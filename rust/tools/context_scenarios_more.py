"""More scenarios for rust/tools/gen_context_fixtures.py (see context_scenarios.py for the helpers):
heat and weather, thresholds and their cache, training load, calendar, zones, personal records,
daily summaries, other users and odd column types."""
import json

from context_scenarios import (  # noqa: F401
    PIN, REFS, SHORT_REFS, Q, Raw, add_act, add_json_act, activity_ops, clone_user, columns, curve, daterange, ids_of,
    insert, ref_ops, rows, stream, update,
)


def dump_insert(w, table, rows_, cols=None, **override):
    """Emit INSERT statements for rows read from a scratch run (`override` replaces columns)."""
    cols = cols or [c for c in columns(w, table)]
    for r in rows_:
        vals = {c: v for c, v in zip(cols, r)}
        vals.update(override)
        vals.pop("id", None)
        w.sql(f"INSERT INTO {table} ({', '.join(vals)}) VALUES ({', '.join(Q(v) for v in vals.values())})")


# ---- heat and weather -----------------------------------------------------------------------------------------------

def weather_forms(t, d):
    return [
        {"temp": t, "dewPoint": d}, {"temperature": t}, {"temp": t, "dew_point": d}, {"apparentTemperature": t, "dewPoint": d},
        {"temp": str(t), "dewPoint": str(d)}, {"dewPoint": d}, {"temp": None, "temperature": t}, {"temp": float(t) + 0.5, "dewPoint": None},
    ]


ODD_WEATHER = [
    Raw("[]"), Raw("5"), Raw("null"), Raw("abc"), Raw(""), {}, {"temp": "abc"}, {"temp": [1]}, {"temp": 90, "dewPoint": "bad"},
    {"temp": "inf"}, {"temp": 1e308}, {"temp": " 95 "}, {"temp": "1_0_0"}, {"temp": True}, {"temp": False, "dewPoint": 100},
    {"temp": "nan"}, {"temp": -40}, {"temp": 212, "dewPoint": 212}, {"dewPoint": 50}, {"dewPoint": 51}, {"dewPoint": 100},
    {"weatherTypeDesc": "Sunny"}, {"temp": 7, "apparentTemp": 15, "relativeHumidity": 66},
]


def heat_weather(w):
    uid = 5
    clone_user(w, uid, since="2026-06-01", activities=False, calendar=False, insights=False)
    days = iter(daterange("2026-05-01", 120))
    k = 0
    for t in range(54, 118, 2):
        form = weather_forms(t, 40 + (k * 7) % 45)[k % 8]
        add_json_act(w, uid, next(days) + f" {6 + k % 14:02d}:00:00.000000", name=f"run {t}F", weather_json=form,
                     avg_pace_min_km=4.0 + 0.11 * (k % 17), duration_sec=2400 + 60 * k, distance_m=7000 + 150.0 * k)
        k += 1
    for form in ODD_WEATHER:
        add_json_act(w, uid, next(days) + " 07:30:00.000000", name="odd weather", weather_json=form, avg_pace_min_km=5.0)
    add_json_act(w, uid, next(days) + " 07:30:00.000000", name="hot no pace", weather_json={"temp": 100}, avg_pace_min_km=None)
    add_json_act(w, uid, next(days) + " 07:30:00.000000", name="hot zero pace", weather_json={"temp": 100}, avg_pace_min_km=0.0)
    add_json_act(w, uid, "2026-04-27 07:00:00.000000", name="inf pace hot", weather_json={"temp": 100}, avg_pace_min_km=float("inf"))
    add_json_act(w, uid, "2026-04-28 07:00:00.000000", name="overflowing penalty", weather_json={"temp": 1e300}, avg_pace_min_km=1e307)
    # two runs on the same day, three weathered runs of which only older ones are hot
    for h, t in ((6, 100), (18, 70), (20, 71)):
        add_json_act(w, uid, "2026-06-10 %02d:00:00.000000" % h, name=f"same day {h}", weather_json={"temp": t, "dewPoint": 60})
    act_ids = ids_of(w, f"user_id = {uid}")
    activity_ops(w, act_ids, user_id=uid, flavours=("activity_for", "activity_nodb"))
    window = daterange("2026-04-20", 75)
    for d in window:
        w.op(op="heat", user_id=uid, reference_date=d)
        w.op(op="heat_note", user_id=uid, reference_date=d)
    ref_ops(w, user_id=uid, refs=window[::3], offset=1)
    # check-ins: the note chain "(readiness + heat).strip() + check-in" with and without a readiness block
    for d, s, e, m, note in (("2026-04-25", 2, 3, 4, "right calf"), ("2026-05-20", 5, None, None, None), ("2026-06-12", 1, 1, 1, "  spaces  ")):
        insert(w, "daily_checkins", user_id=uid, date=d, soreness=s, energy=e, mood=m, soreness_note=note,
               created_at=d + " 07:00:00.000000", updated_at=d + " 07:00:00.000000")
    for d in ("2026-04-25", "2026-05-20", "2026-06-12", "2026-04-24"):
        w.op(op="build", trigger_type="briefing", trigger_data="heat", reference_date=d, user_id=uid)
    # the newest weathered run has an infinite pace: its penalty is NaN, `round()` raises, the run is skipped
    clone_user(w, 6, since="2099-01-01", zones=False, insights=False, calendar=False)
    for k, (d, t, pace) in enumerate((("2026-06-01", 95, 5.0), ("2026-06-02", 95, 5.0), ("2026-06-03", 100, 4.5), ("2026-06-04", 100, float("inf")))):
        add_json_act(w, 6, d + " 07:00:00.000000", name=f"run {k}", weather_json={"temp": t, "dewPoint": 70}, avg_pace_min_km=pace)
    for ref in ("2026-06-03", "2026-06-04", "2026-06-08", "2026-06-12"):
        w.op(op="heat", user_id=6, reference_date=ref)
        w.op(op="heat_note", user_id=6, reference_date=ref)
        w.op(op="build", trigger_type="chat", trigger_data="x", reference_date=ref, user_id=6)
    activity_ops(w, ids_of(w, "user_id = 6"), user_id=6, flavours=("activity_for", "activity_nodb"))
    # the seed athlete: weather is cold there, so heat is only reachable once a few runs are hot
    update(w, "activities", "id IN (875, 876, 877)", weather_json=json.dumps({"temp": 95, "dewPoint": 75}))
    update(w, "activities", "id = 874", weather_json=json.dumps({"temp": 99, "dewPoint": 80}))
    for ref in ("2026-06-23", "2026-06-20", "2026-06-17", "2026-06-24", "2026-06-30"):
        w.op(op="heat", user_id=1, reference_date=ref)
        w.op(op="heat_note", user_id=1, reference_date=ref)
        w.op(op="build", trigger_type="chat", trigger_data="x", reference_date=ref, user_id=1)
    activity_ops(w, [874, 875, 876, 877], user_id=1, flavours=("activity_for", "activity_nodb"))


# ---- thresholds ---------------------------------------------------------------------------------------------------------

def runs_for(w, uid, specs, start="2026-04-02", every=4):
    """Run activities (one per spec) every `every` days from `start`; spec keys override defaults."""
    days = daterange(start, len(specs) * every, every)
    for d, spec in zip(days, specs):
        spec = dict(spec)
        hour = spec.pop("hour", 7)
        add_json_act(w, uid, f"{d} {hour:02d}:00:00.000000", **spec)


