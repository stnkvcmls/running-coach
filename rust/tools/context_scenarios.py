"""Scenarios for rust/tools/gen_context_fixtures.py: database states and the operations run on them.

The seed database (perf/perf.db) has no heat, no custom zones, no check-ins, no coach memory, no
personal records, no cycling, ... so most branches of `app/coach/context.py` need a mutated copy.
A scenario writes plain SQL (`Writer.sql`), which is stored next to the fixtures and replayed by the
Rust test, and lists the operations (`Writer.op`). Extra users (`clone_user`, `add_act`, ...) hold
variants of the athlete side by side in one database, so one scenario can cover many data shapes.
"""
import json
import math
import random
import sqlite3
from datetime import date, datetime, timedelta

PIN = "2026-06-23 18:30:00"
REFS = [
    None, "2023-01-01", "2023-06-24", "2023-06-25", "2023-07-04", "2024-02-29", "2025-06-15", "2026-03-02",
    "2026-06-01", "2026-06-15", "2026-06-22", "2026-06-23", "2026-06-24", "2026-07-06", "2026-07-27",
    "2026-08-10", "2026-09-15", "2026-09-21", "2027-02-01",
]
SHORT_REFS = [None, "2023-07-04", "2026-03-02", "2026-06-15", "2026-06-23", "2026-07-06", "2026-08-10", "2026-09-15"]
TRIGGERS = ["chat", "activity", "weekly_review", "briefing", "daily_summary"]
TRIGGER_DATA = [
    "The athlete is conversing with the AI running coach.",
    "Interval Run (running)\nDate: 2026-06-23 10:20\nDistance: 9.22 km",
    "## Weekly Review (2026-06-16 to 2026-06-23)\n\n**Easy Run** — 5:42 /km ❤ café \U0001f3c3",
    "",
    "  trailing spaces and tabs\t \n",
    "CRLF\r\nline   separators   \x1f end",
]


def Q(v):
    """A SQL literal. Control characters (newlines in particular) go through char() so that no
    line-ending conversion of the stored .sql file can change them."""
    if v is None:
        return "NULL"
    if isinstance(v, bool):
        return "1" if v else "0"
    if isinstance(v, float) and math.isnan(v):
        return "NULL"
    if isinstance(v, float) and math.isinf(v):
        return "9e999" if v > 0 else "-9e999"
    if isinstance(v, (int, float)):
        return repr(v)
    text = str(v)
    out, buf = [], ""
    for ch in text:
        if ord(ch) < 0x20 or ch == "\x7f":
            if buf:
                out.append("'" + buf.replace("'", "''") + "'")
                buf = ""
            out.append(f"char({ord(ch)})")
        else:
            buf += ch
    if buf or not out:
        out.append("'" + buf.replace("'", "''") + "'")
    return " || ".join(out)


def jq(v):
    """A JSON document as a SQL text literal (Python's json.dumps, like the app stores it)."""
    return Q(json.dumps(v))


# ---- database building blocks ------------------------------------------------------------------------------

def columns(w, table):
    con = sqlite3.connect(w.base)
    try:
        return [r[1] for r in con.execute(f"PRAGMA table_info({table})")]
    finally:
        con.close()


def rows(w, sql):
    """Rows of a query on a scratch database holding the SQL written so far."""
    import sqlite3 as s3
    path = w._scratch()
    con = s3.connect(path)
    try:
        return con.execute(sql).fetchall()
    finally:
        con.close()
        path.unlink(missing_ok=True)


def clone_user(w, uid, since="2026-03-01", activities=True, daily=True, calendar=True, insights=True, zones=True, profile=True):
    """Copy user 1's rows to user `uid` (new row ids, same garmin ids: they are unique per user)."""
    def copy(table, where="1 = 1"):
        cs = [c for c in columns(w, table) if c != "id"]
        sel = ", ".join(str(uid) if c == "user_id" else c for c in cs)
        w.sql(f"INSERT INTO {table} ({', '.join(cs)}) SELECT {sel} FROM {table} WHERE user_id = 1 AND {where}")
    if activities:
        copy("activities", f"started_at >= '{since}'")
    if daily:
        copy("daily_summaries", f"date >= '{since[:10]}'")
    if calendar:
        copy("garmin_calendar_events")
    if insights:
        copy("insights")
    if zones:
        copy("zone_configs")
    if profile:
        copy("athlete_profiles")


