//! What `app/main.py` registers and runs at startup (`lifespan`, :676-790) and the job bodies it schedules, ported.
//!
//! | job id / name                      | trigger (main.py)                                                  | body                          |
//! | ---------------------------------- | ------------------------------------------------------------------ | ----------------------------- |
//! | `activity_sync` Activity Sync      | `IntervalTrigger(minutes=ACTIVITY_POLL_MINUTES)` :702              | `_scheduled_activity_sync` :540 |
//! | `calendar_sync` Calendar Sync      | `IntervalTrigger(hours=CALENDAR_SYNC_HOURS)` :711                  | `_scheduled_calendar_sync` :564 |
//! | `daily_sync` Daily Summary Sync    | `CronTrigger(hour=DAILY_SYNC_HOUR, minute=0, timezone=TIMEZONE)` :720 | `_scheduled_daily_sync` :552 |
//! | `weekly_review` Weekly Review      | `CronTrigger(day_of_week="sun", hour=8, minute=0, timezone=tz)` :729 | `_scheduled_weekly_review` :584 |
//! | `plan_generation` Training Plan Generation | `CronTrigger(day_of_week="sun", hour=9, minute=0, timezone=tz)` :738 | `_scheduled_plan_generation` :595 |
//! | `ai_job_worker` AI Job Worker      | `IntervalTrigger(seconds=30)` :748 (ADR-012)                       | `JobWorker::poll`             |
//! | `ai_job_reaper` AI Job Reaper      | `IntervalTrigger(minutes=10)` :751 (ADR-012)                       | `JobWorker::reap`             |
//!
//! Startup besides the jobs: `seed_bootstrap_user()` (:685, before the jobs), the startup reap of `running` AI jobs
//! (:695, ADR-012), the "Scheduler started" log, and the `_run_backfill` thread when `GARMIN_EMAIL` and
//! `GARMIN_PASSWORD` are both set (:782). `init_db()` and `os.makedirs(garmin_token_dir)` stay with the original (it
//! creates and migrates the schema before it listens).

use std::sync::Arc;
use std::time::Duration;

use chrono::Duration as Delta;
use chrono_tz::Tz;
use serde_json::json;
use tokio::task::JoinHandle;

use super::trigger::{CronSpec, CronTrigger, IntervalTrigger, local_tz};
use super::{spawn_interval, spawn_scheduled};
use crate::clock;
use crate::coach::jobs::{JobWorker, enqueue_job};
use crate::garmin::{account, cooldown, sync};
use crate::state::AppState;

/// The AI job worker (ADR-012): poll every 30 s, reap every 10 min, reap everything once at startup.
pub async fn start_job_worker(state: &AppState, handles: &mut Vec<JoinHandle<()>>) {
    if !super::rust_worker_enabled() {
        eprintln!("AI job worker: Python (RC_ORIGINAL_JOBS)");
        return;
    }
    eprintln!("AI job worker: Rust");
    let worker = JobWorker::new(state.db.clone(), state.settings.clone());
    // Nothing can legitimately be running before the worker starts: every `running` job is a leftover.
    worker.reap_all_at_startup().await;
    let w = worker.clone();
    handles.push(spawn_interval("AI Job Worker", Duration::from_secs(30), move || {
        let w = w.clone();
        async move { w.poll().await }
    }));
    handles.push(spawn_interval("AI Job Reaper", Duration::from_secs(10 * 60), move || {
        let w = worker.clone();
        async move { w.reap().await }
    }));
}

/// Everything else of `lifespan()`: bootstrap user, the five jobs, the backfill thread.
pub async fn start_scheduler(state: &AppState, handles: &mut Vec<JoinHandle<()>>) {
    // Seed user #1 from env GARMIN_EMAIL/PASSWORD and migrate the flat token dir. Idempotent.
    if let Err(e) = account::seed_bootstrap_user(state).await {
        eprintln!("Bootstrap user seeding failed: {}", e.text());
    }
    let settings = &state.settings;

    // `tz = pytz.timezone(settings.timezone)`: an unknown zone raises at startup in the original (the app does not
    // come up); here the three cron jobs are skipped with an error instead of taking the front door down.
    let tz: Option<Tz> = match settings.timezone.parse::<Tz>() {
        Ok(tz) => Some(tz),
        Err(_) => {
            eprintln!("Scheduler: unknown TIMEZONE {:?}; the daily sync, weekly review and plan generation are NOT scheduled", settings.timezone);
            None
        }
    };

    let s = state.clone();
    handles.push(interval_job("Activity Sync", Delta::minutes(settings.activity_poll_minutes), move || {
        let s = s.clone();
        async move { scheduled_activity_sync(&s).await }
    }));
    let s = state.clone();
    handles.push(interval_job("Calendar Sync", Delta::hours(settings.calendar_sync_hours), move || {
        let s = s.clone();
        async move { scheduled_calendar_sync(&s).await }
    }));
    if let Some(tz) = tz {
        let hour = settings.daily_sync_hour.to_string();
        let s = state.clone();
        cron_job(handles, "Daily Summary Sync", tz, CronSpec { hour: Some(&hour), minute: Some("0"), ..CronSpec::default() }, move || {
            let s = s.clone();
            async move { scheduled_daily_sync(&s).await }
        });
        let s = state.clone();
        cron_job(
            handles,
            "Weekly Review",
            tz,
            CronSpec { day_of_week: Some("sun"), hour: Some("8"), minute: Some("0"), ..CronSpec::default() },
            move || {
                let s = s.clone();
                async move { scheduled_enqueue(&s, "weekly_review", "Weekly review").await }
            },
        );
        let s = state.clone();
        cron_job(
            handles,
            "Training Plan Generation",
            tz,
            CronSpec { day_of_week: Some("sun"), hour: Some("9"), minute: Some("0"), ..CronSpec::default() },
            move || {
                let s = s.clone();
                async move { scheduled_enqueue(&s, "generate_plan", "Plan generation").await }
            },
        );
    }
    eprintln!(
        "Scheduler started (activities every {}m, calendar every {}h, daily at {}:00 {})",
        settings.activity_poll_minutes, settings.calendar_sync_hours, settings.daily_sync_hour, settings.timezone
    );

    // Backfill in the background so startup is not blocked.
    if !settings.garmin_email.is_empty() && !settings.garmin_password.is_empty() {
        let s = state.clone();
        handles.push(tokio::spawn(async move { run_backfill(&s).await }));
    }
}