def normal_runs(n=14, rnd_seed=3, **extra):
    import random
    rnd = random.Random(rnd_seed)
    out = []
    for k in range(n):
        spec = dict(mean_max_json=curve(cp=270 + rnd.uniform(0, 30), cv=3.7 + rnd.uniform(0, 0.4), scale=1 + rnd.uniform(-0.03, 0.03), rnd=rnd),
                    max_hr=170 + (k * 3) % 20, avg_hr=140 + (k * 5) % 30, duration_sec=2400.0 + 300 * (k % 6))
        spec.update(extra)
        out.append(spec)
    return out


def thresholds(w):
    cases = {}

    def user(uid, name, setup, profile=None, build_refs=("2026-06-23", None)):
        clone_user(w, uid, since="2099-01-01", profile=False, zones=False, insights=False, calendar=False, daily=False)
        if profile is not None:
            insert(w, "athlete_profiles", user_id=uid, created_at="2026-06-01 00:00:00.000000", **profile)
        setup(uid)
        cases[uid] = (name, build_refs)

    user(201, "normal", lambda u: runs_for(w, u, normal_runs()), profile={"name": "T"})
    user(202, "no profile row", lambda u: runs_for(w, u, normal_runs()))
    user(203, "all set", lambda u: runs_for(w, u, normal_runs()), profile=dict(threshold_power=290, threshold_pace_min_km=4.4, threshold_hr=168, max_hr=190))
    user(204, "only power set", lambda u: runs_for(w, u, normal_runs()), profile=dict(threshold_power=290))
    user(205, "no power curves", lambda u: runs_for(w, u, normal_runs(mean_max_json=curve(power=False))), profile={"name": "T"})
    user(206, "short durations only", lambda u: runs_for(w, u, normal_runs(mean_max_json=curve(durs=(5, 15, 30, 60)))), profile={"name": "T"})
    user(207, "treadmill", lambda u: runs_for(w, u, normal_runs(mean_max_json=curve(treadmill=True))), profile={"name": "T"})
    user(208, "two points", lambda u: runs_for(w, u, normal_runs(3, mean_max_json=curve(durs=(300, 600)))), profile={"name": "T"})
    user(209, "one run", lambda u: runs_for(w, u, normal_runs(1)), profile={"name": "T"})
    user(210, "cycling only", lambda u: runs_for(w, u, normal_runs(5, activity_type="cycling")), profile={"name": "T"})
    user(211, "no curves", lambda u: runs_for(w, u, normal_runs(6, mean_max_json=None)), profile={"name": "T"})
    user(212, "pct of max hr", lambda u: runs_for(w, u, normal_runs(3, mean_max_json=None, avg_hr=120, max_hr=185)), profile={"name": "T"})
    user(213, "sustained effort", lambda u: runs_for(w, u, normal_runs(5, mean_max_json=None, avg_hr=170, max_hr=190, duration_sec=1800.0)), profile={"name": "T"})
    user(214, "sustained odd", lambda u: runs_for(w, u, [dict(mean_max_json=None, avg_hr=h, max_hr=190, duration_sec=1500.0) for h in (166, 170, 171, 180)]),
         profile={"name": "T"})
    user(215, "garmin lthr", lambda u: runs_for(w, u, [dict(normal_runs(1)[0], raw_json=r) for r in (
        {"lactateThresholdHeartRate": 171.6}, {"x": 1}, None)] + normal_runs(4)), profile={"name": "T"})
    user(216, "garmin lthr newest wins", lambda u: runs_for(w, u, [
        dict(raw_json={"lactateThresholdBpm": 160}, mean_max_json=curve()), dict(raw_json={"lactateThresholdBpm": 250}), dict(raw_json={"LactateThresholdHeartRate": 165}),
        dict(raw_json=Raw("[1]")), dict(raw_json=Raw("nonsense"))]), profile={"name": "T"})
    user(217, "run types", lambda u: runs_for(w, u, [
        dict(activity_type=t, mean_max_json=curve(cp=250 + 10 * k), max_hr=180 + k) for k, t in
        enumerate(["running", "Running", "treadmill_running", "trail_running", "virtual_run", "indoor_cardio", "walking", None, "RUN", "cycling"])]),
         profile={"name": "T"})
    user(218, "curve is a list", lambda u: runs_for(w, u, normal_runs(3, mean_max_json=Raw("[1]"))), profile={"name": "T"})
    user(219, "sub-curve is a list", lambda u: runs_for(w, u, normal_runs(3, mean_max_json={"power": [1], "gap_speed": {"300": 4.0}})), profile={"name": "T"})
    user(220, "odd keys and values", lambda u: runs_for(w, u, normal_runs(4, mean_max_json={
        "power": {"abc": 300, "300": "310", " 600 ": 280.5, "0300": 305, "1200": None, "1800": [1], "-5": 400, "120": True, "2400": "x", "1_200": 260},
        "gap_speed": {"300": 4.1, "600": 3.95, "1200": 3.85, "1800": 3.8, "30": "4.5"}, "is_treadmill": 0})), profile={"name": "T"})
    user(221, "outside window", lambda u: runs_for(w, u, normal_runs(5), start="2025-01-01", every=10), profile={"name": "T"})
    user(222, "window edge", lambda u: [
        add_json_act(w, u, "2026-03-25 18:30:00.000000", mean_max_json=curve(cp=400), max_hr=199),
        add_json_act(w, u, "2026-03-25 18:29:59.999999", mean_max_json=curve(cp=500), max_hr=210),
        add_json_act(w, u, "2026-03-25 18:30:00.000001", mean_max_json=curve(cp=300), max_hr=180)], profile={"name": "T"})
    user(223, "null curve", lambda u: runs_for(w, u, normal_runs(3, mean_max_json=Raw("null"))), profile={"name": "T"})
    user(224, "number curve", lambda u: runs_for(w, u, normal_runs(3, mean_max_json=Raw("5"))), profile={"name": "T"})
    user(225, "empty curve", lambda u: runs_for(w, u, normal_runs(3, mean_max_json={})), profile={"name": "T"})
    user(226, "pace not enough", lambda u: runs_for(w, u, normal_runs(6, mean_max_json={"power": curve()["power"], "gap_speed": {"300": 4.0, "3000": 3.5}, "is_treadmill": False})),
         profile={"name": "T"})
    user(227, "non physical fit", lambda u: runs_for(w, u, normal_runs(4, mean_max_json={"power": {"120": 100, "300": 400, "600": 500, "1200": 600},
                                                                                   "gap_speed": {"120": 3, "300": 4, "600": 5, "1200": 6}, "is_treadmill": False})),
         profile={"name": "T"})
    user(228, "w prime clamp", lambda u: runs_for(w, u, normal_runs(4, mean_max_json=curve(w_prime=90000.0, d_prime=9000.0))), profile={"name": "T"})
    user(229, "w prime floor", lambda u: runs_for(w, u, normal_runs(4, mean_max_json=curve(w_prime=10.0, d_prime=1.0))), profile={"name": "T"})
    user(230, "many samples", lambda u: runs_for(w, u, normal_runs(30), start="2026-03-27", every=3), profile={"name": "T"})
    user(231, "medium confidence", lambda u: runs_for(w, u, normal_runs(3, mean_max_json=curve(durs=(180, 300, 600))), start="2026-05-01"), profile={"name": "T"})
    user(241, "no short anchor", lambda u: runs_for(w, u, normal_runs(5, mean_max_json=curve(durs=(480, 600, 720, 1200, 1800))), start="2026-05-01"), profile={"name": "T"})
    user(242, "no long anchor", lambda u: runs_for(w, u, normal_runs(5, mean_max_json=curve(durs=(120, 180, 240, 300, 600))), start="2026-05-01"), profile={"name": "T"})
    user(232, "high confidence", lambda u: runs_for(w, u, normal_runs(5, mean_max_json=curve(durs=(120, 240, 600, 1200, 2400))), start="2026-05-01"), profile={"name": "T"})
    # near-threshold HR from streams: CV 3.5 m/s, a 15 minute block at 3.5 m/s with drifting HR
    cv_curve = curve(cp=280, w_prime=18000.0, cv=3.5, d_prime=200.0)

    def band(i):
        return 3.5 if 100 <= i < 800 else 5.0

    streams_ok = stream(n=900, band=band, hr0=150.0, hr_drift=0.02)
    streams_short = stream(n=500, band=lambda i: 3.5 if 100 <= i < 400 else 5.0)
    user(233, "near threshold segment", lambda u: runs_for(w, u, [
        dict(mean_max_json=cv_curve, laps_json=streams_ok), dict(mean_max_json=cv_curve, laps_json=streams_ok),
        dict(mean_max_json=cv_curve, laps_json=streams_short), dict(mean_max_json=cv_curve, laps_json=Raw("not json")),
        dict(mean_max_json=cv_curve, laps_json=Raw("[1]")), dict(mean_max_json=cv_curve), dict(mean_max_json=cv_curve, laps_json={})]),
         profile={"name": "T"})
    user(234, "near threshold one", lambda u: runs_for(w, u, [dict(mean_max_json=cv_curve, laps_json=streams_ok, max_hr=190)]), profile={"name": "T"})
    user(235, "near threshold even count", lambda u: runs_for(w, u, [
        dict(mean_max_json=cv_curve, laps_json=stream(n=900, band=band, hr0=140.0 + 4 * k, hr_drift=0.02)) for k in range(4)]), profile={"name": "T"})
    user(236, "near threshold exception", lambda u: runs_for(w, u, [
        dict(mean_max_json=cv_curve, laps_json={"metricDescriptors": [{"key": ["x"], "metricsIndex": 0}], "activityDetailMetrics": [{"metrics": [1]}]})]),
         profile={"name": "T"})
    # backfill: curves missing, streams present
    user(237, "backfill curves", lambda u: runs_for(w, u, [
        dict(mean_max_json=None, laps_json=stream(n=900, band=band, hr0=150.0 + 3 * k)) for k in range(6)]), profile={"name": "T"})
    user(238, "backfill bad streams", lambda u: runs_for(w, u, [
        dict(mean_max_json=None, laps_json=Raw("not json")), dict(mean_max_json=None, laps_json={"x": 1}),
        dict(mean_max_json=None, laps_json=stream(n=900)), dict(mean_max_json=None, laps_json=Raw("[1]"))]), profile={"name": "T"})
    user(239, "backfill exception", lambda u: runs_for(w, u, [
        dict(mean_max_json=None, laps_json=stream(n=900)),
        dict(mean_max_json=None, laps_json={"metricDescriptors": [{"key": ["x"], "metricsIndex": 0}], "activityDetailMetrics": [{"metrics": [1]}]}),
        dict(mean_max_json=None, laps_json=stream(n=900, hr0=160.0))]), profile={"name": "T"})
    user(240, "treadmill backfill", lambda u: runs_for(w, u, [
        dict(activity_type="treadmill_running", mean_max_json=None, laps_json=stream(n=900)) for _ in range(3)]), profile={"name": "T"})
    for uid, (name, refs) in cases.items():
        w.notes.append(f"user {uid}: {name}")
        ref_ops(w, user_id=uid, refs=list(refs), offset=uid)


