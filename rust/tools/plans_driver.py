"""Drive the ORIGINAL plan code (app/coach/plans.py) for one scenario and print what it returned as one JSON line.

The Rust twin is the ignored test `coach::plans::tests::drive` (`cargo test drive -- --ignored --nocapture` with
RC_PLANS_SCENARIO set); `rust/tools/plans_proof.py` runs both against their own DB copy and their own `ai_stub.py`,
then diffs the printed results, the stub logs and every table of the two databases.

Usage: plans_driver.py '<scenario json>'
Environment: DB_PATH (the throwaway DB copy), ANTHROPIC_API_KEY / GEMINI_API_KEY / ANTHROPIC_BASE_URL /
GOOGLE_GEMINI_BASE_URL (the stub), TIMEZONE. The clock is frozen at scenario["now"] (freezegun, tick=False; the Rust
twin reads the same instant from RC_FAKE_NOW with RC_FAKE_NOW_FROZEN=1), so every stored timestamp is comparable.

Scenario: {"fn": "generate" | "weekly_review" | "briefing" | "realign" | "prompts",
           "now": "YYYY-MM-DD HH:MM:SS", "reference_date": null | "YYYY-MM-DD", "user_id": 1, "note": null | "...",
           "plan_day_id": 1 (briefing)}

Result: {"ok": <value>} | {"err": "transient"|"fatal"|"other", "type": <exception class>, "msg": str(exc)};
always plus "sleeps": [seconds requested through time.sleep].
"""
import json
import os
import sys
import time
from datetime import date, datetime
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))
os.chdir(ROOT)
sys.stdout.reconfigure(encoding="utf-8")

SLEEPS = []
_real_sleep = time.sleep
time.sleep = lambda s: SLEEPS.append(round(float(s), 3))  # recorded, not slept: SDK and app backoff alike


def classify(exc):
    from app.coach.providers import AIFatalError, AITransientError

    if isinstance(exc, AITransientError):
        return "transient"
    if isinstance(exc, AIFatalError):
        return "fatal"
    return "other"


def jsonable(v):
    if isinstance(v, (date, datetime)):
        return v.isoformat()
    if isinstance(v, dict):
        return {k: jsonable(x) for k, x in v.items()}
    if isinstance(v, (list, tuple)):
        return [jsonable(x) for x in v]
    return v


def main():
    sc = json.loads(sys.argv[1])
    from freezegun import freeze_time

    out = {}
    with freeze_time(sc.get("now", "2026-06-23 18:30:00"), tick=False,
                     ignore=["uvicorn", "asyncio", "anyio", "watchfiles", "httpx", "httpcore", "anthropic", "google"]):
        from app import ai_coach
        from app.coach import plans

        ref = date.fromisoformat(sc["reference_date"]) if sc.get("reference_date") else None
        uid = sc.get("user_id", 1)
        try:
            fn = sc["fn"]
            if fn == "generate":
                plan = ai_coach.generate_training_plan(reference_date=ref, user_id=uid, note=sc.get("note"))
                out["ok"] = plan.id
            elif fn == "weekly_review":
                ai_coach.weekly_review(user_id=uid)
                out["ok"] = None
            elif fn == "briefing":
                ai_coach.generate_briefing(sc["plan_day_id"])
                out["ok"] = None
            elif fn == "realign":
                with ai_coach.db_session() as db:
                    out["ok"] = jsonable(ai_coach.detect_plan_realignment(db, ref or date.today(), user_id=uid))
            elif fn == "prompts":
                out["ok"] = {
                    "system": plans._PLAN_SYSTEM_PROMPT,
                    "tool": plans._PLAN_TOOL_SCHEMA,
                    "briefing": plans._BRIEFING_SYSTEM_PROMPT,
                    "max_tokens": plans._PLAN_MAX_TOKENS,
                }
            else:
                raise SystemExit(f"unknown fn {fn}")
        except Exception as exc:
            out["err"] = classify(exc)
            out["type"] = type(exc).__name__
            out["msg"] = str(exc)
    out["sleeps"] = SLEEPS
    print(json.dumps(out, ensure_ascii=False))


main()
