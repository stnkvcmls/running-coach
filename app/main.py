import concurrent.futures
import ctypes
import json
import logging
import os
import threading
import time

from contextlib import asynccontextmanager
from datetime import datetime, timedelta, timezone

from apscheduler.events import EVENT_JOB_ERROR, EVENT_JOB_EXECUTED
from apscheduler.schedulers.background import BackgroundScheduler
from apscheduler.triggers.cron import CronTrigger
from apscheduler.triggers.interval import IntervalTrigger
from fastapi import FastAPI
from fastapi.staticfiles import StaticFiles
import pytz

from app.config import settings
from app.database import db_session, init_db
from app.models import DailySummary, GarminCalendarEvent, Insight, SyncStatus, User
from app.plan_days import get_active_plan_day
from app.utils import local_today

logging.basicConfig(
    level=logging.INFO,
    format="%(asctime)s [%(levelname)s] %(name)s: %(message)s",
)
logger = logging.getLogger(__name__)

scheduler = BackgroundScheduler()

# Small pool the AI job worker executes claimed jobs on (P3-2) -- sized to
# match the worker's per-poll claim batch so a full batch always runs in
# parallel rather than queuing behind each other on the pool itself.
_JOB_POOL_SIZE = 5
_job_executor = concurrent.futures.ThreadPoolExecutor(
    max_workers=_JOB_POOL_SIZE, thread_name_prefix="ai-job-worker"
)

# RC_PYTHON_JOBS=0 hands the AI job worker (poll, reaper, startup reap) to the Rust front door, which runs
# its own (rust/DECISIONS.md ADR-012). Unset, or anything else, keeps it here, as before.
_PYTHON_JOBS = os.environ.get("RC_PYTHON_JOBS", "1").strip().lower() not in ("0", "false", "no", "off")

# RC_PYTHON_SCHEDULER=0 hands everything else lifespan() starts besides the AI job worker to the Rust front door: the
# activity / calendar / daily sync, weekly review and plan generation jobs, seed_bootstrap_user() and the startup
# backfill thread (rust/DECISIONS.md ADR-013). Unset, or anything else, keeps them here, as before.
_PYTHON_SCHEDULER = os.environ.get("RC_PYTHON_SCHEDULER", "1").strip().lower() not in ("0", "false", "no", "off")

_LOOPBACK_HOSTS: frozenset[str] = frozenset({"127.0.0.1", "::1", "localhost"})


def _check_security_config() -> None:
    """Refuse to start when auth is disabled on a non-loopback bind address.

    Auth-disabled mode trusts a synthetic dev user for every request — anyone
    who can reach the socket gets full data access.  That is fine on loopback
    (only local processes can connect) but catastrophic on 0.0.0.0 or any
    public interface.  This guard fires once at startup so the unsafe
    combination is caught before the app ever accepts a request; set
    ALLOW_INSECURE_BIND=true to explicitly opt out (e.g. a trusted, firewalled
    private network) and downgrade this back to a warning.
    """
    if not settings.auth_enabled and settings.bind_host not in _LOOPBACK_HOSTS:
        logger.critical(
            "!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!\n"
            "  SECURITY WARNING\n"
            "  auth_enabled=False  AND  bind_host=%r (non-loopback)\n"
            "  Every request is accepted without authentication.\n"
            "  All user data is publicly readable and writable.\n"
            "  Set AUTH_ENABLED=true (with Cloudflare Access) or restrict\n"
            "  BIND_HOST to 127.0.0.1 before exposing this instance.\n"
            "  Refusing to start. Set ALLOW_INSECURE_BIND=true to override.\n"
            "!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!",
            settings.bind_host,
        )
        if not settings.allow_insecure_bind:
            raise RuntimeError(
                f"Refusing to start: auth_enabled=False and bind_host={settings.bind_host!r} "
                "(non-loopback). Set AUTH_ENABLED=true or BIND_HOST=127.0.0.1, or set "
                "ALLOW_INSECURE_BIND=true to override."
            )

_libc = None


def _trim_memory():
    """Release freed heap pages back to the OS.

    Sync jobs allocate large, bursty stream/JSON buffers; glibc keeps the
    freed memory in its arenas rather than returning it, so RSS stays pinned
    at its high-water mark. Calling malloc_trim once the work is done lets the
    resident set fall back down after each peak. No-op on non-glibc platforms.
    """
    global _libc
    try:
        if _libc is None:
            _libc = ctypes.CDLL("libc.so.6")
        _libc.malloc_trim(0)
    except (OSError, AttributeError):
        pass


