"""Compare the SCHEDULER and WEB PUSH of the Python original and the Rust build end to end (ADR-013).

For one scenario (below) it starts, per build, a copy of the seed DB, an AI stub (`ai_stub.py`), a push service stub
(`push_stub.py`, VAPID keys generated here), the fake Garmin (`garmin_fake`, rust/GARMIN.md) and the build itself, with the
clock pinned (`RC_FAKE_NOW`, ticking) shortly before the trigger of the job under test. It waits for the jobs to fire, lets the
queued AI jobs settle, then diffs:
  1. the database, table by table (ids, timestamps within an hour after the pin masked; `insights` as a set),
  2. what each build asked the fake Garmin (every login, token event and HTTP request, in order),
  3. what each build sent upstream to its AI stub (path, auth, body),
  4. what each build pushed to its push stub: the decrypted payload, the headers, the VAPID claims (`aud`, `sub`, signature
     verified, `exp` checked against the pin) and the HTTP status the stub answered,
  5. who ran what: the Rust build's log must show the Rust scheduler running the jobs and the Python child skipping them
     (`RC_PYTHON_SCHEDULER=0`), the original's own log the APScheduler lines.

Scenarios (`--list`): activity, daily, daily-dst, daily-drift, weekly, plan, calendar, backfill, reauth, reap, pushmix, pushconn.
Switch tests: `--rust-env RC_ORIGINAL_SCHEDULER=1 --expect-owner python` (Python keeps every job but the worker),
`--rust-env RC_ORIGINAL_JOBS=1 --expect-worker python`.

Usage (repo root, project Python; RC_VENV as for compare_routes.py):
  .venv2/Scripts/python.exe rust/tools/compare_scheduler.py activity [--rust-bin PATH] [--keep]
Exit code 1 on any difference. A run takes 1.5 to 4 minutes (it waits for real trigger times).
"""
from __future__ import annotations

import argparse
import base64
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
from datetime import datetime
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE / "garmin_fake"))

# ---- the scenarios ----------------------------------------------------------------------------------------------------

QUIET = {"ACTIVITY_POLL_MINUTES": "1000", "CALENDAR_SYNC_HOURS": "99", "DAILY_SYNC_HOUR": "3"}  # nothing fires within minutes
NICHE_SQL = ("INSERT INTO coach_memories (user_id, category, tag, note, active, created_at, updated_at) VALUES "
             "(1, 'niggle', 'left calf', 'tight', 1, '2026-06-20 08:00:00.000000', '2026-06-20 08:00:00.000000');")
ALL_SUBS = ["ok", "gone", "notfound", "rate", "err", "accepted", "ok.2"]

