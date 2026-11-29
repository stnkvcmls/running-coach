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
    # RC_AUTH_ENABLED=true turns on the Cloudflare Access JWT check (rust/tools/compare_auth.py); CF_ACCESS_* come
    # from the caller's environment.
    "AUTH_ENABLED": os.environ.get("RC_AUTH_ENABLED", "false"),
    "BIND_HOST": "127.0.0.1",
    # RC_GARMIN_EMAIL / RC_GARMIN_PASSWORD / RC_TIMEZONE (rust/tools/compare_scheduler.py): the bootstrap account of the startup backfill
    # and the cron zone; empty / UTC for every other tool.
    "GARMIN_EMAIL": os.environ.get("RC_GARMIN_EMAIL", ""), "GARMIN_PASSWORD": os.environ.get("RC_GARMIN_PASSWORD", ""),
    "TIMEZONE": os.environ.get("RC_TIMEZONE", "UTC"),
})
# Provider keys stay empty so nothing can reach a real account (ADR-007), unless the caller points the
# SDKs at a local stub (rust/tools/ai_stub.py) and says so with RC_AI_STUB=1 (compare_routes --stubs).
if os.environ.get("RC_AI_STUB") != "1":
    os.environ.update({"ANTHROPIC_API_KEY": "", "GEMINI_API_KEY": ""})
sys.path.insert(0, str(ROOT))
os.chdir(ROOT)

# TEST HOOK: RC_CF_JWKS_URL makes app.auth fetch its JWKS from a local stub instead of
# https://{cf_access_team_domain}/cdn-cgi/access/certs. app/auth.py is not edited: `httpx.get` is wrapped so that
# only that one URL is redirected (and proxy environment variables are ignored for it, so a corporate proxy cannot
# intercept 127.0.0.1). Done on the httpx module, not on app.auth: importing the app before freezegun starts makes
# pydantic see the real `datetime` instead of the frozen one (PydanticSchemaGenerationError). The Rust build reads
# the same variable (config.rs `cf_jwks_url_override`).
_jwks_override = os.environ.get("RC_CF_JWKS_URL")
if _jwks_override:
    import httpx as _httpx

    _real_get = _httpx.get

    def _get(url, **kwargs):
        if str(url).endswith("/cdn-cgi/access/certs"):
            return _real_get(_jwks_override, trust_env=False, **kwargs)
        return _real_get(url, **kwargs)

    _httpx.get = _get
# TEST HOOK: RC_FAKE_GARMIN=<scenario.json> puts the recorded-fixture fake Garmin (rust/tools/garmin_fake) under the
# real `garminconnect` library, before `app.garmin_sync` imports `Garmin`; the same fake serves the Rust build's sidecar.
_fake_garmin = bool(os.environ.get("RC_FAKE_GARMIN"))
if _fake_garmin:
    sys.path.insert(0, str(ROOT / "rust" / "tools" / "garmin_fake"))
    import fake_garmin  # noqa: E402

    fake_garmin.install()
import uvicorn  # noqa: E402
from freezegun import freeze_time  # noqa: E402  (dev-only; lives in .venv2, not in requirements)

# The seed DB ends 2026-06-23 (ADR-007): pin the clock there so cases never go stale.
# tick=True keeps time moving from the pinned instant so timeouts/schedulers still work.
PINNED_NOW = os.environ.get("RC_FAKE_NOW", "2026-06-23 18:30:00")
# RC_NO_FREEZE=1 (rust/tools/bench.py --real-clock): no freezegun, which slows the original down and would flatter Rust.
from contextlib import nullcontext  # noqa: E402

with (nullcontext() if os.environ.get("RC_NO_FREEZE") == "1"
      else freeze_time(PINNED_NOW, tick=True, ignore=["uvicorn", "asyncio", "anyio", "watchfiles"])):
    _target = "app.main:app"
    # The Rust file server reproduces the Docker image (Linux): on Windows the original's static files are made to
    # answer like there (rust/tools/linux_static.py), so `compare_routes.py requests/static.txt` can prove the port.
    sys.path.insert(0, str(ROOT / "rust" / "tools"))
    import linux_static  # noqa: E402

    linux_static.use_builtin_mime_types()
    if _fake_garmin or os.name == "nt":  # import under the frozen clock (see above)
        from app.main import app as _app  # noqa: E402

        if _fake_garmin:  # add the test-only /__rc/garmin/call route
            import original_hooks  # noqa: E402

            original_hooks.install_routes(_app)
        if os.name == "nt":
            linux_static.use_linux_paths(_app)
        _target = _app
    uvicorn.run(_target, host="127.0.0.1", port=int(os.environ.get("PORT", "8000")), log_level="warning")
