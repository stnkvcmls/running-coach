"""Fixtures for rust/app/src/routes/pyval.rs: what the real json.loads does with text, good and bad.

Output: rust/app/src/routes/pyjson_fixtures.jsonl, one object per line:
  {"in": text, "ok": "<compact dump>"}           parsed (NaN/Infinity spelled as Python's json writes them)
  {"in": text, "ok": null, "surrogate": true}    parsed, but a lone surrogate sits in a string
  {"in": text, "err": [message, pos]}            JSONDecodeError(msg, pos)
  {"in": text, "toolong": true}                  an int literal over the 4300-digit limit (ValueError)
Run: .venv2/Scripts/python rust/tools/gen_pyjson_fixtures.py
"""
import json
import random
from pathlib import Path

BS = chr(92)
OUT = Path(__file__).resolve().parents[1] / "app" / "src" / "routes" / "pyjson_fixtures.jsonl"

SEEDS = [
    '{"tag": "a", "note": "b"}',
    '{"a": [1, 2.5, -0, 1e5, 1E-7, true, false, null, "x"], "b": {"c": {}}}',
    '[]', '{}', '[[[]]]', '"plain"', '1', '-1.5e+3', '0', 'null', 'NaN', 'Infinity', '-Infinity',
    '{"a": NaN, "b": [Infinity, -Infinity]}',
    '{"dup": 1, "other": 2, "dup": 3}',
    '  {"padded" : [ 1 , 2 ] }  ',
    '"' + BS + 'u00e9' + BS + 'ud83d' + BS + 'ude00 ok"',
    '"' + BS + 'ud800"', '"' + BS + 'ud800' + BS + 'u0041"', '"' + BS + 'udc00' + BS + 'ud800"',
    '"esc ' + BS + 'n' + BS + 't' + BS + '"' + BS + BS + BS + '/' + BS + 'b' + BS + 'f' + BS + 'r"',
    '{"é": "日本語 🏃"}',
    '12345678901234567890123456789', '-12345678901234567890', '1.0', '1e400', '-1e400', '0.1', '123456789012345678.0',
    '{"x": 1e16, "y": 1.5e-7, "z": 100.0}',
]
ALPHABET = list('{}[]",:\' \n\t-+.eE01239tfnuNI' + BS + '/xéZ') + ['\u0001', '퟿', '🏃', 'nul', 'true', 'NaN']


def mutate(rng, text):
    kind = rng.randrange(6)
    pos = rng.randrange(len(text) + 1)
    if kind == 0 and text:
        return text[:pos] + text[pos + 1:]
    if kind == 1:
        return text[:pos] + rng.choice(ALPHABET) + text[pos:]
    if kind == 2 and text:
        return text[:pos] + rng.choice(ALPHABET) + text[pos + 1:]
    if kind == 3:
        return text[:pos]
    if kind == 4:
        return text + rng.choice(ALPHABET)
    return text[:pos] + text[pos:][::-1]


def has_surrogate(v):
    if isinstance(v, str):
        return any(0xD800 <= ord(c) <= 0xDFFF for c in v)
    if isinstance(v, list):
        return any(has_surrogate(x) for x in v)
    if isinstance(v, dict):
        return any(has_surrogate(k) or has_surrogate(x) for k, x in v.items())
    return False


def run(text):
    try:
        value = json.loads(text)
    except json.JSONDecodeError as e:
        return {"in": text, "err": [e.msg, e.pos]}
    except ValueError:
        return {"in": text, "toolong": True}
    if has_surrogate(value):
        return {"in": text, "ok": None, "surrogate": True}
    return {"in": text, "ok": json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=True)}


def main():
    rng = random.Random(20260623)
    cases = list(SEEDS) + ["1" * 4301, "-" + "1" * 4301, "[" + "1" * 4300 + "]"]
    while len(cases) < 4000:
        text = rng.choice(SEEDS)
        for _ in range(rng.randrange(1, 4)):
            text = mutate(rng, text)
        cases.append(text)
    with OUT.open("w", encoding="utf-8", newline="\n") as f:
        for text in cases:
            f.write(json.dumps(run(text), ensure_ascii=True) + "\n")
    print(f"{len(cases)} cases -> {OUT}")


main()
