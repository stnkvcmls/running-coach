//! Port of `app/coach/jobs.py` (the durable AI job queue and the activity-insight jobs) plus the worker
//! side of `app/main.py` (`_worker_run_pending_jobs`, `_reap_stuck_jobs`, the startup reap).
//!
//! The worker runs inside this process as tokio tasks (`scheduler.rs`), so the Python child behind the
//! front door must NOT run its own (ADR-012: `RC_PYTHON_JOBS=0` for the child, `RC_ORIGINAL_JOBS=1`
//! to give the whole worker back to Python).
//!
//! Where the Rust code deliberately differs from the Python (the observable result is the same):
//! * `analyze_activity_force` / `analyze_activity_with_feedback` delete the old insight BEFORE the context is
//!   built (the prompt's "Recent Insights" must not list it: proven by `compare_jobs.py`). Python holds that
//!   delete uncommitted, in its session, across the model call and rolls it back when the call fails. Here the
//!   delete commits at once and a failed job puts the saved rows back (`take_insights` / `restore_insights`):
//!   same final tables, but the old insight is invisible to readers for the length of the call, and lost if
//!   the process dies in between (nothing is locked for minutes, which Python's open write transaction does).
//!   Python's rollback is not reliable either: when the context build commits (a cold threshold / load cache
//!   does) that commit takes the delete with it, so after a failed attempt the old insight is gone; with warm
//!   caches it comes back. Rust always puts it back. Only the state between two failed attempts differs;
//!   the final failure replaces the insight with the error insight in both.
//! * The context builders of `coach/context.rs` that also WRITE (load series extension, threshold
//!   cache) commit immediately; Python commits them with the insight, or rolls them back when the
//!   call fails. They are idempotent caches, so only a failed job can leave a row Python would not.
//! * A panic in a handler (e.g. the `todo!()` skeletons of an unmerged port) is caught and recorded as
//!   that job's error, like Python's `except Exception`, instead of killing the worker.
//! * Web push (`notifications.notify`) is `push.rs` (ADR-013). The failed-job and reaper notifications run inside the
//!   open outcome transaction, as in the original, so an exception from the push abandons the outcome.
//! * `payload_json` that is not valid JSON makes the Python claim raise for the whole batch (nothing is
//!   claimed, the poll fails every 30 s). The Rust claim does the same (rolls back, logs).

use std::sync::Arc;
use std::time::Duration;

use chrono::{NaiveDate, NaiveDateTime};
use serde_json::Value;
use sqlx::{Row, SqlitePool};
use tokio::sync::Semaphore;

use crate::clock;
use crate::push;
use crate::coach::context::{self, Zones};
use crate::coach::plans;
use crate::coach::providers::{AiError, call_ai};
use crate::coach::pytext::{repr_str, str_value};
use crate::config::Settings;
use crate::routes::activities::adherence::{self, ActivityFacts};
use crate::routes::activities::pyval::dumps_py;

/// `DEFAULT_USER_ID` (models.py): the bootstrap user, owner of rows without a `user_id`.
const DEFAULT_USER_ID: i64 = 1;

/// `_JOB_POOL_SIZE` (main.py:37): jobs claimed per poll and jobs executed at the same time.
pub const JOB_POOL_SIZE: usize = 5;

/// `_JOB_TIMEOUT_SECONDS` (jobs.py:56): how long ONE poll waits for its batch before moving on. The jobs
/// themselves keep running and record their own outcome.
pub const JOB_TIMEOUT: Duration = Duration::from_secs(120);

/// `STUCK_JOB_MINUTES` (jobs.py:62): a job `running` longer than this is presumed dead.
pub const STUCK_JOB_MINUTES: i64 = 30;

/// The message a reaped job carries (jobs.py:173).
const INTERRUPTED: &str = "Interrupted (worker restart or timeout)";

fn now_ts() -> String {
    clock::db_timestamp(clock::utc_now())
}

/// `enqueue_job(task_type, payload, user_id)` (jobs.py:35): persist a pending `AIJob`, return its id.
/// `payload_json` is `json.dumps(payload)` (default separators, ASCII escapes); `max_attempts` 3.
pub async fn enqueue_job(
    db: &SqlitePool,
    task_type: &str,
    payload: &Value,
    user_id: i64,
) -> Result<i64, sqlx::Error> {
    let now = now_ts();
    let result = sqlx::query(
        "INSERT INTO ai_jobs (user_id, task_type, payload_json, status, attempts, max_attempts, created_at, updated_at) \
         VALUES (?, ?, ?, 'pending', 0, 3, ?, ?)",
    )
    .bind(user_id)
    .bind(task_type)
    .bind(dumps_py(payload))
    .bind(&now)
    .bind(&now)
    .execute(db)
    .await?;
    Ok(result.last_insert_rowid())
}

// ---------------------------------------------------------------------------------------------
// Errors

/// Any exception a job handler can raise: the provider errors (`AITransientError`/`AIFatalError`/other
/// SDK errors, `providers.rs`) or anything else (`KeyError` of a payload, `ValueError` of an unknown task,
/// a database error). `message()` is `str(exc)`.
#[derive(Debug, Clone, PartialEq)]
pub enum JobError {
    Ai(AiError),
    Other(String),
}

