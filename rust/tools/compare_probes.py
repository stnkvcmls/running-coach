"""Raw-request probes against BOTH servers (the Python original and the lifted Rust binary): the inputs that used to be
handed to the original (ADR-016), which the line-oriented request files cannot express (raw bytes, content types).

Probe file (JSON list), each probe: {"m": METHOD, "p": "/path?query", "body": "text" | "bytes_hex": "ff00..", "ct": content type}
(default content type `application/json` when there is a body). Every probe is sent, in order, to both servers (each on its own
copy of the seed database, clock pinned like compare_routes.py); status, content type and body must be equal after
`--mask-now`. A difference listed in `known_after_lift.py` (file name = the probe file's) is printed, not counted.

  .venv2/Scripts/python.exe rust/tools/compare_probes.py rust/tools/requests/lift-probes.json [--setup-sql FILE] [--rust-bin PATH]
Environment: RC_VENV as for compare_routes.py. Build the Rust binary first.
"""
import argparse
import http.client
import json
import os
import sqlite3
import subprocess
import sys
import tempfile
import shutil
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import compare_routes as cr  # noqa: E402
import known_after_lift as KL  # noqa: E402

ROOT = cr.ROOT


def send_raw(port, method, path, body, content_type):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=60)
    try:
        conn.putrequest(method, path, skip_accept_encoding=True)
        if content_type is not None:
            conn.putheader("Content-Type", content_type)
        if body is not None:
            conn.putheader("Content-Length", str(len(body)))
        conn.endheaders(body)
        answer = conn.getresponse()
        return answer.status, answer.getheader("content-type"), answer.read()
    except Exception as e:  # noqa: BLE001
        return None, None, repr(e).encode()
    finally:
        conn.close()


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser()
    ap.add_argument("probes")
    ap.add_argument("--setup-sql", default="", help="SQL script run on both database copies before the servers start")
    ap.add_argument("--show", type=int, default=8)
    ap.add_argument("--mask-now", action="store_true", default=True)
    ap.add_argument("--rust-bin", default=str(ROOT / "rust" / "app" / "target" / "debug" / "run_original.exe"))
    args = ap.parse_args()
    probes = json.loads(Path(args.probes).read_text(encoding="utf-8"))
    tmp = Path(tempfile.mkdtemp(prefix="rc_probes_"))
    procs = []
    try:
        sides = {}
        for name in ("py", "rs"):
            db = tmp / name / "running_coach.db"
            cr.make_db(db)
            if args.setup_sql:
                con = sqlite3.connect(db, timeout=60)
                con.executescript(Path(args.setup_sql).read_text(encoding="utf-8"))
                con.commit()
                con.close()
            port = cr.free_port()
            env = {**cr.base_env(db, port), "RC_DB_OVERRIDE": str(db)}
            cmd = [sys.executable, str(ROOT / "rust" / "tools" / "run_original.py")] if name == "py" else [args.rust_bin]
            proc = subprocess.Popen(cmd, env=env, cwd=ROOT, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            procs.append(proc)
            sides[name] = (port, proc)
        for port, proc in sides.values():
            cr.wait_ready(port, proc)
        diffs, known = [], []
        for probe in probes:
            body = bytes.fromhex(probe["bytes_hex"]) if probe.get("bytes_hex") is not None else (
                probe["body"].encode("utf-8") if probe.get("body") is not None else None)
            content_type = probe.get("ct", "application/json" if body is not None else None)
            a = send_raw(sides["py"][0], probe["m"], probe["p"], body, content_type)
            b = send_raw(sides["rs"][0], probe["m"], probe["p"], body, content_type)
            if args.mask_now:
                a, b = cr.mask_now(a), cr.mask_now(b)
            if a != b:
                key = probe.get("body") if probe.get("body") is not None else probe.get("bytes_hex")
                (known if KL.reason(Path(args.probes).name, probe["m"], probe["p"], key) else diffs).append((probe, a, b))
        total = len(probes)
        print(f"{total} probes: {total - len(diffs) - len(known)} identical, {len(diffs)} different"
              f"{f', {len(known)} known after the lift (not counted)' if known else ''}")
        for probe, a, b in diffs[: args.show]:
            print(f"\n--- {probe['m']} {probe['p']} {probe.get('body') or probe.get('bytes_hex') or ''}")
            print(f"python: {a[0]} {a[1]} {a[2][:400]!r}\nrust:   {b[0]} {b[1]} {b[2][:400]!r}")
        for probe, a, b in known:
            key = probe.get("body") if probe.get("body") is not None else probe.get("bytes_hex")
            print(f"known after lift [{KL.reason(Path(args.probes).name, probe['m'], probe['p'], key)}]: {probe['m']} {probe['p']} "
                  f"{key or ''}: python {a[0]} / rust {b[0]}")
        sys.exit(1 if diffs else 0)
    finally:
        for p in procs:
            if os.name == "nt":
                subprocess.run(["taskkill", "/F", "/T", "/PID", str(p.pid)], capture_output=True)
            else:
                p.terminate()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
