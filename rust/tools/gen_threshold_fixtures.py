"""Differential fixtures for threshold-rs's real apply/format logic.

The recording harness hands the ORM `AthleteProfile` to the original as a plain dict, so every
recorded call fails on the profile before the interesting logic runs. To still prove it, run the
ORIGINAL on real ThresholdEstimate dataclasses and real AthleteProfile objects and store the
encoded inputs with what the original returned and wrote.
Deterministic. Run with: .venv2/Scripts/python.exe rust/tools/gen_threshold_fixtures.py
"""
import itertools, json, math, os, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))
os.environ.setdefault("DB_PATH", str(ROOT / "rust" / ".record" / "running_coach.db"))
from app.models import AthleteProfile  # noqa: E402
from app.threshold import (  # noqa: E402
    FieldEstimate, ThresholdEstimate, apply_estimate_to_profile, format_threshold_estimate_context,
)

ATTRS = ("threshold_power", "threshold_pace_min_km", "threshold_hr", "max_hr")


def enc(v):
    if isinstance(v, float):
        if math.isnan(v):
            return {"$num": "NaN"}
        if math.isinf(v):
            return {"$num": "Infinity" if v > 0 else "-Infinity"}
        if v == 0.0 and math.copysign(1.0, v) < 0:
            return {"$num": "-0"}
        return v
    if isinstance(v, (list, tuple)):
        return [enc(x) for x in v]
    if hasattr(v, "__dataclass_fields__"):
        return {"$object": type(v).__name__, "attrs": {k: enc(x) for k, x in vars(v).items()}}
    return v


cps = [None, 0.0, 249.5, 250.5, 312.7, 100000.0]
paces = [None, 4.5, 4.0083, 4.9999, 5.0 + 0.5 / 60, 3.999999, 0.0, 6.2499, 5.4167, 12.0, -0.0]
hrs = [None, 166.0, 0.5, 170.49999, 171.5, 0.0]
maxes = [None, 185.0, 189.5, 190.5]
wps = [None, 15000.0, 3000.5, 0.0, 40000.5]
confs = ["high", "medium", "low", None]
fieldsets = [None, None, [], ["max_hr"], ["threshold_power", "threshold_hr"], ["threshold_pace_min_km", "nope"]]
profiles = [
    {},
    {"threshold_power": 260},
    {"threshold_pace_min_km": 4.4},
    {"threshold_hr": 168, "max_hr": 190},
    {"threshold_power": 0, "threshold_pace_min_km": 0.0, "threshold_hr": 0, "max_hr": 0},
    {"threshold_power": 260, "threshold_pace_min_km": 4.4, "threshold_hr": 168, "max_hr": 190},
]


def fe(value, i, sample):
    return FieldEstimate(value=value, method="m", confidence=confs[i % 4], sample_size=sample,
                         note=None if i % 2 else "n")


out = []
for i, (cp, pace, hr, mx, wp) in enumerate(itertools.product(cps, paces, hrs, maxes, wps)):
    if i % 11:
        continue
    est = ThresholdEstimate(critical_power=fe(cp, i, 3), w_prime=wp,
                            threshold_pace_min_km=fe(pace, i + 1, 2),
                            threshold_hr=fe(hr, i + 2, 0), max_hr=fe(mx, i + 3, 5),
                            lookback_days=90, activities_analyzed=i % 17)
    pv = profiles[(i // 11) % len(profiles)]
    fields = fieldsets[(i // 7) % len(fieldsets)]
    profile = AthleteProfile(**pv)
    text = format_threshold_estimate_context(est, profile)
    applied = apply_estimate_to_profile(profile, est, fields)
    out.append({
        "estimate": enc(est),
        "profile": {"$object": "AthleteProfile", "attrs": {a: pv.get(a) for a in ATTRS}},
        "fields": fields,
        "format": text,
        "format_none": format_threshold_estimate_context(est, None),
        "applied": applied,
        "after": {a: enc(getattr(profile, a)) for a in applied},
    })
dest = ROOT / "rust" / "threshold-rs" / "fixtures" / "threshold.json"
dest.parent.mkdir(exist_ok=True)
dest.write_text(json.dumps(out, ensure_ascii=True), encoding="utf-8")
print(len(out), "fixtures ->", dest)