def update(w, table, where, **fields):
    sets = ", ".join(f"{k} = {Q(v)}" for k, v in fields.items())
    w.sql(f"UPDATE {table} SET {sets} WHERE {where}")


def insert(w, table, **fields):
    w.sql(f"INSERT INTO {table} ({', '.join(fields)}) VALUES ({', '.join(Q(v) for v in fields.values())})")


_gid = [9_000_000_000]


def add_act(w, uid, started_at, **fields):
    """A synthetic activity with sane defaults; `fields` override (None writes NULL)."""
    _gid[0] += 1
    base = dict(
        user_id=uid, garmin_id=_gid[0], activity_type="running", name="Synthetic Run", started_at=started_at,
        synced_at="2026-06-23 15:53:03.833862", duration_sec=3000.0, distance_m=10000.0, avg_hr=150, max_hr=170,
        avg_pace_min_km=5.0,
    )
    base.update(fields)
    insert(w, "activities", **base)


class Raw(str):
    """Text stored as is (a *_json value that is not to be dumped, e.g. invalid JSON)."""


def add_json_act(w, uid, started_at, **fields):
    """Like add_act but the values of *_json fields are dumped the way the app stores them
    (`None` stays NULL; wrap text in `Raw` to store it unchanged)."""
    for k, v in list(fields.items()):
        if k.endswith("_json") and v is not None and not isinstance(v, Raw):
            fields[k] = json.dumps(v)
    add_act(w, uid, started_at, **fields)


def ids_of(w, where):
    return [r[0] for r in rows(w, f"SELECT id FROM activities WHERE {where} ORDER BY id")]


def ref_ops(w, user_id=1, refs=REFS, offset=0):
    """`_build_context` over many reference dates, rotating trigger types and trigger text."""
    for k, ref in enumerate(refs):
        w.op(op="build", trigger_type=TRIGGERS[(k + offset) % len(TRIGGERS)],
             trigger_data=TRIGGER_DATA[(k + offset) % len(TRIGGER_DATA)], reference_date=ref, user_id=user_id)


def activity_ops(w, ids, user_id=1, flavours=("activity_for",)):
    for aid in ids:
        for f in flavours:
            w.op(op=f, user_id=user_id, activity_id=aid)


def daterange(start, n, step=1):
    d = date.fromisoformat(start)
    return [(d + timedelta(days=step * k)).isoformat() for k in range(n)]


# ---- synthetic curves and streams ---------------------------------------------------------------------------

DURS = (5, 15, 30, 60, 120, 180, 300, 480, 600, 720, 1200, 1800, 2400, 3000)


def curve(cp=285.0, w_prime=18000.0, cv=3.8, d_prime=200.0, power=True, pace=True, treadmill=False, durs=DURS, scale=1.0, rnd=None):
    """A mean_max_json document: P(t) = CP + W'/t and v(t) = CV + D'/t, with a little noise."""
    rnd = rnd or random.Random(1)
    doc = {}
    if power:
        doc["power"] = {str(t): round((cp + w_prime / t) * scale * (1 + rnd.uniform(-0.01, 0.0)), 0) for t in durs}
    if pace:
        doc["gap_speed"] = {str(t): round((cv + d_prime / t) * scale * (1 + rnd.uniform(-0.01, 0.0)), 3) for t in durs if t >= 30}
    doc["is_treadmill"] = treadmill
    return doc


def stream(n=1800, speed=3.5, hr0=150.0, hr_drift=0.01, gps=False, keys=None, band=None):
    """A laps_json document (activity details): one sample per second."""
    keys = keys or ["directHeartRate", "directElevation", "directSpeed", "directPower", "sumDistance", "sumElapsedDuration"]
    rnd = random.Random(5)
    rows_ = []
    dist = 0.0
    for i in range(n):
        v = speed * (1 + 0.01 * math.sin(i / 30)) if band is None else band(i)
        dist += v
        cells = {
            "directHeartRate": round(hr0 + hr_drift * i + rnd.uniform(-1, 1), 1),
            "directElevation": round(100 + 5 * math.sin(i / 100), 2),
            "directSpeed": round(v, 3),
            "directPower": 250 + (i % 20),
            "sumDistance": round(dist, 2),
            "sumElapsedDuration": i,
        }
        rows_.append({"metrics": [cells.get(k) for k in keys]})
    return {"metricDescriptors": [{"key": k, "metricsIndex": i} for i, k in enumerate(keys)], "activityDetailMetrics": rows_}


