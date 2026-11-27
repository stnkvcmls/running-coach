"""Compare the Rust front door with the Python original on many requests, without re-recording.

The 120 recorded cases are thin for routes with ids and parameters. This starts BOTH servers on
the same throwaway copy of the seed database (clock pinned the same way), sends every request in
a file to each, and reports any difference in status, content-type or body bytes. It also reports
which requests the Rust build really answered itself (those missing from its fallback log), so a
route that silently still proxies cannot pass for ported.

Requests file: one per line, `METHOD /path` or `METHOD /path {json body}`; blank lines and lines
starting with # are ignored. State-changing requests run in file order against BOTH servers on
their own DB copies, so a sequence like POST then GET compares like for like.

Usage (from the repo root, project Python):
  .venv2/Scripts/python.exe rust/tools/compare_routes.py requests.txt [--show 5] [--rust-bin PATH]
Environment: RC_VENV overrides the folder holding the project's virtualenv (worktrees).
"""
import argparse
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from datetime import datetime, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PIN = os.environ.get("RC_FAKE_NOW", "2026-06-23 18:30:00")


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def make_db(dest: Path):
    """A migrated copy of the seed database at `dest` (same steps as rust/tools/reset_db.py)."""
    dest.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy(ROOT / "perf" / "perf.db", dest)
    sys.path.insert(0, str(ROOT))
    from alembic import command
    from alembic.config import Config

    cfg = Config(str(ROOT / "alembic.ini"))
    cfg.set_main_option("sqlalchemy.url", f"sqlite:///{dest}")
    cfg.set_main_option("script_location", str(ROOT / "alembic"))
    command.upgrade(cfg, "head")


def base_env(db: Path, port: int):
    env = dict(os.environ)
    env.update(
        DB_PATH=str(db), GARMIN_TOKEN_DIR=str(db.parent / "tokens"), AUTH_ENABLED="false", BIND_HOST="127.0.0.1",
        GARMIN_EMAIL="", GARMIN_PASSWORD="", ANTHROPIC_API_KEY="", GEMINI_API_KEY="", TIMEZONE="UTC",
        PORT=str(port), RC_FAKE_NOW=PIN,
    )
    return env


def wait_ready(port: int, proc: subprocess.Popen, timeout=120):
    end = time.time() + timeout
    while time.time() < end:
        if proc.poll() is not None:
            raise SystemExit(f"server on :{port} exited early ({proc.returncode})")
        try:
            urllib.request.urlopen(f"http://127.0.0.1:{port}/api/v1/me", timeout=3).read()
            return
        except Exception:
            time.sleep(0.5)
    raise SystemExit(f"server on :{port} never became ready")


def send(port: int, method: str, path: str, body):
    data = body.encode("utf-8") if body is not None else None
    req = urllib.request.Request(f"http://127.0.0.1:{port}{path}", data=data, method=method)
    if data is not None:
        req.add_header("content-type", "application/json")
    try:
        with urllib.request.urlopen(req, timeout=120) as r:
            return r.status, r.headers.get("content-type"), r.read()
    except urllib.error.HTTPError as e:
        return e.code, e.headers.get("content-type"), e.read()
    except Exception as e:  # no response at all
        return None, None, repr(e).encode()


def parse_requests(path: Path):
    out = []
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 2)
        out.append((parts[0].upper(), parts[1], parts[2] if len(parts) > 2 else None))
    return out


_TS = re.compile(rb"(\d{4}-\d\d-\d\d)([T ])(\d\d:\d\d:\d\d)(\.\d+)?")


def mask_now(answer):
    """Replace timestamps in [PIN, PIN + 1h) with [now]; seed-data timestamps stay literal."""
    status, ctype, body = answer
    start = datetime.strptime(PIN, "%Y-%m-%d %H:%M:%S")

    def swap(m):
        try:
            at = datetime.strptime(f"{m.group(1).decode()} {m.group(3).decode()}", "%Y-%m-%d %H:%M:%S")
        except ValueError:
            return m.group(0)
        return b"[now]" if start <= at < start + timedelta(hours=1) else m.group(0)

    return status, ctype, _TS.sub(swap, body)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("requests")
    ap.add_argument("--show", type=int, default=5, help="differences to print in full")
    ap.add_argument("--mask-now", action="store_true",
                    help="treat timestamps within an hour after the pinned clock as equal: both servers tick "
                         "from the pin but started at different moments, so 'now' differs by seconds")
    ap.add_argument("--rust-bin", default=str(ROOT / "rust" / "app" / "target" / "debug" / "run_original.exe"))
    args = ap.parse_args()
    reqs = parse_requests(Path(args.requests))
    tmp = Path(tempfile.mkdtemp(prefix="rc_compare_"))
    procs = []
    try:
        py_db, rs_db = tmp / "py" / "running_coach.db", tmp / "rs" / "running_coach.db"
        make_db(py_db)
        make_db(rs_db)
        py_port, rs_port = free_port(), free_port()
        fb_log = tmp / "fallbacks.log"
        py = subprocess.Popen([sys.executable, str(ROOT / "rust" / "tools" / "run_original.py")],
                              env={**base_env(py_db, py_port), "RC_DB_OVERRIDE": str(py_db)}, cwd=ROOT,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        procs.append(py)
        rs = subprocess.Popen([args.rust_bin], env={**base_env(rs_db, rs_port), "RUST_ANYTHING_FALLBACK_LOG": str(fb_log),
                                                    "RC_DB_OVERRIDE": str(rs_db)}, cwd=ROOT,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        procs.append(rs)
        wait_ready(py_port, py)
        wait_ready(rs_port, rs)
        fb_before = fb_log.read_text(encoding="utf-8") if fb_log.exists() else ""
        diffs, rust_served = [], 0
        for method, path, body in reqs:
            a = send(py_port, method, path, body)
            before = len(fb_log.read_text(encoding="utf-8").splitlines()) if fb_log.exists() else 0
            b = send(rs_port, method, path, body)
            after = len(fb_log.read_text(encoding="utf-8").splitlines()) if fb_log.exists() else 0
            served_by_rust = after == before
            rust_served += served_by_rust
            if args.mask_now:
                a, b = mask_now(a), mask_now(b)
            if a != b:
                diffs.append((method, path, body, a, b, served_by_rust))
        print(f"{len(reqs)} requests: {len(reqs) - len(diffs)} identical, {len(diffs)} different; "
              f"{rust_served} answered by Rust itself, {len(reqs) - rust_served} proxied to the original")
        for method, path, body, a, b, by_rust in diffs[: args.show]:
            print(f"\n--- {method} {path} {body or ''} (rust answered itself: {by_rust})")
            print(f"python: {a[0]} {a[1]} {a[2][:600]!r}")
            print(f"rust:   {b[0]} {b[1]} {b[2][:600]!r}")
        for method, path, *_ in diffs[args.show:]:
            print(f"also different: {method} {path}")
        sys.exit(1 if diffs else 0)
    finally:
        for p in procs:
            p.terminate()
        for p in procs:
            try:
                p.wait(timeout=10)
            except Exception:
                p.kill()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
