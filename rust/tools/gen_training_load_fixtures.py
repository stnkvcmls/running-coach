"""Differential fixtures for training-load-rs's real formatters.

The recording harness cannot rebuild a Pydantic model (only dataclasses), so every recorded
call to format_training_load_context / format_readiness_context sees a plain dict and raises.
To still prove the formatting logic, run the ORIGINAL on real TrainingLoadPoint /
TrainingReadiness objects and store (encoded input, expected text).
Deterministic. Run with the project's Python: .venv2/Scripts/python.exe rust/tools/gen_training_load_fixtures.py
"""
import itertools
import json
import math
import os
import sys
from datetime import date
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))
os.environ.setdefault("DB_PATH", str(ROOT / "rust" / ".record" / "running_coach.db"))
from app.schemas import TrainingLoadPoint, TrainingReadiness  # noqa: E402
from app.training_load import format_readiness_context, format_training_load_context  # noqa: E402


def enc(v):
    if isinstance(v, bool) or v is None or isinstance(v, (int, str)):
        return v
    if isinstance(v, float):
        if math.isnan(v):
            return {"$num": "NaN"}
        if math.isinf(v):
            return {"$num": "Infinity" if v > 0 else "-Infinity"}
        if v == 0 and math.copysign(1, v) < 0:
            return {"$num": "-0"}
        return {"$float": float.__repr__(v)} if v.is_integer() else v
    if isinstance(v, date):
        return v.isoformat()
    if isinstance(v, list):
        return [enc(x) for x in v]
    if isinstance(v, dict):
        return {k: enc(x) for k, x in v.items()}
    return {"$object": type(v).__name__, "attrs": {k: enc(x) for k, x in vars(v).items()}}


cases = []

# ---- TrainingLoadPoint ------------------------------------------------------------------------
ctls = [0.0, 0.5, 1.5, 2.5, 42.4, 63.5, 100.0, 1234.56]
tsbs = [-100.0, -30.01, -30.0, -29.9, -10.01, -10.0, -0.5, -0.0, 0.0, 0.4, 0.5, 1.5, 2.5, 5.0, 5.01,
        15.0, 15.01, 30.0, float("nan"), float("inf"), float("-inf")]
acwrs = [None, 0.0, 0.79, 0.8, 0.805, 1.0, 1.295, 1.3, 1.31, 1.5, 1.51, 2.0, 12.345, float("nan"), float("inf")]
ramps = [None, 0.0, -0.0, 3.25, -4.5, 7.05, 10.0, 12.34, -0.04]
risks = [None, "", "low", "moderate", "high"]
for i, (c, t, a) in enumerate(itertools.product(ctls, tsbs, acwrs)):
    if i % 7:
        continue
    r7, r28 = ramps[i % len(ramps)], ramps[(i // 7) % len(ramps)]
    cases.append(TrainingLoadPoint(
        date=date(2026, 1, 1 + i % 28), tss=float(i % 150), ctl=c, atl=c - t, tsb=t, acwr=a,
        ramp_rate_7d=r7, ramp_rate_28d=r28, injury_risk=risks[i % len(risks)],
        sport_breakdown=None if i % 2 else {"run": 62.0, "ride": 18.5}))
# Every injury-risk value against every ACWR zone, plus the combined tail lines.
for a, rk in itertools.product(acwrs, risks):
    cases.append(TrainingLoadPoint(date=date(2026, 2, 1), tss=50.0, ctl=40.0, atl=44.0, tsb=-4.0, acwr=a,
                                   ramp_rate_7d=1.0, ramp_rate_28d=None, injury_risk=rk))
cases.append(TrainingLoadPoint(date=date(2026, 3, 1), tss=0.0, ctl=0.0, atl=0.0, tsb=0.0))

out = [{"fn": "load", "input": enc(c), "expected": format_training_load_context(c)} for c in cases]
n_load = len(out)

# ---- TrainingReadiness ------------------------------------------------------------------------
comps = [None, 0, 1, 49, 50, 77, 100]
reasons_opts = [[], ["Short or poor sleep last night."],
                ["Short or poor sleep last night.", "Recent training load is high."]]
for i, (sl, rc, ft, rh, hv, sj) in enumerate(itertools.product(comps, comps, comps, [None, 60], [None, 85], [None, 20])):
    if i % 7:
        continue
    score = (i * 13) % 101
    cases.append(TrainingReadiness(
        score=score, label=["Low", "Fair", "Good", "Very Good", "Excellent"][i % 5],
        verdict="train", verdict_label=["Train as planned", "Ease off today", "Rest or go very easy"][i % 3],
        reasons=reasons_opts[i % 3], sleep_component=sl, recovery_component=rc, fatigue_component=ft,
        rhr_component=rh, hrv_component=hv, subjective_component=sj))
cases.append(TrainingReadiness(score=0, label="Low"))
cases.append(TrainingReadiness(score=100, label="Excellent", reasons=["é — ünïcode"], sleep_component=0))

for c in cases[n_load:]:
    out.append({"fn": "readiness", "input": enc(c), "expected": format_readiness_context(c)})

dest = ROOT / "rust" / "training-load-rs" / "fixtures" / "formatters.json"
dest.parent.mkdir(exist_ok=True)
dest.write_text(json.dumps(out, ensure_ascii=True), encoding="utf-8")
print(n_load, "load +", len(out) - n_load, "readiness fixtures ->", dest)