# ---- scenarios ----------------------------------------------------------------------------------------------------

def seed(w):
    ref_ops(w)
    for k, t in enumerate(TRIGGER_DATA):
        w.op(op="build", trigger_type="chat", trigger_data=t, reference_date="2026-06-10", user_id=1)
    for t in TRIGGERS + ["mystery"]:
        w.op(op="build", trigger_type=t, trigger_data="x", reference_date="2026-06-23", user_id=1)
    activity_ops(w, range(1, 878))
    activity_ops(w, list(range(1, 878, 7)), flavours=("activity_nodb", "activity_bare"))
    activity_ops(w, [0, -1, 878, 99999, 2**40], flavours=("activity_for", "activity_nodb"))
    activity_ops(w, [1, 5, 877], user_id=2)
    for sid in list(range(1, 1096, 5)) + list(range(1060, 1096)):
        w.op(op="daily", summary_id=sid)
    for sid in (0, 5000):
        w.op(op="daily", summary_id=sid)
    for ref in REFS[1:] + [None]:
        w.op(op="profile", user_id=1, reference_date=ref)
        w.op(op="heat", user_id=1, reference_date=ref or "2026-06-23")
    w.op(op="profile", user_id=2, reference_date="2026-06-23")
    w.op(op="memory", user_id=1)
    w.op(op="zone_configs", user_id=1)
    w.op(op="zone_configs", user_id=2)
    w.op(op="zones")
    values = [0, 1, 5.99, 6.1, 6.4, 7.4, 8.1, 8.6, 9.7, 10.1, 11.5, 150.9, 151, 162.5, 163, 173, 173.5, 174, 184.99, 185, 190,
              208, 240, 240.5, 241, 272, 273, 305, 306, 1e9, -3]
    for metric in ("cadence", "gct", "vert_osc", "vert_ratio", "nosuch"):
        for v in values:
            w.op(op="classify", metric=metric, value=v)


def now_variant(w):
    """The seed database seen from other 'today's: the load series, the next workout, the threshold
    window and the 14-day list all move with the clock, not with the reference date."""
    ref_ops(w, refs=SHORT_REFS + ["2026-06-22", "2026-12-31"])
    activity_ops(w, [1, 300, 600, 870, 877], flavours=("activity_for", "activity_nodb"))
    w.op(op="heat", user_id=1, reference_date="2026-06-23")