SCENARIOS = {
    # Interval job: the first run is one period after start. Five new activities -> auto-analysis jobs -> "insight" pushes.
    "activity": dict(pin="2026-06-23 18:30:00", env={**QUIET, "ACTIVITY_POLL_MINUTES": "1"}, jobs=[("Activity Sync", 1)], ai=True, racy_jobs=True,
                     subs=["ok", "gone", "rate"], max_wait=200),
    # Cron at DAILY_SYNC_HOUR in TIMEZONE: profile + calendar + 3 summaries + the morning tail (plan adaptation, race-week
    # reminder (Park Half 2026-06-30), briefing job, canary alarm).
    "daily": dict(pin="2026-06-23 18:58:20", env={**QUIET, "DAILY_SYNC_HOUR": "19"}, jobs=[("Daily Summary Sync", 1)], ai=True,
                  subs=["ok", "notfound", "err", "accepted"], sql=[NICHE_SQL], max_wait=260),
    # Spring-forward gap in New York: 02:00 on 2026-03-08 does not exist; the cron hour 2 fires at 07:00 UTC = 02:00 EST (pytz is_dst=False).
    # (Not Belgrade: the Python scheduler thread of a machine whose LOCAL zone has DST sleeps by wall-clock differences and stalls for an hour
    # across the machine zone's own transition, see ADR-013; this machine's zone is Budapest, whose transition is the Belgrade one.)
    "daily-dst": dict(pin="2026-03-08 06:57:30", tz="America/New_York", env={**QUIET, "DAILY_SYNC_HOUR": "2"},
                      jobs=[("Daily Summary Sync", 1)], ai=True, subs=["ok"], max_wait=300),
    "daily-drift": dict(pin="2026-06-23 18:58:20", env={**QUIET, "DAILY_SYNC_HOUR": "19"}, jobs=[("Daily Summary Sync", 1)], ai=True,
                        garmin="drift", subs=["ok", "err"], max_wait=260),
    # Sunday 08:00: weekly review (enqueue -> job worker -> model -> insight -> "weekly_review" push).
    "weekly": dict(pin="2026-06-28 07:58:30", env=QUIET, jobs=[("Weekly Review", 1)], ai=True, subs=["ok", "gone"],
                   prefs={"insight": False}, max_wait=260),
    # Sunday 09:00: plan generation (enqueue -> job worker -> model -> plan rows).
    "plan": dict(pin="2026-06-28 08:58:30", env=QUIET, jobs=[("Training Plan Generation", 1)], ai=True, subs=["ok"], max_wait=300),
    # CALENDAR_SYNC_HOURS=0 makes APScheduler use a 1 s interval: the first complete runs are compared.
    "calendar": dict(pin="2026-06-23 18:30:00", env={**QUIET, "CALENDAR_SYNC_HOURS": "0"}, jobs=[("Calendar Sync", 2)], ai=False,
                     subs=[], max_wait=120, runs=True),
    # GARMIN_EMAIL/PASSWORD in the environment: seed_bootstrap_user + the startup backfill thread + the inline weekly review.
    "backfill": dict(pin="2026-06-23 18:30:00", env=QUIET, jobs=[], ai=True, warm=False, subs=["ok"], bootstrap=True, connect=False,
                     sql=["INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (1, 'backfill_daily', '362', '2026-06-23 18:00:00.000000');"],
                     wait_log=r"Initial weekly review|Backfill complete", wait_insight="weekly_review", max_wait=240),
    # The activity sync's authentication fails: the user is flagged and a "reauth" push goes out.
    "reauth": dict(pin="2026-06-23 18:30:00", env={**QUIET, "ACTIVITY_POLL_MINUTES": "1"}, jobs=[("Activity Sync", 1)], ai=False,
                   garmin="auth_fail", subs=["ok"], max_wait=140),
    # A job left `running` with no attempts left is failed by the startup reap: a "system_health" push, per user preferences.
    "reap": dict(pin="2026-06-23 18:30:00", env=QUIET, jobs=[], ai=False, subs=["ok", "gone"], reap=True, max_wait=40, startup_only=True),
    # One failed-job push to every kind of subscription outcome (ALL_SUBS), a second user who opted out, a second push.
    "pushmix": dict(pin="2026-06-23 18:30:00", env=QUIET, jobs=[], ai=False, subs=ALL_SUBS, reap=True, user2=True, max_wait=60,
                    startup_only=True, extra_subs=["nocontent", "bad", "unauthorized", "toolarge", "unavailable", "redirect", "slow"]),
    # A subscription whose endpoint refuses connections: requests raises ConnectionError, which notify() does not catch.
    "pushconn": dict(pin="2026-06-23 18:30:00", env=QUIET, jobs=[], ai=False, subs=["ok", "dead:"], reap=True, max_wait=40, startup_only=True),
}

NAME_OF = {  # APScheduler job names (main.py) -> regex of the "executed" log line of either build
    n: re.compile(r'Job "' + re.escape(n) + r'(?: \(trigger[^"]*)?" (?:executed successfully|raised an exception)')
    for n in ("Activity Sync", "Calendar Sync", "Daily Summary Sync", "Weekly Review", "Training Plan Generation")
}


def early(name, default=None):
    return sys.argv[sys.argv.index(name) + 1] if name in sys.argv else default


def scenario_name():
    return next((a for a in sys.argv[1:] if not a.startswith("-") and a in SCENARIOS), None)


if "--list" in sys.argv:
    print("\n".join(SCENARIOS))
    sys.exit(0)
_NAME = scenario_name()
if _NAME is None:
    sys.exit("usage: compare_scheduler.py SCENARIO (see --list)")
