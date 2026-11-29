"""Prove the Rust startup (rust/app/src/startup, ADR-014) leaves the SAME database the Python startup leaves.

For every starting state below, a copy is brought up by (a) the real Python `app.database.init_db()` and (b) the Rust
binary (`RC_STARTUP_ONLY=1`: guard + schema + seeds + token dir, then exit), and the two results are diffed:

  * `sqlite_master`: type, name, tbl_name and the SQL text EXACTLY (no whitespace policy: trailing spaces and tabs inside
    CREATE statements are compared too), as a set; the row ORDER of `sqlite_master` is compared separately (it decides
    the order in which later reflection and PRAGMAs list indexes);
  * per table: `PRAGMA table_xinfo`, `foreign_key_list`, `index_list` + `index_xinfo` of each index;
  * `alembic_version`; EVERY row of EVERY table (rowid and python type of each value, seed rows included);
  * `journal_mode`, `user_version`, `application_id`, `page_size`, `auto_vacuum`, `encoding`, `schema_version`;
  * the Garmin token directory exists.
Then: idempotence (a second run of each side changes nothing), interop (Python on the Rust-migrated DB changes nothing,
Rust on the Python-migrated DB changes nothing), and the security-guard cases (exit status and the banner / RuntimeError
lines on stderr, timestamps stripped, Python through the real uvicorn lifespan, Rust through the real binary).

Starting states (all built with the real alembic / SQLAlchemy in a subprocess):
  empty-nofile, empty-file          no database / a zero-byte file (the parent directory does not exist either)
  rev-<R>-none, rev-<R>-full        the DB at EVERY revision R of the chain (`alembic upgrade R`), without rows / with
                                    representative rows in EVERY table (cm-valued avg_stride incl. the 5.0 boundary,
                                    several users, per-user duplicates after c3d4); `none` runs both seeds
  head-partial-zones / -metric      head DB with only metric_zones / only zone_configs filled (one seed skipped)
  baseline-createall(-full)         `Base.metadata.create_all`, no alembic_version (tables, no version: stamp head)
  baseline-noversion                head DB with the alembic_version table dropped
  versionless-empty                 head DB with an empty alembic_version table
  createall-stamp-<R>               create_all schema stamped at an old revision (guards decide, the topology differs)
  perf-seed                         perf/perf.db (the seed DB the other tools use, at c3d4e5f6a7b8, 877 activities)
  unknown-revision, two-heads       alembic refuses; Rust must refuse too (exit status and message, no DB comparison)
  createall-stamp-b2c3...           both fail inside c3d4 (a create_all DB has no `races` table): exit status only

Usage (repo root, project Python; the Rust binary must be built: cargo build in rust/app):
  .venv2/Scripts/python.exe rust/tools/compare_schema.py [--rust-bin PATH] [--jobs 4] [--only SUBSTRING] [--keep] [--show 8]
Environment: CARGO_TARGET_DIR is respected for the default binary path.
"""
import argparse
import concurrent.futures as cf
import hashlib
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PY = sys.executable

# Python's startup, light (schema cases): what lifespan does minus the guard, plus database.py's import-time makedirs.
PY_INIT = (
    "import os\n"
    "from app.config import settings\n"
    "from app.database import init_db\n"
    "init_db()\n"
    "os.makedirs(settings.garmin_token_dir, exist_ok=True)\n"
)
# Python's startup as lifespan runs it (guard cases without a server).
PY_LIFESPAN_START = (
    "import os\n"
    "from app.config import settings\n"
    "from app.main import _check_security_config\n"
    "from app.database import init_db\n"
    "_check_security_config()\n"
    "init_db()\n"
    "os.makedirs(settings.garmin_token_dir, exist_ok=True)\n"
)
# Python's startup through the real uvicorn lifespan (a refusing guard exits with status 3 before listening).
PY_UVICORN = (
    "import os, uvicorn\n"
    "uvicorn.run('app.main:app', host='127.0.0.1', port=int(os.environ['RC_PORT']), log_level='info')\n"
)