def memory_checkin(w):
    # coach memory: > 10 active rows, ties on created_at (id breaks them), inactive rows, odd text
    mem = [
        ("niggle", "left achilles", "Tight in the morning; avoid hill repeats.", 1, "2026-06-20 08:00:00.000000"),
        ("constraint", "travel", "Away 2026-07-01 to 07-08, hotel gym only.", 1, "2026-06-20 08:00:00.000000"),
        ("preference", "long run day", "Prefers Sunday long runs.\nNo tempo before 07:00.", 1, "2026-06-19 21:15:00.000000"),
        ("note", "café ☕", "Unicode 中文 \U0001f3c3 note, trailing space ", 1, "2026-06-18 10:00:00.000000"),
        ("niggle", "resolved shin", "Resolved.", 0, "2026-06-17 10:00:00.000000"),
        ("note", "", "", 1, "2026-06-16 10:00:00.000000"),
        ("constraint", "work", "Deadline week.", 1, "2026-06-15 10:00:00.000000"),
        ("preference", "surface", "Trails when possible", 1, "2026-06-14 10:00:00.000000"),
        ("note", "n9", "Nine", 1, "2026-06-13 10:00:00.000000"),
        ("note", "n10", "Ten", 1, "2026-06-12 10:00:00.000000"),
        ("note", "n11", "Eleven", 1, "2026-06-11 10:00:00.000000"),
        ("note", "n12", "Twelve (dropped by the limit)", 1, "2026-06-10 10:00:00.000000"),
        ("niggle", "no timestamp", "created_at is NULL", 1, None),
        ("note", "active=2", "a truthy but not 1 flag", 2, "2026-06-21 10:00:00.000000"),
    ]
    for cat, tag, note, active, created in mem:
        insert(w, "coach_memories", user_id=1, category=cat, tag=tag, note=note, active=active, created_at=created, updated_at=created)
    for cat, tag, note, active, created in mem[:3]:
        insert(w, "coach_memories", user_id=2, category=cat, tag=tag + " (u2)", note=note, active=active, created_at=created, updated_at=created)
    # a user with exactly 10 and one with a single active memory
    clone_user(w, 4, since="2026-06-01")
    for k in range(10):
        insert(w, "coach_memories", user_id=4, category="note", tag=f"t{k}", note=f"n{k}", active=1, created_at=f"2026-06-0{k % 9 + 1} 10:00:00.000000", updated_at=None)
    # daily check-ins: complete, partial, empty, with notes
    checkins = [
        ("2026-06-23", 2, 3, 4, "left knee"), ("2026-06-22", 5, 5, 5, None), ("2026-06-21", None, 2, None, None),
        ("2026-06-20", None, None, None, "ignored note"), ("2026-06-19", 1, 1, 1, ""), ("2026-06-18", 3, None, 2, " trailing note \t "),
        ("2026-06-17", 4, 4, None, "line one\nline two"), ("2026-06-16", None, None, 3, "café ☕ 中文"),
        ("2026-07-06", 3, 3, 3, "no data that day"), ("2026-06-10", 2, 2, 2, "u"),
    ]
    for d, s, e, m, note in checkins:
        insert(w, "daily_checkins", user_id=1, date=d, soreness=s, energy=e, mood=m, soreness_note=note,
               created_at=d + " 07:00:00.000000", updated_at=d + " 07:00:00.000000")
        insert(w, "daily_checkins", user_id=4, date=d, soreness=m, energy=s, mood=e, soreness_note=note,
               created_at=d + " 07:00:00.000000", updated_at=d + " 07:00:00.000000")
    refs = [c[0] for c in checkins] + ["2026-06-24", None]
    ref_ops(w, refs=refs)
    ref_ops(w, user_id=4, refs=refs, offset=2)
    for u in (1, 2, 3, 4, 5):
        w.op(op="memory", user_id=u)
        ref_ops(w, user_id=u, refs=["2026-06-23"])


PROFILES = [
    {},
    {"name": "Only Name"},
    {"name": ""},
    {"name": "Zéro 中文 \U0001f3c3"},
    {"date_of_birth": "1990-06-23"},
    {"date_of_birth": "1990-06-24"},
    {"date_of_birth": "2026-06-23"},
    {"date_of_birth": "2030-01-01"},
    {"date_of_birth": "2000-02-29"},
    {"weight_kg": 0.0},
    {"weight_kg": 61.25},
    {"weight_kg": 61.35},
    {"weight_kg": 70},
    {"goal_race": "Local 10K"},
    {"goal_race": "Local 10K", "goal_race_date": "2026-06-23"},
    {"goal_race": "Past Race", "goal_race_date": "2026-01-01"},
    {"goal_race": "Berlin Marathon", "goal_race_date": "2026-09-21"},
    {"goal_race_date": "2026-09-21"},
    {"goal_race": "", "goal_race_date": "2026-09-21"},
    {"threshold_pace_min_km": 4.0},
    {"threshold_pace_min_km": 4.999999999},
    {"threshold_pace_min_km": 0.0},
    {"threshold_pace_min_km": 6.9},
    {"threshold_pace_min_km": 3.7777},
    {"threshold_hr": 0}, {"threshold_hr": 171}, {"threshold_power": 0}, {"threshold_power": 305}, {"max_hr": 190}, {"resting_hr": 0},
    {"resting_hr": 44},
    {"running_ability": "intermediate"},
    {"training_volume": "gradual"}, {"training_volume": "steady"}, {"training_volume": "progressive"}, {"training_volume": "extreme"},
    {"difficulty": "comfortable"}, {"difficulty": "balanced"}, {"difficulty": "challenging"}, {"difficulty": ""},
    {"elevation_profile": "flat"}, {"elevation_profile": "rolling"}, {"elevation_profile": "moderate"}, {"elevation_profile": "hilly"},
    {"elevation_profile": "mountainous"},
    {"target_weekly_km": 62.25}, {"target_weekly_km": 0.0}, {"weekly_mileage_km": 48.05}, {"longest_run_km": 22.5},
    {"runs_per_week": 0}, {"runs_per_week": 5},
    {"available_days": '["Mon", "Wed", "Sun"]'}, {"available_days": "[]"}, {"available_days": '"Mon"'},
    {"available_days": '{"mon": 1, "wed": 2}'}, {"available_days": "[1, 2]"}, {"available_days": "not json"},
    {"available_days": "null"}, {"available_days": "3"}, {"available_days": '["Mon", null]'},
    {"long_run_day": "Sunday"},
    {"race_times_json": '{"5K": "22:10", "10K": "46:30", "half": "", "marathon": null, "x": 0}'},
    {"race_times_json": '{"5K": 1330, "m": 3.5, "b": true, "l": [1], "d": {"a": "b"}}'},
    {"race_times_json": "[1, 2]"}, {"race_times_json": "not json"}, {"race_times_json": '{"only": ""}'}, {"race_times_json": "{}"},
    {"weekly_availability": "6 days, ~6-8 hours — café"},
    {"training_preferences": "line one\nline two"},
    {"injury_history": "Achilles 2024\n\tTrailing space "},
    {
        "name": "Everything", "date_of_birth": "1985-11-05", "weight_kg": 72.5, "goal_race": "Marathon", "goal_race_date": "2026-10-04",
        "threshold_pace_min_km": 4.55, "threshold_hr": 168, "threshold_power": 290, "max_hr": 188, "resting_hr": 50,
        "running_ability": "advanced", "training_volume": "steady", "difficulty": "balanced", "elevation_profile": "rolling",
        "target_weekly_km": 80.0, "weekly_mileage_km": 65.5, "longest_run_km": 28.0, "runs_per_week": 6,
        "available_days": '["Tue", "Thu", "Sat", "Sun"]', "long_run_day": "Sunday", "race_times_json": '{"5K": "20:30", "HM": "1:34:10"}',
        "weekly_availability": "w", "training_preferences": "p", "injury_history": "i",
    },
]