os.environ["RC_FAKE_NOW"] = early("--pin", SCENARIOS[_NAME]["pin"])
import compare_routes as cr  # noqa: E402  (reads RC_FAKE_NOW at import; not edited)
import compare_jobs as cj  # noqa: E402
import compare_garmin as cg  # noqa: E402  (reused: mask_text, read_log, tree)
import push_stub as ps  # noqa: E402

PIN = cr.PIN
PIN_EPOCH = int(datetime.strptime(PIN, "%Y-%m-%d %H:%M:%S").replace(tzinfo=__import__("datetime").timezone.utc).timestamp())


# ---- helpers ----------------------------------------------------------------------------------------------------------

def b64u(b: bytes) -> str:
    return base64.urlsafe_b64encode(b).rstrip(b"=").decode()


def vapid_keys(fmt: str, tmp: Path):
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric import ec

    key = ec.generate_private_key(ec.SECP256R1())
    pub = b64u(key.public_key().public_bytes(serialization.Encoding.X962, serialization.PublicFormat.UncompressedPoint))
    if fmt == "der":
        priv = b64u(key.private_bytes(serialization.Encoding.DER, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))
    elif fmt == "pem-file":
        path = tmp / "vapid_private.pem"
        path.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))
        priv = str(path)
    else:
        priv = b64u(key.private_numbers().private_value.to_bytes(32, "big"))
    return pub, priv