def _trim_after_job(_event):
    """APScheduler listener: trim memory after each job finishes."""
    _trim_memory()


def _iter_garmin_users() -> list[User]:
    """Return all users with a Garmin connection, scoped for per-user sync.

    Excludes users flagged ``garmin_needs_reauth`` — a cron can't answer their
    MFA prompt, so they're skipped until they reconnect from Settings. Returned
    objects are detached but carry the id + credential fields the sync path
    needs (no further DB access required).
    """
    with db_session() as db:
        users = (
            db.query(User)
            .filter(
                User.garmin_email.isnot(None),
                User.garmin_needs_reauth == False,  # noqa: E712
            )
            .all()
        )
        for u in users:
            db.expunge(u)
        return users


# Per-user Garmin 429 rate-limit cooldown state (G2/G1).
# Starts at 30 min and doubles on consecutive 429s up to 4 h; cleared on
# the next successful sync. Only gates scheduled loops; manual API syncs
# still run on demand.
_GARMIN_COOLDOWN_BASE_SECONDS = 30 * 60
_GARMIN_COOLDOWN_MAX_SECONDS = 4 * 60 * 60
_garmin_cooldown_until: dict[int, float] = {}
_garmin_cooldown_step: dict[int, int] = {}


def _start_garmin_cooldown(user_id: int) -> float:
    """Start or escalate a Garmin 429 cooldown for ``user_id`` (30m -> 4h)."""
    step = _garmin_cooldown_step.get(user_id, 0)
    delay = min(_GARMIN_COOLDOWN_BASE_SECONDS * (2 ** step), _GARMIN_COOLDOWN_MAX_SECONDS)
    _garmin_cooldown_step[user_id] = step + 1
    _garmin_cooldown_until[user_id] = time.monotonic() + delay
    logger.warning(
        "Garmin rate-limited (429) for user %s; pausing scheduled syncs for %d minutes",
        user_id, delay // 60,
    )
    return delay


def _garmin_in_cooldown(user_id: int) -> bool:
    """Return True if ``user_id`` is currently inside a 429 cooldown window."""
    until = _garmin_cooldown_until.get(user_id)
    if until is None:
        return False
    if time.monotonic() >= until:
        _garmin_cooldown_until.pop(user_id, None)
        return False
    return True


def _clear_garmin_cooldown(user_id: int) -> None:
    """Clear any active 429 cooldown and backoff step after a successful sync."""
    _garmin_cooldown_until.pop(user_id, None)
    _garmin_cooldown_step.pop(user_id, None)


def _authenticate_or_flag(user: User) -> bool:
    """Verify a user's Garmin client authenticates; flag for re-auth only on auth errors.

    A cron can't satisfy an interactive MFA prompt or recover from bad/undecryptable
    credentials, so those mark ``needs_reauth`` and skip until the user reconnects.
    Rate limits (429) start a temporary cooldown; transient network/5xx errors only
    log a warning and leave background sync enabled. Returns True when authenticated.
    """
    from cryptography.fernet import InvalidToken
    from garminconnect.exceptions import (
        GarminConnectAuthenticationError,
        GarminConnectTooManyRequestsError,
    )
    from app.garmin_sync import get_garmin_client, mark_garmin_needs_reauth

    try:
        get_garmin_client(user)
        return True
    except (GarminConnectAuthenticationError, InvalidToken):
        logger.exception("Garmin auth failed for user %s; flagging needs_reauth", user.id)
        mark_garmin_needs_reauth(user.id, True)
        return False
    except GarminConnectTooManyRequestsError:
        _start_garmin_cooldown(user.id)
        return False
    except Exception as exc:
        logger.warning(
            "Transient Garmin error during auth for user %s (not flagging needs_reauth): %s",
            user.id, exc,
        )
        return False


