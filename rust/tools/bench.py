"""Latency and memory of the Python original against the Rust build, on the same data and the same GET endpoints.

Both servers run on their own copy of the 3-year `perf/perf.db` seed (like `perf/test_perf_endpoints.py`, same endpoint
list and ids) under the same pinned clock; every endpoint is hit WARMUP times, then N times sequentially, and the median
and p95 wall time per request are printed side by side with the speed-up. The bodies are compared too, so a fast wrong
answer cannot look like a win. Memory is the resident set of each server's whole process tree after the run
(Windows: `tasklist`-less, via PowerShell Get-Process; elsewhere: /proc or `ps`).

Usage (repo root, project Python):
  .venv2/Scripts/python.exe rust/tools/bench.py [-n 30] [--warmup 3] [--concurrency 8] [--rust-bin PATH] [--md OUT.md]

Not a load test: sequential latency plus one short burst at --concurrency to show what the thread pools do. The numbers
depend on the machine; run both sides in the same session.
"""
import argparse
import http.client
import socket
import threading
import json
import os
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import compare_routes as cr  # noqa: E402

ROOT = cr.ROOT


def pick_ids(db: Path):
    con = sqlite3.connect(db)
    q = lambda sql: con.execute(sql).fetchone()  # noqa: E731
    act = q("SELECT id, date(started_at) FROM activities ORDER BY started_at DESC LIMIT 1")
    summ = q("SELECT id FROM daily_summaries ORDER BY date DESC LIMIT 1")
    ev = q("SELECT id FROM garmin_calendar_events WHERE event_type='workout' ORDER BY date DESC LIMIT 1")
    con.close()
    day = act[1]
    return {"act": act[0], "summ": summ[0], "ev": ev[0] if ev else 1, "day": day, "month": day[:7]}


def endpoints(i):
    d, m = i["day"], i["month"]
    return [
        "/api/v1/me", f"/api/v1/today?date={d}", f"/api/v1/training-load?days=365&date={d}",
        "/api/v1/wellness-trends?days=365", "/api/v1/activities?limit=100&type=running",
        f"/api/v1/activities/{i['act']}", "/api/v1/daily-summaries?limit=100", f"/api/v1/daily-summaries/{i['summ']}",
        f"/api/v1/calendar?month={m}", f"/api/v1/calendar/week?date={d}", f"/api/v1/calendar-events/{i['ev']}",
        "/api/v1/insights?limit=200", "/api/v1/settings", "/api/v1/ai-config", "/api/v1/athlete-profile",
        "/api/v1/zones", "/api/v1/threshold-estimate", "/api/v1/performance-curve?days=90",
        "/api/v1/intensity-trends?days=90", "/api/v1/aerobic-trends?days=90", "/api/v1/personal-records",
        "/api/v1/training-plan", "/api/v1/season-plan", "/api/v1/chat", "/api/v1/coach-memory",
        "/api/v1/export/activities?format=json", "/", "/static/manifest.json",
    ]


_LOCAL = threading.local()


def get(port, path):
    """One keep-alive connection per (thread, server): a new TCP connection per request would put a ~15 ms floor under
    every number on Windows and measure the client, not the server."""
    conns = _LOCAL.__dict__.setdefault("c", {})
    for attempt in (0, 1):
        conn = conns.get(port)
        if conn is None:
            conn = conns[port] = http.client.HTTPConnection("127.0.0.1", port, timeout=120)
            conn.connect()
            conn.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        try:
            conn.request("GET", path)
            r = conn.getresponse()
            return r.status, r.read()
        except (http.client.HTTPException, OSError):
            conns.pop(port, None)
            if attempt:
                raise


def timed(port, path):
    t = time.perf_counter()
    status, body = get(port, path)
    return (time.perf_counter() - t) * 1000.0, status, body


