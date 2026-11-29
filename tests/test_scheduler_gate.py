"""The `RC_PYTHON_SCHEDULER` / `RC_PYTHON_JOBS` gates of `lifespan()` (rust/DECISIONS.md ADR-012, ADR-013).

Default (both on): exactly the jobs, bootstrap seeding and backfill thread `lifespan()` always started. With the Rust front door
owning a group, Python must not register or start anything of it.
"""
import asyncio
from unittest.mock import MagicMock

import app.main as main

ALL_JOBS = {"activity_sync", "calendar_sync", "daily_sync", "weekly_review", "plan_generation", "ai_job_worker", "ai_job_reaper"}
SCHEDULER_JOBS = {"activity_sync", "calendar_sync", "daily_sync", "weekly_review", "plan_generation"}
WORKER_JOBS = {"ai_job_worker", "ai_job_reaper"}


def _run_lifespan(monkeypatch, *, python_scheduler: bool, python_jobs: bool, with_garmin_env: bool = True):
    scheduler = MagicMock()
    monkeypatch.setattr(main, "scheduler", scheduler)
    monkeypatch.setattr(main, "_PYTHON_SCHEDULER", python_scheduler)
    monkeypatch.setattr(main, "_PYTHON_JOBS", python_jobs)
    monkeypatch.setattr(main, "_check_security_config", lambda: None)
    monkeypatch.setattr(main, "init_db", lambda: None)
    monkeypatch.setattr(main.os, "makedirs", lambda *a, **k: None)
    monkeypatch.setattr(main.settings, "garmin_email", "a@example.test" if with_garmin_env else "")
    monkeypatch.setattr(main.settings, "garmin_password", "pw" if with_garmin_env else "")
    seed, reap, thread = MagicMock(), MagicMock(), MagicMock()
    import app.ai_coach
    import app.garmin_sync

    monkeypatch.setattr(app.garmin_sync, "seed_bootstrap_user", seed)
    monkeypatch.setattr(app.ai_coach, "reap_stuck_jobs", reap)
    monkeypatch.setattr(main.threading, "Thread", thread)

    async def go():
        async with main.lifespan(main.app):
            pass

    asyncio.run(go())
    ids = {call.kwargs["id"] for call in scheduler.add_job.call_args_list}
    return ids, seed.called, reap.called, thread.called, scheduler


def test_default_keeps_everything_in_python(monkeypatch):
    ids, seeded, reaped, backfill, scheduler = _run_lifespan(monkeypatch, python_scheduler=True, python_jobs=True)
    assert ids == ALL_JOBS
    assert seeded and reaped and backfill
    scheduler.start.assert_called_once()


def test_rust_owns_the_scheduler_jobs(monkeypatch):
    ids, seeded, reaped, backfill, scheduler = _run_lifespan(monkeypatch, python_scheduler=False, python_jobs=True)
    assert ids == WORKER_JOBS
    assert not seeded and not backfill, "seed_bootstrap_user and the startup backfill belong to the Rust scheduler"
    assert reaped, "the startup reap follows RC_PYTHON_JOBS, not RC_PYTHON_SCHEDULER"
    scheduler.start.assert_called_once()


def test_rust_owns_the_job_worker(monkeypatch):
    ids, seeded, reaped, backfill, _ = _run_lifespan(monkeypatch, python_scheduler=True, python_jobs=False)
    assert ids == SCHEDULER_JOBS
    assert seeded and backfill
    assert not reaped


def test_rust_owns_everything(monkeypatch):
    ids, seeded, reaped, backfill, _ = _run_lifespan(monkeypatch, python_scheduler=False, python_jobs=False)
    assert ids == set()
    assert not seeded and not reaped and not backfill


def test_defaults_without_the_environment_variables():
    """Unset keeps both groups in Python (the same rule as RC_PYTHON_JOBS: only 0/false/no/off hand them over)."""
    import os

    if "RC_PYTHON_SCHEDULER" not in os.environ:
        assert main._PYTHON_SCHEDULER is True
    if "RC_PYTHON_JOBS" not in os.environ:
        assert main._PYTHON_JOBS is True