BUILD_STARTS = r'''
import os, shutil, sqlite3, sys
from pathlib import Path
out = Path(sys.argv[1]); root = Path(sys.argv[2])
sys.path.insert(0, str(root))
from app.database import Base, engine
from app import models  # noqa: F401
from alembic import command
from alembic.config import Config
from alembic.script import ScriptDirectory
cfg = Config(str(root / "alembic.ini")); cfg.set_main_option("script_location", str(root / "alembic"))
cfg.set_main_option("sqlalchemy.url", os.environ["DB_PATH"])
sd = ScriptDirectory.from_config(cfg)
revs = [r.revision for r in reversed(list(sd.walk_revisions()))]
db = Path(os.environ["DB_PATH"])

def snapshot(dest):
    engine.dispose()
    src = sqlite3.connect(db); dst = sqlite3.connect(dest)
    src.backup(dst); src.close(); dst.close()

SHARED = 3
def filler(conn, rev_has_user_unique):
    """Rows for every table of the connection's schema."""
    tables = [r[0] for r in conn.execute("select name from sqlite_master where type='table' and name not like 'sqlite_%' and name != 'alembic_version' order by rowid")]
    for t in tables:
        cols = [(r[1], (r[2] or "").upper(), r[5]) for r in conn.execute(f"pragma table_info({t})")]
        has_user = any(c[0] == "user_id" for c in cols)
        for i in range(1, 6):
            if t == "athlete_profiles" and not rev_has_user_unique and i > 1:
                continue  # one profile per athlete: the per-user unique index arrives with c3d4
            for shared in ([True, False] if has_user and rev_has_user_unique else [False]):
                g = (i - 1) // SHARED if shared else i
                row = {}
                for name, typ, pk in cols:
                    if name == "id":
                        continue
                    if name == "user_id":
                        row[name] = ((i - 1) % SHARED) + 1 if shared else 1
                    elif name == "avg_stride":
                        row[name] = [180.0, 1.1, 5.0, 5.01, 250.5][i - 1]
                    elif "BOOL" in typ:
                        row[name] = i % 2
                    elif "INT" in typ:
                        row[name] = g * 10 + 3 if name.endswith("_id") or name == "garmin_id" else g + i
                    elif typ.startswith(("FLOAT", "REAL", "DOUBLE")):
                        row[name] = g * 1.5 + 0.25 + i
                    elif typ == "DATE":
                        row[name] = f"2026-06-{10 + g + (0 if shared else i):02d}"
                    elif typ == "DATETIME":
                        row[name] = f"2026-06-{10 + g:02d} 07:30:00.{i:06d}"
                    else:
                        row[name] = f"{t}.{name}-{g}" if name in ("email", "endpoint", "key", "garmin_id", "zone_type", "metric_key") else f"{name}-{g}-{i}"
                if t == "users":
                    row["email"] = f"u{i}@example.com"
                if t == "zone_configs":
                    row["zone_number"] = i
                    row["zone_type"] = f"zt{g}"
                names = ", ".join(f'"{k}"' for k in row)
                try:
                    conn.execute(f'insert into "{t}" ({names}) values ({", ".join("?" * len(row))})', list(row.values()))
                    conn.commit()
                except sqlite3.IntegrityError:
                    conn.rollback()

def full_copy(src, dest, rev_has_user_unique):
    shutil.copy(src, dest)
    c = sqlite3.connect(dest)
    filler(c, rev_has_user_unique)
    c.close()

past_c3 = False
for rev in revs:
    command.upgrade(cfg, rev)
    if rev == "c3d4e5f6a7b8":
        past_c3 = True
    snapshot(out / f"rev-{rev}-none.db")
    full_copy(out / f"rev-{rev}-none.db", out / f"rev-{rev}-full.db", past_c3)
head = revs[-1]
# partial seeds on the head schema
shutil.copy(out / f"rev-{head}-none.db", out / "head-partial-zones.db")
shutil.copy(out / f"rev-{head}-none.db", out / "head-partial-metric.db")
c = sqlite3.connect(out / "head-partial-zones.db")
c.executemany("insert into metric_zones (metric_key, zone_name, zone_color, percentile_label, min_value, max_value) values (?,?,?,?,?,?)", [("cadence", "x", "#fff", "p", 1.0, None)])
c.commit(); c.close()
c = sqlite3.connect(out / "head-partial-metric.db")
c.executemany("insert into zone_configs (zone_type, zone_number, zone_name, zone_color, min_pct, max_pct) values (?,?,?,?,?,?)", [("hr", 9, "Custom", "#000", 1.0, 2.0)])
c.commit(); c.close()
# a head DB whose alembic_version is gone / empty
shutil.copy(out / f"rev-{head}-full.db", out / "baseline-noversion.db")
c = sqlite3.connect(out / "baseline-noversion.db"); c.execute("drop table alembic_version"); c.commit(); c.close()
shutil.copy(out / f"rev-{head}-full.db", out / "versionless-empty.db")
c = sqlite3.connect(out / "versionless-empty.db"); c.execute("delete from alembic_version"); c.commit(); c.close()
shutil.copy(out / f"rev-{head}-none.db", out / "unknown-revision.db")
c = sqlite3.connect(out / "unknown-revision.db"); c.execute("update alembic_version set version_num='zzzzzzzzzzzz'"); c.commit(); c.close()
shutil.copy(out / f"rev-{head}-none.db", out / "two-heads.db")
c = sqlite3.connect(out / "two-heads.db"); c.execute("insert into alembic_version values ('e3a9b1c2d4f5')"); c.commit(); c.close()
# create_all baselines (a different topology than the migrations build)
ca = out / "baseline-createall.db"
engine.dispose()
shutil.copy(out / "empty.db", ca)
import sqlalchemy
e2 = sqlalchemy.create_engine(f"sqlite:///{ca}")
Base.metadata.create_all(e2); e2.dispose()
full_copy(ca, out / "baseline-createall-full.db", True)
VER = "CREATE TABLE alembic_version (\n\tversion_num VARCHAR(32) NOT NULL, \n\tCONSTRAINT alembic_version_pkc PRIMARY KEY (version_num)\n)"
for rev in sys.argv[3].split(","):
    d = out / f"createall-stamp-{rev}.db"
    shutil.copy(ca, d)
    c = sqlite3.connect(d); c.execute(VER); c.execute("insert into alembic_version values (?)", (rev,)); c.commit(); c.close()
'''


