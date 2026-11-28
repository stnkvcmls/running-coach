"""Compare the original (in-process garminconnect) and the Rust build (Rust + Garmin sidecar) over the SAME fake Garmin.

For one fake-Garmin scenario (rust/tools/garmin_fake/scenarios/<name>.json) and one clock pin it starts both builds on
their own copy of the seed DB (a user connected to the scenario's account, password Fernet-encrypted under a throwaway
key), runs a requests file against both, and diffs:
  1. the HTTP answers (status, content type, body; `--mask-now` for clock-derived values),
  2. the database, table by table, after the run (rows ordered by id; timestamps within an hour after the pin masked;
     Fernet ciphertexts compared by their plaintext),
  3. what each side asked the fake Garmin: login attempts, token loads/dumps and every HTTP request with its query
     and body, in order,
  4. the token directory tree.
It also reports which requests the Rust build answered itself (the rest were proxied to the original).

Requests file (one per line, `#` comments): `METHOD /path [json body]` as compare_routes.py, plus
  SLEEP seconds                      wait for background work
  HOOK function {"kwargs": {...}}    POST /__rc/garmin/call on both (function-level calls, rust/GARMIN.md)
  SQL statement                      run on BOTH database files at this point ({CIPHER} = encrypted fake password,
                                     {EMAIL} = the scenario account)
Usage (repo root):  .venv2/Scripts/python.exe rust/tools/compare_garmin.py REQUESTS --scenario base [--pin "2026-06-23 18:30:00"]
Environment: RC_VENV overrides the virtualenv folder (worktrees); the Rust binary must be built (cargo build).
"""
import argparse
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def _early(name: str, default: str) -> str:
    """compare_routes reads the clock pin at import time, so the argument is read before importing it."""
    if name in sys.argv:
        return sys.argv[sys.argv.index(name) + 1]
    return default


os.environ["RC_FAKE_NOW"] = _early("--pin", os.environ.get("RC_FAKE_NOW", "2026-06-23 18:30:00"))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import compare_routes as cr  # noqa: E402  (not edited; its helpers are reused)

SCEN = ROOT / "rust" / "tools" / "garmin_fake" / "scenarios"
PIN = cr.PIN
_TS = re.compile(r"(\d{4}-\d\d-\d\d)([T ])(\d\d:\d\d:\d\d)(\.\d+)?")


def mask_text(text: str) -> str:
    start = datetime.strptime(PIN, "%Y-%m-%d %H:%M:%S")

    def swap(m):
        try:
            at = datetime.strptime(f"{m.group(1)} {m.group(3)}", "%Y-%m-%d %H:%M:%S")
        except ValueError:
            return m.group(0)
        return "[now]" if start <= at < start + timedelta(hours=1) else m.group(0)

    return _TS.sub(swap, text)


def parse_file(path: Path):
    out = []
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        verb, _, rest = line.partition(" ")
        verb = verb.upper()
        if verb in ("SLEEP", "SQL"):
            out.append((verb, rest.strip(), None))
        elif verb == "HOOK":
            fn, _, body = rest.strip().partition(" ")
            out.append(("HOOK", fn, body or "{}"))
        else:
            path_, _, body = rest.strip().partition(" ")
            out.append((verb, path_, body or None))
    return out


def db_state(db: Path, fernet) -> dict:
    """{table: [row dicts]} with volatile values normalised."""
    con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    con.row_factory = sqlite3.Row
    out = {}
    for (name,) in con.execute("select name from sqlite_master where type='table' and name not like 'sqlite_%' order by name"):
        if name == "alembic_version":
            continue
        cols = [r[1] for r in con.execute(f"pragma table_info({name})")]
        order = "id" if "id" in cols else "rowid"
        rows = []
        for r in con.execute(f"select * from {name} order by {order}"):
            if name == "sync_status" and r["key"] == "threshold_estimate":
                continue  # a cache the AI context fills when the original's job worker runs: worker timing, not Garmin data
            d = {}
            for c in cols:
                v = r[c]
                if isinstance(v, str):
                    if name == "users" and c == "garmin_password_encrypted":
                        try:
                            v = "<decrypts to %s>" % fernet.decrypt(v.encode()).decode()
                        except Exception:
                            v = "<undecryptable>"
                    else:
                        v = mask_text(v)
                        if name == "sync_status" and r["key"] == "threshold_estimate":
                            # a cached estimate whose `weight`s decay with the (pinned, ticking) clock: not Garmin data
                            v = re.sub(r'"weight": [0-9.e-]+', '"weight": [t]', v)
                d[c] = v
            if name == "ai_jobs":  # what was enqueued is compared; whether the original's worker already ran it is timing
                for k in ("status", "attempts", "error_message", "started_at", "completed_at", "updated_at", "result_json"):
                    d.pop(k, None)
            rows.append(d)
        out[name] = rows
    con.close()
    return out


