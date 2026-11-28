"""Start the ORIGINAL Python app for recording/replay, isolated from real data.

DB: rust/.record/running_coach.db (reset by reset_db.py). Garmin/AI creds are empty,
so scheduled syncs no-op and nothing touches a real account (ADR-007).
Usage: .venv2/Scripts/python rust/tools/run_original.py   (port from $PORT, default 8000)
"""
import os, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
REC = ROOT / "rust" / ".record"
REC.mkdir(parents=True, exist_ok=True)
# RC_DB_OVERRIDE (set by rust/tools/compare_routes.py) points the original at its own DB copy.
_db = Path(os.environ.get("RC_DB_OVERRIDE") or REC / "running_coach.db")
os.environ.update({
    "DB_PATH": str(_db),
    "GARMIN_TOKEN_DIR": str(_db.parent / "tokens"),
    "AUTH_ENABLED": "false",
    "BIND_HOST": "127.0.0.1",
    "GARMIN_EMAIL": "", "GARMIN_PASSWORD": "",
    "TIMEZONE": "UTC",
})
# Provider keys stay empty so nothing can reach a real account (ADR-007), unless the caller points the
# SDKs at a local stub (rust/tools/ai_stub.py) and says so with RC_AI_STUB=1 (compare_routes --stubs).
if os.environ.get("RC_AI_STUB") != "1":
    os.environ.update({"ANTHROPIC_API_KEY": "", "GEMINI_API_KEY": ""})
sys.path.insert(0, str(ROOT))
os.chdir(ROOT)
import uvicorn  # noqa: E402
from freezegun import freeze_time  # noqa: E402  (dev-only; lives in .venv2, not in requirements)

# The seed DB ends 2026-06-23 (ADR-007): pin the clock there so cases never go stale.
# tick=True keeps time moving from the pinned instant so timeouts/schedulers still work.
PINNED_NOW = os.environ.get("RC_FAKE_NOW", "2026-06-23 18:30:00")
with freeze_time(PINNED_NOW, tick=True, ignore=["uvicorn", "asyncio", "anyio", "watchfiles"]):
    uvicorn.run("app.main:app", host="127.0.0.1", port=int(os.environ.get("PORT", "8000")), log_level="warning")