def profile_variants(w):
    """One athlete per profile shape (users 100+), each with the last weeks of data so that every
    other section is present too, and the profile-only operation at several reference dates."""
    for k, fields in enumerate(PROFILES):
        uid = 100 + k
        clone_user(w, uid, since="2026-06-01", profile=False, zones=(k % 3 == 0), insights=False, calendar=(k % 2 == 0))
        if k % 2 == 0:
            insert(w, "athlete_profiles", user_id=uid, **fields)
        else:
            insert(w, "athlete_profiles", user_id=uid, created_at="2026-06-01 00:00:00.000000", **fields)
    for k, fields in enumerate(PROFILES):
        uid = 100 + k
        for ref in ("2026-06-23", "2026-06-24", "2024-02-29"):
            w.op(op="profile", user_id=uid, reference_date=ref)
        ref_ops(w, user_id=uid, refs=["2026-06-23"], offset=k)
    # a user without any profile row, and a user without data at all
    clone_user(w, 99, since="2026-06-01", profile=False)
    ref_ops(w, user_id=99, refs=["2026-06-23", None])
    w.op(op="profile", user_id=99, reference_date="2026-06-23")
    ref_ops(w, user_id=98, refs=["2026-06-23", None])


# ---- activity formatting ---------------------------------------------------------------------------------------

