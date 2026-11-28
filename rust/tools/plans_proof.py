"""Prove rust/app/src/coach/plans.rs against app/coach/plans.py, request for request and row for row.

For every scenario (rust/tools/plans_scenarios.py) this makes two copies of one migrated seed database, applies the
scenario's SQL to both, starts two `ai_stub.py` servers (raw logging on), runs the ORIGINAL code
(`rust/tools/plans_driver.py`: generate_training_plan, weekly_review, generate_briefing, detect_plan_realignment)
against one pair and the Rust twin (the ignored test `coach::plans::tests::drive`) against the other, then diffs
(1) what each returned (value, or error class and message, and the sleeps it asked for),
(2) every request each stub logged (path, query, meaningful headers, raw body text), and
(3) EVERY table of the two databases, row for row (both clocks are frozen at the scenario's instant).

Usage (repo root):  .venv2/Scripts/python.exe rust/tools/plans_proof.py [--only SUBSTR] [--python-only] [-v] [--jobs N]
Environment: RC_VENV (folder holding the virtualenv, worktrees), CARGO_TARGET_DIR is respected.
"""
import argparse
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import provider_proof as pp  # noqa: E402  (stub start-up, env, upstream log reading, the Rust test binary)
from plans_scenarios import scenarios  # noqa: E402

ROOT = pp.ROOT
TOOLS = pp.TOOLS
PY = pp.PY


WARM_UP = """
from datetime import date
from freezegun import freeze_time
with freeze_time("2026-06-23 18:30:00", tick=False):
    from app.database import db_session
    from app import training_load, threshold
    with db_session() as db:
        training_load.current_load(db, as_of=date(2026, 6, 23), user_id=1)
        threshold.estimate_thresholds(db, user_id=1)
"""


def make_base_db(dest: Path, warm: bool):
    """The seed database migrated to head (same steps as rust/tools/reset_db.py). `warm` also lets the ORIGINAL fill
    the caches every context build reads and extends (the daily load series, the threshold estimate), as of the seed's
    "today": recomputing three years of history takes seconds in each of the two implementations, so most scenarios
    start from it (they still extend the series to their own date, and a mutated seed invalidates the caches). The
    scenarios marked "cold" start without, and prove the first computation in Rust too."""
    shutil.copy(ROOT / "perf" / "perf.db", dest)
    env = {**os.environ, "DB_PATH": str(dest), "TIMEZONE": "UTC"}
    # alembic/env.py takes the URL from the app settings, so migrate in a child that sees DB_PATH.
    steps = [("from app.database import init_db; init_db()", "migrate")] + ([(WARM_UP, "warm up")] if warm else [])
    for code, what in steps:
        r = subprocess.run([PY, "-c", code], cwd=ROOT, capture_output=True, text=True, env=env)
        if r.returncode != 0:
            raise SystemExit(f"could not {what} the seed database:\n" + r.stderr[-2000:])


def apply_sql(db: Path, statements):
    con = sqlite3.connect(db)
    try:
        for s in statements:
            con.executescript(s)
        con.commit()
    finally:
        con.close()


def env_for(db: Path, port: int, sc: dict, rust: bool):
    env = pp.env_for(port)
    env.update(DB_PATH=str(db), TIMEZONE=sc.get("timezone", "UTC"), ANTHROPIC_API_KEY=sc.get("anthropic_key", "test-key"),
               GEMINI_API_KEY=sc.get("gemini_key", "test-key"))
    env.update(sc.get("env", {}))
    if rust:
        env.update(RC_FAKE_NOW=sc["scenario"].get("now", "2026-06-23 18:30:00"), RC_FAKE_NOW_FROZEN="1")
    return env


def run_python(scenario, db, port, sc):
    r = subprocess.run([PY, str(TOOLS / "plans_driver.py"), json.dumps(scenario)], env=env_for(db, port, sc, False),
                       cwd=ROOT, capture_output=True, text=True, encoding="utf-8")
    res = pp.last_json_line(r.stdout)
    return res if res is not None else {"driver_failed": (r.stdout + r.stderr)[-2500:]}


def run_rust(exe, scenario, db, port, sc):
    r = subprocess.run([exe, "coach::plans::tests::drive", "--ignored", "--nocapture", "--exact"],
                       env={**env_for(db, port, sc, True), "RC_PLANS_SCENARIO": json.dumps(scenario)}, cwd=ROOT,
                       capture_output=True, text=True, encoding="utf-8")
    res = pp.last_json_line(r.stdout, "RESULT:")
    return res if res is not None else {"driver_failed": (r.stdout + r.stderr)[-2500:]}


def dump_db(path: Path):
    """{table: [row, ...]} for every table, rows in rowid order (values as sqlite returns them)."""
    con = sqlite3.connect(path)
    con.text_factory = lambda b: b.decode("utf-8", "replace")
    try:
        names = [r[0] for r in con.execute("select name from sqlite_master where type='table' and name not like 'sqlite_%' order by name")]
        out = {}
        for t in names:
            try:
                out[t] = [list(r) for r in con.execute(f'select * from "{t}" order by rowid')]
            except sqlite3.OperationalError:  # WITHOUT ROWID
                out[t] = [list(r) for r in con.execute(f'select * from "{t}"')]
        return out
    finally:
        con.close()