def threshold_cache(w):
    """Pre-seeded SyncStatus caches: hit, fingerprint refresh, incremental merge with and without a
    new best, dropped activities, malformed JSON. The cache rows are produced by the original itself
    (probe) and then edited."""
    base_uid = 300
    clone_user(w, base_uid, since="2099-01-01", profile=False, zones=False, insights=False, calendar=False, daily=False)
    insert(w, "athlete_profiles", user_id=base_uid, name="T", created_at="2026-06-01 00:00:00.000000")
    runs_for(w, base_uid, normal_runs(12))
    estimate_ops = [dict(op="build", trigger_type="chat", trigger_data="x", reference_date="2026-06-23", user_id=base_uid)]
    _, cache = w.probe(lambda r: [r.run(o) for o in estimate_ops], "SELECT value FROM sync_status WHERE user_id = 300 AND key = 'threshold_estimate'")
    cache_value = json.loads(cache[0][0])
    fp = cache_value["fp"]
    parts = fp.split("|")

    def seed_user(uid, cache_doc, extra=None, keep_runs=True):
        clone_user(w, uid, since="2099-01-01", profile=False, zones=False, insights=False, calendar=False, daily=False)
        insert(w, "athlete_profiles", user_id=uid, name="T", created_at="2026-06-01 00:00:00.000000")
        runs_for(w, uid, normal_runs(12))
        if extra:
            extra(uid)
        if cache_doc is not None:
            text = cache_doc if isinstance(cache_doc, Raw) else json.dumps(cache_doc)
            insert(w, "sync_status", user_id=uid, key="threshold_estimate", value=text, updated_at="2026-06-20 00:00:00.000000")

    def with_fp(new_fp, **edits):
        doc = json.loads(json.dumps(cache_value))
        doc["fp"] = new_fp
        for k, v in edits.items():
            if v is None:
                doc.pop(k, None)
            else:
                doc[k] = v
        return doc

    def sentinel(doc):
        doc = json.loads(json.dumps(doc))
        doc["estimate"]["critical_power"]["value"] = 999.0
        doc["estimate"]["threshold_hr"] = {"value": 177, "method": "x", "confidence": "high", "sample_size": 1, "note": None}
        return doc

    stale_fp = "|".join([parts[0], parts[1], parts[2], "2000-01-01T00:00:00"])
    NEWER = "|".join([parts[0], str(int(parts[1]) - 1), parts[2], parts[3]])  # one run fewer than now, nothing synced since

    def weighted(frontier, keep_duration):
        """Every point weight 0 except the one at `keep_duration` (weight 1)."""
        return [dict(p, weight=(1.0 if p["duration"] == keep_duration else 0.0)) for p in frontier]

    def bad_estimate():
        est = json.loads(json.dumps(cache_value["estimate"]))
        est["critical_power"]["extra"] = 1
        return est

    fewer_fp = "|".join([parts[0], str(int(parts[1]) + 5), parts[2], parts[3]])
    scenarios = {
        301: ("exact hit with a marked estimate", sentinel(with_fp(fp)), None),
        302: ("fingerprint refresh, nothing new", sentinel(with_fp("|".join([parts[0], parts[1], "0", parts[3]]))), None),
        303: ("old max sync far in the past: every curve is new, no better", sentinel(with_fp(stale_fp)), None),
        304: ("new better run", sentinel(with_fp("|".join([parts[0], str(int(parts[1]) - 1), parts[2], parts[3]]))),
              lambda u: add_json_act(w, u, "2026-06-22 07:00:00.000000", mean_max_json=curve(cp=330, cv=4.3), synced_at="2026-06-24 09:00:00.000000")),
        305: ("new worse run", sentinel(with_fp("|".join([parts[0], str(int(parts[1]) - 1), parts[2], parts[3]]))),
              lambda u: add_json_act(w, u, "2026-06-22 07:00:00.000000", mean_max_json=curve(cp=200, cv=3.0), synced_at="2026-06-24 09:00:00.000000")),
        306: ("activities dropped out of the window", sentinel(with_fp(fewer_fp)), None),
        307: ("no frontier in cache", sentinel(with_fp(stale_fp, power_frontier=None, pace_frontier=None)), None),
        308: ("invalid cache text", Raw("{not json"), None),
        309: ("cache is a list", Raw("[1, 2]"), None),
        310: ("estimate with a missing key", with_fp(stale_fp, estimate={"critical_power": {}}), None),
        311: ("bad fingerprint", sentinel(with_fp("abc")), None),
        312: ("empty max sync", sentinel(with_fp("|".join([parts[0], "1", parts[2], ""]))), None),
        313: ("new treadmill run", sentinel(with_fp("|".join([parts[0], str(int(parts[1]) - 1), parts[2], parts[3]]))),
              lambda u: add_json_act(w, u, "2026-06-22 07:00:00.000000", activity_type="treadmill_running",
                                     mean_max_json=curve(cp=320, cv=4.5, treadmill=True), synced_at="2026-06-24 09:00:00.000000")),
        314: ("only a power frontier", sentinel(with_fp(stale_fp, pace_frontier=None)), None),
        315: ("bad frontier entry", sentinel(with_fp(stale_fp, power_frontier=[{"duration": 1}])), None),
        316: ("new run with a list curve", sentinel(with_fp("|".join([parts[0], str(int(parts[1]) - 1), parts[2], parts[3]]))),
              lambda u: add_json_act(w, u, "2026-06-22 07:00:00.000000", mean_max_json=Raw("[1]"), synced_at="2026-06-24 09:00:00.000000")),
        317: ("estimate has an extra key", with_fp(fp, estimate=dict(sentinel(with_fp(fp))["estimate"], extra=1)), None),
        318: ("fp is not a string", sentinel(with_fp(5)), None),
        319: ("cache without estimate", with_fp(stale_fp, estimate=None), None),
        320: ("empty cache text", Raw(""), None),
        323: ("run count is not a number", sentinel(with_fp("90|x|0|")), None),
        324: ("new run with an unreadable curve", sentinel(with_fp(NEWER)),
              lambda u: add_json_act(w, u, "2026-06-22 07:00:00.000000", mean_max_json=Raw("bad"), synced_at="2026-06-24 09:00:00.000000")),
        325: ("stale cache, estimate with an unknown field", with_fp(stale_fp, estimate=bad_estimate()), None),
        326: ("fingerprint match, estimate with an unknown field", with_fp(fp, estimate=bad_estimate()), None),
        327: ("zero-weight frontier then a new best", sentinel(with_fp(NEWER, power_frontier=weighted(cache_value["power_frontier"], None),
                                                                    pace_frontier=weighted(cache_value["pace_frontier"], None))),
              lambda u: add_json_act(w, u, "2026-06-22 07:00:00.000000", mean_max_json={"power": {"5": 9999.0}, "gap_speed": {"30": 99.0}, "is_treadmill": False},
                                     synced_at="2026-06-24 09:00:00.000000")),
        328: ("one weighted point then a new best", sentinel(with_fp(NEWER, power_frontier=weighted(cache_value["power_frontier"], 300),
                                                                    pace_frontier=weighted(cache_value["pace_frontier"], 300))),
              lambda u: add_json_act(w, u, "2026-06-22 07:00:00.000000", mean_max_json={"power": {"5": 9999.0}, "gap_speed": {"30": 99.0}, "is_treadmill": False},
                                     synced_at="2026-06-24 09:00:00.000000")),
        329: ("new better run, unreadable stream in the HR step", sentinel(with_fp(NEWER)),
              lambda u: add_json_act(w, u, "2026-06-22 07:00:00.000000", mean_max_json=curve(cp=330, cv=4.3), synced_at="2026-06-24 09:00:00.000000",
                                     laps_json={"metricDescriptors": [{"key": ["x"], "metricsIndex": 0}], "activityDetailMetrics": [{"metrics": [1]}]})),
        330: ("new run with odd curve keys", sentinel(with_fp(NEWER)),
              lambda u: add_json_act(w, u, "2026-06-22 07:00:00.000000", synced_at="2026-06-24 09:00:00.000000",
                                     mean_max_json={"power": {"abc": 1, "300": None, "600": 700.0}, "gap_speed": {"x": 2}, "is_treadmill": False})),
        321: ("new run, stale cache without curves for pace", sentinel(with_fp("|".join([parts[0], str(int(parts[1]) - 1), parts[2], parts[3]]), pace_frontier=[])),
              lambda u: add_json_act(w, u, "2026-06-22 07:00:00.000000", mean_max_json=curve(cp=270, cv=3.9), synced_at="2026-06-24 09:00:00.000000")),
    }
    for uid, (name, doc, extra) in scenarios.items():
        seed_user(uid, doc, extra)
        w.notes.append(f"user {uid}: {name}")
    seed_user(322, None)
    for uid in list(scenarios) + [322]:
        # twice: the second build reads whatever the first one left in the cache
        ref_ops(w, user_id=uid, refs=["2026-06-23", "2026-06-23", "2026-07-20"], offset=uid)


