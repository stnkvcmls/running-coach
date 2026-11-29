"""The requests whose answers the Rust server (lifted, ADR-016) is KNOWN to give differently from the Python original.

Each entry is one line of one of the `rust/tools/requests/*.txt` files, left exactly as it is (the request files are not
edited to hide a difference). `compare_routes.py` reports a difference that matches an entry under "known after lift" and
does not count it; every other difference still fails the run. The reasons are written out in `rust/ROUTES.md`, section
"Lift: inputs that no longer match the original".

    python rust/tools/known_after_lift.py          # print the list
"""
import json
from pathlib import Path

REASONS = {
    "lone-surrogate": (
        "a lone surrogate in the body (json `\\ud800`, raw `ED A0 80`, a lone UTF-16/32 unit). Python parses it and answers a "
        "bare 500 only where the string is stored or echoed (else the normal 200 / 4xx); Rust answers a bare 500 for any "
        "body that holds one (a Rust String cannot)"
    ),
    "infinity": (
        "an infinity in a float field that Python stores: it answers a bare 500 now and for every later read of that row "
        "(the stored value cannot be printed); Rust answers the same bare 500 but stores nothing"
    ),
}

# (request file, method, path, body or None, reason key)
KNOWN = [
    ("coach.txt", "POST", "/api/v1/coach-memory", '{"tag":"ok","note":"x","unused":"\\ud800"}', "lone-surrogate"),
    ("coach.txt", "POST", "/api/v1/coach-memory", '{"tag":1,"note":"\\ud800"}', "lone-surrogate"),
    # lift-probes.json (compare_probes.py): raw requests the line-oriented files cannot express
    ("lift-probes.json", "POST", "/api/v1/garmin-credentials", '{"email":"a\\ud800","password":"x"}', "lone-surrogate"),
    ("lift-probes.json", "POST", "/api/v1/daily-checkin", '{"zzz":"\\ud800"}', "lone-surrogate"),
    ("lift-probes.json", "POST", "/api/v1/threshold-estimate/apply", '{"fields":["\\ud800"]}', "lone-surrogate"),
    ("lift-probes.json", "GET", "/api/v1/athlete-profile", None, "infinity"),
]


def reason(request_file: str, method: str, path: str, body):
    """The reason key when this request of this file is a known difference, else None."""
    for file, m, p, b, why in KNOWN:
        if (file, m, p, b) == (request_file, method, path, body):
            return why
    return None


def explain(why: str) -> str:
    return REASONS[why]


if __name__ == "__main__":
    for file, method, path, body, why in KNOWN:
        print(f"{file}: {method} {path} {body or ''}\n    -> {why}: {REASONS[why]}")
    print(json.dumps({"count": len(KNOWN)}))
