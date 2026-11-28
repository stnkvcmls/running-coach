"""The scenarios `plans_proof.py` runs. Each is {"name", "sql": [seed mutations], "rules": [stub rules], "scenario": {...}}
plus optional "env" (environment for BOTH sides), "anthropic_key" / "gemini_key" (default "test-key") and
"loose_msg" (compare only the first line of an error message: SQLAlchemy appends the statement and its parameters,
which the Rust port does not reproduce).

See `ai_stub.py` for the stub rules and `plans_driver.py` for the scenario fields. Add scenarios freely; never edit
one to make a difference go away.

The seed (perf/perf.db) is "today" 2026-06-23 18:30 (a Tuesday): one athlete (Berlin Marathon 2026-09-21 as goal and
as a calendar race, plus a 10K on 07-11 and a half on 08-07), 877 activities and 1095 daily summaries up to that day,
one plan (id 1) of 28 days from 2026-06-22, claude / claude-sonnet-4-6 configured.
"""
import json
from datetime import date, timedelta

NOW = "2026-06-23 18:30:00"
NEXT_MONDAY = date(2026, 6, 29)  # the Monday after the seed's "today"

# ---- seed mutations (SQL applied to both databases) ---------------------------------------------------------------

NO_RACES = "DELETE FROM garmin_calendar_events WHERE event_type='race'; UPDATE athlete_profiles SET goal_race=NULL, goal_race_date=NULL;"
NO_PLAN = "DELETE FROM training_plan_days; DELETE FROM training_plans;"
NO_PROFILE = "DELETE FROM athlete_profiles;"
NO_ACTIVITIES = "DELETE FROM activities;"
NO_SUMMARIES = "DELETE FROM daily_summaries;"
NO_INSIGHTS = "DELETE FROM insights;"
BARE_PROFILE = (
    "UPDATE athlete_profiles SET name=NULL, date_of_birth=NULL, weight_kg=NULL, goal_race=NULL, goal_race_date=NULL, "
    "threshold_pace_min_km=NULL, threshold_hr=NULL, threshold_power=NULL, max_hr=NULL, resting_hr=NULL, injury_history=NULL, "
    "weekly_availability=NULL, training_preferences=NULL;"
)


def race(rid, day, title, dist, label, prio):
    q = lambda v: "NULL" if v is None else (f"'{v}'" if isinstance(v, str) else repr(v))
    return (
        "INSERT INTO garmin_calendar_events (id, garmin_id, event_type, date, title, distance_m, distance_label, priority, user_id) "
        f"VALUES ({rid}, 'race-{rid}', 'race', '{day}', {q(title)}, {q(dist)}, {q(label)}, {q(prio)}, 1);"
    )


def activity(aid, started, dist, kind="running", name="Run"):
    d = "NULL" if dist is None else dist
    return (
        "INSERT INTO activities (id, garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_hr, avg_pace_min_km, user_id) "
        f"VALUES ({aid}, {aid + 900000}, '{kind}', '{name}', '{started}', 3000, {d}, 150, 5.5, 1);"
    )


def plan_day(did, plan_id, day, dow, wtype, dist=None, pace=None, pace_text=None, desc="d", notes=None, theme=None, week=1):
    q = lambda v: "NULL" if v is None else (f"'{v}'" if isinstance(v, str) else repr(v))
    return (
        "INSERT INTO training_plan_days (id, plan_id, day_date, day_of_week, week_number, workout_type, target_distance_m, "
        "target_pace_min_km, target_pace_display, description, notes, week_theme, user_id) "
        f"VALUES ({did}, {plan_id}, '{day}', '{dow}', {week}, '{wtype}', {q(dist)}, {q(pace)}, {q(pace_text)}, {q(desc)}, {q(notes)}, {q(theme)}, 1);"
    )


def set_provider(provider, model=None):
    sql = [f"UPDATE sync_status SET value='{provider}' WHERE key='ai_provider' AND user_id=1;"]
    if model:
        sql.append(f"UPDATE sync_status SET value='{model}' WHERE key='ai_model' AND user_id=1;")
    return sql


# ---- plan JSON the model could answer -----------------------------------------------------------------------------


def day(dt, wtype="easy", km=8, pace="5:30/km", desc="d", **extra):
    d = {"date": dt.isoformat(), "day_of_week": dt.strftime("%A"), "workout_type": wtype, "description": desc}
    if km is not None:
        d["target_distance_km"] = km
    if pace is not None:
        d["target_pace_display"] = pace
    d.update(extra)
    return d


def valid_plan(weeks=4, phase="build"):
    types = ["easy", "tempo", "easy", "interval", "rest", "long", "strength"]
    out = []
    for w in range(weeks):
        days = []
        for i, t in enumerate(types):
            dt = NEXT_MONDAY + timedelta(days=7 * w + i)
            bare = t in ("rest", "strength")
            extra = {"routine_id": "running-base"} if t == "strength" else {}
            if t == "tempo":
                extra["notes"] = "Controlled; é \U0001f3c3"
            days.append(day(dt, t, None if bare else 8 + w + i, None if bare else "5:15/km", f"{t} day {w}.{i}", **extra))
        out.append({"week_number": w + 1, "theme": f"Theme {w + 1}", "notes": f"Week notes {w + 1}", "days": days})
    return {"phase": phase, "overview": "A four-week build.", "weeks": out}


def small_plan(**day_fields):
    """One week, one day (fields overridden by `day_fields`; a value of KEY_GONE removes the key)."""
    d = day(NEXT_MONDAY, "tempo", 10, "4:30/km", "Tempo 3x10", notes="warm up", routine_id="running-base")
    for k, v in day_fields.items():
        if v is GONE:
            d.pop(k, None)
        else:
            d[k] = v
    return {"phase": "base", "overview": "Short.", "weeks": [{"week_number": 1, "theme": "Base", "notes": "n", "days": [d]}]}


class _Gone:
    def __repr__(self):
        return "GONE"


