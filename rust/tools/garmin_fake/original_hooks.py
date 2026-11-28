"""TEST-ONLY routes mounted on the original app by `rust/tools/run_original.py` when `RC_FAKE_GARMIN` is set.

`POST /__rc/garmin/call {"fn": NAME, "kwargs": {...}}` runs one sync function of `app/garmin_sync.py` / `app/main.py`
synchronously and answers `{"ok": true, "result": ...}` or `{"ok": false, "error": {"type", "message"}}`. The Rust
build serves the same route with the same shapes (`routes/garmin.rs`, env `RC_GARMIN_TEST_HOOKS=1`), so
`rust/tools/compare_garmin.py` can compare function-level behaviour (explicit dates, backfills, cooldown state)
without waiting for the scheduler. App code is not edited: the route is prepended to the router from outside.
"""
from datetime import date


def _user(user_id):
    if user_id is None:
        return None
    from app.database import db_session
    from app.models import User

    with db_session() as db:
        user = db.query(User).filter(User.id == user_id).first()
        if user is not None:
            db.expunge(user)
        return user


def _call(fn: str, kw: dict):
    from app import garmin_sync as gs
    from app import main as m

    uid = kw.get("user_id")
    if fn == "sync_activities":
        # only the count: the returned ORM objects may be detached after a failed sync (their attributes unreadable)
        return {"count": len(gs.sync_activities(_user(uid)))}
    if fn == "sync_daily_summary":
        d = date.fromisoformat(kw["date"]) if kw.get("date") else None
        s = gs.sync_daily_summary(d, _user(uid))
        return {"date": s.date.isoformat() if s else None}
    if fn == "sync_athlete_profile":
        p = gs.sync_athlete_profile(_user(uid))
        return {"synced": p is not None}
    if fn == "sync_calendar":
        return {"count": gs.sync_calendar(_user(uid))}
    if fn == "backfill_activities":
        gs.backfill_activities()
        return None
    if fn == "backfill_daily_summaries":
        gs.backfill_daily_summaries()
        return None
    if fn == "run_activity_sync_for_user":
        m.run_activity_sync_for_user(uid, kw.get("include_calendar", True))
        return None
    if fn == "run_daily_sync_for_user":
        m.run_daily_sync_for_user(uid)
        return None
    if fn == "authenticate_or_flag":
        return {"authenticated": m._authenticate_or_flag(_user(uid))}
    if fn == "canary":
        return gs.get_canary_status()
    if fn == "cooldown":
        return {"in_cooldown": m._garmin_in_cooldown(uid), "step": m._garmin_cooldown_step.get(uid, 0)}
    if fn == "start_cooldown":
        return {"delay": m._start_garmin_cooldown(uid)}
    if fn == "clear_cooldown":
        m._clear_garmin_cooldown(uid)
        return None
    if fn == "iter_garmin_users":
        return {"ids": [u.id for u in m._iter_garmin_users()]}
    raise ValueError(f"unknown hook function {fn!r}")


def install_routes(app) -> None:
    from fastapi import Body
    from fastapi.routing import APIRoute

    def hook(body: dict = Body(...)):
        try:
            return {"ok": True, "result": _call(body["fn"], body.get("kwargs") or {})}
        except Exception as exc:  # the type and text are part of what is compared
            return {"ok": False, "error": {"type": type(exc).__name__, "message": str(exc)}}

    app.router.routes.insert(0, APIRoute("/__rc/garmin/call", hook, methods=["POST"]))
