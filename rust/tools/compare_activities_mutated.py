"""Differential run on a MUTATED seed DB so branches the plain seed never reaches get exercised
(synthetic streams with GPS, hot weather, plan-day matching, odd calendar workouts, bad JSON).
Writes rust/.record/mut.pkl; `rust/tools/analyze_compare_log.py mut.pkl` prints field-level diffs.
Usage: python rust/tools/compare_activities_mutated.py <repo root> rust/tools/requests/activities_mutated.txt
       [main|badcurve|emptyhistory]"""
import json
import math
import random
import sqlite3
import sys
from pathlib import Path

ROOT = Path(sys.argv[1])
sys.path.insert(0, str(ROOT / "rust" / "tools"))
import compare_routes as cr  # noqa: E402

SCENARIO = sys.argv[3] if len(sys.argv) > 3 else "main"
orig_make_db = cr.make_db
rnd = random.Random(7)

DESCRIPTORS = ["directHeartRate", "directElevation", "directSpeed", "directRunCadence", "directPower",
               "directLatitude", "directLongitude", "sumDistance", "sumElapsedDuration", "directTimestamp"]


def stream(n=1800, gps=True, epoch_ms=False, floats=False, hr_drift=0.02, step=1, keys=DESCRIPTORS):
    rows = []
    dist = 0.0
    for i in range(n):
        t = i * step
        v = 3.2 + 0.4 * math.sin(i / 90) + (rnd.random() - 0.5) * 0.1
        if i % 331 == 7:
            v = 15.0  # GPS glitch, rejected by the clamp
        dist += v * step
        elev = 100 + 15 * math.sin(i / 120) + (rnd.random() - 0.5)
        hr = 140 + hr_drift * i + (rnd.random() - 0.5) * 2
        if i % 400 == 9:
            hr = 300
        cells = {
            "directHeartRate": None if i % 211 == 5 else round(hr, 1),
            "directElevation": round(elev, 2),
            "directSpeed": None if i % 97 == 3 else round(v, 3),
            "directRunCadence": 85 + (i % 5) if i % 150 else None,
            "directPower": 250 + (i % 40) if i % 3 else None,
            "directLatitude": 45.25 + i * 1e-5 if gps else None,
            "directLongitude": 19.83 + i * 1.3e-5 if gps else None,
            "sumDistance": round(dist, 2),
            "sumElapsedDuration": (t + 0.5 if floats else t),
            "directTimestamp": (1_700_000_000_000 + t * 1000) if epoch_ms else t,
        }
        rows.append({"metrics": [cells.get(k) for k in keys]})
    return {"metricDescriptors": [{"key": k, "metricsIndex": i} for i, k in enumerate(keys)],
            "activityDetailMetrics": rows}


