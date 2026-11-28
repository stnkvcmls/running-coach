"""The `gps` fake-Garmin scenario: answers for the on-demand GPS re-fetch of `GET /activities/{id}`
(`routers/activities.py:98`, `get_activity_details(garmin_id, maxchart=10000, maxpoly=10000)`).

Written next to this file (scenarios/gps.json + payloads/gps/*.json); the existing scenarios are not touched.
Run from the repo root:  .venv2/Scripts/python.exe rust/tools/garmin_fake/gen_gps.py
Details documents come from the stored streams of a `perf/perf.db` activity, with GPS columns added.
Garmin activity id -> answer:
  9100000001  streams with GPS (120 samples)           9100000008  1000 samples, GPS, gaps in the metric columns
  9100000002  streams without GPS columns (treadmill)    9100000009  GPS columns holding strings
  9100000003  404                                        9100000010  200 with a body that is not JSON
  9100000004  500                                        9100000011  a JSON list
  9100000005  {}                                         9100000012  GPS + non-ASCII key + extreme floats
  9100000006  429                                        9100000013  GPS columns present, every value null
  9100000007  GPS, answered only the 2nd time (sequence: first 500)
  anything else: the fake's 404.
"""
import copy
import json
import sqlite3
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import gen_scenarios as g  # noqa: E402


def base_details():
    con = sqlite3.connect(g.ROOT / "perf" / "perf.db")
    row = con.execute("select laps_json from activities where laps_json is not null order by id desc limit 1").fetchone()
    return json.loads(row[0])


def with_gps(doc, samples=None, nulls=False, strings=False, extra_key=None, extreme=False):
    d = copy.deepcopy(doc)
    n = len(d["metricDescriptors"])
    d["metricDescriptors"] += [{"key": "directLatitude", "metricsIndex": n}, {"key": "directLongitude", "metricsIndex": n + 1}]
    if extra_key:
        d["metricDescriptors"].append({"key": extra_key, "metricsIndex": n + 2})
    metrics = d["activityDetailMetrics"]
    if samples:
        metrics = [copy.deepcopy(metrics[i % len(metrics)]) for i in range(samples)]
    for i, m in enumerate(metrics):
        row = m["metrics"]
        lat, lng = 47.0 + i * 0.00011, 8.0 + i * 0.00017
        if nulls:
            row += [None, None]
        elif strings:
            row += [str(lat), str(lng)]
        else:
            row += [round(lat, 6), round(lng, 6)]
        if extra_key:
            row.append(0.1 + 0.2 if i % 2 else 1e22 if i % 3 == 0 else 1.5e-7)
        if samples and i % 7 == 3:
            row[0] = None  # gap in the heart-rate column
        if samples and i % 11 == 5:
            row[2] = 0  # a standstill
    d["activityDetailMetrics"] = metrics
    return d


def main():
    doc = base_details()
    no_gps = copy.deepcopy(doc)
    docs = {
        1: with_gps(doc),
        2: no_gps,
        7: with_gps(doc),
        8: with_gps(doc, samples=1000),
        9: with_gps(doc, strings=True),
        12: with_gps(doc, extra_key="ünï-metric", extreme=True),
        13: with_gps(doc, nulls=True),
    }
    routes = []

    def det(gid, respond):
        routes.append({"method": "GET", "path": f"/activity-service/activity/{9100000000 + gid}/details",
                       "respond": respond})

    def file(gid):
        return {"status": 200, "json": {"$file": g.write(f"payloads/gps/{gid}.json", docs[gid])}}

    det(1, file(1))
    det(2, file(2))
    det(3, {"status": 404, "json": {"message": "Activity not found"}})
    det(4, {"status": 500, "json": {"message": "Internal Server Error"}})
    det(5, {"status": 200, "json": {}})
    det(6, {"status": 429, "json": {"message": "Too Many Requests"}})
    routes.append({"method": "GET", "path": "/activity-service/activity/9100000007/details",
                   "sequence": [{"status": 500, "json": {"message": "boom"}}, file(7)]})
    det(8, file(8))
    det(9, file(9))
    det(10, {"status": 200, "text": "<html>maintenance</html>"})
    det(11, {"status": 200, "json": [1, 2]})
    det(12, file(12))
    det(13, file(13))
    det(14, file(1))  # an activity that already has streams without GPS
    g.scenario("gps", g.profile_routes() + routes)


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8")
    main()
    print("written to", g.OUT)