JSON_VARIANTS = {
    "zones_ok": [{"zoneNumber": 1, "secsInZone": 600}, {"zoneNumber": 2, "secsInZone": 1250.5}, {"zoneNumber": 3, "secsInZone": 0},
                 {"zoneNumber": 4, "secsInZone": -5}, {"zoneNumber": 5, "secsInZone": 59}],
    "zones_float_secs": [{"zoneNumber": 1, "secsInZone": 59.999}, {"zoneNumber": 2, "secsInZone": 120.0}, {"zoneNumber": 3, "secsInZone": 3600}],
    "zones_missing_keys": [{"secsInZone": 90}, {"zoneNumber": "Z"}, {"zoneNumber": None, "secsInZone": 120}, {"zoneNumber": 2.0, "secsInZone": 61}],
    "zones_str_secs": [{"zoneNumber": 1, "secsInZone": "600"}],
    "zones_null_secs": [{"zoneNumber": 1, "secsInZone": None}],
    "zones_bool_secs": [{"zoneNumber": 1, "secsInZone": True}, {"zoneNumber": 2, "secsInZone": False}],
    "zones_not_dict": [1, 2],
    "zones_mixed_not_dict": [{"zoneNumber": 1, "secsInZone": 100}, "x"],
    "zones_empty": [],
    "zones_dict": {"zoneNumber": 1, "secsInZone": 100},
    "zones_scalar": 5,
    "zones_null": Raw("null"),
    "zones_nested": [{"zoneNumber": [1, 2], "secsInZone": 100}, {"zoneNumber": {"a": 1}, "secsInZone": 100}, {"zoneNumber": "it's", "secsInZone": 100}],
    "zones_list_secs": [{"zoneNumber": 1, "secsInZone": [1]}],
    "zones_big": [{"zoneNumber": 1, "secsInZone": 1e22}, {"zoneNumber": 2, "secsInZone": 1e-7}],
}
SPLIT_VARIANTS = {
    "list": [1, 2, 3],
    "empty_list": [],
    "dict_ok": {"lapDTOs": [{"distance": 1000, "duration": 300.0, "averageHR": 150}, {"distance": 1000.5, "duration": 301, "averageHR": 152.5},
                            {"distance": 0, "duration": 100}, {"distance": 500, "duration": 0}, {"distance": 400, "duration": 80}]},
    "dict_12_laps": {"lapDTOs": [{"distance": 1000 + k, "duration": 300 + k * 3, "averageHR": 140 + k} for k in range(12)]},
    "dict_empty_laps": {"lapDTOs": []},
    "dict_no_laps": {"x": 1},
    "dict_null_laps": {"lapDTOs": None},
    "dict_str_laps": {"lapDTOs": "abc"},
    "dict_empty_str_laps": {"lapDTOs": ""},
    "dict_dict_laps": {"lapDTOs": {"a": 1}},
    "dict_int_laps": {"lapDTOs": 5},
    "dict_str_dist": {"lapDTOs": [{"distance": "1000", "duration": 300}]},
    "dict_null_dist": {"lapDTOs": [{"distance": None, "duration": 300}]},
    "dict_str_dur": {"lapDTOs": [{"distance": 1000, "duration": "300"}]},
    "dict_zero_then_bad": {"lapDTOs": [{"distance": 0, "duration": "x"}]},
    "dict_missing_hr": {"lapDTOs": [{"distance": 1000, "duration": 300}, {"distance": 1000, "duration": 300, "averageHR": None},
                                    {"distance": 1000, "duration": 300, "averageHR": "n/a"}, {"distance": 1000, "duration": 300, "averageHR": [1]}]},
    "dict_lap_not_dict": {"lapDTOs": [1, 2]},
    "dict_first_ok_then_str": {"lapDTOs": [{"distance": 1000, "duration": 300}, "x"]},
    "dict_pace_edges": {"lapDTOs": [{"distance": 1000, "duration": 359.99}, {"distance": 1000, "duration": 360}, {"distance": 1, "duration": 1},
                                    {"distance": 1e9, "duration": 1e9}, {"distance": 3.3, "duration": 1000.7}]},
    "dict_bool": {"lapDTOs": [{"distance": True, "duration": True}]},
    "str": "abc",
    "scalar": 7,
    "null": Raw("null"),
}
LAP_VARIANTS = {"dict": {"metricDescriptors": [], "activityDetailMetrics": []}, "list3": [1, 2, 3], "list0": [], "str": "abc", "num": 3, "null": None,
                "emptydict": {}}
LAP_VARIANTS["null"] = Raw("null")


