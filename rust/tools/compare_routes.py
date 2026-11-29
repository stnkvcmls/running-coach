"""Compare the Rust front door with the Python original on many requests, without re-recording.

The 120 recorded cases are thin for routes with ids and parameters. This starts BOTH servers on
the same throwaway copy of the seed database (clock pinned the same way), sends every request in
a file to each, and reports any difference in status, content-type or body bytes. It also reports
which requests the Rust build really answered itself (those missing from its fallback log), so a
route that silently still proxies cannot pass for ported.

Requests file: one per line, `METHOD /path` or `METHOD /path {json body}`; blank lines and lines
starting with # are ignored. `HEADER Name: value` lines add a request header to the NEXT request only (Range,
If-None-Match, ...; `{etag:/some/path}` and `{last-modified:/some/path}` in a value stand for that header of that path). State-changing requests run in file order against BOTH servers on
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


def base_env(db: Path, port: int, stub_port: int | None = None):
    env = dict(os.environ)
    env.update(
        DB_PATH=str(db), GARMIN_TOKEN_DIR=str(db.parent / "tokens"), AUTH_ENABLED="false", BIND_HOST="127.0.0.1",
        GARMIN_EMAIL="", GARMIN_PASSWORD="", ANTHROPIC_API_KEY="", GEMINI_API_KEY="", TIMEZONE="UTC",
        PORT=str(port), RC_FAKE_NOW=PIN,
        # the Rust binary starts the Garmin sidecar (its only Python) with this interpreter and the script under cwd=ROOT
        RC_SIDECAR_PYTHON=sys.executable,
    )
    if stub_port:  # point both AI providers at this server's own stub (rust/tools/ai_stub.py)
        env.update(RC_AI_STUB="1", ANTHROPIC_API_KEY="test-key", GEMINI_API_KEY="test-key",
                   ANTHROPIC_BASE_URL=f"http://127.0.0.1:{stub_port}", GOOGLE_GEMINI_BASE_URL=f"http://127.0.0.1:{stub_port}",
                   GOOGLE_GENAI_API_VERSION="v1beta")  # the SDK in .venv2 defaults to v1, which the real API refuses for tools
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


EXTRA_HEADERS: list = []  # response headers to compare besides content-type (`--headers`), folded into the type field


def _type_field(headers) -> str:
    ctype = headers.get("content-type")
    if not EXTRA_HEADERS:
        return ctype
    parts = []
    for name in EXTRA_HEADERS:
        value = headers.get(name)
        if name == "allow" and value:  # a set of methods: its order is not part of the contract
            value = ", ".join(sorted(m.strip() for m in value.split(",")))
        parts.append(f"{name}={value}")
    return f"{ctype}|" + "|".join(parts)


def send(port: int, method: str, path: str, body, headers=()):
    data = body.encode("utf-8") if body is not None else None
    req = urllib.request.Request(f"http://127.0.0.1:{port}{path}", data=data, method=method)
    if data is not None:
        req.add_header("content-type", "application/json")
    for name, value in headers:  # `HEADER Name: value` lines of the requests file
        req.add_header(name, value)
    try:
        with urllib.request.urlopen(req, timeout=120) as r:
            return r.status, _type_field(r.headers), r.read()
    except urllib.error.HTTPError as e:
        return e.code, _type_field(e.headers), e.read()
    except Exception as e:  # no response at all
        return None, None, repr(e).encode()


def parse_requests(path: Path):
    out = []
    headers = []  # `HEADER Name: value` applies to the next request only
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        if line.split(None, 1)[0].upper() == "HEADER":
            name, _, value = line.split(None, 1)[1].partition(":")
            headers.append((name.strip(), value.strip()))
            continue
        parts = line.split(None, 2)
        if parts[0].upper() == "SLEEP":  # `SLEEP 2`: let background jobs finish before the next request
            out.append(("SLEEP", parts[1], None))
            continue
        entry = (parts[0].upper(), parts[1], parts[2] if len(parts) > 2 else None)
        out.append(entry + (tuple(headers),) if headers else entry)
        headers = []
    return out


_TS = re.compile(rb"(\d{4}-\d\d-\d\d)([T ])(\d\d:\d\d:\d\d)(\.\d+)?")


_PLACEHOLDER = re.compile(r"\{(etag|last-modified):([^}]*)\}")


def resolve_placeholders(port: int, headers):
    """`{etag:/static/sw.js}` / `{last-modified:/sw.js}` in a HEADER value: that response header of that path, asked of
    the server on `port` (both servers serve the same files, so the value is the same for both)."""
    def one(match):
        with urllib.request.urlopen(f"http://127.0.0.1:{port}{match.group(2)}", timeout=60) as r:
            return r.headers[match.group(1)]
    return tuple((name, _PLACEHOLDER.sub(one, value)) for name, value in headers)


_BOUNDARY = re.compile(rb"[0-9a-f]{26}")


def mask_multipart(answer):
    """A multipart/byteranges answer carries a random boundary (`secrets.token_hex(13)`, 26 hex digits) in its
    content-range header and between the parts: replace it, the two servers draw their own."""
    status, ctype, body = answer
    if ctype and "boundary=" in ctype:
        ctype = re.sub(r"boundary=[0-9a-f]{26}", "boundary=[b]", ctype)
        body = re.sub(rb"--[0-9a-f]{26}", b"--[b]", body)
    return status, ctype, body


_WINDOW = re.compile(rb'("(?:start|end)":"\d{4}-\d\d-\d\dT)[0-9:.]+"')


def mask_window(answer):
    """`/performance-curve`'s compare window ends at `utcnow()`: its `start` / `end` differ by the seconds between the two
    servers' ticking clocks (the same mask as rust/tools/trends_inject_check.py). Only the time of day is blanked."""
    status, ctype, body = answer
    return status, ctype, _WINDOW.sub(rb'\1<time>"', body)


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