def _auto_analyze_new_activities(user_id: int, new_activities) -> None:
    """Enqueue AI analysis for newly synced recent runs without an existing insight."""
    if not settings.auto_analyze_activities or not new_activities:
        return
    try:
        candidates = list(new_activities)
    except TypeError:
        return
    if not candidates:
        return

    from app import training_load
    from app.ai_coach import enqueue_job

    cutoff_utc = datetime.now(timezone.utc) - timedelta(hours=48)
    cutoff_naive = cutoff_utc.replace(tzinfo=None)

    with db_session() as db:
        for a in candidates:
            try:
                if not training_load.is_run(getattr(a, "activity_type", None)):
                    continue
                started_at = getattr(a, "started_at", None)
                if started_at is None:
                    continue
                if started_at.tzinfo is not None:
                    if started_at < cutoff_utc:
                        continue
                elif started_at < cutoff_naive:
                    continue
                existing = (
                    db.query(Insight)
                    .filter(
                        Insight.user_id == user_id,
                        Insight.trigger_type == "activity",
                        Insight.trigger_id == a.id,
                    )
                    .first()
                )
                if existing is not None:
                    continue
                enqueue_job("analyze_activity", {"activity_id": a.id}, user_id)
            except Exception:
                logger.exception(
                    "Auto-analyze enqueue failed for activity %s (user %s)",
                    getattr(a, "id", None),
                    user_id,
                )


def run_activity_sync_for_user(user_id: int, include_calendar: bool = True) -> None:
    """Sync one user's activities (and optionally calendar; manual trigger keeps default True)."""
    from garminconnect.exceptions import GarminConnectTooManyRequestsError
    from app.garmin_sync import sync_activities, sync_calendar

    with db_session() as db:
        user = db.query(User).filter(User.id == user_id).first()
        if user is None:
            return
        db.expunge(user)

    if not _authenticate_or_flag(user):
        return
    try:
        new_activities = sync_activities(user)
    except GarminConnectTooManyRequestsError:
        _start_garmin_cooldown(user_id)
        return

    try:
        _auto_analyze_new_activities(user_id, new_activities)
    except Exception:
        logger.exception("Auto-analyze check failed for user %s", user_id)

    if include_calendar:
        try:
            sync_calendar(user)
        except GarminConnectTooManyRequestsError:
            _start_garmin_cooldown(user_id)
            return
        except Exception:
            logger.exception("Calendar sync failed for user %s", user_id)

    _clear_garmin_cooldown(user_id)


def run_daily_sync_for_user(user_id: int) -> None:
    """Sync one user's rolling window of daily summaries and trigger morning checks.

    Garmin attributes overnight metrics (sleep, HRV, resting HR) to the wake-up
    day, so we sync *today* to capture last night's data on the correct date, and
    re-sync the prior days in the window so their full-day totals finalize.
    """
    from garminconnect.exceptions import GarminConnectTooManyRequestsError
    from app.garmin_sync import sync_athlete_profile, sync_calendar, sync_daily_summary

    with db_session() as db:
        user = db.query(User).filter(User.id == user_id).first()
        if user is None:
            return
        db.expunge(user)

    if not _authenticate_or_flag(user):
        return

    try:
        sync_athlete_profile(user)
    except GarminConnectTooManyRequestsError:
        _start_garmin_cooldown(user_id)
        return
    except Exception:
        logger.exception("Athlete profile sync failed for user %s", user_id)

    try:
        sync_calendar(user)
    except GarminConnectTooManyRequestsError:
        _start_garmin_cooldown(user_id)
        return
    except Exception:
        logger.exception("Calendar sync failed for user %s", user_id)

    window = max(1, settings.daily_sync_window_days)
    today = local_today()
    today_summary = None
    for offset in range(window):
        target = today - timedelta(days=offset)
        try:
            summary = sync_daily_summary(target, user)
        except GarminConnectTooManyRequestsError:
            _start_garmin_cooldown(user_id)
            return
        if offset == 0:
            today_summary = summary

    _clear_garmin_cooldown(user_id)

    try:
        _push_plan_adaptation_if_needed(user_id, today_summary)
    except Exception:
        logger.exception("Plan-adaptation push check failed for user %s", user_id)

    try:
        _push_race_week_reminders(user_id)
    except Exception:
        logger.exception("Race-week reminder push check failed for user %s", user_id)

    try:
        _generate_briefing_if_needed(user_id)
    except Exception:
        logger.exception("Briefing generation check failed for user %s", user_id)

    try:
        _push_canary_alarms_if_needed(user_id)
    except Exception:
        logger.exception("Canary alarm push check failed for user %s", user_id)