def run(cmd, env, timeout=180, stdin_script=None):
    p = subprocess.run(cmd, env=env, cwd=ROOT, capture_output=True, text=True, timeout=timeout, encoding="utf-8", errors="replace")
    return p.returncode, p.stderr, p.stdout


def base_env(db: Path, tokens: Path, **extra):
    env = dict(os.environ)
    for k in ("RC_ORIGINAL_STARTUP", "RC_STARTUP_ONLY", "PYTHONIOENCODING", "BIND_HOST", "AUTH_ENABLED", "ALLOW_INSECURE_BIND"):
        env.pop(k, None)
    env.update(PYTHONHASHSEED="0", DB_PATH=str(db), GARMIN_TOKEN_DIR=str(tokens), BIND_HOST="127.0.0.1", AUTH_ENABLED="false",
               GARMIN_EMAIL="", GARMIN_PASSWORD="", ANTHROPIC_API_KEY="", GEMINI_API_KEY="", TIMEZONE="UTC")
    env.update({k: str(v) for k, v in extra.items()})
    return env


def run_python(db: Path, script=PY_INIT, **extra):
    return run([PY, "-c", script], base_env(db, db.parent / "tokens", **extra))


def run_rust(rust_bin: Path, db: Path, **extra):
    return run([str(rust_bin)], base_env(db, db.parent / "tokens", RC_STARTUP_ONLY="1", **extra))


# ---------------------------------------------------------------------------------------------------- dumping
def ident(name):
    return '"' + name.replace('"', '""') + '"'