# ---- training load ----------------------------------------------------------------------------------------------------

LOAD_ACTS = [
    dict(activity_type="running", duration_sec=3600.0, avg_hr=150, avg_pace_min_km=5.0),
    dict(activity_type="running", duration_sec=3600.0, avg_hr=150, avg_pace_min_km=None),
    dict(activity_type="running", duration_sec=3600.0, avg_hr=None, avg_pace_min_km=None, rpe=7),
    dict(activity_type="running", duration_sec=3600.0, avg_hr=None, avg_pace_min_km=None),
    dict(activity_type="running", duration_sec=1800.0, avg_hr=190, avg_pace_min_km=3.0),
    dict(activity_type="cycling", duration_sec=5400.0, avg_hr=140, avg_pace_min_km=2.0),
    dict(activity_type="road_biking", duration_sec=3600.0, avg_hr=None, avg_pace_min_km=None, rpe=5),
    dict(activity_type="lap_swimming", duration_sec=2700.0, avg_hr=120),
    dict(activity_type="strength_training", duration_sec=3000.0, avg_hr=None, rpe=8),
    dict(activity_type="yoga", duration_sec=1800.0, avg_hr=None),
    dict(activity_type="hiking", duration_sec=7200.0, avg_hr=110),
    dict(activity_type=None, duration_sec=3600.0, avg_hr=130),
    dict(activity_type="pilates", duration_sec=0.0, avg_hr=130),
    dict(activity_type="cycling", duration_sec=-300.0, avg_hr=130),
    dict(activity_type="cycling", duration_sec=None),
    dict(activity_type="cycling", duration_sec=3600.0, training_stress_score=77.77, avg_hr=140),
    dict(activity_type="cycling", duration_sec=3600.0, training_stress_score=0.0, avg_hr=140, rpe=3),
    dict(activity_type="treadmill_running", duration_sec=3000.0, avg_hr=0, avg_pace_min_km=0.0, rpe=0),
    dict(activity_type="running", duration_sec=3600.0, avg_hr=300, avg_pace_min_km=2.0),
    dict(activity_type="swimming_open", duration_sec=3600.0, avg_hr=155, rpe=10),
]
LOAD_PROFILES = {
    400: dict(threshold_pace_min_km=4.5),
    401: dict(threshold_hr=170),
    402: dict(max_hr=185),
    403: dict(max_hr=187, threshold_hr=0),
    404: dict(),
    405: dict(threshold_pace_min_km=0.0, threshold_hr=165, max_hr=190),
    406: dict(threshold_pace_min_km=4.5, threshold_hr=165, max_hr=190),
    407: dict(max_hr=190),
    408: dict(max_hr=195, threshold_pace_min_km=5.0),
}