def _push_plan_adaptation_if_needed(user_id: int, today_summary: DailySummary | None) -> None:
    """Push a readiness-driven plan-adaptation suggestion once per plan day.

    Mirrors the same computation ``GET /today`` does live (readiness x today's
    ``TrainingPlanDay``), but runs once during the morning sync so a downgrade
    suggestion reaches the athlete's phone before they open the app. Dedupes
    per plan day via ``SyncStatus`` so a later re-run of the daily sync (or a
    manual trigger) doesn't push the same suggestion twice.
    """
    from app import plan_adaptation as plan_adaptation_mod
    from app import training_load
    from app import notifications as notifications_mod

    if today_summary is None:
        return
    today = local_today()

    with db_session() as db:
        plan_day = get_active_plan_day(db, user_id, today)
        if plan_day is None:
            return

        dedup_key = f"push_sent:plan_adaptation:{plan_day.id}"
        already_sent = (
            db.query(SyncStatus)
            .filter(SyncStatus.user_id == user_id, SyncStatus.key == dedup_key)
            .first()
        )
        if already_sent:
            return

        current_load = training_load.current_load(db, as_of=today, user_id=user_id)
        rhr_cutoff = today - timedelta(days=7)
        recent_rhr = [
            row[0] for row in db.query(DailySummary.resting_hr)
            .filter(
                DailySummary.user_id == user_id,
                DailySummary.date >= rhr_cutoff,
                DailySummary.date < today,
                DailySummary.resting_hr.isnot(None),
            )
            .all()
        ]
        readiness = training_load.compute_readiness(today_summary, current_load, recent_rhr)
        active_niggle = plan_adaptation_mod.get_active_niggle(db, user_id)
        suggestion = plan_adaptation_mod.suggest_adaptation(
            plan_day,
            readiness,
            injury_risk=current_load.injury_risk if current_load else None,
            active_niggle=active_niggle,
        )
        if suggestion is None:
            return

        title = (
            "Load caution: consider easing off" if suggestion.trigger == "risk"
            else "Consider easing off today" if suggestion.direction == "downgrade"
            else "You're primed for more today"
        )
        notifications_mod.notify(
            db, user_id, "plan_adaptation", title=title, body=suggestion.reason, url="/",
        )
        db.add(SyncStatus(user_id=user_id, key=dedup_key, value=today.isoformat()))
        db.commit()


def _generate_briefing_if_needed(user_id: int) -> None:
    """Enqueue today's pre-workout briefing once per plan day, during the morning sync.

    Dedupes per plan day via ``SyncStatus`` so a later re-run of the daily sync
    doesn't regenerate (and re-push) the same briefing. The actual generation
    runs on the AIJob worker, not inline, since it's an AI call.
    """
    from app.ai_coach import enqueue_job

    today = local_today()
    with db_session() as db:
        plan_day = get_active_plan_day(db, user_id, today)
        if plan_day is None:
            return

        dedup_key = f"briefing_generated:{plan_day.id}"
        already_generated = (
            db.query(SyncStatus)
            .filter(SyncStatus.user_id == user_id, SyncStatus.key == dedup_key)
            .first()
        )
        if already_generated:
            return

        plan_day_id = plan_day.id
        db.add(SyncStatus(user_id=user_id, key=dedup_key, value=today.isoformat()))
        db.commit()

    enqueue_job("generate_briefing", {"plan_day_id": plan_day_id}, user_id)


def _push_race_week_reminders(user_id: int, days_out: int = 7) -> None:
    """Push a one-time reminder when a race lands exactly ``days_out`` days away.

    Reuses the same "next race" source as the Today dashboard (Garmin calendar
    race events); dedupes per calendar event via ``SyncStatus`` so a race only
    ever gets one reminder.
    """
    from app import notifications as notifications_mod

    target_date = local_today() + timedelta(days=days_out)
    with db_session() as db:
        races = (
            db.query(GarminCalendarEvent)
            .filter(
                GarminCalendarEvent.user_id == user_id,
                GarminCalendarEvent.event_type == "race",
                GarminCalendarEvent.date == target_date,
            )
            .all()
        )
        for race in races:
            dedup_key = f"push_sent:race_reminder:{race.id}"
            already_sent = (
                db.query(SyncStatus)
                .filter(SyncStatus.user_id == user_id, SyncStatus.key == dedup_key)
                .first()
            )
            if already_sent:
                continue
            notifications_mod.notify(
                db, user_id, "race_reminder",
                title="Race week!",
                body=f"{race.title or 'Your race'} is one week away ({race.date}).",
                url="/",
            )
            db.add(SyncStatus(user_id=user_id, key=dedup_key, value=local_today().isoformat()))
        db.commit()