def dump(db: Path, tokens_dir: Path | None = None):
    """Everything compared, as plain data."""
    c = sqlite3.connect(db)
    d = {}
    master = c.execute("select type, name, tbl_name, sql from sqlite_master order by rowid").fetchall()
    d["master_set"] = sorted(master, key=lambda r: (r[0], r[1]))
    d["master_order"] = [(r[0], r[1]) for r in master]
    for pragma in ("journal_mode", "user_version", "application_id", "page_size", "auto_vacuum", "encoding", "schema_version"):
        d[f"pragma.{pragma}"] = c.execute(f"pragma {pragma}").fetchall()
    tables = [r[1] for r in master if r[0] == "table"]
    for t in tables:
        q = ident(t)
        d[f"{t}.table_xinfo"] = c.execute(f"pragma table_xinfo({q})").fetchall()
        d[f"{t}.foreign_keys"] = c.execute(f"pragma foreign_key_list({q})").fetchall()
        idx = c.execute(f"pragma index_list({q})").fetchall()
        d[f"{t}.index_list"] = idx
        for row in idx:
            d[f"{t}.index_xinfo.{row[1]}"] = c.execute(f"pragma index_xinfo({ident(row[1])})").fetchall()
        rows = c.execute(f"select rowid, * from {q} order by rowid").fetchall()
        d[f"{t}.rows"] = [tuple((type(v).__name__, v.hex() if isinstance(v, bytes) else v) for v in r) for r in rows]
    c.close()
    if tokens_dir is not None:
        d["tokens_dir_exists"] = tokens_dir.is_dir()
    return d


def diff(a, b, limit):
    out = []
    for k in sorted(set(a) | set(b)):
        if a.get(k) == b.get(k):
            continue
        va, vb = a.get(k), b.get(k)
        if isinstance(va, list) and isinstance(vb, list):
            sa, sb = set(map(repr, va)), set(map(repr, vb))
            only_a = [x for x in va if repr(x) not in sb][:3]
            only_b = [x for x in vb if repr(x) not in sa][:3]
            out.append(f"  {k}: python-only {only_a} | rust-only {only_b} (lengths {len(va)}/{len(vb)})")
        else:
            out.append(f"  {k}: python {va!r} | rust {vb!r}")
        if len(out) >= limit:
            break
    return out


def sha(path: Path):
    return hashlib.sha256(path.read_bytes()).hexdigest() if path.exists() else None


# Starting states that RUN c3d4e5f6a7b8 (the empty ones and every revision below it): that migration's batch recreations
# re-create each table's indexes in an order that is NOT deterministic in Python. alembic keeps part of its bookkeeping in
# sets: PYTHONHASHSEED changes the order (4 seeds, 4 orders), and with the seed pinned the order still follows the memory
# layout (the same Python run on an empty file and on a zero-byte file gives two different orders), plus how the
# connection came by its schema (one `upgrade head`, a file loaded from disk, a stepwise upgrade). So no single order is
# "Python's": the embedded migrations carry one of them (recorded under PYTHONHASHSEED=0), and for these starts only the
# ORDER of the index creations (sqlite_master row order, index_list order) is excused. Everything else is compared
# strictly: the exact SQL text of every object (as a set), every pragma, every row. Starts at c3d4e5f6a7b8 or above never
# run that migration and are compared strictly in full, order included.
SOFT_ORDER = ("empty-", "rev-e3a9b1c2d4f5", "rev-a1b2c3d4e5f6", "rev-b2c3d4e5f6a7")
# Both sides must fail (alembic raises, so Rust must refuse too); only the exit status and, where known, the message count.
# createall-stamp-b2c3...: a create_all database has no `races` table, c3d4 adds a column to it: NoSuchTableError in Python.
EXPECT_REFUSAL = ("unknown-revision", "two-heads", "createall-stamp-b2c3d4e5f6a7")