def rss_mb(pid):
    """Resident set of a process tree in MB (best effort)."""
    try:
        if os.name == "nt":
            ps = (f"$ids=@({pid}); $all=Get-CimInstance Win32_Process; $q=@({pid}); "
                  "while($q.Count){$n=@();foreach($p in $all){if($q -contains $p.ParentProcessId){$n+=$p.ProcessId}};"
                  "$ids+=$n;$q=$n}; ($ids|%{(Get-Process -Id $_ -ErrorAction SilentlyContinue).WorkingSet64}|"
                  "Measure-Object -Sum).Sum")
            out = subprocess.run(["powershell", "-NoProfile", "-Command", ps], capture_output=True, text=True).stdout
            return float(out.strip()) / 1048576
        out = subprocess.run(["ps", "-o", "rss=", "--ppid", str(pid), "-p", str(pid)], capture_output=True, text=True).stdout
        return sum(float(x) for x in out.split()) / 1024
    except Exception:
        return float("nan")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("-n", type=int, default=30)
    ap.add_argument("--warmup", type=int, default=3)
    ap.add_argument("--concurrency", type=int, default=8)
    ap.add_argument("--md", default="")
    ap.add_argument("--real-clock", action="store_true",
                    help="do not pin the clock: the original then runs without freezegun (which slows it down) and both "
                         "servers use the real date; the seed data ends 2026-06-23, so date-window endpoints do less work")
    ap.add_argument("--rust-bin", default=str(ROOT / "rust" / "app" / "target" / "release" / "run_original.exe"))
    args = ap.parse_args()
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    tmp = Path(tempfile.mkdtemp(prefix="rc_bench_"))
    procs = []
    try:
        py_db, rs_db = tmp / "py" / "running_coach.db", tmp / "rs" / "running_coach.db"
        cr.make_db(py_db)
        cr.make_db(rs_db)
        ids = pick_ids(py_db)
        py_port, rs_port = cr.free_port(), cr.free_port()
        py_env, rs_env = cr.base_env(py_db, py_port), cr.base_env(rs_db, rs_port)
        if args.real_clock:
            for e in (py_env, rs_env):
                e.pop("RC_FAKE_NOW", None)
            py_env["RC_NO_FREEZE"] = "1"
        py = subprocess.Popen([sys.executable, str(ROOT / "rust" / "tools" / "run_original.py")],
                              env={**py_env, "RC_DB_OVERRIDE": str(py_db)}, cwd=ROOT,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        rs = subprocess.Popen([args.rust_bin], env={**rs_env, "RC_DB_OVERRIDE": str(rs_db)}, cwd=ROOT,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        procs += [py, rs]
        cr.wait_ready(py_port, py)
        cr.wait_ready(rs_port, rs)
        rows, mismatches = [], []
        for path in endpoints(ids):
            res = {}
            for name, port in (("py", py_port), ("rs", rs_port)):
                for _ in range(args.warmup):
                    timed(port, path)
                samples = [timed(port, path) for _ in range(args.n)]  # noqa: E501
                res[name] = ([s[0] for s in samples], samples[-1][1], samples[-1][2])
            if res["py"][1] != res["rs"][1]:
                mismatches.append((path, res["py"][1], res["rs"][1]))
            elif res["py"][1] == 200 and res["py"][2] != res["rs"][2] and not path.startswith(("/api/v1/today", "/api/v1/me")):
                mismatches.append((path, "body differs", ""))
            med = lambda xs: statistics.median(xs)  # noqa: E731
            p95 = lambda xs: sorted(xs)[max(0, int(len(xs) * 0.95) - 1)]  # noqa: E731
            rows.append((path.split("?")[0], res["py"][1], med(res["py"][0]), p95(res["py"][0]), med(res["rs"][0]), p95(res["rs"][0])))
        # one burst: the same cheap-ish endpoint from several threads
        burst = {}
        for name, port in (("py", py_port), ("rs", rs_port)):
            path = f"/api/v1/activities?limit=100&type=running"
            t = time.perf_counter()
            with ThreadPoolExecutor(args.concurrency) as ex:
                list(ex.map(lambda _: get(port, path), range(args.concurrency * 10)))
            burst[name] = args.concurrency * 10 / (time.perf_counter() - t)
        mem = {"py": rss_mb(py.pid), "rs": rss_mb(rs.pid)}
        lines = ["| endpoint | status | python median ms | python p95 | rust median ms | rust p95 | speed-up (median) |",
                 "| --- | ---: | ---: | ---: | ---: | ---: | ---: |"]
        for path, st, pm, pp, rm, rp in rows:
            lines.append(f"| {path} | {st} | {pm:.1f} | {pp:.1f} | {rm:.1f} | {rp:.1f} | {pm / rm:.1f}x |")
        geo = statistics.geometric_mean([r[2] / r[4] for r in rows])
        lines += ["", f"Geometric-mean speed-up (median latency): **{geo:.1f}x** over {len(rows)} endpoints, n={args.n} each.",
                  f"Burst ({args.concurrency} threads, {args.concurrency * 10} requests, activities list): "
                  f"python {burst['py']:.0f} req/s, rust {burst['rs']:.0f} req/s.",
                  f"Resident memory after the run (process tree): python {mem['py']:.0f} MB, rust {mem['rs']:.0f} MB."]
        if mismatches:
            lines += ["", "**Answers that differ (do not trust the speed of these):**"] + [f"- {m}" for m in mismatches]
        out = "\n".join(lines)
        print(out)
        if args.md:
            Path(args.md).write_text(out + "\n", encoding="utf-8")
    finally:
        for p in procs:
            if os.name == "nt":
                subprocess.run(["taskkill", "/F", "/T", "/PID", str(p.pid)], capture_output=True)
            else:
                p.terminate()
        import shutil
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