def activity_formats(w):
    uid = 3
    clone_user(w, uid, since="2026-06-01", activities=False)
    day = iter(daterange("2026-05-01", 400))

    def A(**kw):
        started = kw.pop("started_at") if "started_at" in kw else next(day) + " 07:00:00.000000"
        add_json_act(w, uid, started, **kw)

    A()  # defaults
    A(name=None, activity_type=None)
    A(name="", activity_type="")
    A(name="café ☕ 中文 \U0001f3c3 `*_`", activity_type="trail_running")
    A(name="multi\nline name", activity_type="x")
    A(duration_sec=0.0, distance_m=0.0, avg_hr=0, max_hr=0, avg_pace_min_km=0.0)
    A(duration_sec=-5.0, distance_m=-1.0, avg_pace_min_km=-1.0)
    A(duration_sec=59.999, distance_m=0.5, avg_pace_min_km=5.999999)
    A(duration_sec=3599.5, distance_m=1234.5, avg_pace_min_km=4.0)
    A(duration_sec=86399.9, distance_m=999999.5)
    A(duration_sec=1e12, distance_m=1e15)
    A(duration_sec=125.0, avg_pace_min_km=0.0001)
    A(avg_pace_min_km=100.0)
    A(avg_pace_min_km=3.0000001)
    A(avg_pace_min_km=1e307, duration_sec=1e300)
    A(name="inf pace", avg_pace_min_km=float("inf"))
    A(name="inf distance", distance_m=float("inf"), avg_pace_min_km=None)
    A(name="inf cadence", avg_cadence=float("inf"))
    A(avg_pace_min_km=4.2999999)
    for k in (2.99, 3.0, 4.99, 5.0, 7.99, 8.0, 0.0, -1.0, 100.0):
        A(decoupling_pct=k, efficiency_factor=k / 100)
    A(efficiency_factor=0.0, decoupling_pct=0.0)
    A(efficiency_factor=0.0189, avg_cadence=0.0, avg_stride=0.0)
    A(avg_cadence=162.5, avg_ground_contact_time=240.5, avg_vertical_oscillation=8.1, avg_vertical_ratio=7.4, avg_stride=1.005)
    A(avg_cadence=185.0, avg_ground_contact_time=208.0, avg_vertical_oscillation=6.4, avg_vertical_ratio=6.1)
    A(avg_cadence=100.0, avg_ground_contact_time=500.0, avg_vertical_oscillation=15.0, avg_vertical_ratio=12.0)
    A(avg_cadence=151.0, avg_ground_contact_time=305.0, avg_vertical_oscillation=11.5, avg_vertical_ratio=10.1)
    A(avg_cadence=173.5, avg_ground_contact_time=272.5, avg_vertical_oscillation=9.7, avg_vertical_ratio=8.6)
    A(elevation_gain=10.5, elevation_loss=None)
    A(elevation_gain=0.0, elevation_loss=25.5)
    A(elevation_gain=1234.5, elevation_loss=0.0)
    A(elevation_gain=0.4, elevation_loss=0.5)
    A(elevation_gain=2.5, elevation_loss=3.5)
    A(max_elevation=0.0, min_elevation=0.0)
    A(max_elevation=100.5, min_elevation=None)
    A(max_elevation=None, min_elevation=20.4)
    A(max_elevation=1500.5, min_elevation=-12.5)
    A(training_effect_aerobic=3.25, training_effect_anaerobic=0.05, vo2max=52.25, calories=1234.5)
    A(training_effect_aerobic=0.0, training_effect_anaerobic=0.0, vo2max=0.0, calories=0.0)
    A(normalized_power=250.5, training_stress_score=88.88, intensity_factor=0.955)
    A(avg_respiration_rate=34.45, max_respiration_rate=48.25, avg_speed=2.7777, max_speed=4.5)
    A(avg_speed=0.0, max_speed=0.0, min_hr=0, max_cadence=0.0)
    A(min_hr=95, max_cadence=190.5)
    A(run_time_sec=3600.0, walk_time_sec=120.0)
    A(run_time_sec=3600.0, walk_time_sec=0.0)
    A(run_time_sec=0.0, walk_time_sec=120.0)
    A(run_time_sec=59.0, walk_time_sec=59.0)
    A(run_time_sec=119.9)
    A(avg_hr=170, max_hr=190, min_hr=60)
    for name, v in JSON_VARIANTS.items():
        A(name=f"pz {name}", power_zones_json=v, hr_zones_json=v)
    A(name="pz invalid", power_zones_json=Raw("not json"), hr_zones_json=Raw("{oops"))
    A(name="pz empty text", power_zones_json=Raw(""), hr_zones_json=Raw(""))
    A(name="pz null", power_zones_json=None, hr_zones_json=None)
    for name, v in SPLIT_VARIANTS.items():
        A(name=f"splits {name}", splits_json=v)
    A(name="splits invalid", splits_json=Raw("[1,"))
    A(name="splits empty text", splits_json=Raw(""))
    for name, v in LAP_VARIANTS.items():
        A(name=f"laps {name}", laps_json=v)
    A(name="laps invalid", laps_json=Raw("{"))
    A(name="laps empty text", laps_json=Raw(""))
    A(name="mean_max junk", mean_max_json=Raw("not json"))
    # started_at NULL, and a stored date without microseconds
    A(started_at=None)
    A(name="plain seconds", started_at="2026-02-03 04:05:06")
    # heart-rate and pace against the athlete's threshold zones (threshold HR 170, pace 4.3 from user 1's profile)
    for hr in (100, 137, 138, 153, 154, 163, 164, 175, 176, 200, 0):
        A(name=f"hr {hr}", avg_hr=hr)
    for pct in (110, 115, 106, 100, 94, 90, 120):
        A(name=f"pace {pct}", avg_pace_min_km=4.3 * pct / 100, avg_hr=None)
    A(name="pace exactly 115% bound", avg_pace_min_km=4.3 * 115.0 / 100, avg_hr=None)
    ids = ids_of(w, f"user_id = {uid}")
    activity_ops(w, ids, user_id=uid, flavours=("activity_for", "activity_nodb", "activity_bare"))
    for ref in ("2026-05-20", "2026-06-23", "2026-07-30", "2026-12-31"):
        w.op(op="build", trigger_type="activity", trigger_data="x", reference_date=ref, user_id=uid)
    # another user's id and the same ids under the wrong user
    activity_ops(w, ids[:5], user_id=1, flavours=("activity_for",))