def diff_db(a, b):
    problems = []
    for t in sorted(set(a) | set(b)):
        ra, rb = a.get(t), b.get(t)
        if ra == rb:
            continue
        if ra is None or rb is None:
            problems.append(f"table {t} only in {'rust' if ra is None else 'python'}")
            continue
        detail = [f"rows python {len(ra)}, rust {len(rb)}"]
        shown = 0
        for i in range(max(len(ra), len(rb))):
            x = ra[i] if i < len(ra) else None
            y = rb[i] if i < len(rb) else None
            if x != y:
                detail.append(f"row {i}:\n        python: {json.dumps(x, ensure_ascii=False)[:700]}\n        rust:   {json.dumps(y, ensure_ascii=False)[:700]}")
                shown += 1
                if shown >= 3:
                    break
        problems.append(f"table {t} differs ({'; '.join(detail[:1])})\n    " + "\n    ".join(detail[1:]))
    return problems


def table_rows(db_dump):
    return sum(len(v) for v in db_dump.values())


def compare(py, rs, py_log, rs_log, loose=False):
    problems = []
    pa, ra = dict(py), dict(rs)
    pa.pop("type", None)  # the Python exception class: the Rust twin only has the app's three kinds
    ps, rsl = pa.pop("sleeps", None), ra.pop("sleeps", None)
    if loose:  # a SQLAlchemy error message continues with the statement and its parameters: compare the first line
        for d in (pa, ra):
            if isinstance(d.get("msg"), str):
                d["msg"] = d["msg"].split("\n")[0]
    if pa != ra:
        problems.append(f"result differs:\n    python: {json.dumps(pa, ensure_ascii=False)[:1800]}\n    rust:   {json.dumps(ra, ensure_ascii=False)[:1800]}")
    if ps is not None and rsl is not None and not pp.close(ps, rsl):
        problems.append(f"sleeps differ: python {ps} rust {rsl}")
    a, b = pp.entries(py_log), pp.entries(rs_log)
    if len(a) != len(b):
        problems.append(f"upstream request count: python {len(a)}, rust {len(b)}")
    for i, (x, y) in enumerate(zip(a, b)):
        for key in sorted(set(x) | set(y)):
            if x.get(key) != y.get(key):
                problems.append(f"upstream #{i + 1} {key}:\n    python: {json.dumps(x.get(key), ensure_ascii=False)[:1500]}\n    rust:   {json.dumps(y.get(key), ensure_ascii=False)[:1500]}")
    return problems, len(a)


def run_one(sc, idx, args, tmp, exe, bases):
    base = bases["cold"] if sc.get("cold") else bases["warm"]
    procs = []
    try:
        py_db, rs_db = tmp / f"py{idx}.db", tmp / f"rs{idx}.db"
        shutil.copy(base, py_db)
        shutil.copy(base, rs_db)
        for db in (py_db, rs_db):
            apply_sql(db, sc.get("sql", []))
        p1, port1, log1 = pp.start_stub(sc["rules"], tmp, f"py{idx}")
        procs.append(p1)
        t0 = time.time()
        py = run_python(sc["scenario"], py_db, port1, sc)
        t1 = time.time()
        if args.python_only:
            lines = [f"{sc['name']}: {json.dumps(py, ensure_ascii=False)[:1200]}"]
            lines += [f"    upstream {e['path']} {e['raw'][:args.raw]}" for e in pp.entries(log1)]
            return lines, [], 0, 0
        p2, port2, log2 = pp.start_stub(sc["rules"], tmp, f"rs{idx}")
        procs.append(p2)
        rs = run_rust(exe, sc["scenario"], rs_db, port2, sc)
        t2 = time.time()
        problems, n = compare(py, rs, log1, log2, sc.get("loose_msg", False))
        d1, d2 = dump_db(py_db), dump_db(rs_db)
        problems += diff_db(d1, d2)
        tag = "ok  " if not problems else ("GAP " if sc.get("known_gap") else "FAIL")
        head = f"{tag} {sc['name']} ({n} upstream request(s), {table_rows(d1)} db rows)"
        lines = [head] + ["  - " + p for p in problems]
        if args.v:
            lines.append(f"    python {t1 - t0:.1f}s, rust {t2 - t1:.1f}s: {json.dumps(py, ensure_ascii=False)[:700]}")
        if problems and sc.get("known_gap"):
            lines.append(f"    known gap: {sc['known_gap']}")
            problems = []
        return lines, problems, n, table_rows(d1)
    finally:
        for p in procs:
            p.kill()
        for f in (tmp / f"py{idx}.db", tmp / f"rs{idx}.db"):
            try:
                f.unlink()
            except OSError:
                pass


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--only", default="")
    ap.add_argument("--python-only", action="store_true")
    ap.add_argument("-v", action="store_true")
    ap.add_argument("--raw", type=int, default=300, help="--python-only: characters of each upstream body to print")
    ap.add_argument("--jobs", type=int, default=6, help="scenarios run side by side")
    ap.add_argument("--cargo-arg", action="append", default=[])
    args = ap.parse_args()
    chosen = [s for s in scenarios() if args.only in s["name"]]
    tmp = Path(tempfile.mkdtemp(prefix="rc_plans_"))
    bases = {"cold": tmp / "base-cold.db", "warm": tmp / "base-warm.db"}
    make_base_db(bases["cold"], warm=False)
    make_base_db(bases["warm"], warm=True)
    exe = None if args.python_only else pp.build_test_exe(args.cargo_arg)
    try:
        with ThreadPoolExecutor(max_workers=args.jobs) as pool:
            futures = [pool.submit(run_one, sc, i, args, tmp, exe, bases) for i, sc in enumerate(chosen)]
            results = [f.result() for f in futures]
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    bad = total = rows = gaps = 0
    for lines, problems, n, r in results:
        print("\n".join(lines))
        total += n
        rows += r
        bad += bool(problems)
        gaps += lines[0].startswith("GAP")
    if not args.python_only:
        print(f"\n{len(chosen)} scenarios, {bad} with differences, {total} upstream requests compared byte for byte, "
              f"{rows} database rows compared; {gaps} known gap(s) (scenarios marked known_gap, differences listed above)")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
