"""Realistic inputs for pacing-rs: generate_pacing_strategy takes only scalars, so the
generated junk the recorder invents mostly just throws. Deterministic (fixed seed)."""
import itertools, json, random
from pathlib import Path

rng = random.Random(42)
distances = [1000, 1000.0, 5000, 5000.0, 10000, 15000.0, 21097.5, 42195, 42195.0, 50000, 1609.344,
             1609.9, 800.4, 999.9, 1000.4, 1000.6, 2500.5, 100000, 0.4, 0.5, 1e-9, 1e7]
times = [600, 1200.5, 1500, 3600, 5400.25, 7200, 12600.3, 15000, 30000.0, 0.001, 1e6]
strategies = ["even", "negative_split"]
units = ["km", "mile"]
temps = [None, -5, 0, 5, 10, 10.0, 15.5, 20, 25, 30, 35, 38.5, 45]
dews = [None, -2, 5, 10, 15, 18, 20, 24.5]
rows = []
for d, t in itertools.product(distances, times):
    s, u = rng.choice(strategies), rng.choice(units)
    kw = {"strategy": s, "split_unit": u}
    if rng.random() < 0.5:
        kw["expected_temp_c"] = rng.choice(temps)
    if rng.random() < 0.4:
        kw["expected_dew_point_c"] = rng.choice(dews)
    if rng.random() < 0.3:
        kw["predicted_time_sec"] = rng.choice([None, 3000, 3000.5, 12000.0])
    if rng.random() < 0.3:
        kw["source"] = rng.choice(["goal", "predicted", "custom"])
    rows.append({"fn": "generate_pacing_strategy", "args": [d, t], "kwargs": kw})
# every strategy x unit x weather corner on a marathon and a 10k
for s, u, te, dp in itertools.product(strategies, units, temps, dews):
    rows.append({"fn": "generate_pacing_strategy", "args": [42195, 12600],
                 "kwargs": {"strategy": s, "split_unit": u, "expected_temp_c": te, "expected_dew_point_c": dp}})
# error paths and odd-but-legal arguments. NOT included: an explicit split_unit=None (the original
# passes it through to the result). The bindings cannot tell an explicit None from an omitted
# argument (see RULES.md), and every real caller passes a str.
for args, kw in [([0, 100], {}), ([-1, 100], {}), ([100, 0], {}), ([100, -5], {}), ([5000, 1200], {"strategy": "fast"}),
                 ([5000, 1200], {"strategy": ""}), ([5000, 1200], {"strategy": None}), ([5000, 1200], {"split_unit": "miles"}),
                 ([5000, 1200], {"split_unit": "Mile"}),
                 ([5000, 1200], {"expected_temp_c": 1e9}), ([5000, 1200], {"expected_temp_c": -1e9, "expected_dew_point_c": 1e9}),
                 ([5000, 1200], {"expected_temp_c": 22, "expected_dew_point_c": None})]:
    rows.append({"fn": "generate_pacing_strategy", "args": args, "kwargs": kw})
out = Path(__file__).with_name("pacing-inputs.jsonl")
out.write_text("\n".join(json.dumps(r) for r in rows) + "\n", encoding="utf-8")
print(len(rows), "inputs ->", out)