impl JobError {
    pub fn message(&self) -> &str {
        match self {
            Self::Ai(e) => e.message(),
            Self::Other(m) => m,
        }
    }

    fn is_fatal(&self) -> bool {
        matches!(self, Self::Ai(AiError::Fatal(_)))
    }
}

impl From<AiError> for JobError {
    fn from(e: AiError) -> Self {
        Self::Ai(e)
    }
}

impl From<sqlx::Error> for JobError {
    fn from(e: sqlx::Error) -> Self {
        Self::Other(e.to_string())
    }
}

/// Python type name of a `json.loads` value, for the error texts of subscripting it.
fn py_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `payload[key]`: a missing key raises `KeyError` (whose `str` is the key's repr), a payload that is not
/// an object raises the `TypeError` of subscripting it.
fn payload_item<'a>(payload: &'a Value, key: &str) -> Result<&'a Value, JobError> {
    match payload {
        Value::Object(map) => map.get(key).ok_or_else(|| JobError::Other(repr_str(key))),
        Value::Array(_) => Err(JobError::Other("list indices must be integers or slices, not str".into())),
        Value::String(_) => Err(JobError::Other("string indices must be integers, not 'str'".into())),
        other => Err(JobError::Other(format!("'{}' object is not subscriptable", py_type(other)))),
    }
}

/// `payload.get(key)`: a payload that is not an object has no `.get` (`AttributeError`).
fn payload_get<'a>(payload: &'a Value, key: &str) -> Result<Option<&'a Value>, JobError> {
    match payload {
        Value::Object(map) => Ok(map.get(key)),
        other => Err(JobError::Other(format!("'{}' object has no attribute 'get'", py_type(other)))),
    }
}

/// An id as SQLite would compare it for `Query.get(value)`: ints, whole floats, numeric strings, bools.
/// `None` = nothing can match (the activity "is not found").
fn as_row_id(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < 9.0e18).map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Claiming

/// What `_claim_job` / `_claim_pending_jobs` hand to the dispatcher.
#[derive(Debug, Clone, PartialEq)]
pub struct Claimed {
    pub job_id: i64,
    pub task_type: String,
    pub payload: Value,
    pub attempts: i64,
    pub max_attempts: i64,
    pub user_id: i64,
}

const CLAIM_COLUMNS: &str = "id, task_type, payload_json, attempts, max_attempts, user_id, created_at";

fn claimed_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<Claimed, String> {
    let payload_json: Option<String> = row.try_get_unchecked("payload_json").map_err(|e: sqlx::Error| e.to_string())?;
    let text = payload_json.filter(|t| !t.is_empty()).unwrap_or_else(|| "{}".into());
    let payload: Value = serde_json::from_str(&text).map_err(|e| format!("payload_json is not JSON: {e}"))?;
    let get = |c: &str| row.try_get_unchecked::<Option<i64>, _>(c).map(|v| v.unwrap_or(0)).map_err(|e| e.to_string());
    Ok(Claimed {
        job_id: get("id")?,
        task_type: row.try_get_unchecked::<Option<String>, _>("task_type").map_err(|e| e.to_string())?.unwrap_or_default(),
        payload,
        attempts: get("attempts")?,
        max_attempts: get("max_attempts")?,
        user_id: row.try_get_unchecked::<Option<i64>, _>("user_id").map_err(|e| e.to_string())?.unwrap_or(DEFAULT_USER_ID),
    })
}