def diff_db(a: dict, b: dict, show: int) -> int:
    bad = 0
    for table in sorted(set(a) | set(b)):
        ra, rb = a.get(table), b.get(table)
        if ra == rb:
            continue
        bad += 1
        print(f"\nDB table {table}: python {len(ra or [])} rows, rust {len(rb or [])} rows")
        shown = 0
        for i in range(max(len(ra or []), len(rb or []))):
            x = (ra or [])[i] if i < len(ra or []) else None
            y = (rb or [])[i] if i < len(rb or []) else None
            if x != y and shown < show:
                shown += 1
                print(f"  row #{i + 1}")
                for k in sorted(set(x or {}) | set(y or {})):
                    if (x or {}).get(k) != (y or {}).get(k):
                        print(f"    {k}: python={str((x or {}).get(k))[:200]!r}")
                        print(f"    {' ' * len(k)}  rust  ={str((y or {}).get(k))[:200]!r}")
    return bad


def read_log(path: Path):
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


def tree(root: Path):
    if not root.exists():
        return {}
    return {str(p.relative_to(root)).replace("\\", "/"): p.read_text(encoding="utf-8") for p in sorted(root.rglob("*")) if p.is_file()}


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser()
    ap.add_argument("requests")
    ap.add_argument("--scenario", default="base")
    ap.add_argument("--pin", default=PIN)
    ap.add_argument("--show", type=int, default=4)
    ap.add_argument("--mask-now", action="store_true", help="timestamps within an hour after the pin compare equal")
    ap.add_argument("--no-user", action="store_true", help="leave the seed user unconnected (no garmin_email)")
    ap.add_argument("--rust-bin", default=str(ROOT / "rust" / "app" / "target" / "debug" / "run_original.exe"))
    ap.add_argument("--settle", type=float, default=1.0)
    ap.add_argument("--trace", action="store_true", help="print every request with the original's answer")
    ap.add_argument("--keep", action="store_true", help="keep the temp dir (DBs, logs) and print its path")
    args = ap.parse_args()

    from cryptography.fernet import Fernet

    scenario_path = SCEN / f"{args.scenario}.json"
    scenario = json.loads(scenario_path.read_text(encoding="utf-8"))
    email = next(iter(scenario["accounts"]))
    password = scenario["accounts"][email]["password"]
    key = Fernet.generate_key().decode()
    fernet = Fernet(key.encode())
    cipher = fernet.encrypt(password.encode()).decode()
    reqs = parse_file(Path(args.requests))

    tmp = Path(tempfile.mkdtemp(prefix="rc_garmin_"))
    procs = []
    try:
        py_db, rs_db = tmp / "py" / "running_coach.db", tmp / "rs" / "running_coach.db"
        cr.make_db(py_db)
        cr.make_db(rs_db)
        for db in (py_db, rs_db):
            if not args.no_user:
                con = sqlite3.connect(db)
                con.execute("update users set garmin_email=?, garmin_password_encrypted=? where id=1", (email, cipher))
                con.commit()
                con.close()
        py_log, rs_log = tmp / "py-garmin.jsonl", tmp / "rs-garmin.jsonl"
        py_port, rs_port = cr.free_port(), cr.free_port()
        common = {"ENCRYPTION_KEY": key, "RC_FAKE_GARMIN": str(scenario_path), "DAILY_SYNC_WINDOW_DAYS": "3"}
        fb_log = tmp / "fallbacks.log"
        py_env = {**cr.base_env(py_db, py_port), **common, "RC_DB_OVERRIDE": str(py_db), "RC_FAKE_GARMIN_LOG": str(py_log)}
        rs_env = {**cr.base_env(rs_db, rs_port), **common, "RC_DB_OVERRIDE": str(rs_db), "RC_FAKE_GARMIN_LOG": str(rs_log),
                  "RC_GARMIN_TEST_HOOKS": "1", "RUST_ANYTHING_FALLBACK_LOG": str(fb_log)}
        py = subprocess.Popen([sys.executable, str(ROOT / "rust" / "tools" / "run_original.py")], env=py_env, cwd=ROOT,
                              stdout=subprocess.DEVNULL, stderr=open(tmp / "py.err", "wb"))
        procs.append(py)
        rs = subprocess.Popen([args.rust_bin], env=rs_env, cwd=ROOT, stdout=subprocess.DEVNULL, stderr=open(tmp / "rs.err", "wb"))
        procs.append(rs)
        cr.wait_ready(py_port, py)
        cr.wait_ready(rs_port, rs)

        diffs, rust_served, total = [], 0, 0
        for verb, path, body in reqs:
            if verb == "SLEEP":
                time.sleep(float(path))
                continue
            if verb == "SQL":
                for db in (py_db, rs_db):
                    con = sqlite3.connect(db, timeout=30)
                    con.execute(path.replace("{CIPHER}", cipher).replace("{EMAIL}", email))
                    con.commit()
                    con.close()
                continue
            method, target, payload = ("POST", "/__rc/garmin/call", json.dumps({"fn": path, "kwargs": json.loads(body).get("kwargs", {})})) \
                if verb == "HOOK" else (verb, path, body)
            payload = payload.replace("{CIPHER}", cipher).replace("{EMAIL}", email) if payload else payload
            a = cr.send(py_port, method, target, payload)
            before = len(fb_log.read_text(encoding="utf-8").splitlines()) if fb_log.exists() else 0
            b = cr.send(rs_port, method, target, payload)
            after = len(fb_log.read_text(encoding="utf-8").splitlines()) if fb_log.exists() else 0
            total += 1
            by_rust = after == before
            if args.trace:
                print(f"  {method} {target} {(payload or '')[:70]} -> {a[0]} {a[2][:160]!r}")
            rust_served += by_rust
            if args.mask_now:
                a, b = cr.mask_now(a), cr.mask_now(b)
            if a != b:
                diffs.append((method, target, payload, a, b, by_rust))
        time.sleep(args.settle)

        print(f"scenario {args.scenario} @ {PIN}: {total} requests: {total - len(diffs)} identical, {len(diffs)} different; "
              f"{rust_served} answered by Rust itself, {total - rust_served} proxied to the original")
        for method, target, payload, a, b, by_rust in diffs[: args.show]:
            print(f"\n--- {method} {target} {payload or ''} (rust answered itself: {by_rust})")
            print(f"python: {a[0]} {a[1]} {a[2][:500]!r}")
            print(f"rust:   {b[0]} {b[1]} {b[2][:500]!r}")

        bad_db = diff_db(db_state(py_db, fernet), db_state(rs_db, fernet), args.show)
        print(f"database: {'identical' if not bad_db else f'{bad_db} table(s) differ'}")

        la, lb = read_log(py_log), read_log(rs_log)
        bad_log = 0
        if la != lb:
            bad_log = 1
            print(f"\nGarmin calls: python made {len(la)}, rust+sidecar made {len(lb)}")
            for i in range(max(len(la), len(lb))):
                x, y = (la[i] if i < len(la) else None), (lb[i] if i < len(lb) else None)
                if x != y:
                    print(f"  first difference at call #{i + 1}\n    python: {x}\n    rust:   {y}")
                    break
        else:
            print(f"Garmin calls: identical ({len(la)} calls, same order and arguments)")
        ta, tb = tree(py_db.parent / "tokens"), tree(rs_db.parent / "tokens")
        bad_tok = ta != tb
        print(f"token dirs: {'identical' if not bad_tok else f'differ python={sorted(ta)} rust={sorted(tb)}'}")
        sys.exit(1 if diffs or bad_db or bad_log or bad_tok else 0)
    finally:
        for p in procs:
            if os.name == "nt":
                subprocess.run(["taskkill", "/F", "/T", "/PID", str(p.pid)], capture_output=True)
            else:
                p.terminate()
        for p in procs:
            try:
                p.wait(timeout=10)
            except Exception:
                p.kill()
        if args.keep:
            print("kept", tmp)
        else:
            shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
