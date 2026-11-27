"""Scratch: like verify_masked.py, but first inject synthetic detail streams into both DBs (after startup
migration) so the stream/aerobic/distance-effort/record code paths see real data."""
import json, random, re, sqlite3, subprocess, sys, tempfile
from pathlib import Path
sys.path.insert(0, "rust/tools")
import compare_routes as cr

FIELD = re.compile(rb'("(?:start|end)":"\d{4}-\d\d-\d\dT)[0-9:.]+"')
mask = lambda r: (r[0], r[1], FIELD.sub(rb'\1<time>"', r[2]))


def inject(db):
    rnd = random.Random(7)
    c = sqlite3.connect(db)
    ids = [r[0] for r in c.execute("select id from activities where started_at >= '2026-01-01' order by id desc limit 400")]
    picks = rnd.sample(ids, 40)
    for n, i in enumerate(picks):
        samples = rnd.choice([900, 2400, 3600, 5400])
        epoch = n % 4 == 1
        dist = 0.0
        rows = []
        base_speed = rnd.uniform(2.5, 4.2)
        hr0 = rnd.uniform(130, 160)
        for k in range(samples):
            sp = max(0.5, base_speed + rnd.uniform(-0.4, 0.4) + (0.5 if (k // 300) % 5 == 4 else 0))
            dist += sp
            hr = hr0 + 20 * k / samples + rnd.uniform(-3, 3)
            el = 100 + 20 * ((k // 120) % 3) + rnd.uniform(-1, 1)
            pw = max(0, 250 * sp / 3.5 + rnd.uniform(-15, 15))
            t = (1700000000000 + k * 1000) if epoch else k
            rows.append({"metrics": [t, round(sp, 3), round(hr, 1), round(el, 1), round(dist, 1), round(pw, 1)]})
        desc = [{"metricsIndex": 0, "key": "directTimestamp" if epoch else "sumElapsedDuration"},
                {"metricsIndex": 1, "key": "directSpeed"}, {"metricsIndex": 2, "key": "directHeartRate"},
                {"metricsIndex": 3, "key": "directElevation"}, {"metricsIndex": 4, "key": "sumDistance"},
                {"metricsIndex": 5, "key": "directPower"}]
        c.execute("update activities set laps_json=?, mean_max_json=NULL, decoupling_pct=NULL, efficiency_factor=NULL where id=?",
                  (json.dumps({"metricDescriptors": desc, "activityDetailMetrics": rows}), i))
        if n % 7 == 3:
            c.execute("update activities set activity_type='treadmill_running' where id=?", (i,))
        if n % 11 == 5:
            c.execute("update activities set activity_type='cycling' where id=?", (i,))
    junk_list = ["not json", "[]", '{"metricDescriptors": 1}',
                 '{"metricDescriptors": [], "activityDetailMetrics": [{"metrics": [1,2]}]}', "{}",
                 '{"metricDescriptors":[{"metricsIndex":0,"key":"directSpeed"}],"activityDetailMetrics":[{"metrics":[3.0]},{"metrics":[4.0]}]}']
    for k, i in enumerate(ids[:6]):
        if i not in picks:
            c.execute("update activities set laps_json=?, mean_max_json=NULL where id=?", (junk_list[k], i))
    c.commit()
    c.close()


reqs = cr.parse_requests(Path(sys.argv[1]))
tmp = Path(tempfile.mkdtemp(prefix="rc_inject_"))
py_db, rs_db = tmp / "py" / "running_coach.db", tmp / "rs" / "running_coach.db"
cr.make_db(py_db)
cr.make_db(rs_db)
pp, rp = cr.free_port(), cr.free_port()
fb = tmp / "fb.log"
py = subprocess.Popen([sys.executable, "rust/tools/run_original.py"], env={**cr.base_env(py_db, pp), "RC_DB_OVERRIDE": str(py_db)}, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
rs = subprocess.Popen([str(cr.ROOT / "rust/app/target/debug/run_original.exe")], env={**cr.base_env(rs_db, rp), "RUST_ANYTHING_FALLBACK_LOG": str(fb), "RC_DB_OVERRIDE": str(rs_db)}, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
try:
    cr.wait_ready(pp, py)
    cr.wait_ready(rp, rs)
    inject(py_db)
    inject(rs_db)
    raw = real = nonempty = 0
    for m, p, b in reqs:
        a = cr.send(pp, m, p, b)
        c = cr.send(rp, m, p, b)
        if len(a[2]) > 200 and ("aerobic" in p or "personal" in p) and b'"points":[]' not in a[2]:
            nonempty += 1
        if a != c:
            raw += 1
            if mask(a) != mask(c):
                real += 1
                print("REAL DIFF", m, p, a[0], c[0], a[2][:300], c[2][:300])
    print(f"raw differences {raw}, after masking start/end time of day: {real}; non-trivial aerobic/PR bodies: {nonempty}")
    print(cr.send(rp, "GET", "/api/v1/aerobic-trends?days=365", None)[2][:400])
finally:
    py.terminate()
    rs.terminate()