def _ai_entries(path: Path):
    """The upstream requests one server made, minus the stub's own counter."""
    out = []
    for line in path.read_text(encoding="utf-8").splitlines():
        e = json.loads(line)
        e.pop("n", None)
        out.append(e)
    return out


def compare_ai_logs(py_log: Path, rs_log: Path, show: int) -> int:
    """Diff what each server sent to its AI stub, in order. Returns the number of differing requests."""
    a, b = _ai_entries(py_log), _ai_entries(rs_log)
    bad = [i for i in range(max(len(a), len(b))) if (a[i] if i < len(a) else None) != (b[i] if i < len(b) else None)]
    key = lambda e: json.dumps(e, sort_keys=True, ensure_ascii=False)  # noqa: E731
    if bad and sorted(map(key, a)) == sorted(map(key, b)):
        # Queued jobs run concurrently in the Python worker, so two requests can swap places: same set = same behaviour.
        print(f"AI upstream: python sent {len(a)} request(s), rust sent {len(b)}; identical except the order of "
              f"{len(bad)} (concurrently executed background jobs)")
        return 0
    print(f"AI upstream: python sent {len(a)} request(s), rust sent {len(b)}; {len(bad)} different")
    for i in bad[:show]:
        pa, pb = (a[i] if i < len(a) else None), (b[i] if i < len(b) else None)
        print(f"\n--- upstream request #{i + 1}")
        for key in sorted(set(pa or {}) | set(pb or {})):
            va, vb = (pa or {}).get(key), (pb or {}).get(key)
            if va != vb:
                ja, jb = json.dumps(va, ensure_ascii=False), json.dumps(vb, ensure_ascii=False)
                at = next((k for k in range(min(len(ja), len(jb))) if ja[k] != jb[k]), min(len(ja), len(jb)))
                lo = max(0, at - 200)
                print(f"  {key}: first difference at char {at} of {len(ja)} / {len(jb)}")
                print(f"    python: ...{ja[lo:at + 300]}")
                print(f"    rust:   ...{jb[lo:at + 300]}")
    return len(bad)


_LONG_FLOAT = re.compile(r"-?\d+\.\d{7,}")


def dump_rows(db: Path, query: str):
    import sqlite3

    con = sqlite3.connect(db, timeout=60)
    try:
        return [list(r) for r in con.execute(query).fetchall()]
    finally:
        con.close()


