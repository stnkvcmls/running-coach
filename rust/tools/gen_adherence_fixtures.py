"""Differential fixtures for adherence-rs's real formatter.

The recording harness cannot rebuild a Pydantic model (only dataclasses), so every recorded
call to format_adherence_context sees a plain dict and raises. To still prove the formatting
logic, run the ORIGINAL on real WorkoutAdherence objects and store (encoded input, expected text).
Deterministic. Run with the project's Python: .venv2/Scripts/python.exe rust/tools/gen_adherence_fixtures.py
"""
import itertools, json, os, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))
os.environ.setdefault("DB_PATH", str(ROOT / "rust" / ".record" / "running_coach.db"))
from app.adherence import format_adherence_context  # noqa: E402
from app.schemas import IntervalAdherence, WorkoutAdherence  # noqa: E402


def enc(v):
    if isinstance(v, bool) or v is None or isinstance(v, (int, str)):
        return v
    if isinstance(v, float):
        return {"$float": float.__repr__(v)} if v.is_integer() else v
    if isinstance(v, list):
        return [enc(x) for x in v]
    return {"$object": type(v).__name__, "attrs": {k: enc(x) for k, x in vars(v).items()}}


floats = [None, 0.0, 100.0, 2000.0, 7200.5, 12345.678, 999.5, 0.5]
rest = [None, 0.0, 160.0, 749.5, 0.4]
pct = [None, 100.0, 87.5, 0.0, 99.5]
delta = [None, 0.0, 5.0, -2.0, 0.4, -0.6, 12.5, 0.5, 1.5]
paces = [None, "", "4:30/km", "5:02/km"]
cases = []
for i, (p, a, r, pc, d) in enumerate(itertools.product(floats, floats, rest, pct, delta)):
    if i % 29:  # deterministic thinning to ~ a few hundred
        continue
    pp, ap = paces[i % 4], paces[(i // 4) % 4]
    cases.append(WorkoutAdherence(planned_distance_m=p, actual_distance_m=a, actual_rest_distance_m=r,
                                  distance_pct=pc, pace_delta_sec_per_km=d, planned_pace_display=pp,
                                  actual_pace_display=ap, planned_intervals=(None, 0, 6)[i % 3],
                                  actual_laps=(None, 5, 12)[(i // 3) % 3], adherence_score=[0.0, 55.5, 87.4, 100.0, 62.5][i % 5],
                                  summary=f"summary {i} é — ok"))
ivs = [
    IntervalAdherence(step_order=1, label="Warmup", step_type="warmup", matched=True),
    IntervalAdherence(step_order=2, label="Interval 1", step_type="interval", actual_distance_m=1000.0, actual_pace_display="4:10/km", pace_delta_sec_per_km=3.0),
    IntervalAdherence(step_order=3, label="Recovery 1", step_type="rest", matched=False),
    IntervalAdherence(step_order=4, label="Interval 2", step_type="interval", actual_distance_m=999.5, pace_delta_sec_per_km=-4.4),
    IntervalAdherence(step_order=5, label="Cooldown", step_type="cooldown", actual_pace_display="6:00/km", pace_delta_sec_per_km=0.0),
    IntervalAdherence(step_order=6, label="Odd", step_type="interval", actual_distance_m=0.0, pace_delta_sec_per_km=0.5),
]
for n in (0, 1, 2, 4, 6):
    cases.append(WorkoutAdherence(planned_distance_m=6000.0, actual_distance_m=5900.0, distance_pct=98.0,
                                  adherence_score=90.0, summary="intervals", intervals=ivs[:n] if n else []))
cases.append(WorkoutAdherence(adherence_score=1.0, summary="empty", intervals=None))
out = [{"input": enc(c), "expected": format_adherence_context(c)} for c in cases]
dest = ROOT / "rust" / "adherence-rs" / "fixtures" / "format_adherence.json"
dest.write_text(json.dumps(out, ensure_ascii=True), encoding="utf-8")
print(len(out), "fixtures ->", dest)
