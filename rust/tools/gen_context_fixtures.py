"""Generate ground-truth fixtures for the Rust port of `app/coach/context.py` by running the ORIGINAL.

The prompt text sent to the model must be byte-identical, so every fixture is an input (an operation
against a database state) plus the exact string the original returned (or the exception it raised).

What it does, per scenario (the scenarios and their database mutations are in `context_scenarios.py`):
  1. copies the migrated seed database (`--make-base-db`) to a throwaway file,
  2. applies the scenario's SQL (kept as `setup/<scenario>.sql`, so the Rust test replays the same
     text; the 4.7 MB database itself is derived data and is never committed),
  3. runs the original `_build_context`, `_format_activity_context`, ... under freezegun (the clock
     is pinned like rust/tools/run_original.py, with `tick=False` so results are reproducible),
  4. writes `<scenario>.jsonl`: a `header` line, one operation + expected result per line in
     execution order (`current_load`/`estimate_thresholds` WRITE to the database, so order matters),
     and a final `state` line fingerprinting the rows those writes left behind.

Usage (project Python, from the repo root; set RC_VENV in a worktree, see rust/PHASE2.md):
  .venv2/Scripts/python.exe rust/tools/gen_context_fixtures.py --make-base-db PATH   # rebuild the base DB
  .venv2/Scripts/python.exe rust/tools/gen_context_fixtures.py [--only NAME ...]     # regenerate fixtures
Fixtures are ground truth from the original: regenerate them, never edit them.
"""
import argparse
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "rust" / "app" / "tests" / "fixtures" / "context"
PIN = "2026-06-23 18:30:00"  # the seed database ends 2026-06-23 (ADR-010)
STATE_SYNC_KEYS = ("threshold_estimate", "training_load_watermark")


def base_env(db: Path):
    """The environment `rust/tools/compare_routes.base_env` gives the original, minus the server bits."""
    os.environ.update(
        DB_PATH=str(db), GARMIN_TOKEN_DIR=str(db.parent / "tokens"), AUTH_ENABLED="false", BIND_HOST="127.0.0.1",
        GARMIN_EMAIL="", GARMIN_PASSWORD="", ANTHROPIC_API_KEY="", GEMINI_API_KEY="", TIMEZONE="UTC",
    )
    sys.path.insert(0, str(ROOT))
    os.chdir(ROOT)


def make_base_db(dest: Path):
    """perf/perf.db migrated and seeded exactly the way the app's startup (`init_db`) does it."""
    dest.parent.mkdir(parents=True, exist_ok=True)
    for suffix in ("", "-wal", "-shm"):
        Path(str(dest) + suffix).unlink(missing_ok=True)
    shutil.copy(ROOT / "perf" / "perf.db", dest)
    base_env(dest)
    import logging
    logging.disable(logging.CRITICAL)
    from app.database import engine, init_db
    init_db()
    engine.dispose()
    con = sqlite3.connect(dest)
    con.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    con.execute("PRAGMA journal_mode=DELETE")
    con.close()


# ---- canonical text of database rows (the Rust test computes the same) -------------------------------

def canon(v):
    """A cell as Python repr/str: None -> 'None', float -> repr, int -> str, text as is."""
    return str(v) if not isinstance(v, float) else repr(v)