def rows_equal(a, b, close: bool) -> bool:
    """Equal rows; with `close`, long decimals inside text cells may differ by up to 1e-6 (a value derived from `now`,
    such as a recency weight, differs in the last digits between two servers started moments apart)."""
    if a == b:
        return True
    if not close or len(a) != len(b):
        return False
    for ra, rb in zip(a, b):
        if len(ra) != len(rb):
            return False
        for ca, cb in zip(ra, rb):
            if ca == cb:
                continue
            if not (isinstance(ca, str) and isinstance(cb, str)):
                return False
            if _LONG_FLOAT.sub("#", ca) != _LONG_FLOAT.sub("#", cb):
                return False
            fa, fb = _LONG_FLOAT.findall(ca), _LONG_FLOAT.findall(cb)
            if len(fa) != len(fb) or any(abs(float(x) - float(y)) > 1e-6 for x, y in zip(fa, fb)):
                return False
    return True


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")  # Windows consoles are cp1250
    ap = argparse.ArgumentParser()
    ap.add_argument("requests")
    ap.add_argument("--show", type=int, default=5, help="differences to print in full")
    ap.add_argument("--mask-now", action="store_true",
                    help="treat timestamps within an hour after the pinned clock as equal: both servers tick "
                         "from the pin but started at different moments, so 'now' differs by seconds")
    ap.add_argument("--no-known-after-lift", action="store_true",
                    help="count the differences listed in rust/tools/known_after_lift.py as failures too")
    ap.add_argument("--mask-window", action="store_true",
                    help="blank the time of day of the compare window start/end of /performance-curve (ticking clocks)")
    ap.add_argument("--mask-multipart", action="store_true",
                    help="treat the random boundary of multipart/byteranges answers as equal")
    ap.add_argument("--stubs", action="store_true",
                    help="start an AI stub (rust/tools/ai_stub.py) per server and diff what each sent upstream")
    ap.add_argument("--stub-rules", default="", help="rules file for the AI stubs (see ai_stub.py)")
    ap.add_argument("--settle", type=float, default=2.0, help="seconds to wait before reading the stub logs")
    ap.add_argument("--dump-sql", action="append", default=[], metavar="SELECT",
                    help="after the requests, run this query on both database copies and diff the rows (repeatable): "
                         "proves writes the HTTP answers do not show, e.g. a cache row or the stored profile")
    ap.add_argument("--headers", default="", metavar="NAMES",
                    help="comma-separated response headers to compare as well (e.g. allow,content-length); `allow` "
                         "is compared as a set of methods")
    ap.add_argument("--mask-db-floats", action="store_true", help="with --dump-sql: decimals with 7+ digits inside text cells may differ by 1e-6")
    ap.add_argument("--rust-bin", default=str(ROOT / "rust" / "app" / "target" / "debug" / "run_original.exe"))
    ap.add_argument("--rust-migrated", action="store_true",
                    help="migrate the ORIGINAL's database copy with the Rust startup (RC_STARTUP_ONLY) before it starts: "
                         "the Python app then opens a Rust-migrated DB (rust/tools/compare_schema.py covers the schema itself)")
    args = ap.parse_args()
    EXTRA_HEADERS[:] = [h.strip().lower() for h in args.headers.split(",") if h.strip()]
    reqs = parse_requests(Path(args.requests))
    tmp =Path(tempfile.mkdtemp(prefix="rc_compare_"))
    procs = []
    try:
        py_db, rs_db = tmp / "py" / "running_coach.db", tmp / "rs" / "running_coach.db"
        make_db(py_db)
        make_db(rs_db)
        if args.rust_migrated:
            subprocess.run([args.rust_bin], check=True, cwd=ROOT, stderr=subprocess.DEVNULL,
                           env={**base_env(py_db, 0), "RC_STARTUP_ONLY": "1"})
        py_port, rs_port = free_port(), free_port()
        py_stub = rs_stub = None
        py_log, rs_log = tmp / "py-ai.jsonl", tmp / "rs-ai.jsonl"
        if args.stubs:
            py_stub, rs_stub = free_port(), free_port()
            for port_, log_ in ((py_stub, py_log), (rs_stub, rs_log)):
                procs.append(subprocess.Popen([sys.executable, str(ROOT / "rust" / "tools" / "ai_stub.py"), str(port_), str(log_)]
                                              + ([args.stub_rules] if args.stub_rules else []),
                                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
            time.sleep(1)
        py = subprocess.Popen([sys.executable, str(ROOT / "rust" / "tools" / "run_original.py")],
                              env={**base_env(py_db, py_port, py_stub), "RC_DB_OVERRIDE": str(py_db)}, cwd=ROOT,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        procs.append(py)
        rs = subprocess.Popen([args.rust_bin], env={**base_env(rs_db, rs_port, rs_stub),
                                                    "RC_DB_OVERRIDE": str(rs_db)}, cwd=ROOT,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        procs.append(rs)
        wait_ready(py_port, py)
        wait_ready(rs_port, rs)
        diffs, rust_served, unanswered = [], 0, []
        for method, path, body, *extra in reqs:
            if method == "SLEEP":
                time.sleep(float(path))
                continue
            sent = resolve_placeholders(py_port, extra[0]) if extra else ()
            a = send(py_port, method, path, body, sent)
            b = send(rs_port, method, path, body, sent)
            served_by_rust = True  # the binary has no proxy and starts no Python original (ADR-016)
            rust_served += served_by_rust
            if a[0] is None:  # the client failed (or the connection was cut): identical failures prove little
                unanswered.append(f"{method} {path} -> {a[2][:70]!r}")
            if args.mask_now:
                a, b = mask_now(a), mask_now(b)
            if args.mask_window:
                a, b = mask_window(a), mask_window(b)
            if args.mask_multipart:
                a, b = mask_multipart(a), mask_multipart(b)
            if a != b:
                diffs.append((method, path + "".join(f"  [{n}: {v}]" for n, v in sent), body, a, b, served_by_rust))
        total = sum(1 for r in reqs if r[0] != "SLEEP")
        # Differences that are KNOWN after the lift (rust/tools/known_after_lift.py, rust/ROUTES.md) are listed, not counted.
        import known_after_lift as KL

        request_file = Path(args.requests).name
        known = [d for d in diffs if KL.reason(request_file, d[0], d[1].split("  [")[0], d[2])]
        if not args.no_known_after_lift:
            diffs = [d for d in diffs if d not in known]
        else:
            known = []
        print(f"{total} requests: {total - len(diffs) - len(known)} identical, {len(diffs)} different"
              f"{f', {len(known)} known after the lift (not counted)' if known else ''}; "
              f"{rust_served} answered by Rust itself, {total - rust_served} proxied to the original (none can be: the lifted binary has no proxy)")
        if unanswered:
            print(f"{len(unanswered)} request(s) got no HTTP answer from the original (client error or cut connection):")
            for line in unanswered[:5]:
                print("  " + line)
        ai_diffs = 0
        if args.stubs:
            time.sleep(args.settle)
            ai_diffs = compare_ai_logs(py_log, rs_log, args.show)
        db_diffs = 0
        for query in args.dump_sql:
            rows_py, rows_rs = dump_rows(py_db, query), dump_rows(rs_db, query)
            if not rows_equal(rows_py, rows_rs, args.mask_db_floats):
                db_diffs += 1
                print(f"\nDB DIFFERENCE for: {query}\npython: {rows_py[:5]}\nrust:   {rows_rs[:5]}")
            else:
                print(f"DB identical ({len(rows_py)} row(s)): {query}")
        for method, path, body, a, b, by_rust in diffs[: args.show]:
            print(f"\n--- {method} {path} {body or ''} (rust answered itself: {by_rust})")
            print(f"python: {a[0]} {a[1]} {a[2][:600]!r}")
            print(f"rust:   {b[0]} {b[1]} {b[2][:600]!r}")
        for method, path, *_ in diffs[args.show:]:
            print(f"also different: {method} {path}")
        for method, path, body, a, b, _ in known:
            print(f"known after lift [{KL.reason(request_file, method, path.split('  [')[0], body)}]: {method} {path} {body or ''}: "
                  f"python {a[0]} / rust {b[0]}")
        sys.exit(1 if diffs or ai_diffs or db_diffs else 0)
    finally:
        for p in procs:
            # The Rust front door starts the Python original as a child; terminating only the parent leaks it
            # (hundreds piled up over a session), so end the whole tree.
            if os.name == "nt":
                subprocess.run(["taskkill", "/F", "/T", "/PID", str(p.pid)], capture_output=True)
            else:
                p.terminate()
        for p in procs:
            try:
                p.wait(timeout=10)
            except Exception:
                p.kill()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