def mutate(db: Path):
    rnd.seed(7)
    c = sqlite3.connect(db)
    c.row_factory = sqlite3.Row
    ids = [r[0] for r in c.execute("select id from activities where laps_json is not null order by id")]
    variants = [
        dict(),                                   # full: decoupling, route, charts
        dict(gps=False),                          # no GPS
        dict(epoch_ms=True),                      # timestamp-only time axis
        dict(floats=True, hr_drift=0.0),          # float time, flat HR
        dict(n=300),                              # too short for aerobic metrics
        dict(step=5, n=500, hr_drift=0.05),       # sparse samples
        dict(keys=["directHeartRate", "directSpeed", "sumDistance", "directElevation"], gps=False),
    ]
    for k, v in enumerate(variants):
        aid = ids[k]
        c.execute("update activities set laps_json=?, mean_max_json=null, decoupling_pct=null, efficiency_factor=null where id=?",
                  (json.dumps(stream(**v)), aid))
    # treadmill-typed run with a stream: no distance efforts
    c.execute("update activities set activity_type='treadmill_running' where id=?", (ids[7],))
    c.execute("update activities set laps_json=? where id=?", (json.dumps(stream()), ids[7]))
    # hot weather (Fahrenheit) on several, odd weather shapes on others
    hot = [{"temp": 88, "dewPoint": 72}, {"temperature": 95}, {"dewPoint": 80}, {"temp": "90", "dew_point": "70"},
           {"temp": "abc"}, [], [1], {"temp": None}, {"apparentTemperature": 100, "dewPoint": 50}, "hot", 5]
    for k, w in enumerate(hot):
        c.execute("update activities set weather_json=? where id=?", (json.dumps(w), ids[k]))
    # a summary advertising a polyline with no route -> handed to the original
    c.execute("update activities set raw_json=? where id=?", (json.dumps({"hasPolyline": True}), ids[1]))
    c.execute("update activities set raw_json=? where id=?", (json.dumps({"hasPolyline": False}), ids[2]))
    c.execute("update activities set raw_json=? where id=?", ("[1]", ids[3]))
    c.execute("update activities set raw_json=? where id=?", (json.dumps({"hasPolyline": True}), ids[0]))
    # feedback tags
    for aid, tags in [(1, '["injury","fatigue"]'), (2, "junk"), (3, "[]"), (4, '{"a":1}'), (5, "[1]"), (6, "null"), (7, "")]:
        c.execute("update activities set feedback_tags=?, feedback_rating='good', feedback_text='é, \"x\"\nline' where id=?", (tags, aid))
    # null started_at / odd types
    c.execute("update activities set started_at=null where id=20")
    c.execute("update activities set activity_type=null where id=21")
    c.execute("update activities set activity_type='Cycling' where id=22")
    # plan-day scenarios on dates with no calendar workout
    free = [r for r in c.execute(
        "select id, started_at, distance_m from activities a where laps_json is null and started_at is not null "
        "and not exists (select 1 from garmin_calendar_events e where e.date = date(a.started_at) and e.event_type='workout') "
        "order by id desc limit 40")]
    types = ["easy", "long", "tempo", "interval", "race", "rest", "cross", "easy", "interval", "tempo"]
    for k, r in enumerate(free[:10]):
        d = r["started_at"][:10]
        target = [None, 12000.0, 0.0, 9000.0, 21000.0, 5000.0, 7000.0, r["distance_m"], r["distance_m"] * 0.6, 8000.0][k]
        pace = [None, 5.5, 4.4, 4.2, None, None, None, 5.0, 4.8, 0.0][k]
        c.execute("insert into training_plan_days (plan_id, day_date, day_of_week, week_number, workout_type, target_distance_m, "
                  "target_pace_min_km, description, user_id) values (1, ?, 'Monday', 1, ?, ?, ?, 'x', 1)", (d, types[k], target, pace))
        # a second activity the same day, further from the target
        if k % 2 == 0:
            c.execute("insert into activities (user_id, garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_hr, "
                      "avg_pace_min_km, splits_json) select user_id, garmin_id + 5000000, ?, 'Second', "
                      "datetime(started_at, '+3 hours'), duration_sec, ?, avg_hr, avg_pace_min_km, splits_json from activities where id=?",
                      ("running" if k != 6 else "cycling", (target or 6000) * 1.3 + 100, r["id"]))
    # a newer plan covering the same dates: the most recent plan wins
    c.execute("insert into training_plans (generated_at, week_start, plan_weeks, phase, overview, raw_json, user_id) "
              "values ('2026-06-24 09:00:00.000000', '2026-06-22', 4, 'build', 'n', '{}', 1)")
    pid = c.execute("select max(id) from training_plans").fetchone()[0]
    for r in free[10:14]:
        c.execute("insert into training_plan_days (plan_id, day_date, day_of_week, week_number, workout_type, target_distance_m, "
                  "target_pace_min_km, description, user_id) values (?, ?, 'Monday', 1, 'tempo', 10000, 4.5, 'new', 1)",
                  (pid, r["started_at"][:10]))
        c.execute("insert into training_plan_days (plan_id, day_date, day_of_week, week_number, workout_type, target_distance_m, "
                  "target_pace_min_km, description, user_id) values (1, ?, 'Monday', 1, 'easy', 10000, 5.5, 'old', 1)",
                  (r["started_at"][:10],))
    c.execute("update athlete_profiles set threshold_pace_min_km=4.1 where user_id=1")
    # calendar event shapes
    ev = [
        {"workoutSegments": [{"workoutSteps": [
            {"stepType": {"stepTypeKey": "warmup"}, "endCondition": {"conditionTypeKey": "time"}, "endConditionValue": 600,
             "targetType": {"workoutTargetTypeKey": "no.target"}},
            {"stepType": {"stepTypeKey": "interval"}, "endCondition": {"conditionTypeKey": "distance"}, "endConditionValue": 1000,
             "targetType": {"workoutTargetTypeKey": "pace.zone"}, "targetValueOne": 3.8, "targetValueTwo": 3.4},
            {"stepType": {"stepTypeKey": "recovery"}, "endCondition": {"conditionTypeKey": "lap.button"}},
            {"stepType": {"stepTypeKey": "interval"}, "endCondition": {"conditionTypeKey": "time"}, "endConditionValue": 240,
             "targetType": {"workoutTargetTypeKey": "heart.rate.zone"}, "zoneNumber": 4.0},
            {"stepType": {"stepTypeKey": "cooldown"}, "endCondition": {"conditionTypeKey": "distance"}, "endConditionValue": 12345.6}]}]},
        {"steps": [{"type": "interval", "conditionType": "distance", "conditionValue": 5000, "targetType": "speed", "zoneNumber": 3}]},
        {"workoutSteps": [{"stepType": "repeat", "repeatCount": "3", "steps": [
            {"stepType": "interval", "endCondition": "distance", "endConditionValue": 400, "targetType": "pace", "targetValueOne": 4.5},
            {"stepType": "rest", "endCondition": "time", "endConditionValue": 90.5}]}]},
        {"workoutSteps": []},
        {"workoutSteps": [{"stepType": "interval", "endCondition": "distance", "endConditionValue": "oops"}]},
        {"other": 1},
        {"workoutSteps": [{"stepType": "interval", "description": "tempo block", "endCondition": "distance", "endConditionValue": 3000,
                           "targetType": "pace", "targetValueOne": 3.7}]},
    ]
    evs = [r[0] for r in c.execute("select id from garmin_calendar_events where event_type='workout' order by id limit 7")]
    for eid, body in zip(evs, ev):
        c.execute("update garmin_calendar_events set raw_json=? where id=?", (json.dumps(body), eid))
    c.execute("update garmin_calendar_events set raw_json=null where id=?", (evs[-1] + 1,))
    # a calendar event whose date matches an activity with splits (adherence on the seed activities)
    if SCENARIO == "badcurve":
        c.execute("update activities set mean_max_json='[1,2]' where id=300")
    elif SCENARIO == "emptyhistory":
        c.execute("update activities set started_at=null")
    c.commit()
    c.close()


def migrate(dest):
    import os, subprocess
    code = "from alembic import command; from alembic.config import Config; cfg = Config(\"alembic.ini\"); cfg.set_main_option(\"script_location\", \"alembic\"); command.upgrade(cfg, \"head\")"
    env = dict(os.environ, DB_PATH=str(dest), AUTH_ENABLED="false")
    subprocess.run([sys.executable, "-c", code], cwd=ROOT, env=env, check=True, capture_output=True)


def patched(dest):
    orig_make_db(dest)
    migrate(dest)
    mutate(dest)


cr.make_db = patched
_send = cr.send
_log = []


def logged_send(port, method, path, body):
    r = _send(port, method, path, body)
    _log.append((port, method, path, body, r))
    return r


cr.send = logged_send
import atexit, pickle  # noqa: E402
atexit.register(lambda: pickle.dump(_log, open(str(ROOT / "rust" / ".record" / "mut.pkl"), "wb")))
sys.argv = [sys.argv[0], sys.argv[2], "--show", "8"]
cr.main()