fn interval_job<F, Fut>(name: &'static str, interval: Delta, job: F) -> JoinHandle<()>
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<(), String>> + Send + 'static,
{
    spawn_scheduled(name, IntervalTrigger::new(local_tz(), interval, clock::utc_now()), clock::utc_now, job)
}

fn cron_job<F, Fut>(handles: &mut Vec<JoinHandle<()>>, name: &'static str, tz: Tz, spec: CronSpec<'_>, job: F)
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<(), String>> + Send + 'static,
{
    match CronTrigger::new(tz, &spec) {
        Ok(trigger) => handles.push(spawn_scheduled(name, trigger, clock::utc_now, job)),
        // The original raises ValueError at startup for an invalid expression (DAILY_SYNC_HOUR=25).
        Err(e) => eprintln!("Scheduler: {name} is NOT scheduled: {e}"),
    }
}

// ---- the job bodies ---------------------------------------------------------------------------------------------

/// `_iter_garmin_users()`: a failure of the query propagates (the job "raised an exception").
async fn users(state: &AppState) -> Result<Vec<account::GUser>, String> {
    account::iter_garmin_users(state).await.map_err(|e| e.to_string())
}

/// `_scheduled_activity_sync` (main.py:540).
async fn scheduled_activity_sync(state: &AppState) -> Result<(), String> {
    for user in users(state).await? {
        if cooldown::in_cooldown(user.id) {
            eprintln!("Skipping scheduled activity sync for user {} (Garmin cooldown)", user.id);
            continue;
        }
        if let Err(e) = sync::run_activity_sync_for_user(state, user.id, false).await {
            eprintln!("Activity sync failed for user {}: {}: {}", user.id, e.type_name(), e.text());
        }
    }
    Ok(())
}

/// `_scheduled_daily_sync` (main.py:552).
async fn scheduled_daily_sync(state: &AppState) -> Result<(), String> {
    for user in users(state).await? {
        if cooldown::in_cooldown(user.id) {
            eprintln!("Skipping scheduled daily sync for user {} (Garmin cooldown)", user.id);
            continue;
        }
        if let Err(e) = sync::run_daily_sync_for_user(state, user.id).await {
            eprintln!("Daily sync failed for user {}: {}: {}", user.id, e.type_name(), e.text());
        }
    }
    Ok(())
}

/// `_scheduled_calendar_sync` (main.py:564): races and scheduled workouts of every connected user.
async fn scheduled_calendar_sync(state: &AppState) -> Result<(), String> {
    for user in users(state).await? {
        if cooldown::in_cooldown(user.id) {
            eprintln!("Skipping scheduled calendar sync for user {} (Garmin cooldown)", user.id);
            continue;
        }
        let attempt: Result<(), crate::garmin::Fault> = async {
            if !account::authenticate_or_flag(state, &user).await? {
                return Ok(());
            }
            sync::sync_calendar(state, Some(&user)).await?;
            cooldown::clear(user.id);
            Ok(())
        }
        .await;
        match attempt {
            Ok(()) => {}
            Err(e) if e.is_rate_limited() => {
                cooldown::start(user.id);
            }
            Err(e) => eprintln!("Calendar sync failed for user {}: {}: {}", user.id, e.type_name(), e.text()),
        }
    }
    Ok(())
}

/// `_scheduled_weekly_review` / `_scheduled_plan_generation` (main.py:584, :595): one queued job per connected user.
async fn scheduled_enqueue(state: &AppState, task_type: &str, what: &str) -> Result<(), String> {
    for user in users(state).await? {
        if let Err(e) = enqueue_job(&state.db, task_type, &json!({}), user.id).await {
            eprintln!("{what} enqueue failed for user {}: {e}", user.id);
        }
    }
    Ok(())
}

/// `_run_backfill` (main.py:652): the one-time historical import for the bootstrap account, then a first review.
async fn run_backfill(state: &AppState) {
    eprintln!("Starting historical backfill...");
    if let Err(e) = sync::sync_athlete_profile(state, None).await {
        eprintln!("Athlete profile sync failed: {}: {}", e.type_name(), e.text());
    }
    // `backfill_activities()` and `backfill_daily_summaries()` log and swallow their own failures (garmin_sync.py).
    if let Err(e) = sync::backfill_activities(state).await {
        eprintln!("Activity backfill failed: {}: {}", e.type_name(), e.text());
    }
    if let Err(e) = sync::backfill_daily_summaries(state).await {
        eprintln!("Daily summary backfill failed: {}: {}", e.type_name(), e.text());
    }
    eprintln!("Backfill complete. Generating initial training summary...");
    // `weekly_review()`: the default user, run inline (not queued).
    let settings: Arc<_> = state.settings.clone();
    if let Err(e) = crate::coach::plans::weekly_review(&state.db, &settings, 1).await {
        eprintln!("Initial weekly review failed: {}", e.message());
    }
}