# ---------------------------------------------------------------------------------------------------- one case
def schema_case(name, start: Path | None, work: Path, rust_bin: Path, show, expect_fail=False):
    """Returns (status, notes). status: ok | FAIL."""
    notes, problems = [], []
    case = work / name
    case.mkdir(parents=True)

    def place(tag):
        d = case / tag / "data"
        db = d / "running_coach.db"
        if start is not None:
            d.mkdir(parents=True)
            shutil.copy(start, db)
        return db  # for 'empty-nofile' the directory does not exist: the startup must create it

    py_db, rs_db = place("py"), place("rs")
    if name == "empty-file":
        for db in (py_db, rs_db):
            db.parent.mkdir(parents=True, exist_ok=True)
            db.write_bytes(b"")
    rc_py, err_py, _ = run_python(py_db)
    rc_rs, err_rs, _ = run_rust(rust_bin, rs_db)
    if expect_fail:
        if rc_py == 0 or rc_rs == 0:
            problems.append(f"both must refuse: python exit {rc_py}, rust exit {rc_rs}")
        else:
            notes.append(f"both refuse (python {rc_py}, rust {rc_rs})")
            want = {"unknown-revision": "Can't locate revision identified by", "two-heads": "more than one head"}.get(name)
            if want and (want not in err_py or want not in err_rs):
                problems.append(f"message {want!r} missing (python {want in err_py}, rust {want in err_rs})")
        return ("FAIL" if problems else "ok"), notes + problems
    if rc_py != 0:
        problems.append(f"python init_db failed ({rc_py}): {err_py.strip().splitlines()[-1:]}")
    if rc_rs != 0:
        problems.append(f"rust startup failed ({rc_rs}): {err_rs.strip().splitlines()[-3:]}")
    if problems:
        return "FAIL", problems
    d_py, d_rs = dump(py_db, py_db.parent / "tokens"), dump(rs_db, rs_db.parent / "tokens")
    n_rows = sum(len(v) for k, v in d_rs.items() if k.endswith(".rows"))
    notes.append(f"{sum(1 for k in d_rs if k.endswith('.rows'))} tables, {n_rows} rows compared")
    order_only = False
    found = diff(d_py, d_rs, 10_000)
    if found and name.startswith(SOFT_ORDER) and all(line.split(":")[0].strip() in ("master_order",) or line.split(":")[0].strip().endswith(".index_list") for line in found):
        # same indexes, listed in another order: see SOFT_ORDER
        canon = lambda d: {k: (sorted(x[1:] for x in v) if k.endswith(".index_list") else sorted(v) if k == "master_order" else v) for k, v in d.items()}
        if not diff(canon(d_py), canon(d_rs), 1):
            order_only = True
            notes.append("index creation order after c3d4's table recreation differs (same indexes and SQL; see SOFT_ORDER)")
    if not order_only:
        problems += found[:show]
    # idempotence: a second run of each side changes nothing
    for label, db, base_dump, runner in (("python", py_db, d_py, lambda p: run_python(p)), ("rust", rs_db, d_rs, lambda p: run_rust(rust_bin, p))):
        before = sha(db)
        rc, err, _ = runner(db)
        if rc != 0:
            problems.append(f"{label} second run failed ({rc}): {err.strip().splitlines()[-1:]}")
            continue
        again = dump(db, db.parent / "tokens")
        problems += [f"  idempotence ({label}): " + x.strip() for x in diff(base_dump, again, 3)]
        if sha(db) != before:
            notes.append(f"{label} second run rewrote the db file bytes (logical content identical)" if not diff(base_dump, again, 1) else "")
    # interop: Python on the Rust-migrated DB, Rust on the Python-migrated DB
    for label, src, base_dump, runner in (
        ("python-on-rust-db", rs_db, d_rs, lambda p: run_python(p)),
        ("rust-on-python-db", py_db, d_py, lambda p: run_rust(rust_bin, p)),
    ):
        copy = case / label / "data" / "running_coach.db"
        copy.parent.mkdir(parents=True)
        shutil.copy(src, copy)
        rc, err, _ = runner(copy)
        if rc != 0:
            problems.append(f"{label} failed ({rc}): {err.strip().splitlines()[-1:]}")
            continue
        problems += [f"  interop ({label}): " + x.strip() for x in diff(base_dump, dump(copy, copy.parent / "tokens"), 3)]
    return ("FAIL" if problems else "ok"), [n for n in notes if n] + problems


# ---------------------------------------------------------------------------------------------------- guard cases
TS = re.compile(r"^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d,\d{3} ")