def fnv1a64(text: str) -> str:
    h = 0xCBF29CE484222325
    for b in text.encode("utf-8"):
        h = ((h ^ b) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return f"{h:016x}"


STATE_QUERIES = {
    "daily_load_series": (
        "SELECT user_id, date, tss, ctl, atl, tsb, acwr, ramp_rate_7d, ramp_rate_28d, injury_risk, "
        "sport_breakdown_json FROM daily_load_series ORDER BY user_id, date"
    ),
    "activity_curves": "SELECT id, mean_max_json FROM activities ORDER BY id",
    "sync_status": (
        "SELECT user_id, key, value FROM sync_status WHERE key IN ('threshold_estimate', 'training_load_watermark') "
        "ORDER BY user_id, key"
    ),
}


def dump_state(db: Path) -> dict:
    """Fingerprints of the rows the original's reads write (counts + FNV-1a over canonical lines)."""
    con = sqlite3.connect(db)
    out = {}
    for name, sql in STATE_QUERIES.items():
        rows = con.execute(sql).fetchall()
        text = "\n".join("|".join(canon(c) for c in r) for r in rows)
        out[name] = {"rows": len(rows), "fnv": fnv1a64(text)}
    con.close()
    return out


# ---- running the original -----------------------------------------------------------------------------

class Runner:
    """Runs operations of the original against one database file, one fresh session per operation."""

    def __init__(self, db: Path):
        from sqlalchemy import create_engine
        from sqlalchemy.orm import sessionmaker
        self.engine = create_engine(f"sqlite:///{db}", connect_args={"check_same_thread": False})
        self.Session = sessionmaker(bind=self.engine)
        from app.coach import context as ctx
        from app import models
        self.ctx, self.models = ctx, models

    def close(self):
        self.engine.dispose()

    def _call(self, fn):
        db = self.Session()
        try:
            return {"text": fn(db)}
        except Exception as e:  # the original raised: the Rust port must report an error too
            return {"error": type(e).__name__}
        finally:
            db.close()

    # each op: (op dict) -> result dict
    def run(self, op: dict) -> dict:
        ctx, m = self.ctx, self.models
        kind = op["op"]
        if kind == "build":
            ref = _date(op.get("reference_date"))
            return self._call(lambda db: ctx._build_context(db, op["trigger_type"], op["trigger_data"], ref, op["user_id"]))
        if kind in ("activity_for", "activity_nodb", "activity_bare"):
            def go(db):
                a = db.query(m.Activity).filter(m.Activity.id == op["activity_id"], m.Activity.user_id == op["user_id"]).first()
                if not a:
                    return None
                if kind == "activity_bare":
                    return ctx._format_activity_context(a)
                zones = ctx._load_zones(db)
                zc = ctx._load_zone_configs(db, op["user_id"])
                kw = dict(hr_zone_configs=zc["hr"], pace_zone_configs=zc["pace"],
                          threshold_hr=zc["threshold_hr"], threshold_pace=zc["threshold_pace"])
                if kind == "activity_for":
                    kw["db"] = db
                return ctx._format_activity_context(a, zones, **kw)
            return self._call(go)
        if kind == "daily":
            def go(db):
                s = db.query(m.DailySummary).filter(m.DailySummary.id == op["summary_id"]).first()
                return None if s is None else ctx._format_daily_context(s)
            return self._call(go)
        if kind == "profile":
            ref = _date(op.get("reference_date"))
            def go(db):
                p = db.query(m.AthleteProfile).filter(m.AthleteProfile.user_id == op["user_id"]).first()
                return None if p is None else ctx._format_athlete_profile_context(p, ref)
            return self._call(go)
        if kind == "memory":
            return self._call(lambda db: ctx._format_coach_memory_context(db, op["user_id"]))
        if kind == "heat":
            ref = _date(op["reference_date"])
            return self._call(lambda db: ctx.recent_heat_stress(db, ref, op["user_id"]))
        if kind == "heat_note":
            ref = _date(op["reference_date"])
            return self._call(lambda db: ctx._recent_heat_stress_note(db, ref, op["user_id"]))
        if kind == "zone_configs":
            def go(db):
                zc = ctx._load_zone_configs(db, op["user_id"])
                dump = lambda zs: [[z.zone_type, z.zone_number, z.zone_name, z.min_pct, z.max_pct] for z in zs]
                return {"hr": dump(zc["hr"]), "pace": dump(zc["pace"]), "threshold_hr": zc["threshold_hr"],
                        "threshold_pace": zc["threshold_pace"]}
            return self._call(go)
        if kind == "zones":
            def go(db):
                zs = ctx._load_zones(db)
                return [[k, [[z.zone_name, z.percentile_label, z.min_value, z.max_value] for z in v]] for k, v in zs.items()]
            return self._call(go)
        if kind == "classify":
            def go(db):
                zs = ctx._load_zones(db)
                return ctx._classify_metric(op["value"], zs.get(op["metric"], []))
            return self._call(go)
        raise SystemExit(f"unknown op {kind}")


def _date(s):
    from datetime import date
    return None if s is None else date.fromisoformat(s)


# ---- a scenario being written -----------------------------------------------------------------------------

class Writer:
    """Collects a scenario's SQL; `probe` runs the original on a scratch copy built from it so far."""

    def __init__(self, name: str, now: str, base: Path, work: Path, tz: str = "UTC"):
        self.name, self.now, self.tz, self.base, self.work = name, now, tz, base, work
        self.parts: list[str] = []
        self.ops: list[dict] = []
        self.notes: list[str] = []

    def sql(self, text: str):
        self.parts.append(text.strip().rstrip(";") + ";")

    def script(self) -> str:
        return "\n".join(self.parts) + "\n"

    def _scratch(self) -> Path:
        path = self.work / f"{self.name}-probe.db"
        shutil.copy(self.base, path)
        con = sqlite3.connect(path)
        con.executescript(self.script())
        con.commit()
        con.close()
        return path

    def probe(self, fn, query: str | None = None, now: str | None = None):
        """`fn(runner)` on a scratch database holding the SQL written so far; nothing is kept.
        With `query`, also returns that query's rows read from the scratch database afterwards."""
        from freezegun import freeze_time
        from app.config import settings
        path = self._scratch()
        runner = Runner(path)
        settings.timezone = self.tz
        try:
            with freeze_time(now or self.now, tick=False):
                result = fn(runner)
            if query is None:
                return result
            con = sqlite3.connect(path)
            try:
                return result, con.execute(query).fetchall()
            finally:
                con.close()
        finally:
            settings.timezone = "UTC"
            runner.close()
            for suffix in ("", "-wal", "-shm"):
                Path(str(path) + suffix).unlink(missing_ok=True)

    def op(self, **fields):
        self.ops.append(fields)


def write_scenario(w: Writer, out: Path):
    from freezegun import freeze_time
    db = w.work / f"{w.name}.db"
    shutil.copy(w.base, db)
    con = sqlite3.connect(db)
    con.executescript(w.script())
    con.commit()
    con.close()
    setup_dir = out / "setup"
    setup_dir.mkdir(parents=True, exist_ok=True)
    (setup_dir / f"{w.name}.sql").write_text(w.script(), encoding="utf-8", newline="\n")
    runner = Runner(db)
    lines = [{"op": "header", "scenario": w.name, "now": w.now, "timezone": w.tz, "notes": w.notes}]
    errors = 0
    from app.config import settings
    settings.timezone = w.tz  # `app.utils.local_today` reads it on every call
    try:
        with freeze_time(w.now, tick=False):
            for op in w.ops:
                result = runner.run(op)
                errors += "error" in result
                lines.append({**op, "expect": result})
    finally:
        settings.timezone = "UTC"
        runner.close()
    lines.append({"op": "state", "expect": dump_state(db)})
    with open(out / f"{w.name}.jsonl", "w", encoding="utf-8", newline="\n") as fh:
        for line in lines:
            fh.write(json.dumps(line, ensure_ascii=False) + "\n")
    for suffix in ("", "-wal", "-shm"):
        Path(str(db) + suffix).unlink(missing_ok=True)
    return len(w.ops), errors


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--make-base-db", metavar="PATH", help="build the migrated base database and exit")
    ap.add_argument("--base-db", metavar="PATH", help="base database to copy per scenario (default: build one in a temp dir)")
    ap.add_argument("--only", nargs="*", help="regenerate only these scenarios")
    ap.add_argument("--out", default=str(OUT), help="fixture directory")
    args = ap.parse_args()
    if args.make_base_db:
        make_base_db(Path(args.make_base_db))
        print(f"base database written to {args.make_base_db}")
        return
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    work = Path(tempfile.mkdtemp(prefix="ctxfix-"))
    try:
        base = Path(args.base_db) if args.base_db else work / "base.db"
        if not args.base_db:
            # a child process: DB_PATH is read when `app` is first imported
            subprocess.run([sys.executable, __file__, "--make-base-db", str(base)], check=True)
        base_env(work / "scratch.db")
        import logging
        logging.disable(logging.CRITICAL)
        import context_scenarios as scenarios  # noqa: E402  (imports `app`, so after base_env)
        out = Path(args.out)
        out.mkdir(parents=True, exist_ok=True)
        total_ops = total_errors = 0
        from app.coach.context import SYSTEM_PROMPT
        (out / "system_prompt.txt").write_text(SYSTEM_PROMPT, encoding="utf-8", newline="\n")
        for name, build in scenarios.SCENARIOS.items():
            if args.only and name not in args.only:
                continue
            now, fn, *rest = build
            w = Writer(name, now, base, work, *rest)
            fn(w)
            n, e = write_scenario(w, out)
            total_ops += n
            total_errors += e
            print(f"{name}: {n} operations ({e} raised in the original)")
        print(f"total {total_ops} operations, {total_errors} expected exceptions")
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