def ref_extremes(w):
    """Python's `date` spans years 1..9999: arithmetic on a reference date near year 1 raises
    OverflowError, uncaught in most places but swallowed in the intensity block (0001-02-25)."""
    refs = ["0001-01-01", "0001-01-07", "0001-01-08", "0001-01-20", "0001-02-18", "0001-02-19", "0001-02-24", "0001-02-25", "0001-02-26",
            "0001-03-01", "0001-12-31", "0002-01-01", "1000-01-01"]
    ref_ops(w, refs=refs)
    for ref in refs:
        w.op(op="profile", user_id=1, reference_date=ref)
        w.op(op="heat", user_id=1, reference_date=ref)


def json_edge(w):
    """Python's json.loads accepts NaN/Infinity tokens and integers of any size; serde_json does
    not. Known divergence (see KNOWN_DIVERGENT in tests/context.rs): documented, not reproduced."""
    uid = 70
    clone_user(w, uid, since="2026-06-10", zones=False)
    day = iter(daterange("2026-04-01", 60))
    cases = [
        dict(hr_zones_json=Raw('[{"zoneNumber": 1, "secsInZone": NaN}, {"zoneNumber": 2, "secsInZone": 600}]')),
        dict(hr_zones_json=Raw('[{"zoneNumber": 1, "secsInZone": Infinity}]')),
        dict(power_zones_json=Raw('[{"zoneNumber": 1, "secsInZone": 100000000000000000000000000000000}]')),
        dict(weather_json=Raw('{"temp": NaN, "dewPoint": 80}')),
        dict(splits_json=Raw('{"lapDTOs": [{"distance": 1000, "duration": 300, "averageHR": NaN}]}')),
        dict(laps_json=Raw("[NaN]")),
    ]
    for c in cases:
        add_json_act(w, uid, next(day) + " 07:00:00.000000", **c)
    activity_ops(w, ids_of(w, f"user_id = {uid}")[-len(cases):], user_id=uid, flavours=("activity_for",))


SCENARIOS = {
    # name: (frozen "now" of the original, builder)
    "seed": (PIN, seed),
    "now_late_summer": ("2026-09-02 12:00:00", now_variant),
    "now_2023": ("2023-09-10 08:15:30", now_variant),
    "now_2027": ("2027-03-01 00:00:00", now_variant),
    "now_last_second": ("2026-06-23 23:59:59", now_variant),
    "memory_checkin": (PIN, memory_checkin),
    "profile_variants": (PIN, profile_variants),
    "activity_formats": (PIN, activity_formats),
    "ref_extremes": (PIN, ref_extremes),
    "json_edge": (PIN, json_edge),
    # `local_today()` follows TIMEZONE: the same instant is already the 24th in Auckland, still the 22nd in Los Angeles
    "tz_auckland": (PIN, now_variant, "Pacific/Auckland"),
    "tz_los_angeles": ("2026-06-23 03:00:00", now_variant, "America/Los_Angeles"),
    "tz_unknown": (PIN, now_variant, "Not/A_Zone"),
    "tz_kolkata": ("2026-06-23 20:00:00", now_variant, "Asia/Kolkata"),
}

from context_scenarios_more import MORE  # noqa: E402  (needs the helpers above)

SCENARIOS.update(MORE)