def guard_lines(stderr):
    """The security banner (timestamp stripped) and the RuntimeError line, in order."""
    out, inside = [], False
    for raw in stderr.splitlines():
        line = TS.sub("", raw.rstrip("\r"))
        m = re.match(r"^\[CRITICAL\] app\.main: (!+)$", line)
        if m:
            inside = True
            out.append(m.group(1))
            continue
        if inside:
            out.append(line)
            if re.fullmatch(r"!+", line):
                inside = False
            continue
        if line.startswith("RuntimeError: Refusing to start"):
            out.append(line)
    return out


GUARD_CASES = [
    # name, env, python-through-uvicorn?
    ("auth-off-public-refuses", dict(AUTH_ENABLED="false", BIND_HOST="0.0.0.0"), True),
    ("auth-off-lan-refuses", dict(AUTH_ENABLED="false", BIND_HOST="192.168.1.5"), True),
    ("auth-off-empty-host-refuses", dict(AUTH_ENABLED="false", BIND_HOST=""), True),
    ("auth-off-uppercase-localhost-refuses", dict(AUTH_ENABLED="false", BIND_HOST="LOCALHOST"), True),
    ("auth-off-quote-in-host-refuses", dict(AUTH_ENABLED="false", BIND_HOST="it's"), True),
    ("auth-off-public-allowed-warns", dict(AUTH_ENABLED="false", BIND_HOST="0.0.0.0", ALLOW_INSECURE_BIND="true"), False),
    ("auth-off-public-allowed-yes", dict(AUTH_ENABLED="false", BIND_HOST="0.0.0.0", ALLOW_INSECURE_BIND="yes"), False),
    ("auth-off-public-allowed-junk-refuses", dict(AUTH_ENABLED="false", BIND_HOST="0.0.0.0", ALLOW_INSECURE_BIND="1"), False),
    ("auth-off-loopback4-silent", dict(AUTH_ENABLED="false", BIND_HOST="127.0.0.1"), False),
    ("auth-off-loopback6-silent", dict(AUTH_ENABLED="false", BIND_HOST="::1"), False),
    ("auth-off-localhost-silent", dict(AUTH_ENABLED="false", BIND_HOST="localhost"), False),
    ("auth-off-default-host-silent", dict(AUTH_ENABLED="false", BIND_HOST=None), False),
    ("auth-on-public-silent", dict(AUTH_ENABLED="true", BIND_HOST="0.0.0.0"), False),
    ("auth-default-public-refuses", dict(AUTH_ENABLED=None, BIND_HOST="0.0.0.0"), True),
]


def free_port():
    import socket

    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def guard_case(name, extra, via_uvicorn, work: Path, rust_bin: Path):
    notes, problems = [], []
    results = {}
    for side in ("py", "rs"):
        d = work / "guard" / name / side / "data"
        db = d / "running_coach.db"
        env_extra = {k: v for k, v in extra.items() if v is not None}
        env = base_env(db, d / "tokens", **env_extra)
        for k, v in extra.items():
            if v is None:
                env.pop(k, None)
        if side == "py":
            if via_uvicorn:
                env["RC_PORT"] = str(free_port())
                try:
                    rc, err, _ = run([PY, "-c", PY_UVICORN], env, timeout=60)
                except subprocess.TimeoutExpired:
                    rc, err = -1, "(timeout: the server started)"
            else:
                rc, err, _ = run([PY, "-c", PY_LIFESPAN_START], env)
        else:
            env["RC_STARTUP_ONLY"] = "1"
            rc, err, _ = run([str(rust_bin)], env)
        results[side] = dict(rc=rc, lines=guard_lines(err), dir=d.is_dir(), db=db.exists(), tokens=(d / "tokens").is_dir(), raw=err)
    py, rs = results["py"], results["rs"]
    for key in ("lines", "dir", "db", "tokens"):
        if py[key] != rs[key]:
            problems.append(f"  {key}: python {py[key]!r} | rust {rs[key]!r}")
    refused = bool(py["lines"]) and py["lines"][-1].startswith("RuntimeError")
    if (py["rc"] == 0) != (rs["rc"] == 0):
        problems.append(f"  exit status: python {py['rc']} | rust {rs['rc']}")
    elif refused and py["rc"] != rs["rc"]:
        problems.append(f"  refusing exit code: python {py['rc']} | rust {rs['rc']}")
    notes.append(f"exit python {py['rc']} / rust {rs['rc']}, {len(py['lines'])} stderr lines compared, db file {'created' if rs['db'] else 'not created'}")
    return ("FAIL" if problems else "ok"), notes + problems


