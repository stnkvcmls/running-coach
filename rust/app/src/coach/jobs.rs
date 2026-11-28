//! Port of the insert half of `app/coach/jobs.py`: `enqueue_job`. The WORKER is not ported: the Python
//! original (the child process behind the front door) keeps polling `ai_jobs` every 30 s
//! (`app/main.py:741`, `_worker_run_pending_jobs`) and executes what Rust enqueues.
//! Owner of the rest of this module: the `jobs` port.

use serde_json::Value;
use sqlx::SqlitePool;

use crate::clock;
use crate::routes::activities::pyval::dumps_py;

/// `enqueue_job(task_type, payload, user_id)` (jobs.py:35): persist a pending `AIJob`, return its id.
/// `payload_json` is `json.dumps(payload)` (default separators, ASCII escapes); `max_attempts` 3.
pub async fn enqueue_job(
    db: &SqlitePool,
    task_type: &str,
    payload: &Value,
    user_id: i64,
) -> Result<i64, sqlx::Error> {
    let now = clock::db_timestamp(clock::utc_now());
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