def training_load(w):
    for uid, prof in LOAD_PROFILES.items():
        clone_user(w, uid, since="2099-01-01", profile=False, zones=False, insights=False, calendar=False, daily=False)
        insert(w, "athlete_profiles", user_id=uid, name="L", created_at="2026-06-01 00:00:00.000000", **prof)
        for k, spec in enumerate(LOAD_ACTS):
            add_json_act(w, uid, f"2026-06-{4 + k:02d} {7 + k % 10:02d}:00:00.000000", name=f"load {k}", **spec)
        # a second activity on some days so a day's total adds floats in query order
        for k in (0, 5, 9, 15):
            add_json_act(w, uid, f"2026-06-{4 + k:02d} 19:00:00.000000", name=f"second {k}", **LOAD_ACTS[k])
    clone_user(w, 409, since="2099-01-01", profile=False, zones=False, insights=False, calendar=False, daily=False)  # no profile row
    for k, spec in enumerate(LOAD_ACTS):
        add_json_act(w, 409, f"2026-06-{4 + k:02d} 08:00:00.000000", name=f"load {k}", **spec)
    for uid in list(LOAD_PROFILES) + [409]:
        ref_ops(w, user_id=uid, refs=["2026-06-23", "2026-06-10", None, "2026-07-20", "2026-05-01"], offset=uid)
    # load spikes: a long quiet base then a hard block (moderate and high load spike levels)
    for uid in (420, 421):
        clone_user(w, uid, since="2099-01-01", zones=False, insights=False, calendar=False, daily=False)
        for d in daterange("2026-04-01", 60):
            add_json_act(w, uid, f"{d} 07:00:00.000000", name="base", duration_sec=1800.0, avg_hr=None, avg_pace_min_km=None, rpe=3)
    for k, d in enumerate(daterange("2026-06-01", 8)):
        add_json_act(w, 420, f"{d} 07:00:00.000000", name="block", duration_sec=3600.0 + 600 * k, avg_hr=None, avg_pace_min_km=None, rpe=7)
        add_json_act(w, 421, f"{d} 07:00:00.000000", name="block", duration_sec=5400.0 + 900 * k, avg_hr=None, avg_pace_min_km=None, rpe=9)
    for uid in (420, 421):
        ref_ops(w, user_id=uid, refs=daterange("2026-05-30", 14, 1) + [None], offset=uid)
    # ramp rate alone (ACWR <= 1.3): CTL ~150 from a long base of 150 TSS days, then a week at 205 (moderate) / 260 (high)
    for uid, block in ((422, 205.0), (423, 260.0)):
        clone_user(w, uid, since="2099-01-01", zones=False, insights=False, calendar=False, daily=False)
        for d in daterange("2026-02-15", 100):
            add_json_act(w, uid, f"{d} 07:00:00.000000", name="base", training_stress_score=150.0, avg_hr=None, avg_pace_min_km=None)
        for d in daterange("2026-05-27", 7):
            add_json_act(w, uid, f"{d} 07:00:00.000000", name="block", training_stress_score=block, avg_hr=None, avg_pace_min_km=None)
        ref_ops(w, user_id=uid, refs=daterange("2026-05-26", 12) + [None], offset=uid)
    # persisted-series paths: a past activity changes (dirty date inside the series), a new one
    # arrives after the series end (forward extension), odd watermarks
    seed_rows = [(410, "dirty inside"), (411, "forward extension"), (412, "garbage watermark"), (413, "empty watermark"),
                 (414, "space separated watermark"), (415, "watermark is a date"), (416, "future watermark"), (417, "series gap")]
    for uid, _ in seed_rows:
        clone_user(w, uid, since="2026-05-20", zones=False, insights=False, calendar=False, daily=False)
    ops = [dict(op="build", trigger_type="chat", trigger_data="x", reference_date="2026-06-15", user_id=u) for u, _ in seed_rows]
    _, series = w.probe(lambda r: [r.run(o) for o in ops],
                        "SELECT * FROM daily_load_series WHERE user_id BETWEEN 410 AND 417 ORDER BY id")
    _, marks = w.probe(lambda r: [r.run(o) for o in ops],
                       "SELECT user_id, key, value, updated_at FROM sync_status WHERE user_id BETWEEN 410 AND 417 AND key = 'training_load_watermark'")
    dump_insert(w, "daily_load_series", series, columns(w, "daily_load_series"))
    for uid, key, value, updated_at in marks:
        value_for = {412: "garbage", 413: "", 414: value.replace("T", " "), 415: value[:10], 416: "2999-01-01T00:00:00"}.get(uid, value)
        insert(w, "sync_status", user_id=uid, key=key, value=value_for, updated_at=updated_at)
    first = {u: r[0] for u in [x[0] for x in seed_rows] for r in [rows(w, f"SELECT id FROM activities WHERE user_id = {u} AND started_at < '2026-06-10' ORDER BY id LIMIT 1")[0]]}
    update(w, "activities", f"id = {first[410]}", avg_hr=190, avg_pace_min_km=3.5, synced_at="2026-06-24 10:00:00.000000")
    add_json_act(w, 411, "2026-06-24 07:00:00.000000", name="after the series end", synced_at="2026-06-24 10:00:00.000000")
    add_json_act(w, 412, "2026-06-05 07:00:00.000000", name="changed past", synced_at="2026-06-24 10:00:00.000000")
    add_json_act(w, 413, "2026-06-05 07:00:00.000000", name="changed past", synced_at="2026-06-24 10:00:00.000000")
    add_json_act(w, 414, "2026-06-05 07:00:00.000000", name="changed past", synced_at="2026-06-24 10:00:00.000000")
    add_json_act(w, 415, "2026-06-05 07:00:00.000000", name="changed past", synced_at="2026-06-24 10:00:00.000000")
    add_json_act(w, 416, "2026-06-05 07:00:00.000000", name="changed past", synced_at="2026-06-24 10:00:00.000000")
    w.sql("DELETE FROM daily_load_series WHERE user_id = 417 AND date BETWEEN '2026-06-05' AND '2026-06-09'")
    for uid, name in seed_rows:
        w.notes.append(f"user {uid}: {name}")
        ref_ops(w, user_id=uid, refs=["2026-06-15", "2026-06-23", "2026-06-23", "2026-07-02"], offset=uid)
    w.op(op="heat", user_id=410, reference_date="2026-06-15")