GONE = _Gone()


def plan_reply(provider, plan):
    """A stub rule answering the plan request the way each provider would."""
    if provider == "gemini":
        return {"json": plan}
    return {"tool": {"name": "generate_plan", "input": plan}}


def text_reply(text):
    return {"text": text}


def gen(name, provider, rules, sql=None, now=NOW, ref=None, note=None, model=None, **extra):
    sc = {"fn": "generate", "now": now}
    if ref:
        sc["reference_date"] = ref
    if note is not None:
        sc["note"] = note
    return {
        "name": f"generate/{provider}/{name}",
        "sql": set_provider(provider, model) + (sql or []),
        "rules": rules,
        "scenario": sc,
        **extra,
    }


def scenarios():
    out = []
    add = out.append
    both = ("claude", "gemini")

    # -- the prompts the original and the port build (no provider call) --
    add({"name": "prompts", "sql": [], "rules": [{}], "scenario": {"fn": "prompts", "now": NOW}})

    # -- happy paths, models, configuration --
    for p in both:
        add(gen("valid", p, [plan_reply(p, valid_plan())]))
        add(gen("valid-phase-taper", p, [plan_reply(p, valid_plan(phase="taper"))]))
        add(gen("one-week", p, [plan_reply(p, valid_plan(weeks=1))]))
        add(gen("note", p, [plan_reply(p, valid_plan())], note="I have a sore calf this week."))
        add(gen("note-unicode", p, [plan_reply(p, valid_plan())], note="Reise nach Zürich — kein Lauf am Freitag \U0001f3c3 \"quoted\"\nsecond line"))
        add(gen("note-empty", p, [plan_reply(p, valid_plan())], note=""))
        add(gen("note-long", p, [plan_reply(p, valid_plan())], note="x" * 3000))
    for model in ("claude-opus-4-8", "claude-opus-4-7", "claude-sonnet-4-6", "claude-haiku-4-5-20251001", "not-a-model", "gemini-2.5-flash"):
        add(gen(f"model-{model}", "claude", [plan_reply("claude", valid_plan())], model=model))
    for model in ("gemini-2.5-flash", "gemini-3-flash-preview", "gemini-3.1-flash-lite", "gemma-4-31b-it", "not-a-model", "claude-sonnet-4-6"):
        add(gen(f"model-{model}", "gemini", [plan_reply("gemini", valid_plan())], model=model))
    add(gen("provider-unknown", "claude", [plan_reply("claude", valid_plan())], sql=["UPDATE sync_status SET value='openai' WHERE key='ai_provider';"]))
    add(gen("config-rows-missing", "claude", [plan_reply("claude", valid_plan())], sql=["DELETE FROM sync_status WHERE key IN ('ai_provider','ai_model');"]))
    add(gen("config-provider-null", "claude", [plan_reply("claude", valid_plan())], sql=["UPDATE sync_status SET value=NULL WHERE key='ai_provider';"]))
    add(gen("config-model-empty", "gemini", [plan_reply("gemini", valid_plan())], sql=["UPDATE sync_status SET value='' WHERE key='ai_model';"]))
    add(gen("opus-4-needs-streaming", "claude", [plan_reply("claude", valid_plan())], model="claude-opus-4-20250514",
            env={"AVAILABLE_MODELS": json.dumps({"claude": ["claude-opus-4-20250514"], "gemini": ["gemini-2.5-flash"]})}))
    add(gen("no-key", "claude", [plan_reply("claude", valid_plan())], anthropic_key=""))
    add(gen("no-key", "gemini", [plan_reply("gemini", valid_plan())], gemini_key=""))

    # -- reference dates (the context and the plan start follow them) --
    for label, now, ref in [
        ("sunday", "2026-06-28 23:59:59", None),
        ("monday", "2026-06-29 00:00:01", None),
        ("ref-monday", NOW, "2026-06-29"),
        ("ref-explicit", NOW, "2026-07-08"),
        ("mid-plan", "2026-07-08 06:00:00", None),
        ("after-plan", "2026-07-30 06:00:00", None),
        ("race-week", "2026-09-14 12:00:00", None),
        ("taper", "2026-08-31 12:00:00", None),
        ("after-race", "2026-10-01 08:00:00", None),
        ("far-future", "2027-03-01 08:00:00", None),
        ("year-end", "2026-12-28 08:00:00", None),
    ]:
        for p in both:
            add(gen(f"date-{label}", p, [plan_reply(p, valid_plan())], now=now, ref=ref))
    add(gen("tz-pacific", "claude", [plan_reply("claude", valid_plan())], now="2026-06-28 23:30:00", env={"TIMEZONE": "Pacific/Auckland"}, timezone="Pacific/Auckland"))
    add(gen("tz-unknown", "gemini", [plan_reply("gemini", valid_plan())], now="2026-06-28 23:30:00", env={"TIMEZONE": "Nowhere/Land"}, timezone="Nowhere/Land"))

    # -- seed states: races --
    race_states = {
        "no-races": [NO_RACES],
        "profile-goal-only": [NO_RACES.replace("goal_race=NULL, goal_race_date=NULL", "goal_race='Local 10K', goal_race_date='2026-08-15'") + "DELETE FROM garmin_calendar_events WHERE event_type='race';"],
        "profile-goal-past": ["DELETE FROM garmin_calendar_events WHERE event_type='race'; UPDATE athlete_profiles SET goal_race_date='2026-05-01';"],
        "race-far": [NO_RACES, race(100, "2027-05-02", "Boston", 42195.0, "Marathon", "A")],
        "race-in-plan-marathon": [NO_RACES, race(100, "2026-07-18", "Early Marathon", 42195.0, "Marathon", "A")],
        "race-week-5k": [NO_RACES, race(100, "2026-07-03", "Parkrun", 5000.0, "5K", None)],
        "race-week-null-fields": [NO_RACES, race(100, "2026-07-05", None, None, None, None)],
        "taper-half": [NO_RACES, race(100, "2026-07-20", "Half", 21097.0, "Half Marathon", "B")],
        "taper-10k": [NO_RACES, race(100, "2026-07-14", "Ten", 10000.0, "10K", "C")],
        "recovery-after-marathon": [NO_RACES, race(100, "2026-06-14", "Last Marathon", 42195.0, "Marathon", "A")],
        "recovery-after-half": [NO_RACES, race(100, "2026-06-20", "Last Half", 21097.0, "Half", "B")],
        "before-window": [NO_RACES, race(100, "2026-05-25", "Old", 42195.0, "Marathon", "A")],
        "two-races": [NO_RACES, race(100, "2026-07-12", "Ten", 10000.0, "10K", "B"), race(101, "2026-08-02", "Half", 21097.0, "Half", "B"), race(102, "2026-07-26", "Mara", 42195.0, "Marathon", "A")],
        "same-day-races": [NO_RACES, race(100, "2026-07-12", "Ten", 10000.0, "10K", "B"), race(101, "2026-07-12", "Same", 21097.0, "Half", "B")],
    }
    for label, sql in race_states.items():
        for p in both:
            add(gen(f"races-{label}", p, [plan_reply(p, valid_plan())], sql=sql))
    for label, now in (("taper-half", "2026-07-06 09:00:00"), ("recovery-after-marathon", "2026-06-23 18:30:00"), ("race-in-plan-marathon", "2026-07-08 09:00:00")):
        add(gen(f"races-{label}-later", "claude", [plan_reply("claude", valid_plan())], sql=race_states[label], now=now))

    # -- seed states: plans and adherence --
    plan_states = {
        "no-plan": [NO_PLAN],
        "plan-all-rest": [NO_PLAN, "INSERT INTO training_plans (id, generated_at, week_start, plan_weeks, phase, user_id) VALUES (5, '2026-06-20 09:00:00.000000', '2026-06-22', 4, 'base', 1);"]
        + [plan_day(500 + i, 5, (date(2026, 6, 22) + timedelta(days=i)).isoformat(), "Monday", "rest") for i in range(5)],
        "completed-and-short": [
            activity(2001, "2026-07-01 07:00:00.000000", 7000.0),  # 7 of 9.5 planned km
            activity(2002, "2026-07-02 18:30:00.000000", 9500.0),
            activity(2003, "2026-07-04 08:00:00.000000", None),  # no distance
            activity(2004, "2026-07-05 08:00:00.000000", 30000.0),  # more than planned
            activity(2005, "2026-06-29 06:00:00.000000", 5000.0, kind="cycling"),
        ],
        "two-plans": [
            "INSERT INTO training_plans (id, generated_at, week_start, plan_weeks, phase, overview, user_id) VALUES (6, '2026-06-30 09:00:00.000000', '2026-06-29', 4, 'peak', 'Newer', 1);",
            plan_day(600, 6, "2026-06-29", "Monday", "easy", dist=5000.0, week=1),
            plan_day(601, 6, "2026-06-30", "Tuesday", "tempo", dist=0.0, week=1),
            plan_day(602, 6, "2026-07-01", "Wednesday", "long", dist=None, week=1),
            activity(2010, "2026-06-30 07:00:00.000000", 8000.0),
        ],
        "same-generated-at": [
            "INSERT INTO training_plans (id, generated_at, week_start, plan_weeks, phase, user_id) VALUES (7, '2026-06-23 09:00:00.000000', '2026-06-22', 4, 'x', 1);",
            plan_day(700, 7, "2026-06-22", "Monday", "easy", dist=4000.0),
            plan_day(701, 7, "2026-06-23", "Tuesday", "easy", dist=4000.0),
        ],
        "missed-everything": ["DELETE FROM activities WHERE started_at >= '2026-06-01';"],
    }
    for label, sql in plan_states.items():
        for p in both:
            add(gen(f"plans-{label}", p, [plan_reply(p, valid_plan())], sql=sql, now="2026-07-06 09:00:00"))
    add(gen("plans-seed-past-days", "claude", [plan_reply("claude", valid_plan())], now="2026-07-25 09:00:00"))
    add(gen("plans-seed-today", "gemini", [plan_reply("gemini", valid_plan())], now="2026-06-24 00:00:00"))

    # -- seed states: missing data --
    data_states = {
        "no-profile": [NO_PROFILE],
        "bare-profile": [BARE_PROFILE],
        "no-activities": [NO_ACTIVITIES],
        "no-summaries": [NO_SUMMARIES],
        "nothing": [NO_PROFILE, NO_ACTIVITIES, NO_SUMMARIES, NO_RACES, NO_PLAN, NO_INSIGHTS],
        "profile-text-oddities": ["UPDATE athlete_profiles SET injury_history='Knee é \U0001f3c3 \"x\"', weekly_availability='', training_preferences='not json', name='  ';"],
        "profile-thresholds-only": [BARE_PROFILE + "UPDATE athlete_profiles SET threshold_hr=165, weight_kg=0;"],
    }
    for label, sql in data_states.items():
        for p in both:
            add(gen(f"data-{label}", p, [plan_reply(p, valid_plan())], sql=sql))

    # -- model answers: shape and content of the plan --
    gap = "the Anthropic reply is parsed by serde_json (providers.rs), which holds an int beyond u64 as a float; Python keeps it exact"

    def content(label, plan, claude_gap=False, **kw):
        for p in both:
            extra = dict(kw, known_gap=gap) if (claude_gap and p == "claude") else kw
            add(gen(f"answer-{label}", p, [plan_reply(p, plan)], **extra))

    content("empty-object", {})
    content("no-weeks", {"phase": "base", "overview": "x"})
    content("weeks-empty", {"phase": "base", "overview": "x", "weeks": []})
    content("weeks-null", {"phase": "base", "overview": "x", "weeks": None}, loose_msg=True)
    content("weeks-string", {"phase": "base", "overview": "x", "weeks": "abc"})
    content("weeks-empty-string", {"phase": "base", "overview": "x", "weeks": ""})
    content("weeks-number", {"phase": "base", "overview": "x", "weeks": 3})
    content("weeks-dict", {"phase": "base", "overview": "x", "weeks": {"a": 1}})
    content("weeks-items-strings", {"weeks": ["a", "b"]})
    content("weeks-items-null", {"weeks": [None]})
    content("week-no-days", {"weeks": [{"week_number": 1, "theme": "t"}]})
    content("week-days-null", {"weeks": [{"week_number": 1, "days": None}]})
    content("week-days-number", {"weeks": [{"week_number": 1, "days": 5}]})
    content("week-days-string", {"weeks": [{"week_number": 1, "days": "abc"}]})
    content("week-days-dict", {"weeks": [{"week_number": 1, "days": {"2026-06-29": 1}}]})
    content("week-days-empty", {"weeks": [{"week_number": 1, "days": []}, {"week_number": 2, "days": []}], "phase": "peak"})
    content("day-is-string", {"weeks": [{"days": ["x"]}]})
    content("day-is-list", {"weeks": [{"days": [[1]]}]})
    content("day-is-number", {"weeks": [{"days": [5]}]})
    content("day-is-null", {"weeks": [{"days": [None]}]})
    content("day-empty-object", {"weeks": [{"days": [{}]}]})
    for label, value in [("null", None), ("number", 5), ("invalid", "29 June"), ("us-format", "06/29/2026"), ("with-time", "2026-06-29T08:00:00"),
                         ("compact", "20260629"), ("iso-week", "2026-W27-1"), ("iso-week-compact", "2026W271"), ("space", " 2026-06-29"),
                         ("not-a-day", "2026-02-30"), ("year-zero", "0000-01-01"), ("far", "9999-12-31"), ("old", "1999-01-01"), ("empty", ""), ("list", ["2026-06-29"]),
                         ("unicode-digits", "٢٠٢٦-٠٦-٢٩"), ("bool", True)]:
        content(f"date-{label}", small_plan(date=value), loose_msg=True)
    content("date-missing", small_plan(date=GONE))
    content("dow-missing", small_plan(day_of_week=GONE))
    content("dow-null", small_plan(day_of_week=None), loose_msg=True)
    content("dow-number", small_plan(day_of_week=3))
    content("dow-wrong", small_plan(day_of_week="Someday"))
    content("type-missing", small_plan(workout_type=GONE))
    content("type-null", small_plan(workout_type=None), loose_msg=True)
    content("type-unknown", small_plan(workout_type="fartlek"))
    content("type-number", small_plan(workout_type=7))
    content("desc-missing", small_plan(description=GONE))
    content("desc-null", small_plan(description=None))
    content("desc-number", small_plan(description=12.5))
    content("desc-bool", small_plan(description=True))
    content("desc-unicode", small_plan(description="Tempo — 4×10 min éè \U0001f680 → done"))
    content("desc-long", small_plan(description="y" * 20000))
    content("notes-null", small_plan(notes=None))
    content("notes-missing", small_plan(notes=GONE))
    for label, value in [("int", 12), ("float", 12.5), ("zero", 0), ("zero-float", 0.0), ("negative", -3), ("tiny", 0.0004), ("string", "10"), ("string-text", "ten"),
                         ("empty-string", ""), ("bool", True), ("null", None), ("huge-int", 10 ** 30), ("huge-float", 1e308), ("big-float", 1e22), ("dict", {"a": 1}), ("list", [1, 2])]:
        content(f"km-{label}", small_plan(target_distance_km=value), loose_msg=True, claude_gap=(label == "huge-int"))
    content("km-missing", small_plan(target_distance_km=GONE))
    for label, value in [("normal", "5:15/km"), ("bare", "5:15"), ("seconds-60", "4:60/km"), ("leading-zero", "05:07/km"), ("spaced", " 5 : 15 /km"), ("single", "5"),
                         ("text", "fast"), ("empty", ""), ("null", None), ("number", 5.25), ("number-int", 5), ("true", True), ("hours", "1:05:30"),
                         ("range", "5:00-5:30/km"), ("unicode-digits", "٥:١٥"), ("signed", "-5:15/km"), ("underscore", "1_0:30/km"), ("float-parts", "5.5:15")]:
        content(f"pace-{label}", small_plan(target_pace_display=value), loose_msg=True)
    content("pace-missing", small_plan(target_pace_display=GONE))
    for label, value in [("valid", "hip-glute"), ("unknown", "yoga-flow"), ("null", None), ("empty", ""), ("number", 3), ("zero", 0), ("list", ["running-base"]), ("empty-list", []), ("dict", {"a": 1}),
                         ("case", "Running-Base"), ("space", " running-base")]:
        content(f"routine-{label}", small_plan(routine_id=value), loose_msg=True)
    content("routine-missing", small_plan(routine_id=GONE))
    for label, value in [("null", None), ("string", "2"), ("float", 2.0), ("zero", 0), ("negative", -1), ("huge", 10 ** 25), ("list", [1])]:
        plan = small_plan()
        plan["weeks"][0]["week_number"] = value
        content(f"week-number-{label}", plan, loose_msg=True, claude_gap=(label == "huge"))
    plan = small_plan()
    del plan["weeks"][0]["week_number"]
    content("week-number-missing", plan)
    for label, value in [("null", None), ("number", 4), ("long", "t" * 5000), ("unicode", "Thème \U0001f3d4")]:
        plan = small_plan()
        plan["weeks"][0]["theme"] = value
        content(f"theme-{label}", plan)
    for label, value in [("null", None), ("missing", GONE), ("number", 7), ("list", ["a"]), ("long", "p" * 4000), ("empty", "")]:
        plan = small_plan()
        if value is GONE:
            del plan["phase"]
        else:
            plan["phase"] = value
        content(f"phase-{label}", plan, loose_msg=True)
    for label, value in [("null", None), ("missing", GONE), ("unicode", "Überblick — \U0001f4aa"), ("dict", {"a": 1})]:
        plan = small_plan()
        if value is GONE:
            del plan["overview"]
        else:
            plan["overview"] = value
        content(f"overview-{label}", plan, loose_msg=True)
    big = valid_plan()
    big["weeks"][0]["days"] += [dict(big["weeks"][0]["days"][0]), dict(big["weeks"][0]["days"][1])]  # duplicate dates
    content("duplicate-days", big)
    content("extra-fields", {"phase": "base", "overview": "o", "extra": {"a": [1]}, "weeks": [{"week_number": 1, "unknown": 1, "days": [dict(small_plan()["weeks"][0]["days"][0], bonus="x")]}]})
    content("dates-outside", {"weeks": [{"week_number": 1, "days": [day(date(2025, 1, 1), "easy"), day(date(2030, 6, 6), "long", 30)]}]})
    content("seven-weeks", valid_plan(weeks=7))
    content("one-day-many-weeks", {"weeks": [{"week_number": i, "days": [day(NEXT_MONDAY + timedelta(days=7 * i), "easy")]} for i in range(1, 9)]})

    # -- the model's text instead of structured output --
    plan_text = json.dumps(valid_plan(weeks=1), indent=2)
    plan_unicode = json.dumps(valid_plan(weeks=1), ensure_ascii=False)
    for p in both:
        tx = lambda label, text, **kw: add(gen(f"text-{label}", p, [text_reply(text)], **kw))
        tx("plain-json", plan_text)
        tx("unicode-json", plan_unicode)
        tx("fenced-json", "```json\n" + plan_text + "\n```")
        tx("fenced-bare", "```\n" + plan_text + "\n```")
        tx("fenced-trailing-newlines", "\n\n```json\n" + plan_text + "\n```\n\n")
        tx("fenced-unterminated", "```json\n" + plan_text)
        tx("fenced-crlf", ("```json\n" + plan_text + "\n```").replace("\n", "\r\n"))
        tx("fenced-indented", "```json\n" + plan_text + "\n   ```  ")
        tx("fenced-upper", "```JSON\n" + plan_text + "\n```")
        tx("fenced-python", "```python\n" + plan_text + "\n```")
        tx("fenced-with-prose-after", "```json\n" + plan_text + "\n```\nHope this helps!")
        tx("prose-before-fence", "Here is your plan:\n```json\n" + plan_text + "\n```")
        tx("prose-only", "I cannot create a plan right now.")
        tx("empty-string", "")
        tx("whitespace", " \n\t ")
        tx("json-prefix-prose", "Sure! " + plan_text)
        tx("truncated", plan_text[:400])
        tx("trailing-comma", plan_text.replace("\n}", ",\n}", 1))
        tx("single-quotes", "{'phase': 'base', 'weeks': []}")
        tx("two-objects", plan_text + plan_text)
        tx("bom", "﻿" + plan_text)
        tx("list", "[1, 2, 3]")
        tx("string", '"just a string"')
        tx("number", "42")
        tx("null", "null")
        tx("true", "true")
        tx("nan-km", '{"weeks":[{"days":[{"date":"2026-06-29","target_distance_km":NaN,"description":"x"}]}]}')
        tx("infinity-km", '{"weeks":[{"days":[{"date":"2026-06-29","target_distance_km":Infinity,"description":"x"}]}]}')
        tx("duplicate-keys", '{"phase":"a","phase":"b","weeks":[{"days":[{"date":"2026-06-29","description":"first","description":"second"}]}]}')
        tx("big-int-km", '{"weeks":[{"days":[{"date":"2026-06-29","target_distance_km":123456789012345678901234567890}]}]}', loose_msg=True)
        tx("float-exponent", '{"weeks":[{"days":[{"date":"2026-06-29","target_distance_km":1.5E1,"description":"x"}]}]}')
        tx("deep", "[" * 3000 + "]" * 3000, loose_msg=True)
        tx("control-char", '{"phase":"a\nb"}')
        tx("escapes", '{"phase":"\\u00e9\\ud83d\\ude00\\n","weeks":[]}')

    # -- Anthropic content shapes --
    c = "claude"
    plan = valid_plan(weeks=1)
    for label, rules in [
        ("tool-then-text", [{"blocks": [{"type": "tool_use", "name": "generate_plan", "input": plan}, {"type": "text", "text": "done"}]}]),
        ("text-then-tool", [{"blocks": [{"type": "text", "text": "Planning..."}, {"type": "tool_use", "name": "generate_plan", "input": plan}]}]),
        ("thinking-then-tool", [{"blocks": [{"type": "thinking", "thinking": "hm", "signature": "s"}, {"type": "tool_use", "name": "generate_plan", "input": plan}]}]),
        ("two-tools", [{"blocks": [{"type": "tool_use", "name": "generate_plan", "input": small_plan()}, {"type": "tool_use", "name": "generate_plan", "input": plan}]}]),
        ("other-tool-then-text", [{"blocks": [{"type": "tool_use", "name": "other", "input": plan}, {"type": "text", "text": json.dumps(plan)}]}]),
        ("other-tool-only", [{"blocks": [{"type": "tool_use", "name": "other", "input": plan}]}]),
        ("text-json", [{"blocks": [{"type": "text", "text": json.dumps(plan)}]}]),
        ("thinking-then-text-json", [{"blocks": [{"type": "thinking", "thinking": "hm", "signature": "s"}, {"type": "text", "text": json.dumps(plan)}]}]),
        ("thinking-only", [{"blocks": [{"type": "thinking", "thinking": "hm", "signature": "s"}]}]),
        ("no-blocks", [{"blocks": []}]),
        ("empty-text-block", [{"blocks": [{"type": "text", "text": ""}]}]),
        ("tool-empty-input", [{"blocks": [{"type": "tool_use", "name": "generate_plan", "input": {}}]}]),
        ("tool-list-input", [{"blocks": [{"type": "tool_use", "name": "generate_plan", "input": [1, 2]}]}]),
        ("tool-string-input", [{"blocks": [{"type": "tool_use", "name": "generate_plan", "input": "x"}]}]),
        ("tool-null-input", [{"blocks": [{"type": "tool_use", "name": "generate_plan", "input": None}]}]),
        ("tool-unicode", [{"blocks": [{"type": "tool_use", "name": "generate_plan", "input": small_plan(description="é—\U0001f3c3 \"q\" \\ /")}]}]),
        ("tool-float-forms", [{"blocks": [{"type": "tool_use", "name": "generate_plan", "input": small_plan(target_distance_km=1e-7, target_pace_display="5:15/km", notes=1.0)}]}]),
    ]:
        add(gen(f"blocks-{label}", c, rules, loose_msg=True))

    # -- Gemini response shapes --
    g = "gemini"
    for label, rules in [
        ("no-candidates", [{"body": '{"promptFeedback": {"blockReason": "SAFETY"}}'}]),
        ("empty-candidates", [{"body": '{"candidates": []}'}]),
        ("candidate-no-content", [{"body": '{"candidates": [{"finishReason": "SAFETY", "index": 0}]}'}]),
        ("empty-parts", [{"gemini_chunks": [[]]}]),
        ("thought-then-text", [{"gemini_chunks": [[{"text": "thinking", "thought": True}, {"text": json.dumps(plan)}]]}]),
        ("two-text-parts", [{"gemini_chunks": [[{"text": json.dumps(plan)[:100]}, {"text": json.dumps(plan)[100:]}]]}]),
        ("function-call-part", [{"gemini_chunks": [[{"functionCall": {"name": "x", "args": {}}}]]}]),
        ("not-json", [{"body": "this is not json"}]),
        ("html-200", [{"body": "<html>gateway</html>"}]),
        ("json-list", [{"body": "[1]"}]),
        ("empty-body", [{"body": ""}]),
        ("max-tokens-cut", [{"text": json.dumps(plan)[:500]}]),
    ]:
        add(gen(f"shape-{label}", g, rules, loose_msg=True))

    # -- upstream errors and retries --
    ok = {"claude": plan_reply("claude", valid_plan(weeks=1)), "gemini": plan_reply("gemini", valid_plan(weeks=1))}
    for p in both:
        for status in (400, 401, 403, 404, 408, 409, 413, 422, 429, 500, 502, 503, 504, 529):
            add(gen(f"error-{status}", p, [{"status": status}]))
        add(gen("error-429-then-ok", p, [{"status": 429, "times": 1}, ok[p]]))
        add(gen("error-500-then-ok", p, [{"status": 500, "times": 2}, ok[p]]))
        add(gen("error-500-three-then-ok", p, [{"status": 500, "times": 3}, ok[p]]))
        add(gen("error-429-nine-then-ok", p, [{"status": 429, "times": 9}, ok[p]]))
        add(gen("error-429-ten-then-ok", p, [{"status": 429, "times": 10}, ok[p]]))
        add(gen("error-400-then-ok", p, [{"status": 400, "times": 1}, ok[p]]))
        add(gen("error-500-then-400", p, [{"status": 500, "times": 1}, {"status": 400}]))
        add(gen("error-429-retry-after", p, [{"status": 429, "headers": {"retry-after": "3"}}]))
        add(gen("error-503-retry-after-ms", p, [{"status": 503, "headers": {"retry-after-ms": "1500"}, "times": 2}, ok[p]]))
        add(gen("error-should-retry-false", p, [{"status": 500, "headers": {"x-should-retry": "false"}}]))
        add(gen("error-should-retry-true", p, [{"status": 400, "headers": {"x-should-retry": "true"}, "times": 1}, ok[p]]))
        add(gen("error-json-body", p, [{"status": 500, "body": '{"error": {"message": "boom", "code": 500, "status": "INTERNAL"}}'}]))
        add(gen("error-text-body", p, [{"status": 400, "body": "plain failure text"}]))
        add(gen("error-html-body", p, [{"status": 502, "body": "<html><body>Bad gateway</body></html>"}]))
        add(gen("error-empty-body", p, [{"status": 500, "body": ""}]))
    add(gen("error-overloaded-529-then-ok", "claude", [{"status": 529, "times": 1}, ok["claude"]]))

    # -- weekly review --
    review_texts = {
        "summary-line": "Solid week.\n\n**Summary:** Good volume, keep it easy.\n\nMore detail.",
        "no-summary-line": "A first line that is the summary\nand a second line",
        "long-first-line": "z" * 400,
        "summary-spaced": "intro\n   **Summary:**    spaced   \nrest",
        "unicode": "Woche — gut \U0001f389\n**Summary:** Überblick ✓",
        "empty": "",
    }
    review_states = {
        "default": [],
        "no-activities": [NO_ACTIVITIES],
        "no-recent-activities": [],
        "many-activities": [activity(3000 + i, f"2026-06-{17 + i % 7:02d} 0{i % 9}:15:00.000000", 5000.0 + 100 * i, kind=["running", "cycling", "strength_training"][i % 3]) for i in range(12)],
        "no-profile": [NO_PROFILE],
        "no-summaries": [NO_SUMMARIES],
    }
    for p in both:
        for label, text in review_texts.items():
            add({"name": f"weekly_review/{p}/text-{label}", "sql": set_provider(p), "rules": [text_reply(text)], "scenario": {"fn": "weekly_review", "now": NOW}})
        for label, sql in review_states.items():
            now = "2026-07-20 09:00:00" if label == "no-recent-activities" else NOW
            add({"name": f"weekly_review/{p}/state-{label}", "sql": set_provider(p) + sql, "rules": [{}], "scenario": {"fn": "weekly_review", "now": now}})
        for now in ("2026-06-30 07:00:00", "2026-06-16 00:00:00", "2026-06-24 00:00:00", "2026-06-23 10:20:00"):
            add({"name": f"weekly_review/{p}/now-{now[:10]}-{now[11:13]}", "sql": set_provider(p), "rules": [{}], "scenario": {"fn": "weekly_review", "now": now}})
        for status in (400, 401, 404, 409, 429, 500, 529):
            add({"name": f"weekly_review/{p}/error-{status}", "sql": set_provider(p), "rules": [{"status": status}], "scenario": {"fn": "weekly_review", "now": NOW}})
        add({"name": f"weekly_review/{p}/error-429-then-ok", "sql": set_provider(p), "rules": [{"status": 429, "times": 2}, {}], "scenario": {"fn": "weekly_review", "now": NOW}})
        add({"name": f"weekly_review/{p}/error-500-exhausted", "sql": set_provider(p), "rules": [{"status": 500}], "scenario": {"fn": "weekly_review", "now": NOW}})
    add({"name": "weekly_review/gemini/no-text", "sql": set_provider("gemini"), "rules": [{"gemini_chunks": [[]]}], "scenario": {"fn": "weekly_review", "now": NOW}})
    add({"name": "weekly_review/claude/no-text-block", "sql": set_provider("claude"), "rules": [{"blocks": [{"type": "tool_use", "name": "x", "input": {}}]}], "scenario": {"fn": "weekly_review", "now": NOW}})
    add({"name": "weekly_review/claude/model-haiku", "sql": set_provider("claude", "claude-haiku-4-5-20251001"), "rules": [{}], "scenario": {"fn": "weekly_review", "now": NOW}})
    add({"name": "weekly_review/gemini/model-3-flash", "sql": set_provider("gemini", "gemini-3-flash-preview"), "rules": [{}], "scenario": {"fn": "weekly_review", "now": NOW}})
    add({"name": "weekly_review/claude/other-user-data", "sql": ["INSERT INTO users (id, email) VALUES (2, 'b@x');"], "rules": [{}], "scenario": {"fn": "weekly_review", "now": NOW, "user_id": 2}})
    add({"name": "weekly_review/claude/no-key", "sql": set_provider("claude"), "rules": [{}], "scenario": {"fn": "weekly_review", "now": NOW}, "anthropic_key": ""})
    add({"name": "weekly_review/gemini/no-key", "sql": set_provider("gemini"), "rules": [{}], "scenario": {"fn": "weekly_review", "now": NOW}, "gemini_key": ""})

    # -- briefings --
    briefing_days = [
        plan_day(800, 1, "2026-06-30", "Tuesday", "long", dist=28000.0, pace=5.4, pace_text="5:24/km", desc="Long run", notes="Fuel early", theme="Peak week", week=3),
        plan_day(801, 1, "2026-07-01", "Wednesday", "long", dist=14000.0, pace=5.4, pace_text="5:24/km", week=3),  # under an hour: no fuelling
        plan_day(802, 1, "2026-07-02", "Thursday", "long", dist=30000.0, pace=None, week=3),  # no pace
        plan_day(803, 1, "2026-07-03", "Friday", "strength", desc="Strength", notes="Routine A", theme="T", week=3),
        plan_day(804, 1, "2026-07-04", "Saturday", "easy", dist=0.0, desc=None, week=3),
        plan_day(805, 1, "2026-07-05", "Sunday", "cross", desc="45 min cycling", week=3),
    ]
    ids = {"interval": 2, "long": 7, "rest": 5, "easy": 1, "long-fuelled": 800, "long-short": 801, "long-no-pace": 802, "strength": 803, "zero-dist": 804, "cross": 805}
    for p in both:
        for label, pid in ids.items():
            add({"name": f"briefing/{p}/day-{label}", "sql": set_provider(p) + briefing_days, "rules": [{}], "scenario": {"fn": "briefing", "now": NOW, "plan_day_id": pid}})
        add({"name": f"briefing/{p}/day-missing", "sql": set_provider(p), "rules": [{}], "scenario": {"fn": "briefing", "now": NOW, "plan_day_id": 9999}})
        add({"name": f"briefing/{p}/hot-long-run", "sql": set_provider(p) + briefing_days + [
            "UPDATE activities SET weather_json='{\"temperature\": 92, \"dewPoint\": 74}' WHERE started_at >= '2026-06-15';"],
            "rules": [{}], "scenario": {"fn": "briefing", "now": NOW, "plan_day_id": 800}})
        add({"name": f"briefing/{p}/plan-without-phase", "sql": set_provider(p) + briefing_days + ["UPDATE training_plans SET phase=NULL, overview=NULL WHERE id=1;"], "rules": [{}], "scenario": {"fn": "briefing", "now": NOW, "plan_day_id": 800}})
        add({"name": f"briefing/{p}/plan-phase-only", "sql": set_provider(p) + briefing_days + ["UPDATE training_plans SET overview=NULL WHERE id=1;"], "rules": [{}], "scenario": {"fn": "briefing", "now": NOW, "plan_day_id": 800}})
        add({"name": f"briefing/{p}/plan-overview-only", "sql": set_provider(p) + briefing_days + ["UPDATE training_plans SET phase=NULL WHERE id=1;"], "rules": [{}], "scenario": {"fn": "briefing", "now": NOW, "plan_day_id": 800}})
        add({"name": f"briefing/{p}/plan-row-gone", "sql": set_provider(p) + briefing_days + ["DELETE FROM training_plans WHERE id=1;"], "rules": [{}], "scenario": {"fn": "briefing", "now": NOW, "plan_day_id": 800}})
        add({"name": f"briefing/{p}/no-profile", "sql": set_provider(p) + briefing_days + [NO_PROFILE], "rules": [{}], "scenario": {"fn": "briefing", "now": NOW, "plan_day_id": 800}})
        add({"name": f"briefing/{p}/summary-day-has-data", "sql": set_provider(p), "rules": [{}], "scenario": {"fn": "briefing", "now": "2026-06-24 06:00:00", "plan_day_id": 3}})
        add({"name": f"briefing/{p}/user-2-day", "sql": set_provider(p) + ["INSERT INTO users (id, email) VALUES (2, 'b@x');", plan_day(810, 1, "2026-07-06", "Monday", "easy", dist=8000.0).replace(", 1);", ", 2);")], "rules": [{}], "scenario": {"fn": "briefing", "now": NOW, "plan_day_id": 810}})
        for label, text in review_texts.items():
            add({"name": f"briefing/{p}/text-{label}", "sql": set_provider(p), "rules": [text_reply(text)], "scenario": {"fn": "briefing", "now": NOW, "plan_day_id": 2}})
        old = ["INSERT INTO insights (id, user_id, created_at, trigger_type, trigger_id, content, summary, category) VALUES "
               "(9001, 1, '2026-06-22 06:00:00.000000', 'briefing', 2, 'old', 'old summary', 'briefing'), "
               "(9002, 1, '2026-06-22 06:00:00.000000', 'briefing', 3, 'other day', 'x', 'briefing'), "
               "(9003, 1, '2026-06-22 06:00:00.000000', 'activity', 2, 'not a briefing', 'x', 'workout_analysis');"]
        add({"name": f"briefing/{p}/replaces-old", "sql": set_provider(p) + old, "rules": [{}], "scenario": {"fn": "briefing", "now": NOW, "plan_day_id": 2}})
        add({"name": f"briefing/{p}/replaces-old-highest-id", "sql": set_provider(p) + old + ["DELETE FROM insights WHERE id > 9001 AND id <> 9001; UPDATE insights SET id=100000 WHERE id=9001;"], "rules": [{}], "scenario": {"fn": "briefing", "now": NOW, "plan_day_id": 2}})
        for status in (400, 401, 404, 409, 429, 500, 529):
            add({"name": f"briefing/{p}/error-{status}-keeps-or-drops-old", "sql": set_provider(p) + old, "rules": [{"status": status}], "scenario": {"fn": "briefing", "now": NOW, "plan_day_id": 2}})
            add({"name": f"briefing/{p}/error-{status}-quiet-db", "sql": set_provider(p) + old + [NO_ACTIVITIES, NO_SUMMARIES], "rules": [{"status": status}], "scenario": {"fn": "briefing", "now": NOW, "plan_day_id": 2}})
        add({"name": f"briefing/{p}/error-429-then-ok", "sql": set_provider(p) + old, "rules": [{"status": 429, "times": 2}, {}], "scenario": {"fn": "briefing", "now": NOW, "plan_day_id": 2}})
    add({"name": "briefing/gemini/no-text", "sql": set_provider("gemini"), "rules": [{"gemini_chunks": [[]]}], "scenario": {"fn": "briefing", "now": NOW, "plan_day_id": 2}})

    # -- realignment (no model call) --
    realign_states = {
        "seed": [],
        "no-plan": [NO_PLAN],
        "all-rest": [NO_PLAN, "INSERT INTO training_plans (id, generated_at, week_start, plan_weeks, user_id) VALUES (5, '2026-06-20 09:00:00.000000', '2026-06-22', 4, 1);"]
        + [plan_day(500 + i, 5, (date(2026, 6, 22) + timedelta(days=i)).isoformat(), "Monday", "rest") for i in range(3)],
        "dismissed-future": ["INSERT INTO sync_status (key, value, user_id) VALUES ('plan_realignment_dismissed_until', '2026-07-30', 1);"],
        "dismissed-past": ["INSERT INTO sync_status (key, value, user_id) VALUES ('plan_realignment_dismissed_until', '2026-06-01', 1);"],
        "dismissed-today": ["INSERT INTO sync_status (key, value, user_id) VALUES ('plan_realignment_dismissed_until', '2026-07-10', 1);"],
        "dismissed-garbage": ["INSERT INTO sync_status (key, value, user_id) VALUES ('plan_realignment_dismissed_until', 'soon', 1);"],
        "dismissed-empty": ["INSERT INTO sync_status (key, value, user_id) VALUES ('plan_realignment_dismissed_until', '', 1);"],
        "dismissed-compact": ["INSERT INTO sync_status (key, value, user_id) VALUES ('plan_realignment_dismissed_until', '20260801', 1);"],
        "race-after-plan": [race(100, "2026-07-02", "Mid Marathon", 42195.0, "Marathon", "A")],
        "race-5k": [NO_RACES, race(100, "2026-07-02", None, 5000.0, "5K", None)],
        "race-half-late": [NO_RACES, race(100, "2026-07-05", "Half", 21097.0, "Half", "B")],
        "race-before-plan": [NO_RACES, race(100, "2026-06-10", "Early", 42195.0, "Marathon", "A")],
        "completed-all": [activity(2100 + i, f"2026-06-{22 + i:02d} 07:00:00.000000", 9000.0) for i in range(8) if 22 + i <= 30]
        + [activity(2200 + i, f"2026-07-{1 + i:02d} 07:00:00.000000", 9000.0) for i in range(10)],
    }
    for label, sql in realign_states.items():
        for ref in (None, "2026-06-24", "2026-06-30", "2026-07-10", "2026-07-20", "2026-08-30"):
            add({"name": f"realign/{label}/ref-{ref or 'today'}", "sql": sql, "rules": [{}], "scenario": {"fn": "realign", "now": NOW, "reference_date": ref}})
    # Most scenarios start from a seed whose load series and threshold cache the original already computed (see
    # `plans_proof.WARM_UP`); these start cold, so the first computation is proven in Rust as well.
    cold = {
        "generate/claude/valid", "generate/gemini/valid", "generate/claude/date-after-race", "generate/gemini/data-no-activities",
        "generate/claude/data-nothing", "weekly_review/gemini/state-default", "weekly_review/claude/state-default",
        "briefing/claude/day-interval", "briefing/gemini/day-long-fuelled", "briefing/claude/error-400-keeps-or-drops-old",
    }
    for sc in out:
        if sc["name"] in cold:
            sc["cold"] = True
    return out