_CANARY_ALARM_KEY = "canary_alarm_active"


def _push_canary_alarms_if_needed(user_id: int) -> None:
    """Push a system-health alert when a Garmin API contract newly drifts.

    Compares ``garmin_sync.get_canary_status()`` (updated on every
    ``check_payload_fields`` call during sync) against the set of sources
    already known to be alarmed, persisted in a ``SyncStatus`` row. Only
    newly-drifted sources are pushed, so a standing schema-drift condition
    notifies once rather than on every sync cycle -- the same
    transition-only shape as ``garmin_sync.mark_garmin_needs_reauth``.
    """
    from app import garmin_sync
    from app import notifications as notifications_mod

    status = garmin_sync.get_canary_status()
    bad_sources = sorted(source for source, result in status.items() if not result.get("ok", True))

    with db_session() as db:
        row = (
            db.query(SyncStatus)
            .filter(SyncStatus.user_id == user_id, SyncStatus.key == _CANARY_ALARM_KEY)
            .first()
        )
        previously_bad = set(json.loads(row.value)) if row and row.value else set()
        newly_bad = sorted(set(bad_sources) - previously_bad)

        if newly_bad:
            notifications_mod.notify(
                db, user_id, "system_health",
                title="Garmin API schema drift detected",
                body=(
                    f"Missing expected fields in: {', '.join(newly_bad)}. "
                    "Synced data may be incomplete until this is fixed."
                ),
                url="/settings",
            )

        value = json.dumps(bad_sources)
        if row:
            row.value = value
        else:
            db.add(SyncStatus(user_id=user_id, key=_CANARY_ALARM_KEY, value=value))
        db.commit()


def _scheduled_activity_sync():
    """Scheduled job: sync activities for every connected user."""
    for user in _iter_garmin_users():
        if _garmin_in_cooldown(user.id):
            logger.info("Skipping scheduled activity sync for user %s (Garmin cooldown)", user.id)
            continue
        try:
            run_activity_sync_for_user(user.id, include_calendar=False)
        except Exception:
            logger.exception("Activity sync failed for user %s", user.id)


def _scheduled_daily_sync():
    """Scheduled job: per-user rolling daily-summary sync."""
    for user in _iter_garmin_users():
        if _garmin_in_cooldown(user.id):
            logger.info("Skipping scheduled daily sync for user %s (Garmin cooldown)", user.id)
            continue
        try:
            run_daily_sync_for_user(user.id)
        except Exception:
            logger.exception("Daily sync failed for user %s", user.id)


def _scheduled_calendar_sync():
    """Scheduled job: sync Garmin calendar (races + workouts) for every connected user."""
    from garminconnect.exceptions import GarminConnectTooManyRequestsError
    from app.garmin_sync import sync_calendar

    for user in _iter_garmin_users():
        if _garmin_in_cooldown(user.id):
            logger.info("Skipping scheduled calendar sync for user %s (Garmin cooldown)", user.id)
            continue
        try:
            if not _authenticate_or_flag(user):
                continue
            sync_calendar(user)
            _clear_garmin_cooldown(user.id)
        except GarminConnectTooManyRequestsError:
            _start_garmin_cooldown(user.id)
        except Exception:
            logger.exception("Calendar sync failed for user %s", user.id)


def _scheduled_weekly_review():
    """Scheduled job: enqueue weekly training review for every connected user."""
    from app.ai_coach import enqueue_job

    for user in _iter_garmin_users():
        try:
            enqueue_job("weekly_review", {}, user.id)
        except Exception:
            logger.exception("Weekly review enqueue failed for user %s", user.id)


def _scheduled_plan_generation():
    """Scheduled job: enqueue training plan regeneration for every connected user."""
    from app.ai_coach import enqueue_job

    for user in _iter_garmin_users():
        try:
            enqueue_job("generate_plan", {}, user.id)
        except Exception:
            logger.exception("Plan generation enqueue failed for user %s", user.id)