# ---- calendar and insights ------------------------------------------------------------------------------------------

RACES = [
    # (date, title, distance_m, label, goal_time_sec, priority)
    ("2026-06-23", "On the day", 10000.0, "10K", 2400, "A"),
    ("2026-06-22", "Yesterday (excluded)", 10000.0, "10K", 2400, "A"),
    ("2026-06-24", "Goal 3599", 10000.0, "10K", 3599, "B"),
    ("2026-06-25", "Goal 3600", 10000.0, "10K", 3600, "C"),
    ("2026-06-26", "Goal 59", 1000.0, "1K", 59, None),
    ("2026-06-27", "Goal zero", 5000.0, "5K", 0, ""),
    ("2026-06-28", "No goal", 5000.0, "5K", None, "A"),
    ("2026-06-29", "Goal 86399", 42195.0, "Marathon", 86399, "A"),
    ("2026-06-30", "Goal 100000", 42195.0, "Marathon", 100000, "B"),
    ("2026-07-01", "Negative goal", 5000.0, "5K", -5, "A"),
    ("2026-07-02", "No distance", None, "10K", 2400, "A"),
    ("2026-07-03", "Zero distance", 0.0, "10K", 2400, "A"),
    ("2026-07-04", "Negative distance", -10000.0, "10K", 2400, "A"),
    ("2026-07-05", None, 10000.0, None, 2400, "A"),
    ("2026-07-06", "", 10000.0, "", 2400, "AB"),
    ("2026-07-07", "Pace edge", 10000.0, "10K", 2999, "A"),
    ("2026-07-07", "Pace edge tie", 21097.5, "HM", 5999, "B"),
    ("2026-07-08", "Float pace", 12345.6, "12K", 3333, "C"),
    ("2026-07-09", "Tiny", 0.5, "tiny", 1, "A"),
    ("2026-07-10", "café ☕ 中文 \U0001f3c3", 8000.0, "8K\n", 2000, "Ü"),
    ("2026-12-31", "Far future", 100000.0, "100K", 36000, "A"),
]


def calendar_insights(w):
    uid = 21
    clone_user(w, uid, since="2099-01-01", zones=False, insights=False, calendar=False, daily=False)
    for k, (d, title, dist, label, goal, prio) in enumerate(RACES):
        insert(w, "garmin_calendar_events", user_id=uid, garmin_id=f"r{k}", event_type="race", date=d, title=title, distance_m=dist,
               distance_label=label, goal_time_sec=goal, priority=prio, raw_json="{}", synced_at="2026-06-20 00:00:00.000000")
    for ref in ("2026-06-22", "2026-06-23", "2026-06-30", "2026-07-07", "2026-12-31", "2027-01-01", None):
        w.op(op="build", trigger_type="chat", trigger_data="races", reference_date=ref, user_id=uid)
    # workouts: only the first one on or after local today matters
    uid = 22
    clone_user(w, uid, since="2099-01-01", zones=False, insights=False, calendar=False, daily=False)
    wk = [("2026-06-20", "Past", "easy", "past"), ("2026-06-23", "Today", None, None), ("2026-06-23", "Today again", "tempo", "later"),
          ("2026-06-25", "Descr empty", "", ""), ("2026-06-26", "Later", "long", "café ☕\nsecond line")]
    for k, (d, title, typ, desc) in enumerate(wk):
        insert(w, "garmin_calendar_events", user_id=uid, garmin_id=f"w{k}", event_type="workout", date=d, title=title, workout_type=typ,
               workout_description=desc, raw_json="{}", synced_at="2026-06-20 00:00:00.000000")
    insert(w, "garmin_calendar_events", user_id=uid, garmin_id="race-x", event_type="race", date="2026-06-24", title=None, raw_json="{}",
           synced_at="2026-06-20 00:00:00.000000")
    for ref in ("2026-06-19", "2026-06-23", "2026-06-24", None):
        w.op(op="build", trigger_type="briefing", trigger_data="workouts", reference_date=ref, user_id=uid)
    uid = 23
    clone_user(w, uid, since="2099-01-01", zones=False, insights=False, calendar=False, daily=False)
    insert(w, "garmin_calendar_events", user_id=uid, garmin_id="w", event_type="workout", date="2026-06-23", title=None, workout_type=None,
           workout_description=None, raw_json="{}", synced_at="2026-06-20 00:00:00.000000")
    w.op(op="build", trigger_type="briefing", trigger_data="null workout", reference_date="2026-06-23", user_id=uid)
    # insights: the newest three with a non-empty summary survive; category may be NULL
    uid = 24
    clone_user(w, uid, since="2099-01-01", zones=False, insights=False, calendar=False, daily=False)
    ins = [("2026-06-23 10:00:00.000000", None, "x"), ("2026-06-23 09:00:00.000000", "", "recovery"), ("2026-06-22 09:00:00.000000", "Nulled", None),
           ("2026-06-22 09:00:00.000000", "Tie A", "trend"), ("2026-06-21 09:00:00.000000", "café ☕ 中文\nline2", "workout_analysis"),
           ("2026-06-20 09:00:00.000000", "Old", "trend")]
    for created, summary, cat in ins:
        insert(w, "insights", user_id=uid, created_at=created, trigger_type="activity", trigger_id=1, content="c", summary=summary, category=cat)
    w.op(op="build", trigger_type="chat", trigger_data="insights", reference_date="2026-06-23", user_id=uid)
    uid = 25
    clone_user(w, uid, since="2099-01-01", zones=False, insights=False, calendar=False, daily=False)
    for k in range(3):
        insert(w, "insights", user_id=uid, created_at=f"2026-06-2{k} 09:00:00.000000", trigger_type="activity", trigger_id=1, content="c", summary=None, category="x")
    w.op(op="build", trigger_type="chat", trigger_data="all empty insights", reference_date="2026-06-23", user_id=uid)
    # insights and events of the seed user under other reference dates
    ref_ops(w, user_id=1, refs=["2026-04-14", "2026-07-11", "2026-09-22", "2026-09-21"])


# ---- zones --------------------------------------------------------------------------------------------------------------

