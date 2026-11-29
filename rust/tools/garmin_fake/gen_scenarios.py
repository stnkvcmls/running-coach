"""Generate the fake-Garmin scenarios and payloads (committed next to this file).

Payloads come from the repo's own data: the stored detail documents of `perf/perf.db` activities (streams, splits,
HR zones, weather, typed splits, power zones) become the Garmin answers for NEW activity ids (the seed's own ids
stay in the list too, to exercise the dedupe), and `tests/fixtures/garmin_*.json` give the daily/sleep/HRV/
calendar/workout shapes. Run from the repo root:  .venv2/Scripts/python.exe rust/tools/garmin_fake/gen_scenarios.py
Nothing here is a real person's data; the account is `fake.runner@example.test` / `fake-pass-1`.
"""
import copy
import json
import sqlite3
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
OUT = Path(__file__).resolve().parent
EMAIL, PASSWORD, MFA_EMAIL = "fake.runner@example.test", "fake-pass-1", "mfa.runner@example.test"
DISPLAY = "fakerunner"
FIX = ROOT / "tests" / "fixtures"
NEW_IDS = [9000000001, 9000000002, 9000000003, 9000000004, 9000000005, 9000000006]
SEED_IDS = [1000000876, 1000000875]  # already in perf.db: the dedupe must skip them