/// `_claim_job(job_id)` (jobs.py:66): atomically move one job pending -> running. `None` if it is missing or
/// not pending (the `attempts < max_attempts` bound is not checked here, as in Python).
#[allow(dead_code)] // `execute_job`'s half; used by tests and manual runs, not by the worker
pub async fn claim_job(db: &SqlitePool, job_id: i64) -> Result<Option<Claimed>, String> {
    let now = now_ts();
    let mut tx = db.begin().await.map_err(|e| e.to_string())?;
    let row = sqlx::query(&format!(
        "UPDATE ai_jobs SET status = 'running', started_at = ?1, attempts = attempts + 1, updated_at = ?1 \
         WHERE id = ?2 AND status = 'pending' RETURNING {CLAIM_COLUMNS}"
    ))
    .bind(&now)
    .bind(job_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let claimed = row.as_ref().map(claimed_from_row).transpose()?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(claimed)
}

/// `_claim_pending_jobs(limit)` (jobs.py:96): select the oldest `limit` pending jobs with attempts left AND flip
/// them to running in ONE statement (one transaction), so an overlapping poll can never get the same job.
/// Oldest first (`created_at`, then id). An unparsable `payload_json` fails the whole claim (nothing changes).
pub async fn claim_pending_jobs(db: &SqlitePool, limit: i64) -> Result<Vec<Claimed>, String> {
    let now = now_ts();
    let mut tx = db.begin().await.map_err(|e| e.to_string())?;
    let rows = sqlx::query(&format!(
        "UPDATE ai_jobs SET status = 'running', started_at = ?1, attempts = attempts + 1, updated_at = ?1 \
         WHERE id IN (SELECT id FROM ai_jobs WHERE status = 'pending' AND attempts < max_attempts \
                      ORDER BY created_at, id LIMIT ?2) RETURNING {CLAIM_COLUMNS}"
    ))
    .bind(&now)
    .bind(limit)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    // RETURNING has no defined order: restore the oldest-first order the batch was selected in.
    let mut keyed = Vec::with_capacity(rows.len());
    for row in &rows {
        let created: Option<String> = row.try_get_unchecked("created_at").map_err(|e: sqlx::Error| e.to_string())?;
        let claimed = claimed_from_row(row)?; // an error drops `tx`: rollback, nothing claimed
        keyed.push((created, claimed.job_id, claimed));
    }
    keyed.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(keyed.into_iter().map(|(_, _, c)| c).collect())
}

// ---------------------------------------------------------------------------------------------
// Dispatch and outcome

/// `_dispatch(task_type, payload, user_id)` (jobs.py:132).
async fn dispatch(
    db: &SqlitePool,
    settings: &Settings,
    task_type: &str,
    payload: &Value,
    user_id: i64,
) -> Result<(), JobError> {
    match task_type {
        "analyze_activity" => {
            let id = payload_item(payload, "activity_id")?;
            analyze_activity_force(db, settings, id).await
        }
        "analyze_feedback" => {
            let id = payload_item(payload, "activity_id")?;
            analyze_activity_with_feedback(db, settings, id).await
        }
        "generate_plan" => {
            let note = payload_get(payload, "note")?.filter(|n| !n.is_null()).map(str_value);
            plans::generate_training_plan(db, settings, None, user_id, note.as_deref()).await?;
            Ok(())
        }
        "weekly_review" => Ok(plans::weekly_review(db, settings, user_id).await?),
        "generate_briefing" => {
            let id = payload_item(payload, "plan_day_id")?;
            let Some(id) = as_row_id(id) else {
                return Err(JobError::Other(format!("invalid plan_day_id: {}", str_value(id))));
            };
            Ok(plans::generate_briefing(db, settings, id).await?)
        }
        other => Err(JobError::Other(format!("Unknown task_type: {}", repr_str(other)))),
    }
}

/// `_finish_claimed_job(claimed, exc)` (jobs.py:150): record done, or retry (`pending`) / `failed` on an error.
/// Failed = a fatal provider error, or no attempts left. A failed analysis also stores the error insight.
pub async fn finish_claimed_job(db: &SqlitePool, settings: &Settings, claimed: &Claimed, exc: Option<&JobError>) -> Result<(), sqlx::Error> {
    let now = now_ts();
    let mut ended_failed = false;
    let mut job_user_id = claimed.user_id;
    // IMMEDIATE: a read that later upgrades to a write fails at once with SQLITE_BUSY_SNAPSHOT (no busy wait) when
    // another writer committed in between; taking the write lock first makes the wait honour the busy timeout.
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    let row = sqlx::query("SELECT user_id, task_type, attempts FROM ai_jobs WHERE id = ?")
        .bind(claimed.job_id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(row) = row else { return Ok(()) };
    match exc {
        None => {
            sqlx::query("UPDATE ai_jobs SET status = 'done', completed_at = ?1, updated_at = ?1 WHERE id = ?2")
                .bind(&now)
                .bind(claimed.job_id)
                .execute(&mut *tx)
                .await?;
        }
        Some(exc) => {
            // `str(exc)[:1000]`: a slice by code points.
            let message: String = exc.message().chars().take(1000).collect();
            let failed = exc.is_fatal() || claimed.attempts >= claimed.max_attempts;
            sqlx::query(
                "UPDATE ai_jobs SET status = ?1, error_message = ?2, completed_at = ?3, updated_at = ?3 WHERE id = ?4",
            )
            .bind(if failed { "failed" } else { "pending" })
            .bind(&message)
            .bind(&now)
            .bind(claimed.job_id)
            .execute(&mut *tx)
            .await?;
            if failed {
                ended_failed = true;
                job_user_id = row.try_get_unchecked::<Option<i64>, _>("user_id")?.unwrap_or(DEFAULT_USER_ID);
                let task_type: Option<String> = row.try_get_unchecked("task_type")?;
                let attempts: Option<i64> = row.try_get_unchecked("attempts")?;
                // Inside the open transaction on its connection, like the original's session (see `push::notify`); an
                // exception from it (not a 404/410 or any other HTTP status) abandons the outcome, as in Python.
                push::notify(
                    &mut tx,
                    settings,
                    job_user_id,
                    "system_health",
                    "A background job failed",
                    &format!(
                        "{} failed after {} attempts: {message}",
                        task_type.unwrap_or_default(),
                        attempts.unwrap_or(0)
                    ),
                    Some("/settings"),
                )
                .await
                .map_err(notify_error)?;
            }
        }
    }
    tx.commit().await?;

    if let (true, Some(exc)) = (ended_failed, exc)
        && matches!(claimed.task_type.as_str(), "analyze_activity" | "analyze_feedback")
        && let Some(id) = claimed.payload.get("activity_id").filter(|v| !v.is_null())
    {
        // `_save_error_insight(activity_id, exc, job_user_id)`: an id nothing can match writes nothing useful.
        match as_row_id(id) {
            Some(activity_id) => save_error_insight(db, activity_id, exc, job_user_id).await,
            None => eprintln!("Failed to save error insight for activity {}", str_value(id)),
        }
    }
    Ok(())
}

/// `reap_stuck_jobs(older_than_minutes)` (jobs.py:195): a job `running` since before the cutoff (or with no
/// `started_at`) goes back to `pending`, or to `failed` when it is out of attempts. Returns how many.
pub async fn reap_stuck_jobs(db: &SqlitePool, settings: &Settings, older_than_minutes: i64) -> Result<u64, sqlx::Error> {
    let now_at = clock::utc_now();
    let now = clock::db_timestamp(now_at);
    let cutoff = now_at - chrono::Duration::minutes(older_than_minutes);
    // IMMEDIATE: a read that later upgrades to a write fails at once with SQLITE_BUSY_SNAPSHOT (no busy wait) when
    // another writer committed in between; taking the write lock first makes the wait honour the busy timeout.
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    let running = sqlx::query("SELECT id, user_id, task_type, attempts, max_attempts, started_at FROM ai_jobs WHERE status = 'running'")
        .fetch_all(&mut *tx)
        .await?;
    let mut reaped = 0;
    for job in &running {
        let started: Option<String> = job.try_get_unchecked("started_at")?;
        let started = started.and_then(|t| parse_naive(&t));
        if started.is_some_and(|s| s >= cutoff) {
            continue;
        }
        let attempts = job.try_get_unchecked::<Option<i64>, _>("attempts")?.unwrap_or(0);
        let max_attempts = job.try_get_unchecked::<Option<i64>, _>("max_attempts")?.unwrap_or(0);
        let id = job.try_get_unchecked::<Option<i64>, _>("id")?.unwrap_or(0);
        let failed = attempts >= max_attempts;
        sqlx::query(
            "UPDATE ai_jobs SET status = ?1, error_message = ?2, completed_at = ?3, updated_at = ?3 WHERE id = ?4",
        )
        .bind(if failed { "failed" } else { "pending" })
        .bind(INTERRUPTED)
        .bind(&now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        if failed {
            let user_id = job.try_get_unchecked::<Option<i64>, _>("user_id")?.unwrap_or(DEFAULT_USER_ID);
            let task_type: Option<String> = job.try_get_unchecked("task_type")?;
            push::notify(
                &mut tx,
                settings,
                user_id,
                "system_health",
                "A background job failed",
                &format!("{} failed after {attempts} attempts: {INTERRUPTED}", task_type.unwrap_or_default()),
                Some("/settings"),
            )
            .await
            .map_err(notify_error)?;
        }
        reaped += 1;
    }
    if reaped > 0 {
        tx.commit().await?;
        eprintln!("Reaped {reaped} stuck running AI job(s)");
    }
    Ok(reaped)
}

/// A stored DATETIME as SQLAlchemy writes it (`YYYY-MM-DD HH:MM:SS[.ffffff]`).
fn parse_naive(text: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(text.trim(), "%Y-%m-%d %H:%M:%S%.f").ok()
}

/// A `push::notify` exception as the `sqlx::Error` the callers of the job outcome code already handle.
fn notify_error(e: push::NotifyError) -> sqlx::Error {
    match e {
        push::NotifyError::Db(e) => e,
        other => sqlx::Error::Protocol(other.to_string()),
    }
}

/// What a handler panic looks like as `str(exc)`.
fn panic_text(e: tokio::task::JoinError) -> String {
    match e.try_into_panic() {
        Ok(p) => p
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| p.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "handler panicked".into()),
        Err(_) => "handler was cancelled".into(),
    }
}

/// `_run_claimed_job(claimed)` (jobs.py:241): dispatch an already claimed job and record its outcome.
pub async fn run_claimed_job(db: &SqlitePool, settings: &Arc<Settings>, claimed: Claimed) {
    // The handler runs on its own task so a panic is an error of this job only (Python: `except Exception`).
    let outcome = {
        let (db, settings, claimed) = (db.clone(), settings.clone(), claimed.clone());
        tokio::spawn(async move { dispatch(&db, &settings, &claimed.task_type, &claimed.payload, claimed.user_id).await })
            .await
            .unwrap_or_else(|e| Err(JobError::Other(panic_text(e))))
    };
    let exc = match outcome {
        Ok(()) => match finish_claimed_job(db, settings, &claimed, None).await {
            Ok(()) => return,
            Err(e) => JobError::Other(e.to_string()), // Python: the failure of `_finish` lands in `except`
        },
        Err(exc) => exc,
    };
    eprintln!(
        "Job {} ({}) failed on attempt {}/{}: {}",
        claimed.job_id,
        claimed.task_type,
        claimed.attempts,
        claimed.max_attempts,
        exc.message()
    );
    if let Err(e) = finish_claimed_job(db, settings, &claimed, Some(&exc)).await {
        eprintln!("Job {}: recording the outcome failed: {e}", claimed.job_id);
    }
}

/// `execute_job(job_id)` (jobs.py:258): claim and execute one job synchronously (tests, manual runs).
#[allow(dead_code)] // tests and manual runs; the worker claims batches instead
pub async fn execute_job(db: &SqlitePool, settings: &Arc<Settings>, job_id: i64) -> Result<(), String> {
    if let Some(claimed) = claim_job(db, job_id).await? {
        run_claimed_job(db, settings, claimed).await;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// The worker (main.py:609 `_worker_run_pending_jobs`, :602 `_reap_stuck_jobs`)

/// The job worker: claims batches and executes them on at most `JOB_POOL_SIZE` concurrent tasks.
#[derive(Clone)]
pub struct JobWorker {
    db: SqlitePool,
    settings: Arc<Settings>,
    /// The thread pool: a claimed job holds no permit while it waits, like a task queued on the executor.
    pool: Arc<Semaphore>,
    timeout: Duration,
}

impl JobWorker {
    pub fn new(db: SqlitePool, settings: Arc<Settings>) -> Self {
        Self { db, settings, pool: Arc::new(Semaphore::new(JOB_POOL_SIZE)), timeout: JOB_TIMEOUT }
    }

    /// One poll: claim up to `JOB_POOL_SIZE` oldest pending jobs and run them concurrently. The poll waits at
    /// most `timeout` for the whole batch; a job that runs longer finishes (and records itself) in the
    /// background, the poll just stops waiting for it.
    pub async fn poll(&self) -> Result<(), String> {
        let claimed = claim_pending_jobs(&self.db, JOB_POOL_SIZE as i64).await?;
        if claimed.is_empty() {
            return Ok(());
        }
        let mut handles: Vec<(i64, tokio::task::JoinHandle<()>)> = claimed
            .into_iter()
            .map(|job| {
                let (worker, id) = (self.clone(), job.job_id);
                let handle = tokio::spawn(async move {
                    let _slot = worker.pool.acquire().await;
                    run_claimed_job(&worker.db, &worker.settings, job).await;
                });
                (id, handle)
            })
            .collect();
        let waited = tokio::time::timeout(self.timeout, async {
            for (id, handle) in &mut handles {
                if let Err(e) = handle.await {
                    eprintln!("Worker: unexpected error executing job {id}: {e}");
                }
            }
        })
        .await;
        if waited.is_err() {
            for (id, handle) in handles.iter().filter(|(_, h)| !h.is_finished()) {
                eprintln!(
                    "Worker: job {id} still running past {}s timeout; continuing in the background, worker moving on to the next poll",
                    self.timeout.as_secs()
                );
                let _ = handle;
            }
        }
        Ok(())
    }

    /// `_reap_stuck_jobs`: the 10-minute reaper (`older_than_minutes` = `STUCK_JOB_MINUTES`).
    pub async fn reap(&self) -> Result<(), String> {
        reap_stuck_jobs(&self.db, &self.settings, STUCK_JOB_MINUTES).await.map(|_| ()).map_err(|e| e.to_string())
    }

    /// The startup reap (main.py:688): nothing can be running before the worker starts, so every `running`
    /// job is left over from a previous process.
    pub async fn reap_all_at_startup(&self) {
        if let Err(e) = reap_stuck_jobs(&self.db, &self.settings, 0).await {
            eprintln!("Startup stuck AI job reaping failed: {e}");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Activity insights

type JobResult = Result<(), JobError>;

/// `db.query(Activity).get(id)`: NOT scoped to a user (the job payload carries only the id).
async fn load_activity_any(db: &SqlitePool, id: i64) -> Result<Option<context::Activity>, sqlx::Error> {
    let row = sqlx::query("SELECT * FROM activities WHERE id = ? LIMIT 1").bind(id).fetch_optional(db).await?;
    row.as_ref().map(context::Activity::from_row).transpose()
}

/// `_load_zones`, `_load_zone_configs`, `_format_activity_context(activity, ...)`; `with_db` is the `db=db` argument
/// (the personal-record block) that only some callers pass.
async fn activity_context(
    db: &SqlitePool,
    activity: &context::Activity,
    user_id: i64,
    with_db: bool,
) -> Result<String, sqlx::Error> {
    let by_metric = context::load_zones(db).await?;
    let zc = context::load_zone_configs(db, user_id).await?;
    let zones = Zones {
        by_metric: Some(&by_metric),
        hr: &zc.hr,
        pace: &zc.pace,
        threshold_hr: zc.threshold_hr,
        threshold_pace: zc.threshold_pace,
    };
    context::format_activity_context(activity, &zones, with_db.then_some(db)).await
}

fn reference_date(activity: &context::Activity) -> Option<NaiveDate> {
    activity.started_at.map(|d| d.date())
}

/// Store the insight of `activity` and mark it analysed. `replace` also removes the old insights first (the force
/// and feedback jobs), all in one transaction.
async fn store_insight(
    db: &SqlitePool,
    user_id: i64,
    activity_id: i64,
    answer: &(String, String, String),
    replace: bool,
) -> Result<(), sqlx::Error> {
    let mut tx = db.begin().await?;
    if replace {
        sqlx::query("DELETE FROM insights WHERE user_id = ? AND trigger_type = 'activity' AND trigger_id = ?")
            .bind(user_id)
            .bind(activity_id)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query(
        "INSERT INTO insights (user_id, created_at, trigger_type, trigger_id, content, summary, category) \
         VALUES (?, ?, 'activity', ?, ?, ?, ?)",
    )
    .bind(user_id)
    .bind(now_ts())
    .bind(activity_id)
    .bind(&answer.0)
    .bind(&answer.1)
    .bind(&answer.2)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE activities SET ai_analyzed = 1 WHERE id = ?").bind(activity_id).execute(&mut *tx).await?;
    tx.commit().await
}

/// An insight row removed by a re-analysis, kept so a job that fails can put it back.
struct SavedInsight {
    id: Option<i64>,
    user_id: Option<i64>,
    created_at: Option<String>,
    trigger_type: Option<String>,
    trigger_id: Option<i64>,
    content: Option<String>,
    summary: Option<String>,
    category: Option<String>,
}

/// `db.query(Insight).filter(user, 'activity', activity).delete()` at the top of the force and feedback jobs: the old
/// insight must be gone before the context is built (it would otherwise be listed under "Recent Insights").
async fn take_insights(db: &SqlitePool, user_id: i64, activity_id: i64) -> Result<Vec<SavedInsight>, sqlx::Error> {
    const FILTER: &str = "WHERE user_id = ? AND trigger_type = 'activity' AND trigger_id = ?";
    let rows = sqlx::query(&format!("SELECT * FROM insights {FILTER}")).bind(user_id).bind(activity_id).fetch_all(db).await?;
    let mut saved = Vec::with_capacity(rows.len());
    for r in &rows {
        saved.push(SavedInsight {
            id: r.try_get_unchecked("id")?,
            user_id: r.try_get_unchecked("user_id")?,
            created_at: r.try_get_unchecked("created_at")?,
            trigger_type: r.try_get_unchecked("trigger_type")?,
            trigger_id: r.try_get_unchecked("trigger_id")?,
            content: r.try_get_unchecked("content")?,
            summary: r.try_get_unchecked("summary")?,
            category: r.try_get_unchecked("category")?,
        });
    }
    sqlx::query(&format!("DELETE FROM insights {FILTER}")).bind(user_id).bind(activity_id).execute(db).await?;
    Ok(saved)
}

/// The rollback of `take_insights` (Python's session simply never committed the delete).
async fn restore_insights(db: &SqlitePool, saved: &[SavedInsight]) {
    for s in saved {
        let put = sqlx::query(
            "INSERT OR IGNORE INTO insights (id, user_id, created_at, trigger_type, trigger_id, content, summary, category) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(s.id)
        .bind(s.user_id)
        .bind(&s.created_at)
        .bind(&s.trigger_type)
        .bind(s.trigger_id)
        .bind(&s.content)
        .bind(&s.summary)
        .bind(&s.category)
        .execute(db)
        .await;
        if let Err(e) = put {
            eprintln!("Could not put insight {:?} back: {e}", s.id);
        }
    }
}

/// `analyze_activity_force(activity_id)` (jobs.py:316): a fresh insight, replacing any existing one. A missing
/// activity is a warning and a normal return (the job ends `done`).
pub async fn analyze_activity_force(db: &SqlitePool, settings: &Settings, activity_id: &Value) -> JobResult {
    let Some(id) = as_row_id(activity_id) else {
        eprintln!("Activity {} not found for re-analysis", str_value(activity_id));
        return Ok(());
    };
    let Some(activity) = load_activity_any(db, id).await? else {
        eprintln!("Activity {id} not found for re-analysis");
        return Ok(());
    };
    let user_id = activity.user_id.filter(|u| *u != 0).unwrap_or(DEFAULT_USER_ID);
    let saved = take_insights(db, user_id, activity.id).await?;
    let result: JobResult = async {
        let ctx = activity_context(db, &activity, user_id, true).await?;
        let full = context::build_context(db, "activity", &ctx, reference_date(&activity), user_id).await?;
        let answer = call_ai(db, settings, &full, "activity", user_id, None).await?;
        store_insight(db, user_id, activity.id, &answer, true).await?;
        Ok(())
    }
    .await;
    if let Err(e) = &result {
        eprintln!("AI re-analysis failed for activity {id}: {}", e.message());
        restore_insights(db, &saved).await;
    }
    result
}

/// The `## User Feedback` lines (jobs.py:366-385). `rating`/`tags`/`text` are the activity's `feedback_*` columns.
fn feedback_parts(rating: Option<&str>, tags: Option<&str>, text: Option<&str>) -> Vec<String> {
    let mut parts = Vec::new();
    match rating {
        Some("good") => parts.push("The runner reported this workout went well.".to_string()),
        Some("bad") => {
            parts.push("The runner reported issues with this workout.".to_string());
            if let Some(raw) = tags.filter(|t| !t.is_empty())
                && let Some(joined) = join_tags(raw)
            {
                parts.push(format!("Issues reported: {joined}"));
            }
            if let Some(text) = text.filter(|t| !t.is_empty()) {
                parts.push(format!("Additional comments: \"{text}\""));
            }
        }
        _ => {}
    }
    parts
}

/// `json.loads(tags)` then `if tags: ', '.join(tags)` inside `except (JSONDecodeError, TypeError)`: `None` when the
/// text is not JSON, is falsy, or does not join (a number, a list holding a non-string).
fn join_tags(raw: &str) -> Option<String> {
    let strings = |items: Vec<&Value>| items.into_iter().map(|v| v.as_str().map(str::to_string)).collect::<Option<Vec<_>>>();
    match serde_json::from_str::<Value>(raw).ok()? {
        Value::Array(items) if !items.is_empty() => strings(items.iter().collect()).map(|s| s.join(", ")),
        Value::Object(map) if !map.is_empty() => Some(map.keys().cloned().collect::<Vec<_>>().join(", ")),
        // `', '.join("abc")` iterates the characters.
        Value::String(s) if !s.is_empty() => Some(s.chars().map(String::from).collect::<Vec<_>>().join(", ")),
        _ => None,
    }
}

/// `analyze_activity_with_feedback(activity_id)` (jobs.py:345): like the force job, plus the runner's feedback; the
/// personal-record block of the activity context is NOT included (the original passes no `db`).
pub async fn analyze_activity_with_feedback(db: &SqlitePool, settings: &Settings, activity_id: &Value) -> JobResult {
    let Some(id) = as_row_id(activity_id) else {
        eprintln!("Activity {} not found for feedback analysis", str_value(activity_id));
        return Ok(());
    };
    let Some(activity) = load_activity_any(db, id).await? else {
        eprintln!("Activity {id} not found for feedback analysis");
        return Ok(());
    };
    let user_id = activity.user_id.filter(|u| *u != 0).unwrap_or(DEFAULT_USER_ID);
    let saved = take_insights(db, user_id, activity.id).await?;
    let result: JobResult = async {
        let mut ctx = activity_context(db, &activity, user_id, false).await?;
        let row = sqlx::query("SELECT feedback_rating, feedback_tags, feedback_text FROM activities WHERE id = ?")
            .bind(activity.id)
            .fetch_one(db)
            .await?;
        let get = |c: &str| row.try_get_unchecked::<Option<String>, _>(c);
        let parts = feedback_parts(get("feedback_rating")?.as_deref(), get("feedback_tags")?.as_deref(), get("feedback_text")?.as_deref());
        if !parts.is_empty() {
            ctx.push_str("\n\n## User Feedback\n");
            ctx.push_str(&parts.join("\n"));
        }
        let full = context::build_context(db, "activity", &ctx, reference_date(&activity), user_id).await?;
        let answer = call_ai(db, settings, &full, "activity", user_id, None).await?;
        store_insight(db, user_id, activity.id, &answer, true).await?;
        Ok(())
    }
    .await;
    if let Err(e) = &result {
        eprintln!("AI feedback analysis failed for activity {id}: {}", e.message());
        restore_insights(db, &saved).await;
    }
    result
}

/// `adherence.format_adherence_context(adherence)` (adherence.py:783) over the `WorkoutAdherence` JSON.
fn format_adherence_context(a: &Value) -> String {
    let num = |k: &str| a.get(k).and_then(Value::as_f64);
    let text = |k: &str| a.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
    let mut lines = vec![format!("## Workout Adherence\n{}", a.get("summary").and_then(Value::as_str).unwrap_or(""))];
    if let (Some(planned), Some(actual)) = (num("planned_distance_m"), num("actual_distance_m")) {
        let rest = match num("actual_rest_distance_m").filter(|r| *r != 0.0) {
            Some(r) => format!(" (+{} m rest)", r.round_ties_even() as i64),
            None => String::new(),
        };
        let pct = num("distance_pct").map(|p| format!(" ({p:.0}%)")).unwrap_or_default();
        lines.push(format!(
            "Distance (running only): planned {:.2} km / actual {:.2} km{rest}{pct}",
            planned / 1000.0,
            actual / 1000.0
        ));
    }
    if let (Some(planned), Some(actual)) = (text("planned_pace_display"), text("actual_pace_display")) {
        lines.push(format!("Pace: planned {planned} / actual {actual}"));
    }
    if let Some(delta) = num("pace_delta_sec_per_km") {
        let direction = if delta > 0.0 { "slower" } else { "faster" };
        lines.push(format!("Pace vs plan: {:.0}s/km {direction}", delta.abs()));
    }
    if let (Some(planned), Some(laps)) = (a.get("planned_intervals").and_then(Value::as_i64), a.get("actual_laps").and_then(Value::as_i64)) {
        lines.push(format!("Intervals: {planned} planned / {laps} laps executed"));
    }
    lines.push(format!("Adherence score: {:.0}/100", num("adherence_score").unwrap_or(0.0)));
    if let Some(intervals) = a.get("intervals").and_then(Value::as_array).filter(|i| !i.is_empty()) {
        lines.push("Per-interval execution:".to_string());
        for iv in intervals {
            let label = iv.get("label").and_then(Value::as_str).unwrap_or("");
            if iv.get("matched").and_then(Value::as_bool) != Some(true) {
                lines.push(format!("- {label}: missed (no matching lap)"));
                continue;
            }
            let mut parts = Vec::new();
            if let Some(d) = iv.get("actual_distance_m").and_then(Value::as_f64) {
                parts.push(format!("{:.2} km", d / 1000.0));
            }
            if let Some(p) = iv.get("actual_pace_display").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                parts.push(format!("@ {p}"));
            }
            if let Some(d) = iv.get("pace_delta_sec_per_km").and_then(Value::as_f64).filter(|d| *d != 0.0) {
                let sign = if d > 0.0 { "+" } else { "-" };
                parts.push(format!("({sign}{:.0}s/km)", d.abs()));
            }
            lines.push(if parts.is_empty() { format!("- {label}") } else { format!("- {label}: {}", parts.join(" ")) });
        }
    }
    lines.join("\n")
}

/// `analyze_activity(activity)` (jobs.py:263): the insight for a new activity, with the workout adherence section when
/// a workout was scheduled that day. Every error is logged and swallowed. Only `backfill_missing_insights` calls it.
pub async fn analyze_activity(db: &SqlitePool, settings: &Settings, activity: &context::Activity) {
    let user_id = activity.user_id.filter(|u| *u != 0).unwrap_or(DEFAULT_USER_ID);
    let result: Result<(), String> = async {
        let mut ctx = activity_context(db, activity, user_id, true).await.map_err(|e| e.to_string())?;
        if let Some(date) = reference_date(activity) {
            let event = sqlx::query(
                "SELECT raw_json FROM garmin_calendar_events WHERE user_id = ? AND date = ? AND event_type = 'workout' LIMIT 1",
            )
            .bind(user_id)
            .bind(date.format("%Y-%m-%d").to_string())
            .fetch_optional(db)
            .await
            .map_err(|e| e.to_string())?;
            let raw: Option<String> = match &event {
                Some(r) => r.try_get_unchecked("raw_json").map_err(|e: sqlx::Error| e.to_string())?,
                None => None,
            };
            if let Some(raw) = raw.filter(|r| !r.is_empty()) {
                let steps = adherence::parse_workout_steps(&raw).map_err(|()| "workout steps do not parse".to_string())?;
                let facts = ActivityFacts {
                    splits_json: activity.splits_json.clone(),
                    laps_json: activity.laps_json.clone(),
                    avg_pace_min_km: activity.avg_pace_min_km,
                    distance_m: activity.distance_m,
                };
                if let Some(result) = adherence::compute_adherence(&facts, &steps) {
                    ctx.push_str("\n\n");
                    ctx.push_str(&format_adherence_context(&result));
                }
            }
        }
        let full = context::build_context(db, "activity", &ctx, reference_date(activity), user_id)
            .await
            .map_err(|e| e.to_string())?;
        let answer = call_ai(db, settings, &full, "activity", user_id, None).await.map_err(|e| e.to_string())?;
        store_insight(db, user_id, activity.id, &answer, false).await.map_err(|e| e.to_string())?;
        push::notify_pool(db, settings, user_id, "insight", "New coaching insight", &answer.1, Some(&format!("/activities/{}", activity.id)))
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }
    .await;
    if let Err(e) = result {
        eprintln!("AI analysis failed for activity {}: {e}", activity.id);
    }
}

/// `backfill_missing_insights(user_id)` (jobs.py:407): analyse the last 7 days of activities that have no insight yet.
/// Nothing in the app calls it (not the original either); kept for parity.
#[allow(dead_code)]
pub async fn backfill_missing_insights(db: &SqlitePool, settings: &Settings, user_id: i64) -> Result<(), sqlx::Error> {
    let cutoff = clock::db_timestamp(clock::utc_now() - chrono::Duration::days(7));
    let rows = sqlx::query(
        "SELECT * FROM activities WHERE user_id = ? AND started_at >= ? AND ai_analyzed = 0 ORDER BY started_at ASC",
    )
    .bind(user_id)
    .bind(cutoff)
    .fetch_all(db)
    .await?;
    eprintln!("Backfilling insights for {} activities", rows.len());
    for row in &rows {
        analyze_activity(db, settings, &context::Activity::from_row(row)?).await;
    }
    eprintln!("Insight backfill complete");
    Ok(())
}

/// `_save_error_insight(activity_id, exc, user_id)` (jobs.py:462): the failure insight the UI shows with a retry hint.
/// Errors are logged and swallowed.
pub async fn save_error_insight(db: &SqlitePool, activity_id: i64, exc: &JobError, user_id: i64) {
    let (content, summary) = match exc {
        JobError::Ai(AiError::Transient(_)) => (
            "**Analysis temporarily unavailable**\n\n\
             The AI service returned a rate-limit or server error after multiple retries. \
             This is usually short-lived \u{2014} use **Re-analyze** to try again in a moment.",
            "AI service temporarily unavailable \u{2014} use Re-analyze to retry",
        ),
        JobError::Ai(AiError::Fatal(_)) => (
            "**Analysis configuration error**\n\n\
             The AI request was rejected due to a credential or model error. \
             Check your API key and model selection in **Settings**, then use **Re-analyze**.",
            "AI configuration error \u{2014} check Settings and use Re-analyze",
        ),
        _ => (
            "**Analysis failed unexpectedly**\n\n\
             An unexpected error occurred. Use **Re-analyze** to retry, \
             or check Settings if the problem persists.",
            "Analysis failed \u{2014} use Re-analyze to retry",
        ),
    };
    let write = async {
        let mut tx = db.begin().await?;
        sqlx::query("DELETE FROM insights WHERE user_id = ? AND trigger_type = 'activity' AND trigger_id = ?")
            .bind(user_id)
            .bind(activity_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO insights (user_id, created_at, trigger_type, trigger_id, content, summary, category) \
             VALUES (?, ?, 'activity', ?, ?, ?, 'recommendation')",
        )
        .bind(user_id)
        .bind(now_ts())
        .bind(activity_id)
        .bind(content)
        .bind(summary)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    };
    if let Err(e) = write.await {
        eprintln!("Failed to save error insight for activity {activity_id}: {e}");
    }
}

#[cfg(test)]
mod tests;