def _reap_stuck_jobs():
    """APScheduler job: recover AIJobs stuck in 'running' past the timeout."""
    from app.ai_coach import reap_stuck_jobs

    reap_stuck_jobs()


def _worker_run_pending_jobs():
    """APScheduler job: claim and execute pending AIJobs.

    Claims up to _JOB_POOL_SIZE pending jobs (oldest first) atomically --
    the read and the pending -> running transition happen together in
    ``app.coach.jobs._claim_pending_jobs``, so an overlapping poll can never
    dispatch the same job twice -- then runs them concurrently on a small
    thread pool instead of serially in the scheduler thread. A single slow
    job (e.g. a large plan generation) no longer delays every other user's
    jobs or the next scheduler tick.

    The batch shares one _JOB_TIMEOUT_SECONDS wait window per poll. Any job
    that runs longer keeps executing on its pool thread and records its own
    outcome whenever it finishes -- the poll just stops waiting on it, so
    the scheduler thread is never blocked past the cap.
    """
    from app.ai_coach import _claim_pending_jobs, _run_claimed_job, _JOB_TIMEOUT_SECONDS

    claimed_jobs = _claim_pending_jobs(limit=_JOB_POOL_SIZE)
    if not claimed_jobs:
        return
    futures = {
        _job_executor.submit(_run_claimed_job, claimed): claimed["job_id"]
        for claimed in claimed_jobs
    }
    done, not_done = concurrent.futures.wait(futures, timeout=_JOB_TIMEOUT_SECONDS)
    for future in done:
        try:
            future.result()
        except Exception:
            logger.exception("Worker: unexpected error executing job %s", futures[future])
    for future in not_done:
        logger.warning(
            "Worker: job %s still running past %ds timeout; continuing "
            "in the background, worker moving on to the next poll",
            futures[future], _JOB_TIMEOUT_SECONDS,
        )


def _run_backfill():
    """Run historical backfill in a background thread."""
    from app.garmin_sync import backfill_activities, backfill_daily_summaries, sync_athlete_profile
    from app.ai_coach import weekly_review

    logger.info("Starting historical backfill...")
    try:
        sync_athlete_profile()
    except Exception:
        logger.exception("Athlete profile sync failed")
    backfill_activities()
    backfill_daily_summaries()
    logger.info("Backfill complete. Generating initial training summary...")
    try:
        weekly_review()
    except Exception:
        logger.exception("Initial weekly review failed")
    finally:
        # Backfill is the largest one-time allocation burst; hand the freed
        # pages back to the OS so startup RSS settles instead of staying high.
        _trim_memory()