def default_rust_bin():
    target = Path(os.environ.get("CARGO_TARGET_DIR") or ROOT / "rust" / "app" / "target")
    return target / "debug" / ("run_original.exe" if os.name == "nt" else "run_original")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rust-bin", type=Path, default=default_rust_bin())
    ap.add_argument("--jobs", type=int, default=4)
    ap.add_argument("--only", default="")
    ap.add_argument("--keep", action="store_true")
    ap.add_argument("--show", type=int, default=8)
    ap.add_argument("--_build", nargs=2, metavar=("OUT", "REVS"), help=argparse.SUPPRESS)
    args = ap.parse_args()
    if not args.rust_bin.exists():
        raise SystemExit(f"build the Rust binary first (cargo build in rust/app): {args.rust_bin}")

    work = Path(tempfile.mkdtemp(prefix="rc-schema-"))
    starts = work / "starts"
    starts.mkdir()
    print(f"work dir {work}")
    # empty.db (a zero-byte file would not be a SQLite database for the backup helper): created by sqlite itself
    sqlite3.connect(starts / "empty.db").close()
    env = base_env(work / "build" / "x.db", work / "build" / "tokens")
    (work / "build").mkdir()
    revs = "c3d4e5f6a7b8,b2c3d4e5f6a7,d4e5f6a7b8c9,g7b8c9d0e1f2,p9q0r1s2t3u4,r1s2t3u4v5w6"
    t0 = time.time()
    rc, err, _ = run([PY, "-c", BUILD_STARTS, str(starts), str(ROOT), revs], env, timeout=600)
    if rc != 0:
        raise SystemExit(f"building the starting databases failed:\n{err[-3000:]}")
    (starts / "empty.db").unlink()
    shutil.copy(ROOT / "perf" / "perf.db", starts / "perf-seed.db")
    print(f"built {len(list(starts.glob('*.db')))} starting databases in {time.time() - t0:.0f}s")

    cases = [("empty-nofile", None, False), ("empty-file", None, False)]
    for p in sorted(starts.glob("*.db")):
        name = p.stem
        cases.append((name, p, name in EXPECT_REFUSAL))
    cases = [c for c in cases if args.only in c[0]]
    guards = [g for g in GUARD_CASES if args.only in g[0]]
    results = []
    t0 = time.time()
    with cf.ThreadPoolExecutor(args.jobs) as pool:
        futs = {pool.submit(schema_case, n, s, work / "cases", args.rust_bin, args.show, ef): n for n, s, ef in cases}
        futs.update({pool.submit(guard_case, n, e, u, work, args.rust_bin): "guard:" + n for n, e, u in guards})
        for fut in cf.as_completed(futs):
            name = futs[fut]
            try:
                status, notes = fut.result()
            except Exception as e:  # a harness error is a failure, loudly
                status, notes = "FAIL", [f"harness error: {e!r}"]
            results.append((name, status, notes))
    for name, status, notes in sorted(results):
        if status == "ok":
            print(f"{status:4} {name}: " + "; ".join(notes))
        else:
            print(f"{status:4} {name}")
            for n in notes:
                print("     " + n)
    bad = [r for r in results if r[1] != "ok"]
    n_schema = sum(1 for r in results if not r[0].startswith("guard:"))
    print(f"\n{len(results) - len(bad)}/{len(results)} cases identical ({n_schema} starting states, {len(results) - n_schema} guard cases) in {time.time() - t0:.0f}s")
    if not args.keep:
        shutil.rmtree(work, ignore_errors=True)
    return 1 if bad else 0


if __name__ == "__main__":
    raise SystemExit(main())
