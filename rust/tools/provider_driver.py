"""Drive the ORIGINAL provider code (app/coach/providers.py, app/coach/chat.py) for one scenario and print
what it returned as one JSON line. The Rust twin is the ignored test `coach::chat::tests::drive`
(`cargo test drive -- --ignored --nocapture` with RC_PROVIDER_SCENARIO set); `rust/tools/provider_proof.py`
runs both against their own `ai_stub.py` and diffs the printed results and the stub logs.

Usage: provider_driver.py '<scenario json>'   (env: ANTHROPIC_API_KEY, GEMINI_API_KEY, ANTHROPIC_BASE_URL,
GOOGLE_GEMINI_BASE_URL point at the stub)

Scenario: {"fn": "call_claude" | "call_gemini" | "call_ai" | "stream_claude" | "stream_gemini",
           "provider": "claude" | "gemini"   (call_ai only), "model": "...", "context": "...", "trigger": "...",
           "system_prompt": null | "...", "history": [{"role","content"}], "system": "..."}

Result: {"ok": [...]} | {"err": "transient"|"fatal"|"other", "msg": "..."} for call_*;
        {"events": [...], "err": null | {...}} for stream_*; always plus "sleeps": [seconds requested].
"""
import json
import os
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))
os.chdir(ROOT)

sys.stdout.reconfigure(encoding="utf-8")
SLEEPS = []
time.sleep = lambda s: SLEEPS.append(round(float(s), 3))  # recorded, not slept: SDK and app backoff alike


def classify(exc):
    from app.coach.providers import AIFatalError, AITransientError

    if isinstance(exc, AITransientError):
        return "transient"
    if isinstance(exc, AIFatalError):
        return "fatal"
    return "other"


def fake_dispatch(db, user_id, tool_name, tool_input):
    """Stands in for the DB-bound `_dispatch_chat_tool`; the Rust test implements the same function."""
    action = None
    if tool_name != "explain_workout":
        action = {"type": tool_name, "status": "fake", "job_id": 7, "summary": f"did {tool_name}"}
    return {"status": "fake", "name": tool_name, "input": tool_input}, action


def main():
    sc = json.loads(sys.argv[1])
    fn = sc["fn"]
    out = {}
    from app import ai_coach
    from app.coach import chat, providers

    chat._dispatch_chat_tool = fake_dispatch
    try:
        if fn in ("call_claude", "call_gemini"):
            f = providers._call_claude if fn == "call_claude" else providers._call_gemini
            out["ok"] = list(f(sc["context"], sc["trigger"], sc["model"], sc.get("system_prompt")))
        elif fn == "call_ai":
            ai_coach._get_ai_config = lambda db, uid: (sc["provider"], sc["model"])
            out["ok"] = list(providers._call_ai(None, sc["context"], sc["trigger"], 1, sc.get("system_prompt")))
        elif fn == "system_prompt":
            from app.coach.context import SYSTEM_PROMPT

            out["ok"] = [SYSTEM_PROMPT]
        elif fn == "chat_tail":
            from app.coach.context import SYSTEM_PROMPT

            out["ok"] = [chat.CHAT_SYSTEM_PROMPT[len(SYSTEM_PROMPT):]]
        elif fn in ("stream_claude", "stream_gemini"):
            f = chat._stream_claude if fn == "stream_claude" else chat._stream_gemini
            events, err = [], None
            try:
                for ev in f(sc["history"], sc["system"], sc["model"], None, 1):
                    events.append(ev)
            except Exception as exc:  # the route turns this into an SSE error event
                err = {"err": classify(exc), "msg": str(exc)}
            out["events"] = events
            out["err"] = err
        else:
            raise SystemExit(f"unknown fn {fn}")
    except Exception as exc:
        out["err"] = classify(exc)
        out["msg"] = str(exc)
    out["sleeps"] = SLEEPS
    print(json.dumps(out, ensure_ascii=False))


main()