def write(rel: str, doc) -> str:
    path = OUT / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(doc, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    return rel


def fix(name: str):
    return json.loads((FIX / name).read_text(encoding="utf-8"))


def seed_rows():
    con = sqlite3.connect(ROOT / "perf" / "perf.db")
    con.row_factory = sqlite3.Row
    rows = con.execute(
        "select * from activities where laps_json is not null and typed_splits_json is not null "
        "order by started_at desc limit 40").fetchall()
    return rows


def j(v):
    return json.loads(v) if v else None


def summary_from_row(r, gid, start, type_key, name):
    s = {
        "activityId": gid, "activityName": name, "startTimeLocal": start, "activityType": {"typeId": 1, "typeKey": type_key, "parentTypeId": 17},
        "duration": r["duration_sec"], "distance": r["distance_m"], "averageHR": r["avg_hr"], "maxHR": r["max_hr"],
        "calories": r["calories"], "elevationGain": r["elevation_gain"], "elevationLoss": r["elevation_loss"],
        "averageRunningCadenceInStepsPerMinute": r["avg_cadence"],
        "avgStrideLength": None if r["avg_stride"] is None else round(r["avg_stride"] * 100, 1),
        "aerobicTrainingEffect": r["training_effect_aerobic"], "anaerobicTrainingEffect": r["training_effect_anaerobic"],
        "vO2MaxValue": r["vo2max"], "avgPower": r["avg_power"], "hasPolyline": type_key == "running",
        "beginTimestamp": 1782000000000, "ownerId": 4242, "manufacturer": "GARMIN",
    }
    return s


def full_from_row(r, s):
    f = dict(s)
    f.update({
        "avgGroundContactTime": r["avg_ground_contact_time"], "avgVerticalOscillation": r["avg_vertical_oscillation"],
        "avgVerticalRatio": r["avg_vertical_ratio"], "normPower": r["normalized_power"],
        "trainingStressScore": r["training_stress_score"], "intensityFactor": r["intensity_factor"],
        "avgRespirationRate": r["avg_respiration_rate"], "maxRespirationRate": r["max_respiration_rate"],
        "averageSpeed": r["avg_speed"], "maxSpeed": r["max_speed"], "minHR": r["min_hr"],
        "maxElevation": r["max_elevation"], "minElevation": r["min_elevation"],
        "maxRunningCadenceInStepsPerMinute": r["max_cadence"], "powerZoneSummaries": j(r["power_zones_json"]),
    })
    return f


def typed_list(run, walk, style="RWD"):
    """Typed splits. Garmin's own names are RWD_RUN/RWD_WALK, which `_store_activity` (it looks for RUNNING / WALK)
    only half recognises; the `plain` style spells RUNNING/WALKING so both branches are exercised."""
    names = ("RUNNING", "WALKING") if style == "plain" else ("RWD_RUN", "RWD_WALK")
    out = [{"splitType": names[0], "totalElapsedDuration": run}]
    if walk:
        out.append({"splitType": names[1], "totalElapsedDuration": walk})
    return out


def activity_payloads(rows):
    """(list_items, per-id route list) for the six new activities."""
    plan = [  # (id, start, type, name, row index, shape of the optional endpoints)
        (9000000001, "2026-06-23 07:10:00", "running", "Morning Run", 0, "all"),
        (9000000002, "2026-06-22 18:05:00", "running", "Tempo Intervals", 1, "all"),
        (9000000003, "2026-06-21 08:30:00", "treadmill_running", "Treadmill Easy", 2, "no_poly"),
        (9000000004, "2026-06-20 17:00:00", "cycling", "Evening Ride", 3, "all"),
        (9000000005, "2026-06-19 06:45:00", "running", "Long Run", 4, "partial"),
        (9000000006, "2026-06-18 12:00:00", "trail_running", "Hill Repeats", 5, "walk"),
    ]
    items, routes = [], []
    for gid, start, kind, name, idx, shape in plan:
        r = rows[idx]
        s = summary_from_row(r, gid, start, kind, name)
        if shape == "no_poly":
            s["hasPolyline"] = False
        items.append(s)
        base = f"payloads/activities/{gid}"
        full = full_from_row(r, s)
        splits, zones, weather = j(r["splits_json"]), j(r["hr_zones_json"]), j(r["weather_json"])
        details = j(r["laps_json"])
        typed = typed_list(float(r["run_time_sec"] or 0), float(r["walk_time_sec"] or 0), "plain" if idx % 2 == 0 else "RWD") if shape != "walk" else \
            [{"splitType": "RWD_RUN", "totalElapsedDuration": 1500.5}, {"splitType": "RWD_WALK", "totalElapsedDuration": 240.0},
             {"splitType": "RWD_RUN", "totalElapsedDuration": 900.0}, {"splitType": "RWD_STAND", "totalElapsedDuration": 30.0}]
        gen = f"/activity-service/activity/{gid}"
        ep = lambda suffix, doc, name_: {"method": "GET", "path": gen + suffix, "respond": {"status": 200, "json": {"$file": write(f"{base}/{name_}.json", doc)}}}  # noqa: E731
        routes.append(ep("", full, "full") if shape != "partial" else {"method": "GET", "path": gen, "respond": {"status": 404, "json": {"message": "Activity not found"}}})
        routes.append(ep("/splits", splits, "splits"))
        routes.append(ep("/hrTimeInZones", zones, "hr_zones"))
        routes.append(ep("/weather", weather, "weather") if shape != "no_poly" else {"method": "GET", "path": gen + "/weather", "respond": {"status": 204}})
        routes.append(ep("/split_summaries", {"splitSummaries": [{"splitType": "INTERVAL_ACTIVE", "noOfSplits": 6, "distance": 4800.0}]}, "split_summaries"))
        routes.append(ep("/typedsplits", typed, "typed_splits"))
        routes.append(ep("/details", details, "details"))
    return items, routes


def profile_routes():
    return [
        {"path": "/userprofile-service/socialProfile", "respond": {"status": 200, "json": {"displayName": DISPLAY, "fullName": "Fake Runner", "profileId": 4242}}},
        {"path": "/userprofile-service/userprofile/user-settings", "respond": {"status": 200, "json": {"id": 4242, "userData": {"birthDate": "1988-04-12", "weight": 72400.0, "height": 178.0, "measurementSystem": "metric"}}}},
        {"path": "/weight-service/weight/dateRange", "respond": {"status": 200, "json": {"dateWeightList": [{"calendarDate": "2026-06-10", "weight": 72900.0}, {"calendarDate": "2026-06-20", "weight": 72100.0}, {"calendarDate": "2026-06-21", "weight": None}], "totalAverage": {}}}},
    ]


def daily_routes(stats_doc=None, hrv=True):
    stats = stats_doc if stats_doc is not None else fix("garmin_daily_stats.json")
    vary_stats = {"int": {"totalSteps": 2500, "totalKilocalories": 150, "activeKilocalories": 90, "restingHeartRate": 3, "maxHeartRate": 6,
                          "averageStressLevel": 6, "bodyBatteryHighestValue": 8, "bodyBatteryLowestValue": 5, "moderateIntensityMinutes": 7,
                          "vigorousIntensityMinutes": 6, "floorsAscended": 4}, "date_fields": ["calendarDate"]}
    stats = dict(stats, calendarDate="x", privacyProtected=False)
    rules = [
        {"path_re": rf"/usersummary-service/usersummary/daily/{DISPLAY}", "params": {"calendarDate": "*"}, "respond": {"status": 200, "json": stats, "vary": vary_stats}},
        {"path_re": rf"/wellness-service/wellness/dailyHeartRate/{DISPLAY}", "respond": {"status": 200, "json": {"calendarDate": "x", "restingHeartRate": 49, "maxHeartRate": 171, "heartRateValues": [[1782000000000, 52], [1782000120000, 55]]}, "vary": {"int": {"restingHeartRate": 2}, "date_fields": ["calendarDate"]}}},
        {"path_re": rf"/wellness-service/wellness/dailySleepData/{DISPLAY}", "respond": {"status": 200, "json": fix("garmin_sleep_data.json"), "vary": {"int": {"dailySleepDTO.sleepTimeSeconds": 2400, "dailySleepDTO.sleepScores.overall.value": 8}, "date_fields": ["dailySleepDTO.calendarDate"]}}},
        {"path_re": r"/wellness-service/wellness/dailyStress/\d{4}-\d\d-\d\d", "respond": {"status": 200, "json": {"calendarDate": "x", "overallStressLevel": 31, "maxStressLevel": 88, "stressValuesArray": [[1782000000000, 25], [1782000180000, 31]]}, "vary": {"int": {"overallStressLevel": 5}, "date_fields": ["calendarDate"]}}},
    ]
    if hrv:
        rules.append({"path_re": r"/hrv-service/hrv/\d{4}-\d\d-\d\d", "respond": {"status": 200, "json": fix("garmin_hrv_data.json"), "vary": {"int": {"hrvSummary.lastNightAvg": 6, "hrvSummary.weeklyAvg": 3}, "date_fields": ["hrvSummary.calendarDate"]}}})
    return rules


def calendar_routes():
    """Every month of 2026-01..2027-12 (0-indexed in the URL) with a workout, plus races in a few months."""
    workout_doc = fix("garmin_workout_steps.json")
    routes = []
    for year in (2026, 2027):
        for month in range(12):
            items = [{"itemType": "workout", "date": f"{year}-{month + 1:02d}-15", "workoutId": 500000 + year % 100 * 100 + month,
                      "title": f"Easy Run {month + 1}", "workoutType": "running", "workoutDescription": ""}]
            items.append({"itemType": "sleep", "date": f"{year}-{month + 1:02d}-02"})
            if (year, month) == (2026, 8):
                items += [{"itemType": "race", "date": "2026-09-27", "eventId": 1001, "title": "Berlin Marathon", "distance": 42195, "primaryEvent": True, "shareableEventUuid": "abc-123-def", "completionTarget": {"value": None, "unit": None}},
                          {"itemType": "event", "date": "2026-09-06", "id": 1002, "eventName": "City 10K", "raceDistance": 10050, "primaryEvent": False, "shareableEventUuid": None}]
            if (year, month) == (2026, 5):
                items.append({"itemType": "race", "date": "2026-06-30", "eventId": 1003, "title": "Park Half", "distance": 21097.5, "priority": 2, "goalTimeInSeconds": 5400, "shareableEventUuid": "half-uuid-1"})
            if (year, month) == (2026, 6):
                items.append({"itemType": "race", "date": "2026-07-04", "eventId": 1004, "title": "Beach 5K", "completionTarget": {"value": 5000, "unit": "meter"}, "primaryEvent": True, "shareableEventUuid": "five-uuid-1"})
            routes.append({"path": f"/calendar-service/year/{year}/month/{month}", "respond": {"status": 200, "json": {"calendarItems": items, "startDayOfWeek": 1}}})
    routes += [
        {"path_re": r"/workout-service/workout/\d+", "respond": {"status": 200, "json": workout_doc}},
        {"path": "/calendar-service/event/abc-123-def/shareable", "respond": {"status": 200, "json": {"eventName": "Berlin Marathon", "eventCustomization": {"customGoal": {"value": 12600, "unitType": "time"}, "isPrimaryEvent": True, "projectedRaceTimeDurationSeconds": 12900.4, "predictedRaceTimeDurationSeconds": 13100}}}},
        {"path": "/calendar-service/event/half-uuid-1/shareable", "respond": {"status": 200, "json": {"goalTime": 5600000, "eventCustomization": {"isPrimaryEvent": False, "projectedRaceTimeDurationSeconds": "bad"}}}},
        {"path": "/calendar-service/event/five-uuid-1/shareable", "respond": {"status": 404, "json": {"message": "event gone"}}},
    ]
    return routes


def push_routes(fail=None):
    up = {"method": "POST", "path": "/workout-service/workout", "respond": {"status": 200, "json": {"workoutId": 777000111, "workoutName": "x"}}}
    sch = {"method": "POST", "path_re": r"/workout-service/schedule/\d+", "respond": {"status": 200, "json": {"workoutScheduleId": 55}}}
    if fail == "upload_500":
        up["respond"] = {"status": 500, "json": {"message": "Internal Server Error"}}
    elif fail == "upload_no_id":
        up["respond"] = {"status": 200, "json": {"workoutName": "x"}}
    elif fail == "upload_list":
        up["respond"] = {"status": 200, "json": [1, 2]}
    elif fail == "schedule_fail":
        sch["respond"] = {"status": 400, "json": {"message": "Date in the past"}}
    return [up, sch]


def accounts():
    return {EMAIL: {"password": PASSWORD}, MFA_EMAIL: {"password": PASSWORD, "mfa_code": "123456"}}


def scenario(name, routes, accts=None, extra=None):
    doc = {"name": name, "accounts": accts or accounts(), "routes": routes}
    doc.update(extra or {})
    write(f"scenarios/{name}.json", doc)


def main():
    rows = seed_rows()
    items, act_routes = activity_payloads(rows)
    seed_items = []
    for gid in SEED_IDS:
        r = next(x for x in rows if x["garmin_id"] == gid) if any(x["garmin_id"] == gid for x in rows) else rows[0]
        seed_items.append(summary_from_row(r, gid, r["started_at"][:19], "running", r["name"] or "Seed Run"))
    listing = {"path": "/activitylist-service/activities/search/activities"}
    list_all = dict(listing, params={"start": "0", "limit": "20"}, respond={"status": 200, "json": items[:3] + seed_items + items[3:]})
    list_page0 = dict(listing, params={"start": "0", "limit": "100"}, respond={"status": 200, "json": items + seed_items})
    list_page1 = dict(listing, params={"start": "100", "limit": "100"}, respond={"status": 200, "json": []})
    common = profile_routes() + daily_routes() + calendar_routes() + push_routes()
    base = [list_all, list_page0, list_page1] + act_routes + common
    scenario("base", base)

    # errors: transient failures in the middle of a healthy sync (library-shaped 429/500/404/204 answers)
    err_routes = [dict(list_all)]
    err = copy.deepcopy(act_routes)
    for rule in err:
        if rule.get("path", "").endswith("9000000002/weather"):
            rule["respond"] = {"status": 500, "json": {"message": "Internal Server Error"}}
        if rule.get("path", "").endswith("9000000004/details"):
            rule["respond"] = {"status": 429, "json": {"message": "Too Many Requests"}}
        if rule.get("path", "").endswith("9000000001/splits"):
            rule["respond"] = {"status": 200, "text": "<html>maintenance</html>"}
    ok_day = {"status": 200, "json": dict(fix("garmin_daily_stats.json"), calendarDate="x"), "vary": {"date_fields": ["calendarDate"]}}
    # One entry per request (get_stats and get_user_summary are two requests of one day): day 1 healthy, day 2's
    # second request is a 429, day 3 answers empty, day 4 a 500, day 5 a privacy-protected day, then healthy again.
    daily_err = [{"path_re": r"/usersummary-service/usersummary/daily/.*", "params": {"calendarDate": "*"}, "sequence": [
        ok_day, ok_day, ok_day,
        {"status": 429, "json": {"message": "Too Many Requests"}},
        {"status": 200, "json": {}},
        {"status": 500, "text": "boom"},
        {"status": 200, "json": dict(fix("garmin_daily_stats.json"), calendarDate="x", privacyProtected=True)},
        ok_day,
    ]}]
    cal_err = [{"path": "/calendar-service/year/2026/month/6", "respond": {"status": 429, "json": {"message": "Too Many Requests"}}}]
    scenario("errors", err_routes + err + daily_err + [r for r in daily_routes() if "usersummary" not in r["path_re"]] + profile_routes() + cal_err + calendar_routes() + push_routes())

    # empty days / no data / null bodies
    empty = [dict(list_all, respond={"status": 200, "json": []}), dict(list_page0, respond={"status": 200, "json": []}), list_page1,
             {"path_re": r"/usersummary-service/usersummary/daily/.*", "respond": {"status": 200, "json": {}}},
             {"path_re": r"/wellness-service/wellness/dailySleepData/.*", "respond": {"status": 200, "json": {}}},
             {"path_re": r"/hrv-service/hrv/.*", "respond": {"status": 204}},
             {"path_re": r"/calendar-service/year/\d+/month/\d+", "respond": {"status": 200, "json": {}}},
             {"path": "/userprofile-service/userprofile/user-settings", "respond": {"status": 200, "json": {"userData": {}}}},
             {"path": "/weight-service/weight/dateRange", "respond": {"status": 200, "json": {"dateWeightList": []}}}]
    scenario("empty", profile_routes()[:1] + empty + push_routes())

    # canary: schema drift (renamed/missing fields) and the day with sleep but no stats contract fields
    drift_items = [{k: v for k, v in it.items() if k not in ("averageHR", "elevationGain")} for it in items]
    drift_stats = {"steps": 9000, "calories": 2300, "calendarDate": "x"}
    drift = [dict(list_all, respond={"status": 200, "json": drift_items}), list_page1] + act_routes + [
        {"path_re": r"/usersummary-service/usersummary/daily/.*", "respond": {"status": 200, "json": drift_stats, "vary": {"date_fields": ["calendarDate"]}}},
        {"path_re": r"/wellness-service/wellness/dailySleepData/.*", "respond": {"status": 200, "json": {"sleepSummary": {"x": 1}}}},
        {"path_re": r"/hrv-service/hrv/.*", "respond": {"status": 200, "json": {"hrvSummaryRenamed": {}}}},
        {"path_re": r"/calendar-service/year/\d+/month/\d+", "respond": {"status": 200, "json": {"items": []}}}]
    scenario("drift", profile_routes() + drift + push_routes())

    # weird types: numbers as strings, an object where a list is expected, missing activityType, odd calendar values
    w_items = copy.deepcopy(items[:4])
    w_items[0]["averageHR"] = "151"
    w_items[1].pop("activityType")
    w_items[2]["distance"] = None
    w_items[3]["avgStrideLength"] = "120"
    w = [dict(list_all, respond={"status": 200, "json": w_items}), list_page1] + act_routes
    w_cal = [{"path": "/calendar-service/year/2026/month/5", "respond": {"status": 200, "json": {"calendarItems": [
        {"itemType": "workout", "date": 1782000000000, "workoutId": 31, "title": None, "workoutSteps": [{"stepName": "Warm", "endConditionValue": 600}, {"type": "Run", "endConditionValue": ""}, {}]},
        {"itemType": "race", "startDate": "2026-06-28T09:00:00.0", "id": 77, "eventName": "Odd Race", "raceDistance": 9800, "duration": 2400000, "racePriority": "primary"},
        {"itemType": "race", "date": "not a date", "eventId": 5},
        {"itemType": "RACE", "date": "2026-06-29", "eventId": 6, "title": "Upper", "priority": "fun", "distance": 5200}]}}}]
    scenario("weird", profile_routes() + w + w_cal + [r for r in calendar_routes() if r.get("path") != "/calendar-service/year/2026/month/5"] + daily_routes() + push_routes())

    # push failures
    for fail in ("upload_500", "upload_no_id", "upload_list", "schedule_fail"):
        scenario(f"push_{fail}", profile_routes() + push_routes(fail) + [list_all, list_page1] + act_routes + daily_routes() + calendar_routes())

    # login failures and MFA
    scenario("auth_fail", base, {EMAIL: {"password": PASSWORD, "login_error": "auth"}, MFA_EMAIL: {"password": PASSWORD, "mfa_code": "123456"}})
    scenario("login_429", base, {EMAIL: {"password": PASSWORD, "login_error": "429"}, MFA_EMAIL: {"password": PASSWORD, "mfa_code": "123456"}})
    scenario("login_conn", base, {EMAIL: {"password": PASSWORD, "login_error": "conn"}, MFA_EMAIL: {"password": PASSWORD, "mfa_code": "123456"}})


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    main()
    print("written to", OUT)