def zones_variants(w):
    # the metric_zones table is global: reshape it (names with underscores, overlaps, NULL bounds)
    w.sql("DELETE FROM metric_zones WHERE metric_key = 'cadence' AND zone_name IN ('average', 'below_avg')")
    insert(w, "metric_zones", metric_key="cadence", zone_name="very_hard_zone", zone_color="#000", percentile_label="1-2%", min_value=None, max_value=None)
    insert(w, "metric_zones", metric_key="gct", zone_name="CAPS_and_digits_2x", zone_color="#000", percentile_label="x", min_value=100.0, max_value=300.0)
    w.sql("DELETE FROM metric_zones WHERE metric_key = 'vert_ratio'")
    insert(w, "metric_zones", metric_key="vert_ratio", zone_name="only_floor", zone_color="#000", percentile_label="top", min_value=7.0, max_value=None)
    insert(w, "metric_zones", metric_key="vert_osc", zone_name="gap", zone_color="#000", percentile_label="mid", min_value=20.0, max_value=30.0)
    w.op(op="zones")
    values = [0, 1, 5.99, 6.1, 6.4, 7.0, 7.4, 8.1, 8.6, 9.7, 10.1, 11.5, 20, 25, 30, 150.9, 151, 162.5, 163, 173, 173.5, 174, 184.99, 185, 190,
             208, 240, 240.5, 241, 272, 273, 299.9, 300, 305, 306, 1e9, -3]
    for metric in ("cadence", "gct", "vert_osc", "vert_ratio"):
        for v in values:
            w.op(op="classify", metric=metric, value=v)
    activity_ops(w, list(range(1, 878, 23)), flavours=("activity_for", "activity_nodb", "activity_bare"))
    # zone configs: none, only HR, unbounded zones, a zero threshold, overlapping bounds
    cfgs = {
        31: dict(zone_rows=[], prof=dict(threshold_hr=170, threshold_pace_min_km=4.3)),
        32: dict(zone_rows=[("hr", 1, "Recovery", None, 81.0), ("hr", 2, "Aerobic", 81.0, 90.0), ("hr", 3, "Tempo", 90.0, None)], prof=dict(threshold_hr=170, threshold_pace_min_km=4.3)),
        33: dict(zone_rows=[("hr", 1, "All", None, None), ("pace", 1, "All", None, None)], prof=dict(threshold_hr=170, threshold_pace_min_km=4.3)),
        34: dict(zone_rows=[("hr", 1, "A", None, 90.0), ("hr", 2, "B", 80.0, 120.0), ("pace", 2, "P2", 90.0, 120.0), ("pace", 1, "P1", None, 100.0)],
                 prof=dict(threshold_hr=170, threshold_pace_min_km=4.3)),
        35: dict(zone_rows=[("hr", 1, "A", None, 90.0), ("hr", 2, "B", 90.0, None), ("pace", 1, "P1", None, 100.0), ("pace", 2, "P2", 100.0, None)],
                 prof=dict(threshold_hr=0, threshold_pace_min_km=0.0)),
        36: dict(zone_rows=[("hr", 5, "Z5", 103.0, None), ("hr", 1, "Z1", None, 81.0), ("hr", 3, "Z3", 90.0, 96.0), ("power", 1, "ignored", None, 55.0),
                            ("pace", 3, "café 中文", 94.0, 100.0)], prof=dict(threshold_hr=168, threshold_pace_min_km=4.55)),
        37: dict(zone_rows=[("hr", 1, "Recovery", None, 81.0), ("hr", 2, "Aerobic", 81.0, 90.0)], prof=dict()),
    }
    for uid, spec in cfgs.items():
        clone_user(w, uid, since="2026-06-10", profile=False, zones=False, insights=False, calendar=False)
        insert(w, "athlete_profiles", user_id=uid, name="Z", created_at="2026-06-01 00:00:00.000000", **spec["prof"])
        for zt, num, name, lo, hi in spec["zone_rows"]:
            insert(w, "zone_configs", user_id=uid, zone_type=zt, zone_number=num, zone_name=name, zone_color="#fff", min_pct=lo, max_pct=hi)
        w.op(op="zone_configs", user_id=uid)
        activity_ops(w, ids_of(w, f"user_id = {uid}")[:8], user_id=uid, flavours=("activity_for", "activity_nodb"))
    w.op(op="zone_configs", user_id=99)
    w.op(op="zones")


# ---- personal records -------------------------------------------------------------------------------------------------

def pr_context(w):
    uid = 40
    clone_user(w, uid, since="2026-06-01", zones=False, insights=False, calendar=False)
    ids = ids_of(w, f"user_id = {uid}")
    recs = []

    def R(k, **kw):
        base = dict(user_id=uid, record_type="duration", metric="power", duration_sec=1200, distance_label=None, value=300.0, previous_value=None,
                    activity_id=ids[k], achieved_at="2026-06-10 07:00:00.000000", created_at="2026-06-10 07:00:00.000000")
        base.update(kw)
        recs.append(base)

    R(0, previous_value=290.0)
    R(0, metric="gap_speed", duration_sec=300, value=4.1, previous_value=3.9)
    R(0, record_type="distance", metric=None, duration_sec=None, distance_label="5K", value=1250.0, previous_value=1300.4)
    R(1, duration_sec=30, value=512.49)
    R(1, duration_sec=59, value=512.5)
    R(1, duration_sec=60, value=513.5)
    R(1, duration_sec=90, value=100.0)
    R(1, duration_sec=5400, value=100.0)
    R(1, duration_sec=7200, value=100.0)
    R(2, metric="gap_speed", value=0.0)
    R(2, metric="gap_speed", value=-1.0, previous_value=0.0)
    R(2, metric="gap_speed", value=3.5, previous_value=3.3333)
    R(2, metric="gap_speed", value=2.7777)
    R(2, metric="gap_speed", value=16.6667)
    R(2, metric="gap_speed", value=3.3299)
    R(2, metric=None, value=3.5)
    R(2, metric="other", value=3.5, previous_value=4.0)
    R(3, record_type="distance", metric=None, duration_sec=None, distance_label="Half Marathon", value=5445.4)
    R(3, record_type="distance", metric=None, duration_sec=None, distance_label="10K", value=3725.0, previous_value=3724.5)
    R(3, record_type="distance", metric=None, duration_sec=None, distance_label="400m", value=59.5)
    R(3, record_type="distance", metric=None, duration_sec=None, distance_label="1K", value=0.4)
    R(3, record_type="distance", metric=None, duration_sec=None, distance_label="Marathon", value=86399.5, previous_value=3600.0)
    R(3, record_type="distance", metric=None, duration_sec=None, distance_label=None, value=100.0)
    R(3, record_type="distance", metric=None, duration_sec=None, distance_label="", value=100.0)
    R(3, record_type="weird", metric=None, duration_sec=None, distance_label="x", value=100.0)
    R(4, duration_sec=None)  # raises in the original: the whole block is dropped
    R(5, value=300.0)
    R(5, user_id=99, value=1.0)  # another user's record on this activity: ignored
    R(6, record_type="distance", metric=None, duration_sec=None, distance_label="5K", value=1.0, achieved_at="2026-06-10 07:00:00.000000")
    for r in recs:
        insert(w, "personal_records", **r)
    activity_ops(w, ids[:9], user_id=uid, flavours=("activity_for", "activity_nodb"))


# ---- daily summaries --------------------------------------------------------------------------------------------------

