"""compare_routes.py for BACKGROUND JOBS: the `ai_jobs` queue, the `insights` it writes, and what the worker sends upstream.

compare_routes.py diffs HTTP answers and the requests each server sent to its AI stub. The AI job worker adds
state that no HTTP answer shows: the `ai_jobs` / `insights` / `activities.ai_analyzed` tables, and WHEN a job
changes state (30 s polls, retries). This script runs the same two servers the same way (it imports its helpers;
compare_routes.py itself is untouched) and in addition

  * runs SQL statements on both database copies at a chosen point of the request list (`SQL ...`),
  * dumps the tables at chosen points (`SNAPSHOT name`) and at the end and diffs them (timestamps near the
    pinned clock are masked like `--mask-now`; the ids of concurrently written insights are ignored),
  * polls both databases every 0.25 s while `SLEEP n` waits, so it knows when each job changed `(status, attempts)`:
    the sequence of states must be equal, and the gap between two states of the same job must agree within
    `--gap-tolerance` seconds (the two servers started a few seconds apart, so absolute times never agree).

Requests file: as compare_routes.py (`METHOD /path [json]`, `SLEEP n`, `#` comments) plus
    SQL <one or more statements>       run on both DBs (sqlite3 executescript), e.g. INSERT INTO ai_jobs ...
    SNAPSHOT <name>                    diff the tables now
Typical flow: POST /activities/N/analyze (or SQL INSERT INTO ai_jobs ...), SLEEP 40 (one 30 s poll), SNAPSHOT a, ...

Usage (repo root, project Python; RC_VENV as for compare_routes.py):
  .venv2/Scripts/python.exe rust/tools/compare_jobs.py rust/tools/requests/jobs-x.txt [--stub-rules RULES.json]
      [--mask-now] [--show 5] [--gap-tolerance 3] [--rust-bin PATH] [--setup-sql FILE] [--tables extra,tables]
The Rust build runs the worker itself (ADR-012); the Python original runs its own. Exit code 1 on any difference.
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

sys.path.insert(0, str(Path(__file__).resolve().parent))
import compare_routes as cr  # noqa: E402

ROOT = cr.ROOT
PIN = cr.PIN
_TS = re.compile(r"^\d{4}-\d\d-\d\d[ T]\d\d:\d\d:\d\d(\.\d+)?$")


def connect(path: Path):
    con = sqlite3.connect(path, timeout=60)
    con.row_factory = sqlite3.Row
    return con


def mask_ts(value):
    """Timestamps in [PIN, PIN + 1h) -> '[now]' (the servers' ticking clocks differ by seconds); others stay."""
    if isinstance(value, str) and _TS.match(value):
        start = datetime.strptime(PIN, "%Y-%m-%d %H:%M:%S")
        try:
            at = datetime.strptime(value.replace("T", " ")[:19], "%Y-%m-%d %H:%M:%S")
        except ValueError:
            return value
        if start <= at < start + timedelta(hours=1):
            return "[now]"
    return value


def dump(db: Path, extra_tables):
    """The comparable state of one server's database, as plain JSON-able values."""
    con = connect(db)
    try:
        jobs = [{k: mask_ts(r[k]) for k in r.keys()} for r in con.execute("SELECT * FROM ai_jobs ORDER BY id")]
        # Concurrent jobs write their insights in no fixed order: compare as a set, without the autoincrement id.
        insights = sorted(
            (json.dumps({k: mask_ts(r[k]) for k in r.keys() if k != "id"}, sort_keys=True, ensure_ascii=False)
             for r in con.execute("SELECT * FROM insights")))
        analyzed = [(r["id"], r["ai_analyzed"]) for r in con.execute("SELECT id, ai_analyzed FROM activities ORDER BY id")]
        out = {"ai_jobs": jobs, "insights": insights, "activities.ai_analyzed": analyzed}
        for table in extra_tables:
            out[table] = sorted(json.dumps({k: mask_ts(r[k]) for k in r.keys()}, sort_keys=True, default=str)
                                for r in con.execute(f"SELECT * FROM {table}"))  # noqa: S608 (a test tool)
        return out
    finally:
        con.close()


def diff_dumps(label, a, b, show):
    """Print the differences of two dumps; returns how many tables differ."""
    bad = 0
    for table in a:
        if a[table] == b[table]:
            continue
        bad += 1
        pa, pb = a[table], b[table]
        print(f"--- {label}: table {table} differs (python {len(pa)} rows, rust {len(pb)} rows)")
        if table == "ai_jobs":
            for ja, jb in zip(pa, pb):
                if ja != jb:
                    cols = [k for k in ja if ja[k] != jb.get(k)]
                    print(f"  job {ja['id']}: " + "; ".join(f"{k}: python={ja[k]!r} rust={jb.get(k)!r}" for k in cols))
        else:
            only_a = [x for x in pa if x not in pb][:show]
            only_b = [x for x in pb if x not in pa][:show]
            for x in only_a:
                print(f"  only python: {str(x)[:700]}")
            for x in only_b:
                print(f"  only rust:   {str(x)[:700]}")
    return bad


def parse(path: Path, defines=()):
    out = []
    text = path.read_text(encoding="utf-8")
    for name, value in defines:  # `--define ACT=9101` replaces {ACT}
        text = text.replace("{" + name + "}", value)
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        head = line.split(None, 1)
        word = head[0].upper()
        if word in ("SQL", "SNAPSHOT", "SLEEP"):
            out.append((word, head[1] if len(head) > 1 else "", None))
            continue
        parts = line.split(None, 2)
        out.append((parts[0].upper(), parts[1], parts[2] if len(parts) > 2 else None))
    return out


class Timeline:
    """`(status, attempts)` changes per job, observed by polling one database."""

    def __init__(self, db: Path):
        self.db, self.last, self.events = db, {}, []

    def poll(self, now):
        con = connect(self.db)
        try:
            for r in con.execute("SELECT id, status, attempts FROM ai_jobs"):
                state = (r["status"], r["attempts"])
                if self.last.get(r["id"]) != state:
                    self.last[r["id"]] = state
                    self.events.append((now, r["id"], state))
        finally:
            con.close()


_RECENT = re.compile(r"## Recent Insights \(avoid repeating these\)\n(?:- [^\n]*(?:\n|$))*")


def _mask_recent(value):
    if isinstance(value, str):
        return _RECENT.sub("## Recent Insights [masked]\n", value)
    if isinstance(value, list):
        return [_mask_recent(v) for v in value]
    if isinstance(value, dict):
        return {k: _mask_recent(v) for k, v in value.items()}
    return value


def masked_copy(path: Path):
    """The stub log with the "Recent Insights" section of each prompt blanked. That section lists the last three
    insights, so when jobs run CONCURRENTLY it depends on which of them finished first (also between two runs of the
    Python original alone); scenarios with one job at a time compare it byte for byte instead."""
    out = path.with_suffix(".masked.jsonl")
    with open(path, encoding="utf-8") as src, open(out, "w", encoding="utf-8") as dst:
        for line in src:
            entry = json.loads(line)
            entry["body"] = _mask_recent(entry["body"])
            dst.write(json.dumps(entry, ensure_ascii=False) + "\n")
    return out


def clusters(t: Timeline, gap):
    """The finished/retried states in time order, events less than `gap` seconds apart grouped (their order is noise)."""
    events = sorted((at, job, state) for at, job, state in t.events if state[0] != "running" and state[1] > 0)
    groups, last = [], None
    for at, job, state in events:
        if last is None or at - last >= gap:
            groups.append(set())
        groups[-1].add((job, state))
        last = at
    return groups


def compare_timelines(py: Timeline, rs: Timeline, tolerance, show):
    """Same sequence of (status, attempts) per job, 'running' left out; the gap between consecutive states of a job within
    `tolerance` seconds.
    (The wait of a new job for its first claim is not compared: it depends on where the 30 s grid of each worker is.)"""
    def per_job(t):
        jobs = {}
        for at, job, state in t.events:
            if state[0] != "running":  # the Rust worker often finishes a job between two 0.25 s polls, Python rarely
                jobs.setdefault(job, []).append((at, state))
        return jobs

    a, b = per_job(py), per_job(rs)
    bad = 0
    ca, cb = clusters(py, tolerance), clusters(rs, tolerance)
    if ca != cb:
        bad += 1
        print("--- the order in which jobs changed state differs (groups of events less than "
              f"{tolerance}s apart)\n  python: {[sorted(g) for g in ca]}\n  rust:   {[sorted(g) for g in cb]}")
    for job in sorted(set(a) | set(b)):
        sa, sb = [s for _, s in a.get(job, [])], [s for _, s in b.get(job, [])]
        if sa != sb:
            bad += 1
            print(f"--- job {job}: state sequence differs\n  python: {sa}\n  rust:   {sb}")
            continue
        skip = 1 if sa[0][1] == 0 else 0  # a job seen with 0 attempts waits for the next poll: that wait is grid phase
        gaps_a = [round(y[0] - x[0], 1) for x, y in zip(a[job][skip:], a[job][skip + 1:])]
        gaps_b = [round(y[0] - x[0], 1) for x, y in zip(b[job][skip:], b[job][skip + 1:])]
        late = [i for i, (x, y) in enumerate(zip(gaps_a, gaps_b)) if abs(x - y) > tolerance]
        if late:
            bad += 1
            print(f"--- job {job}: timing differs beyond {tolerance}s\n  states: {sa}\n  python gaps: {gaps_a}\n  rust gaps:   {gaps_b}")
        elif show and len(sa) > 2:
            print(f"job {job}: {len(sa)} states, gaps python {gaps_a} / rust {gaps_b}")
    return bad


def check_worker(expect, py_out: Path, rs_out: Path):
    """Exactly one process runs the job worker (ADR-012). The Rust front door and the Python app each log one line."""
    py_text = py_out.read_text(encoding="utf-8", errors="replace")
    rs_text = rs_out.read_text(encoding="utf-8", errors="replace")
    rust_runs = "AI job worker: Rust" in rs_text
    rust_left = "AI job worker: Python (RC_ORIGINAL_JOBS" in rs_text
    child_runs = "AI job worker: Python\n" in rs_text.replace("\r\n", "\n")
    child_skips = "AI job worker: skipped (RC_PYTHON_JOBS=0" in rs_text
    own = "AI job worker: Python" in py_text
    ok = own and (
        (expect == "rust" and rust_runs and child_skips and not child_runs and not rust_left)
        or (expect == "python" and rust_left and child_runs and not rust_runs and not child_skips))
    print(f"job worker owner: expected {expect}; rust build: rust worker={rust_runs}, python child worker={child_runs}, "
          f"python child skipped={child_skips}; python original runs its own={own} -> {'ok' if ok else 'WRONG'}")
    return 0 if ok else 1


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser()
    ap.add_argument("requests")
    ap.add_argument("--show", type=int, default=5)
    ap.add_argument("--mask-now", action="store_true")
    ap.add_argument("--stub-rules", default="")
    ap.add_argument("--settle", type=float, default=2.0)
    ap.add_argument("--gap-tolerance", type=float, default=3.0)
    ap.add_argument("--setup-sql", default="", help="SQL script run on both DB copies before the servers start")
    ap.add_argument("--define", action="append", default=[], help="NAME=VALUE: replaces {NAME} in the requests file")
    ap.add_argument("--tables", default="", help="extra tables to diff (comma separated)")
    ap.add_argument("--rust-env", default="", help="extra environment for the Rust build only, NAME=VALUE[,NAME=VALUE]")
    ap.add_argument("--python-env", default="", help="extra environment for the Python original only")
    ap.add_argument("--mask-recent-insights", action="store_true",
                    help="blank the 'Recent Insights' prompt section before diffing the stub logs (concurrent jobs)")
    ap.add_argument("--expect-worker", choices=["rust", "python"], default="rust",
                    help="who must run the job worker in the Rust build (ADR-012): checked from the processes' log lines")
    ap.add_argument("--rust-bin", default=str(ROOT / "rust" / "app" / "target" / "debug" / "run_original.exe"))
    args = ap.parse_args()
    reqs = parse(Path(args.requests), [d.split("=", 1) for d in args.define])
    extra_tables = [t for t in args.tables.split(",") if t]
    tmp = Path(tempfile.mkdtemp(prefix="rc_jobs_"))
    procs = []

    def envs(spec):
        return dict(kv.split("=", 1) for kv in spec.split(",") if kv)

    try:
        py_db, rs_db = tmp / "py" / "running_coach.db", tmp / "rs" / "running_coach.db"
        cr.make_db(py_db)
        cr.make_db(rs_db)
        if args.setup_sql:
            for dest in (py_db, rs_db):
                con = sqlite3.connect(dest, timeout=60)
                con.executescript(Path(args.setup_sql).read_text(encoding="utf-8"))
                con.commit()
                con.close()
        py_port, rs_port = cr.free_port(), cr.free_port()
        py_stub, rs_stub = cr.free_port(), cr.free_port()
        py_log, rs_log = tmp / "py-ai.jsonl", tmp / "rs-ai.jsonl"
        for port_, log_ in ((py_stub, py_log), (rs_stub, rs_log)):
            procs.append(subprocess.Popen([sys.executable, str(ROOT / "rust" / "tools" / "ai_stub.py"), str(port_), str(log_)]
                                          + ([args.stub_rules] if args.stub_rules else []),
                                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        time.sleep(1)
        fb_log = tmp / "fallbacks.log"
        py_out, rs_out = tmp / "py.out", tmp / "rs.out"
        py = subprocess.Popen([sys.executable, str(ROOT / "rust" / "tools" / "run_original.py")],
                              env={**cr.base_env(py_db, py_port, py_stub), "RC_DB_OVERRIDE": str(py_db), **envs(args.python_env)},
                              cwd=ROOT, stdout=open(py_out, "wb"), stderr=subprocess.STDOUT)
        procs.append(py)
        rs = subprocess.Popen([args.rust_bin], env={**cr.base_env(rs_db, rs_port, rs_stub), "RUST_ANYTHING_FALLBACK_LOG": str(fb_log),
                                                    "RC_DB_OVERRIDE": str(rs_db), **envs(args.rust_env)},
                              cwd=ROOT, stdout=open(rs_out, "wb"), stderr=subprocess.STDOUT)
        procs.append(rs)
        cr.wait_ready(py_port, py)
        cr.wait_ready(rs_port, rs)
        t_py, t_rs = Timeline(py_db), Timeline(rs_db)
        begin = time.time()
        fb_lines = lambda: len(fb_log.read_text(encoding="utf-8").splitlines()) if fb_log.exists() else 0  # noqa: E731
        diffs, served, snapshots, snap_bad = [], 0, 0, 0
        both = (py_db, rs_db)
        for method, path, body in reqs:
            if method == "SLEEP":
                end = time.time() + float(path)
                while time.time() < end:
                    now = time.time() - begin
                    t_py.poll(now)
                    t_rs.poll(now)
                    time.sleep(0.25)
                continue
            if method == "SQL":
                for dest in both:
                    con = sqlite3.connect(dest, timeout=60)
                    con.executescript(path)
                    con.commit()
                    con.close()
                now = time.time() - begin
                t_py.poll(now)
                t_rs.poll(now)
                continue
            if method == "SNAPSHOT":
                t_py.poll(time.time() - begin)
                t_rs.poll(time.time() - begin)
                snapshots += 1
                snap_bad += diff_dumps(f"snapshot {path}", dump(py_db, extra_tables), dump(rs_db, extra_tables), args.show)
                continue
            a = cr.send(py_port, method, path, body)
            before = fb_lines()
            b = cr.send(rs_port, method, path, body)
            served += fb_lines() == before
            now = time.time() - begin
            t_py.poll(now)
            t_rs.poll(now)
            if args.mask_now:
                a, b = cr.mask_now(a), cr.mask_now(b)
            if a != b:
                diffs.append((method, path, body, a, b))
        total = sum(1 for r in reqs if r[0] not in ("SLEEP", "SQL", "SNAPSHOT"))
        print(f"{total} requests: {total - len(diffs)} identical, {len(diffs)} different; "
              f"{served} answered by Rust itself, {total - served} proxied to the original")
        time.sleep(args.settle)
        t_py.poll(time.time() - begin)
        t_rs.poll(time.time() - begin)
        final_bad = diff_dumps("final", dump(py_db, extra_tables), dump(rs_db, extra_tables), args.show)
        print(f"tables: {snapshots + 1} snapshot(s), {snap_bad + final_bad} table difference(s)")
        timing_bad = compare_timelines(t_py, t_rs, args.gap_tolerance, args.show)
        print(f"job timelines: {len(set(t_py.last) | set(t_rs.last))} job(s), {timing_bad} difference(s)")
        if args.mask_recent_insights:
            py_log, rs_log = masked_copy(py_log), masked_copy(rs_log)
        ai_diffs = cr.compare_ai_logs(py_log, rs_log, args.show)
        for method, path, body, a, b in diffs[: args.show]:
            at = next((i for i in range(min(len(a[2]), len(b[2]))) if a[2][i] != b[2][i]), min(len(a[2]), len(b[2])))
            print(f"\n--- {method} {path} {body or ''}: {a[0]}/{b[0]}, {len(a[2])}/{len(b[2])} bytes, first difference at byte {at}\n"
                  f"python: ...{a[2][max(0, at - 150):at + 250]!r}\nrust:   ...{b[2][max(0, at - 150):at + 250]!r}")
        for method, path, *_ in diffs[args.show:]:
            print(f"also different: {method} {path}")
        worker_bad = check_worker(args.expect_worker, py_out, rs_out)
        sys.exit(1 if diffs or snap_bad or final_bad or timing_bad or ai_diffs or worker_bad else 0)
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
        if os.environ.get("RC_KEEP_TMP"):
            print(f"kept {tmp}")
        else:
            shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