def migrate(db: Path):
    """What the original's `init_db()` does at startup (alembic upgrade to head on DB_PATH, zone seeding): done here so the
    setup SQL can already use every table (`make_db` leaves the seed at its old revision)."""
    env = {**os.environ, "DB_PATH": str(db), "PYTHONPATH": str(ROOT)}
    subprocess.run([sys.executable, "-c", "from app.database import init_db; init_db()"], env=env, cwd=ROOT, check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def sql_all(db: Path, statements):
    con = sqlite3.connect(db, timeout=60)
    for s in statements:
        con.executescript(s)
    con.commit()
    con.close()


def push_rows(endpoints, user_id=1):
    keys = ps.subscription_keys()
    return [f"INSERT INTO push_subscriptions (user_id, endpoint, p256dh, auth, user_agent, created_at) VALUES "
            f"({user_id}, '{e}', '{keys['p256dh']}', '{keys['auth']}', 'compare_scheduler', '2026-06-20 08:00:00.000000');" for e in endpoints]


def endpoint(port: int, name: str) -> str:
    return f"http://127.0.0.1:{1 if name.startswith('dead:') else port}/push/{name.removeprefix('dead:') or 'x'}"


def ports_masked(text: str, *ports) -> str:
    for p in ports:
        text = text.replace(f"127.0.0.1:{p}", "127.0.0.1:{PORT}")
    return text


def db_state(db: Path, fernet, ports, racy_jobs=False) -> dict:
    con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    con.row_factory = sqlite3.Row
    out = {}
    for (name,) in con.execute("select name from sqlite_master where type='table' and name not like 'sqlite_%' order by name"):
        if name == "alembic_version":
            continue
        cols = [r[1] for r in con.execute(f"pragma table_info({name})")]
        rows = []
        for r in con.execute(f"select * from {name} order by {'id' if 'id' in cols else 'rowid'}"):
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
                        v = ports_masked(cg.mask_text(v), *ports)
                        if name == "sync_status" and r["key"] == "threshold_estimate":
                            v = re.sub(r'"weight": [0-9.e-]+', '"weight": [t]', v)
                d[c] = v
            if racy_jobs and name == "ai_jobs":
                # Concurrent first analyses on a cold database collide on UNIQUE(daily_load_series) in the ORIGINAL too, and which job
                # fails is a race (ROUTES.md trap 21b): compare the outcome, not the attempts.
                for k in ("attempts", "error_message", "started_at", "completed_at", "updated_at"):
                    d.pop(k, None)
            rows.append(d)
        if name in ("insights", "sync_status", "daily_load_series", "personal_records"):  # concurrent writers: insertion order is not behaviour
            rows = sorted(({k: v for k, v in d.items() if k != "id"} for d in rows), key=lambda d: json.dumps(d, sort_keys=True))
        out[name] = rows
    con.close()
    return out


def push_entries(path: Path, ports):
    """The push stub's log, normalised: nondeterministic values (salt, ephemeral key, JWT signature, exp) validated, not compared."""
    out = []
    for line in path.read_text(encoding="utf-8").splitlines():
        e = json.loads(line)
        e.pop("n", None)
        v = e.get("vapid")
        if v:
            rel = (v.get("exp") or 0) - PIN_EPOCH - 12 * 3600
            # now + 12 h on the pinned, ticking clock. HARNESS ARTIFACT: freezegun hands `time.time()` the REAL time when `threading`
            # is within 5 frames (the original's inline weekly review of the startup backfill thread), so that exp is real-now + 12 h.
            real = int(time.time()) - PIN_EPOCH
            v["exp"] = "ok" if 0 <= rel <= 4 * 3600 or abs(rel - real) <= 4 * 3600 else f"BAD({rel})"
            if v.get("aud"):
                v["aud"] = ports_masked(v["aud"], *ports)
        h = e["headers"]
        if "authorization" in h:
            h["authorization"] = "vapid t=<jwt>,k=<key>" if h["authorization"].startswith("vapid t=") else h["authorization"][:20]
        out.append(e)
    return out


def count_matches(path: Path, regex) -> int:
    return len(regex.findall(path.read_text(encoding="utf-8", errors="replace"))) if path.exists() else 0


def ai_idle(db: Path) -> bool:
    try:
        con = sqlite3.connect(f"file:{db}?mode=ro", uri=True, timeout=10)
        n = con.execute("select count(*) from ai_jobs where status in ('pending','running')").fetchone()[0]
        con.close()
        return n == 0
    except sqlite3.Error:
        return False


def runs_of(entries, first_path_re):
    """Split a Garmin call log into runs at each request whose path matches `first_path_re`."""
    runs, cur = [], None
    for e in entries:
        if e.get("path") and re.search(first_path_re, e["path"]):
            cur = []
            runs.append(cur)
        if cur is not None and e.get("path"):
            cur.append(e)
    return runs


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser()
    ap.add_argument("scenario", choices=list(SCENARIOS))
    ap.add_argument("--pin", default=SCENARIOS[_NAME]["pin"])
    ap.add_argument("--show", type=int, default=4)
    ap.add_argument("--vapid-format", choices=["raw", "der", "pem-file"], default="raw")
    ap.add_argument("--rust-env", default="", help="NAME=VALUE[,NAME=VALUE] for the Rust build only")
    ap.add_argument("--python-env", default="", help="NAME=VALUE[,...] for the Python original only")
    ap.add_argument("--expect-owner", choices=["rust", "python"], default="rust", help="who runs the scheduler jobs in the Rust build (ADR-013)")
    ap.add_argument("--expect-worker", choices=["rust", "python"], default="rust", help="who runs the AI job worker in the Rust build (ADR-012)")
    ap.add_argument("--rust-bin", default=str(ROOT / "rust" / "app" / "target" / "debug" / "run_original.exe"))
    ap.add_argument("--no-vapid", action="store_true", help="no VAPID keys: notify() must be a no-op in both builds")
    ap.add_argument("--keep", action="store_true")
    args = ap.parse_args()
    scn = SCENARIOS[args.scenario]
    envs = lambda spec: dict(kv.split("=", 1) for kv in spec.split(",") if kv)  # noqa: E731

    from cryptography.fernet import Fernet

    garmin_json = HERE / "garmin_fake" / "scenarios" / f"{scn.get('garmin', 'base')}.json"
    scenario_doc = json.loads(garmin_json.read_text(encoding="utf-8"))
    email = next(iter(scenario_doc["accounts"]))
    password = scenario_doc["accounts"][email]["password"]
    fkey = Fernet.generate_key().decode()
    fernet = Fernet(fkey.encode())
    cipher = fernet.encrypt(password.encode()).decode()

    tmp = Path(tempfile.mkdtemp(prefix="rc_sched_"))
    procs = []
    try:
        pub, priv = vapid_keys(args.vapid_format, tmp)
        py_db, rs_db = tmp / "py" / "running_coach.db", tmp / "rs" / "running_coach.db"
        cr.make_db(py_db)
        cr.make_db(rs_db)
        migrate(py_db)
        migrate(rs_db)
        py_port, rs_port = cr.free_port(), cr.free_port()
        py_ai, rs_ai = cr.free_port(), cr.free_port()
        py_push, rs_push = cr.free_port(), cr.free_port()
        ports = (py_push, rs_push)
        for db, push_port in ((py_db, py_push), (rs_db, rs_push)):
            stm = []
            if scn.get("connect", True):
                stm.append(f"update users set garmin_email='{email}', garmin_password_encrypted='{cipher}' where id=1;")
            names = list(scn.get("subs", [])) + list(scn.get("extra_subs", []))
            stm += push_rows([endpoint(push_port, n) for n in names])
            if scn.get("prefs"):
                stm.append("INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (1, 'notification_preferences', '%s', '2026-06-20 08:00:00.000000');"
                           % json.dumps(scn["prefs"]))
            if scn.get("user2"):
                stm.append("INSERT INTO users (id, email, created_at, garmin_needs_reauth) VALUES (2, 'second@example.test', '2026-06-01 00:00:00.000000', 0);")
                stm += push_rows([endpoint(push_port, "ok.u2"), endpoint(push_port, "gone.u2")], user_id=2)
                stm.append("INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (2, 'notification_preferences', '{\"system_health\": false}', '2026-06-20 08:00:00.000000');")
            if scn.get("reap"):
                for uid in (1, 2) if scn.get("user2") else (1,):
                    stm.append("INSERT INTO ai_jobs (user_id, task_type, payload_json, status, attempts, max_attempts, created_at, updated_at, started_at) VALUES "
                               f"({uid}, 'weekly_review', '{{}}', 'running', 3, 3, '2026-06-23 17:00:00.000000', '2026-06-23 17:00:00.000000', '2026-06-23 17:01:00.000000');")
            stm += scn.get("sql", [])
            sql_all(db, stm)

        py_ailog, rs_ailog = tmp / "py-ai.jsonl", tmp / "rs-ai.jsonl"
        py_pushlog, rs_pushlog = tmp / "py-push.jsonl", tmp / "rs-push.jsonl"
        py_glog, rs_glog = tmp / "py-garmin.jsonl", tmp / "rs-garmin.jsonl"
        for port_, log_ in ((py_ai, py_ailog), (rs_ai, rs_ailog)):
            procs.append(subprocess.Popen([sys.executable, str(HERE / "ai_stub.py"), str(port_), str(log_)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        for port_, log_ in ((py_push, py_pushlog), (rs_push, rs_pushlog)):
            procs.append(subprocess.Popen([sys.executable, str(HERE / "push_stub.py"), str(port_), str(log_), "--vapid-public", pub],
                                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        time.sleep(1.5)

        common = {"ENCRYPTION_KEY": fkey, "RC_FAKE_GARMIN": str(garmin_json), "DAILY_SYNC_WINDOW_DAYS": "3", "TIMEZONE": scn.get("tz", "UTC"),
                  "RC_TIMEZONE": scn.get("tz", "UTC"), "PYTHONUNBUFFERED": "1", "NO_PROXY": "127.0.0.1,localhost", "no_proxy": "127.0.0.1,localhost", **scn["env"]}
        if not args.no_vapid:
            common.update(VAPID_PUBLIC_KEY=pub, VAPID_PRIVATE_KEY=priv, VAPID_SUBJECT="mailto:coach@example.com")
        if scn.get("bootstrap"):
            common.update(GARMIN_EMAIL=email, GARMIN_PASSWORD=password, RC_GARMIN_EMAIL=email, RC_GARMIN_PASSWORD=password)
        fb_log = tmp / "fallbacks.log"
        py_out, rs_out = tmp / "py.out", tmp / "rs.out"
        py_env = {**cr.base_env(py_db, py_port, py_ai), **common, "RC_DB_OVERRIDE": str(py_db), "RC_FAKE_GARMIN_LOG": str(py_glog), **envs(args.python_env)}
        rs_env = {**cr.base_env(rs_db, rs_port, rs_ai), **common, "RC_DB_OVERRIDE": str(rs_db), "RC_FAKE_GARMIN_LOG": str(rs_glog),
                  "RUST_ANYTHING_FALLBACK_LOG": str(fb_log), **envs(args.rust_env)}
        if scn.get("bootstrap"):
            for e in (py_env, rs_env):
                e.update(GARMIN_EMAIL=email, GARMIN_PASSWORD=password, RC_GARMIN_EMAIL=email, RC_GARMIN_PASSWORD=password)
        py = subprocess.Popen([sys.executable, str(HERE / "run_original.py")], env=py_env, cwd=ROOT, stdout=open(py_out, "wb"), stderr=subprocess.STDOUT)
        procs.append(py)
        rs = subprocess.Popen([args.rust_bin], env=rs_env, cwd=ROOT, stdout=open(rs_out, "wb"), stderr=subprocess.STDOUT)
        procs.append(rs)
        cr.wait_ready(py_port, py)
        cr.wait_ready(rs_port, rs)
        if scn.get("ai") and scn.get("warm", True):
            # Warm the caches the GET routes fill (daily load series, threshold estimate): jobs that run CONCURRENTLY on a cold
            # database collide on a UNIQUE constraint in the original AND the port, and which job fails is a race (ROUTES.md trap 21).
            for path in ("/api/v1/today", "/api/v1/training-load",
                         "/api/v1/athlete-profile"):
                for port_ in (py_port, rs_port):
                    cr.send(port_, "GET", path, None)
        t0 = time.time()
        print(f"scenario {args.scenario}: both builds are up; waiting for {scn.get('jobs') or 'startup work'} ...")

        # ---- wait for the jobs ----
        deadline = time.time() + scn["max_wait"]
        if scn.get("startup_only"):
            time.sleep(8)
        while time.time() < deadline and not scn.get("startup_only"):
            ok = all(count_matches(out, NAME_OF[name]) >= n for out in (py_out, rs_out) for name, n in scn.get("jobs", []))
            if scn.get("wait_log"):
                ok = ok and all(count_matches(out, re.compile(scn["wait_log"])) >= 1 for out in (py_out, rs_out))
            if scn.get("wait_insight"):
                def has(db):
                    c = sqlite3.connect(f"file:{db}?mode=ro", uri=True, timeout=10)
                    n = c.execute("select count(*) from insights where trigger_type=?", (scn["wait_insight"],)).fetchone()[0]
                    c.close()
                    return n
                ok = ok and has(py_db) >= 1 and has(rs_db) >= 1
            if ok:
                break
            time.sleep(1)
        else:
            if not scn.get("startup_only"):
                print("TIMEOUT waiting for the jobs")
        if scn.get("ai"):
            for _ in range(120):
                if ai_idle(py_db) and ai_idle(rs_db):
                    break
                time.sleep(1)
        time.sleep(4 if scn.get("ai") else 2)

        bad = 0
        # 1. who ran what
        py_text = py_out.read_text(encoding="utf-8", errors="replace")
        rs_text = rs_out.read_text(encoding="utf-8", errors="replace")
        py_runs_jobs = re.findall(r'Running job "([^"]+) \(trigger', rs_text)
        rust_runs = re.findall(r'Running job "([^"(]+)" \(scheduled', rs_text)
        owner_ok = ("Scheduler jobs and startup backfill: Python" in py_text)
        if args.expect_owner == "rust":
            owner_ok = owner_ok and "RC_PYTHON_SCHEDULER=0" in rs_text and not [j for j in py_runs_jobs if j in NAME_OF] \
                and all(rust_runs.count(n) >= c for n, c in scn.get("jobs", [])) and "Scheduler started" in rs_text
        else:
            owner_ok = owner_ok and "Scheduler: Python (RC_ORIGINAL_SCHEDULER)" in rs_text and not [j for j in rust_runs if j in NAME_OF] \
                and all(py_runs_jobs.count(n) >= c for n, c in scn.get("jobs", []))
        worker_ok = ("AI job worker: Rust" in rs_text and "AI job worker: skipped (RC_PYTHON_JOBS=0" in rs_text) if args.expect_worker == "rust" \
            else ("AI job worker: Python (RC_ORIGINAL_JOBS" in rs_text)
        print(f"owners: scheduler jobs -> {args.expect_owner}: {'ok' if owner_ok else 'WRONG'}; AI job worker -> {args.expect_worker}: {'ok' if worker_ok else 'WRONG'}"
              f" (rust ran {sorted(set(rust_runs))}, python child ran {sorted(set(j for j in py_runs_jobs if j in NAME_OF))})")
        bad += (not owner_ok) + (not worker_ok)

        # 2. database
        time.sleep(1)
        racy = bool(scn.get("racy_jobs"))
        a, b = db_state(py_db, fernet, ports, racy), db_state(rs_db, fernet, ports, racy)
        bad_db = cg.diff_db(a, b, args.show)
        print(f"database: {'identical' if not bad_db else f'{bad_db} table(s) differ'}  "
              f"(ai_jobs {len(a['ai_jobs'])}, insights {len(a['insights'])}, push_subscriptions {len(a['push_subscriptions'])}, "
              f"activities {len(a['activities'])}, daily_summaries {len(a['daily_summaries'])})")
        bad += bad_db

        # 3. Garmin
        la, lb = cg.read_log(py_glog), cg.read_log(rs_glog)
        if scn.get("runs"):
            first = r"/calendar-service/year/2026/month/5$"  # the pin is in June 2026: a run starts with the current month
            ra, rb = runs_of(la, first), runs_of(lb, first)
            # complete runs only (the last one may be cut by the end of the test) and the first month of a run is the current one
            ra, rb = ra[:-1], rb[:-1]
            n = min(len(ra), len(rb))
            same = n >= 1 and all(ra[i] == rb[i] for i in range(n)) and all(r == ra[0] for r in ra) and all(r == rb[0] for r in rb)
            print(f"Garmin calendar runs: python {len(ra)}, rust {len(rb)} complete runs; first {n}: {'identical' if same else 'DIFFERENT'} "
                  f"({len(ra[0]) if ra else 0} requests per run)")
            bad += not same
        elif la == lb:
            print(f"Garmin calls: identical ({len(la)} calls, same order and arguments)")
        else:
            bad += 1
            print(f"Garmin calls: python made {len(la)}, rust+sidecar made {len(lb)}")
            for i in range(max(len(la), len(lb))):
                x, y = (la[i] if i < len(la) else None), (lb[i] if i < len(lb) else None)
                if x != y:
                    print(f"  first difference at call #{i + 1}\n    python: {x}\n    rust:   {y}")
                    break

        # 4. AI upstream
        ai_bad = cr.compare_ai_logs(cj.masked_copy(py_ailog), cj.masked_copy(rs_ailog), args.show)
        bad += ai_bad

        # 5. pushes
        pa, pb = push_entries(py_pushlog, ports), push_entries(rs_pushlog, ports)
        key = lambda e: json.dumps(e, sort_keys=True, ensure_ascii=False)  # noqa: E731
        if pa == pb:
            print(f"web push: identical ({len(pa)} request(s) at the push stub)")
        elif sorted(map(key, pa)) == sorted(map(key, pb)):
            print(f"web push: identical except the order ({len(pa)} requests; concurrent background jobs)")
        else:
            bad += 1
            print(f"web push: python sent {len(pa)}, rust sent {len(pb)}")
            for i in range(max(len(pa), len(pb))):
                x, y = (pa[i] if i < len(pa) else None), (pb[i] if i < len(pb) else None)
                if x != y:
                    print(f"  first difference at push #{i + 1}\n    python: {json.dumps(x, ensure_ascii=False)[:900]}\n    rust:   {json.dumps(y, ensure_ascii=False)[:900]}")
                    break
        structural = [e for e in pb if not e["decrypt_ok"] or not (e["vapid"] or {}).get("valid_signature") or (e["vapid"] or {}).get("key_matches") is not True
                      or (e["vapid"] or {}).get("exp") != "ok"]
        if structural:
            bad += 1
            print(f"web push: {len(structural)} rust push(es) failed the structural checks (decrypt / VAPID signature / key / exp): {structural[0]}")
        cats = sorted({json.loads(e["payload"])["category"] for e in pb if e["payload"]})
        print(f"web push categories seen: {cats}; statuses: {sorted({e['status'] for e in pb})}")
        print(f"\n{'ALL IDENTICAL' if not bad else f'{bad} DIFFERENCE GROUP(S)'}")
        if args.keep:
            print("kept", tmp)
        sys.exit(1 if bad else 0)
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
        if not args.keep:
            shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