DAILY = [
    dict(),
    dict(steps=0, total_calories=0, resting_hr=0, stress_avg=0, sleep_seconds=0, sleep_score=0.0, body_battery_high=0, body_battery_low=0,
         intensity_minutes=0, hrv_avg=0.0, hrv_status=""),
    dict(steps=999, total_calories=999, resting_hr=44, stress_avg=1, sleep_seconds=3599, sleep_score=0.5, body_battery_high=1, body_battery_low=None,
         intensity_minutes=1, hrv_avg=0.4, hrv_status="balanced"),
    dict(steps=1000, total_calories=1000, resting_hr=60, stress_avg=100, sleep_seconds=3600, sleep_score=55.5, body_battery_high=100, body_battery_low=5,
         intensity_minutes=30, hrv_avg=45.5, hrv_weekly_avg=50.0, hrv_status="UNBALANCED"),
    dict(steps=1234567, total_calories=1234567, resting_hr=51, stress_avg=25, sleep_seconds=86399, sleep_score=100.5, body_battery_high=77, body_battery_low=20,
         hrv_avg=60.5, hrv_weekly_avg=0.0, hrv_status="LOW"),
    dict(steps=-5, sleep_seconds=-100, resting_hr=40, hrv_avg=50.0, hrv_weekly_avg=40.0, hrv_status="poor"),
    dict(steps=12345, resting_hr=48, hrv_avg=20.0, hrv_weekly_avg=60.0, hrv_status="weird status"),
    dict(hrv_avg=55.0, hrv_status=None, body_battery_high=0, body_battery_low=10),
    dict(sleep_seconds=18000, sleep_score=90.0, stress_avg=10, body_battery_high=95, resting_hr=70, hrv_avg=80.0, hrv_weekly_avg=50.0),
    dict(sleep_seconds=30000, sleep_score=20.0, stress_avg=90, body_battery_high=10, resting_hr=60, hrv_avg=30.0, hrv_weekly_avg=50.0, hrv_status="x y z"),
    dict(hrv_status="café été", hrv_avg=1.0),
    dict(resting_hr=50, sleep_seconds=25200, sleep_score=75.0, stress_avg=40, body_battery_high=60, body_battery_low=30, steps=8000),
    dict(resting_hr=50, sleep_seconds=25200, sleep_score=75.0, stress_avg=40, body_battery_high=60, body_battery_low=30, steps=8000),
]


def daily_variants(w):
    uid = 50
    clone_user(w, uid, since="2099-01-01", zones=False, insights=False, calendar=False, daily=False)
    days = daterange("2026-06-05", len(DAILY))
    for d, spec in zip(days, DAILY):
        insert(w, "daily_summaries", user_id=uid, date=d, raw_json="{}", synced_at="2026-06-20 00:00:00.000000", **spec)
    for d, (s, e, m) in zip(days[::2], [(3, 3, 3), (1, 2, 3), (5, 5, 5), (None, 4, None), (2, 2, None), (4, 1, 1), (3, 3, 3)]):
        insert(w, "daily_checkins", user_id=uid, date=d, soreness=s, energy=e, mood=m, soreness_note=None,
               created_at=d + " 07:00:00.000000", updated_at=d + " 07:00:00.000000")
    ids = [r[0] for r in rows(w, f"SELECT id FROM daily_summaries WHERE user_id = {uid} ORDER BY date")]
    for sid in ids:
        w.op(op="daily", summary_id=sid)
    # readiness needs activities for the load component on some days
    add_json_act(w, uid, "2026-06-06 07:00:00.000000", name="a run", avg_hr=155)
    add_json_act(w, uid, "2026-06-09 07:00:00.000000", name="a run", avg_hr=165)
    ref_ops(w, user_id=uid, refs=days + ["2026-06-04", "2026-06-30"], offset=3)
    uid = 51  # no load series (no activities): readiness from wellness only, then from nothing
    clone_user(w, uid, since="2099-01-01", zones=False, insights=False, calendar=False, daily=False, activities=False)
    for d, spec in zip(days, DAILY):
        insert(w, "daily_summaries", user_id=uid, date=d, raw_json="{}", synced_at="2026-06-20 00:00:00.000000", **spec)
    ref_ops(w, user_id=uid, refs=days + ["2026-06-04", "2026-07-30"], offset=1)


# ---- other users, odd column types ------------------------------------------------------------------------------------

def other_users(w):
    clone_user(w, 2, since="2026-04-01")
    update(w, "athlete_profiles", "user_id = 2", name="Second Athlete", goal_race="Other Race", threshold_hr=160)
    update(w, "activities", "user_id = 2", name="Their run")
    update(w, "daily_summaries", "user_id = 2", steps=1)
    insert(w, "coach_memories", user_id=2, category="note", tag="theirs", note="not for user 1", active=1,
           created_at="2026-06-20 00:00:00.000000", updated_at="2026-06-20 00:00:00.000000")
    insert(w, "daily_checkins", user_id=2, date="2026-06-23", soreness=1, energy=1, mood=1, soreness_note="theirs",
           created_at="2026-06-23 00:00:00.000000", updated_at="2026-06-23 00:00:00.000000")
    for u in (1, 2, 3):
        ref_ops(w, user_id=u, refs=["2026-06-23", "2026-06-10", None], offset=u)
    mine = [r[0] for r in rows(w, "SELECT id FROM activities WHERE user_id = 1 ORDER BY id DESC LIMIT 3")]
    theirs = [r[0] for r in rows(w, "SELECT id FROM activities WHERE user_id = 2 ORDER BY id DESC LIMIT 3")]
    for uid, lst in ((1, mine + theirs), (2, theirs + mine), (3, mine + theirs)):
        activity_ops(w, lst, user_id=uid, flavours=("activity_for", "activity_nodb"))
    w.op(op="memory", user_id=1)
    w.op(op="memory", user_id=2)
    w.op(op="zone_configs", user_id=2)


def typed_columns(w):
    """SQLite lets any value sit in any column; a REAL in an INTEGER column is read back as a float."""
    uid = 60
    clone_user(w, uid, since="2026-06-10")
    ids = ids_of(w, f"user_id = {uid}")
    update(w, "activities", f"id = {ids[0]}", avg_hr=150.5, max_hr=170.25, min_hr=90.5, rpe=5)
    update(w, "activities", f"id = {ids[1]}", name=12345, activity_type=7)
    update(w, "daily_summaries", f"user_id = {uid} AND date = '2026-06-22'", steps=10000.5, resting_hr=48.5, stress_avg=30.5, sleep_seconds=25000.5,
           body_battery_high=70.5, body_battery_low=20.5, intensity_minutes=33.5, total_calories=2500.5)
    update(w, "athlete_profiles", f"user_id = {uid}", threshold_hr=170.5, max_hr=190.5, resting_hr=48.5, runs_per_week=5.5, threshold_power=300.5)
    activity_ops(w, ids[:3], user_id=uid, flavours=("activity_for",))
    ids_d = [r[0] for r in rows(w, f"SELECT id FROM daily_summaries WHERE user_id = {uid} AND date >= '2026-06-21'")]
    for sid in ids_d:
        w.op(op="daily", summary_id=sid)
    w.op(op="profile", user_id=uid, reference_date="2026-06-23")
    ref_ops(w, user_id=uid, refs=["2026-06-23", "2026-06-22"])


MORE = {
    "heat_weather": (PIN, heat_weather),
    "thresholds": (PIN, thresholds),
    "threshold_cache": (PIN, threshold_cache),
    "training_load": (PIN, training_load),
    "calendar_insights": (PIN, calendar_insights),
    "zones_variants": (PIN, zones_variants),
    "pr_context": (PIN, pr_context),
    "daily_variants": (PIN, daily_variants),
    "other_users": (PIN, other_users),
    "typed_columns": (PIN, typed_columns),
}