@asynccontextmanager
async def lifespan(app: FastAPI):
    # Startup
    _check_security_config()
    init_db()
    os.makedirs(settings.garmin_token_dir, exist_ok=True)
    # Seed user #1 from env GARMIN_EMAIL/PASSWORD and migrate the flat token dir
    # into the per-user layout ({garmin_token_dir}/{user_id}/). Idempotent.
    from app.garmin_sync import seed_bootstrap_user
    try:
        if _PYTHON_SCHEDULER:
            seed_bootstrap_user()
    except Exception:
        logger.exception("Bootstrap user seeding failed")
    logger.info("Database initialized")

    # Nothing can legitimately be running before the scheduler starts, so every
    # "running" job left over is from a previous process: reap them all now.
    from app.ai_coach import reap_stuck_jobs
    try:
        if _PYTHON_JOBS:
            reap_stuck_jobs(older_than_minutes=0)
    except Exception:
        logger.exception("Startup stuck AI job reaping failed")

    tz = pytz.timezone(settings.timezone)

    if _PYTHON_SCHEDULER:
        # Schedule activity sync every N minutes
        scheduler.add_job(
            _scheduled_activity_sync,
            IntervalTrigger(minutes=settings.activity_poll_minutes),
            id="activity_sync",
            name="Activity Sync",
            replace_existing=True,
        )

        # Schedule calendar sync every N hours (races + scheduled workouts)
        scheduler.add_job(
            _scheduled_calendar_sync,
            IntervalTrigger(hours=settings.calendar_sync_hours),
            id="calendar_sync",
            name="Calendar Sync",
            replace_existing=True,
        )

        # Schedule daily summary sync at configured hour
        scheduler.add_job(
            _scheduled_daily_sync,
            CronTrigger(hour=settings.daily_sync_hour, minute=0, timezone=tz),
            id="daily_sync",
            name="Daily Summary Sync",
            replace_existing=True,
        )

        # Schedule weekly review on Sundays at 8am
        scheduler.add_job(
            _scheduled_weekly_review,
            CronTrigger(day_of_week="sun", hour=8, minute=0, timezone=tz),
            id="weekly_review",
            name="Weekly Review",
            replace_existing=True,
        )

        # Regenerate training plan on Sundays at 9am (after weekly review)
        scheduler.add_job(
            _scheduled_plan_generation,
            CronTrigger(day_of_week="sun", hour=9, minute=0, timezone=tz),
            id="plan_generation",
            name="Training Plan Generation",
            replace_existing=True,
        )

    if _PYTHON_JOBS:
        # Poll the AI job ledger every 30 seconds and execute pending jobs
        scheduler.add_job(
            _worker_run_pending_jobs,
            IntervalTrigger(seconds=30),
            id="ai_job_worker",
            name="AI Job Worker",
            replace_existing=True,
        )

        # Reap AI jobs left stuck in 'running' past the timeout every 10 minutes
        scheduler.add_job(
            _reap_stuck_jobs,
            IntervalTrigger(minutes=10),
            id="ai_job_reaper",
            name="AI Job Reaper",
            replace_existing=True,
        )

    logger.info(
        "AI job worker: %s",
        "Python" if _PYTHON_JOBS else "skipped (RC_PYTHON_JOBS=0, the Rust front door runs it)",
    )

    scheduler.add_listener(_trim_after_job, EVENT_JOB_EXECUTED | EVENT_JOB_ERROR)
    scheduler.start()
    logger.info(
        "Scheduler started (activities every %dm, calendar every %dh, daily at %d:00 %s)",
        settings.activity_poll_minutes,
        settings.calendar_sync_hours,
        settings.daily_sync_hour,
        settings.timezone,
    )

    logger.info(
        "Scheduler jobs and startup backfill: %s",
        "Python" if _PYTHON_SCHEDULER else "skipped (RC_PYTHON_SCHEDULER=0, the Rust front door runs them)",
    )

    # Run backfill in background thread to not block startup
    if _PYTHON_SCHEDULER and settings.garmin_email and settings.garmin_password:
        backfill_thread = threading.Thread(target=_run_backfill, daemon=True)
        backfill_thread.start()

    yield

    # Shutdown
    scheduler.shutdown(wait=False)
    _job_executor.shutdown(wait=False)
    logger.info("Scheduler stopped")


app = FastAPI(title="Running Coach", lifespan=lifespan)

# Mount static files
static_dir = os.path.join(os.path.dirname(os.path.dirname(__file__)), "static")
app.mount("/static", StaticFiles(directory=static_dir), name="static")

# Mount React build assets if available
frontend_dist = os.path.join(os.path.dirname(os.path.dirname(__file__)), "frontend", "dist")
if os.path.isdir(os.path.join(frontend_dist, "assets")):
    app.mount("/assets", StaticFiles(directory=os.path.join(frontend_dist, "assets")), name="react-assets")

# Import and mount API router
from app.api import api_router  # noqa: E402

app.include_router(api_router)


# SPA: serve React index.html for all non-API, non-static paths
from fastapi.responses import FileResponse  # noqa: E402


@app.get("/sw.js", include_in_schema=False)
async def service_worker():
    """Serve the PWA service worker at root scope so it can control '/' and push."""
    return FileResponse(
        os.path.join(static_dir, "sw.js"),
        media_type="application/javascript",
        headers={"Cache-Control": "no-cache", "Service-Worker-Allowed": "/"},
    )


@app.get("/{full_path:path}", include_in_schema=False)
async def spa_catch_all(full_path: str):
    """Serve the React SPA for client-side routing."""
    if full_path.startswith("api/") or full_path.startswith("static/") or full_path.startswith("assets/"):
        from fastapi import HTTPException
        raise HTTPException(status_code=404, detail="Not found")
    index_path = os.path.join(frontend_dist, "index.html")
    if os.path.isfile(index_path):
        return FileResponse(index_path, media_type="text/html")
    from fastapi import HTTPException
    raise HTTPException(status_code=404, detail="Not found")
