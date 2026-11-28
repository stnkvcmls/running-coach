//! Tests of `coach/jobs.rs` against an in-memory SQLite database (the two tables the queue touches).

use serde_json::json;
use sqlx::sqlite::SqlitePoolOptions;

use super::*;

async fn db() -> SqlitePool {
    let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.expect("memory db");
    for ddl in [
        "CREATE TABLE ai_jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, user_id INTEGER NOT NULL, task_type VARCHAR(50) NOT NULL, \
         payload_json TEXT, status VARCHAR(20) NOT NULL, attempts INTEGER NOT NULL, max_attempts INTEGER NOT NULL, \
         error_message TEXT, created_at DATETIME, updated_at DATETIME, started_at DATETIME, completed_at DATETIME)",
        "CREATE TABLE insights (id INTEGER PRIMARY KEY AUTOINCREMENT, user_id INTEGER, created_at DATETIME, \
         trigger_type TEXT, trigger_id INTEGER, content TEXT, summary TEXT, category TEXT)",
    ] {
        sqlx::query(ddl).execute(&pool).await.expect("ddl");
    }
    pool
}

async fn job(pool: &SqlitePool, task: &str, payload: Option<&str>, status: &str, attempts: i64, created: &str) -> i64 {
    sqlx::query(
        "INSERT INTO ai_jobs (user_id, task_type, payload_json, status, attempts, max_attempts, created_at) VALUES (1, ?, ?, ?, ?, 3, ?)",
    )
    .bind(task)
    .bind(payload)
    .bind(status)
    .bind(attempts)
    .bind(created)
    .execute(pool)
    .await
    .expect("insert")
    .last_insert_rowid()
}

async fn state(pool: &SqlitePool, id: i64) -> (String, i64, Option<String>) {
    let r = sqlx::query("SELECT status, attempts, error_message FROM ai_jobs WHERE id = ?")
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("row");
    (r.get("status"), r.get("attempts"), r.get("error_message"))
}

fn claimed(id: i64, task: &str, payload: Value, attempts: i64) -> Claimed {
    Claimed { job_id: id, task_type: task.into(), payload, attempts, max_attempts: 3, user_id: 1 }
}

#[tokio::test]
async fn claim_takes_the_oldest_pending_with_attempts_left() {
    let pool = db().await;
    let late = job(&pool, "analyze_activity", Some("{\"activity_id\": 2}"), "pending", 0, "2026-06-23 10:00:02.000000").await;
    let early = job(&pool, "weekly_review", None, "pending", 1, "2026-06-23 10:00:01.000000").await;
    let running = job(&pool, "x", None, "running", 1, "2026-06-23 10:00:00.000000").await;
    let spent = job(&pool, "x", None, "pending", 3, "2026-06-23 10:00:00.500000").await;
    let third = job(&pool, "x", Some("{}"), "pending", 0, "2026-06-23 10:00:03.000000").await;
    let got = claim_pending_jobs(&pool, 2).await.expect("claim");
    assert_eq!(got.iter().map(|c| c.job_id).collect::<Vec<_>>(), [early, late]);
    assert_eq!((got[0].attempts, got[0].payload.clone()), (2, json!({})), "NULL payload is {{}}, attempts bumped");
    assert_eq!(got[1].payload, json!({"activity_id": 2}));
    assert_eq!(state(&pool, early).await.0, "running");
    assert_eq!(state(&pool, third).await.0, "pending", "past the limit");
    assert_eq!(state(&pool, running).await, ("running".into(), 1, None));
    assert_eq!(state(&pool, spent).await, ("pending".into(), 3, None));
    assert_eq!(claim_pending_jobs(&pool, 5).await.expect("claim").len(), 1, "a second poll gets only what is left");
}

#[tokio::test]
async fn claim_job_only_takes_a_pending_job_and_ignores_the_attempt_bound() {
    let pool = db().await;
    let spent = job(&pool, "x", Some("{\"a\": 1}"), "pending", 3, "2026-06-23 10:00:00.000000").await;
    let running = job(&pool, "x", None, "running", 1, "2026-06-23 10:00:00.000000").await;
    assert_eq!(claim_job(&pool, spent).await.expect("claim").map(|c| c.attempts), Some(4));
    assert_eq!(claim_job(&pool, spent).await.expect("claim"), None);
    assert_eq!(claim_job(&pool, running).await.expect("claim"), None);
    assert_eq!(claim_job(&pool, 999).await.expect("claim"), None);
}

#[tokio::test]
async fn a_bad_payload_fails_the_whole_claim_and_changes_nothing() {
    let pool = db().await;
    let good = job(&pool, "x", Some("{}"), "pending", 0, "2026-06-23 10:00:00.000000").await;
    job(&pool, "x", Some("{nope"), "pending", 0, "2026-06-23 10:00:01.000000").await;
    assert!(claim_pending_jobs(&pool, 5).await.is_err());
    assert_eq!(state(&pool, good).await, ("pending".into(), 0, None));
}

#[tokio::test]
async fn finish_applies_the_done_retry_and_failed_rules() {
    let pool = db().await;
    let id = job(&pool, "weekly_review", None, "running", 1, "2026-06-23 10:00:00.000000").await;
    let c = |attempts| claimed(id, "weekly_review", json!({}), attempts);
    finish_claimed_job(&pool, &Settings::from_env(), &c(1), None).await.expect("done");
    assert_eq!(state(&pool, id).await.0, "done");

    let transient = JobError::Ai(AiError::Transient("rate limited".into()));
    finish_claimed_job(&pool, &Settings::from_env(), &c(2), Some(&transient)).await.expect("retry");
    assert_eq!(state(&pool, id).await, ("pending".into(), 1, Some("rate limited".into())));
    finish_claimed_job(&pool, &Settings::from_env(), &c(3), Some(&transient)).await.expect("exhausted");
    assert_eq!(state(&pool, id).await.0, "failed", "no attempts left");

    let fatal = JobError::Ai(AiError::Fatal("bad key".into()));
    finish_claimed_job(&pool, &Settings::from_env(), &c(1), Some(&fatal)).await.expect("fatal");
    assert_eq!(state(&pool, id).await, ("failed".into(), 1, Some("bad key".into())), "fatal fails at once");

    let other = JobError::Other("\u{e9}".repeat(1500));
    finish_claimed_job(&pool, &Settings::from_env(), &c(1), Some(&other)).await.expect("other");
    let (status, _, message) = state(&pool, id).await;
    assert_eq!((status.as_str(), message.map(|m| m.chars().count())), ("pending", Some(1000)), "other errors retry; cut at 1000 chars");
    finish_claimed_job(&pool, &Settings::from_env(), &claimed(999, "x", json!({}), 1), Some(&other)).await.expect("a vanished job is ignored");
}

#[tokio::test]
async fn a_failed_analysis_leaves_an_error_insight_that_replaces_the_old_one() {
    let pool = db().await;
    sqlx::query(
        "INSERT INTO insights (user_id, trigger_type, trigger_id, content, summary, category) VALUES (1, 'activity', 7, 'old', 'old', 'workout_analysis')",
    )
    .execute(&pool)
    .await
    .expect("seed");
    let id = job(&pool, "analyze_activity", Some("{\"activity_id\": 7}"), "running", 3, "2026-06-23 10:00:00.000000").await;
    let c = claimed(id, "analyze_activity", json!({"activity_id": 7}), 3);
    finish_claimed_job(&pool, &Settings::from_env(), &c, Some(&JobError::Ai(AiError::Transient("x".into())))).await.expect("finish");
    let rows = sqlx::query("SELECT summary, category FROM insights WHERE trigger_id = 7").fetch_all(&pool).await.expect("rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<String, _>("summary"), "AI service temporarily unavailable \u{2014} use Re-analyze to retry");
    assert_eq!(rows[0].get::<String, _>("category"), "recommendation");
    save_error_insight(&pool, 7, &JobError::Ai(AiError::Fatal("x".into())), 1).await;
    let summary: String = sqlx::query_scalar("SELECT summary FROM insights WHERE trigger_id = 7").fetch_one(&pool).await.expect("one row");
    assert_eq!(summary, "AI configuration error \u{2014} check Settings and use Re-analyze");
    save_error_insight(&pool, 7, &JobError::Other("x".into()), 1).await;
    let summary: String = sqlx::query_scalar("SELECT summary FROM insights WHERE trigger_id = 7").fetch_one(&pool).await.expect("one row");
    assert_eq!(summary, "Analysis failed \u{2014} use Re-analyze to retry");
}

async fn running_job(pool: &SqlitePool, attempts: i64, started: Option<String>) -> i64 {
    sqlx::query("INSERT INTO ai_jobs (user_id, task_type, status, attempts, max_attempts, started_at) VALUES (1, 'x', 'running', ?, 3, ?)")
        .bind(attempts)
        .bind(started)
        .execute(pool)
        .await
        .expect("insert")
        .last_insert_rowid()
}

#[tokio::test]
async fn reaping_puts_stale_jobs_back_or_fails_them() {
    let pool = db().await;
    let ago = |minutes| Some(clock::db_timestamp(clock::utc_now() - chrono::Duration::minutes(minutes)));
    let fresh = running_job(&pool, 1, ago(5)).await;
    let stale = running_job(&pool, 1, ago(45)).await;
    let spent = running_job(&pool, 3, ago(45)).await;
    let unstarted = running_job(&pool, 1, None).await;
    assert_eq!(reap_stuck_jobs(&pool, &Settings::from_env(), STUCK_JOB_MINUTES).await.expect("reap"), 3);
    assert_eq!(state(&pool, fresh).await.0, "running");
    assert_eq!(state(&pool, stale).await, ("pending".into(), 1, Some(INTERRUPTED.into())));
    assert_eq!(state(&pool, spent).await.0, "failed");
    assert_eq!(state(&pool, unstarted).await.0, "pending", "NULL started_at counts as stuck");
    assert_eq!(reap_stuck_jobs(&pool, &Settings::from_env(), 0).await.expect("startup reap"), 1, "older_than_minutes=0 reaps the fresh one too");
    assert_eq!(state(&pool, fresh).await.0, "pending");
}

async fn dispatch_text(pool: &SqlitePool, task: &str, payload: Value) -> Result<(), String> {
    dispatch(pool, &Settings::from_env(), task, &payload, 1).await.map_err(|e| e.message().to_string())
}

#[tokio::test]
async fn dispatch_errors_read_like_the_python_exceptions() {
    let pool = db().await;
    assert_eq!(dispatch_text(&pool, "nope", json!({})).await, Err("Unknown task_type: 'nope'".into()));
    assert_eq!(dispatch_text(&pool, "it's", json!({})).await, Err("Unknown task_type: \"it's\"".into()));
    assert_eq!(dispatch_text(&pool, "analyze_activity", json!({})).await, Err("'activity_id'".into()), "KeyError");
    let list = dispatch_text(&pool, "analyze_feedback", json!([1])).await;
    assert_eq!(list, Err("list indices must be integers or slices, not str".into()));
    let none = dispatch_text(&pool, "generate_briefing", json!(null)).await;
    assert_eq!(none, Err("'NoneType' object is not subscriptable".into()));
    let get = dispatch_text(&pool, "generate_plan", json!("s")).await;
    assert_eq!(get, Err("'str' object has no attribute 'get'".into()));
}

#[tokio::test]
async fn the_worker_retries_until_the_attempts_are_used_up() {
    let pool = db().await;
    let worker = JobWorker::new(pool.clone(), Arc::new(Settings::from_env()));
    let id = job(&pool, "mystery", Some("{}"), "pending", 0, "2026-06-23 10:00:00.000000").await;
    for attempt in 1..=3 {
        worker.poll().await.expect("poll");
        let (status, attempts, message) = state(&pool, id).await;
        assert_eq!(attempts, attempt);
        assert_eq!(message.as_deref(), Some("Unknown task_type: 'mystery'"));
        assert_eq!(status, if attempt < 3 { "pending" } else { "failed" });
    }
    worker.poll().await.expect("poll");
    assert_eq!(state(&pool, id).await.1, 3, "a failed job is never claimed again");
}

#[tokio::test]
async fn a_panicking_handler_is_an_error_of_that_job_only() {
    // `weekly_review` is a `todo!()` skeleton until the plans port lands: it must not take the worker down.
    let pool = db().await;
    let worker = JobWorker::new(pool.clone(), Arc::new(Settings::from_env()));
    let id = job(&pool, "weekly_review", Some("{}"), "pending", 0, "2026-06-23 10:00:00.000000").await;
    worker.poll().await.expect("poll");
    let (status, attempts, message) = state(&pool, id).await;
    assert_eq!((status.as_str(), attempts), ("pending", 1));
    assert!(message.is_some_and(|m| !m.is_empty()));
}

#[tokio::test]
async fn a_missing_activity_is_a_warning_and_the_job_ends_done() {
    let pool = db().await;
    sqlx::query("CREATE TABLE activities (id INTEGER PRIMARY KEY, user_id INTEGER)").execute(&pool).await.expect("ddl");
    assert_eq!(dispatch_text(&pool, "analyze_activity", json!({"activity_id": 12345})).await, Ok(()));
    assert_eq!(dispatch_text(&pool, "analyze_feedback", json!({"activity_id": null})).await, Ok(()));
}

#[test]
fn feedback_lines() {
    assert_eq!(feedback_parts(Some("good"), Some("[\"x\"]"), Some("t")), ["The runner reported this workout went well."]);
    assert!(feedback_parts(None, Some("[\"x\"]"), Some("t")).is_empty());
    assert!(feedback_parts(Some("ok"), None, Some("t")).is_empty());
    assert_eq!(
        feedback_parts(Some("bad"), Some("[\"hot\", \"cramp\"]"), Some("legs \"dead\"")),
        [
            "The runner reported issues with this workout.",
            "Issues reported: hot, cramp",
            "Additional comments: \"legs \"dead\"\""
        ]
    );
    // tags that are not a joinable list are skipped, the comment stays
    for tags in ["[]", "[1]", "{", "7", "null", "\"\"", ""] {
        assert_eq!(feedback_parts(Some("bad"), Some(tags), Some("c")).len(), 2, "{tags}");
    }
    assert_eq!(join_tags("\"abc\"").as_deref(), Some("a, b, c"));
    assert_eq!(join_tags("{\"k\": 1, \"j\": 2}").as_deref(), Some("k, j"));
}

#[test]
fn adherence_text_matches_python() {
    // Expected texts printed by app.adherence.format_adherence_context for the same WorkoutAdherence.
    let full = json!({"planned_distance_m": 10000.0, "actual_distance_m": 9876.5, "actual_rest_distance_m": 250.5,
        "distance_pct": 98.8, "planned_pace_display": "4:30/km", "actual_pace_display": "4:38/km", "pace_delta_sec_per_km": 8.0,
        "planned_intervals": 6, "actual_laps": 7, "adherence_score": 87.5, "summary": "Close to plan", "intervals": [
          {"label": "Warmup", "actual_distance_m": 2000.0, "actual_pace_display": "5:30/km", "pace_delta_sec_per_km": 0.0, "matched": true},
          {"label": "Interval 1", "actual_distance_m": 1000.0, "actual_pace_display": "4:00/km", "pace_delta_sec_per_km": -12.4, "matched": true},
          {"label": "Interval 2", "matched": false},
          {"label": "Cooldown", "matched": true},
          {"label": "Recovery", "actual_distance_m": 400.0, "pace_delta_sec_per_km": 3.5, "matched": true}]});
    assert_eq!(
        format_adherence_context(&full),
        "## Workout Adherence\nClose to plan\nDistance (running only): planned 10.00 km / actual 9.88 km (+250 m rest) (99%)\n\
         Pace: planned 4:30/km / actual 4:38/km\nPace vs plan: 8s/km slower\nIntervals: 6 planned / 7 laps executed\n\
         Adherence score: 88/100\nPer-interval execution:\n- Warmup: 2.00 km @ 5:30/km\n- Interval 1: 1.00 km @ 4:00/km (-12s/km)\n\
         - Interval 2: missed (no matching lap)\n- Cooldown\n- Recovery: 0.40 km (+4s/km)"
    );
    let small = json!({"planned_distance_m": 2500.0, "actual_distance_m": 1500.0, "actual_rest_distance_m": 0.0, "distance_pct": 0.5,
        "pace_delta_sec_per_km": -0.5, "adherence_score": 0.5, "summary": "s", "intervals": null});
    assert_eq!(
        format_adherence_context(&small),
        "## Workout Adherence\ns\nDistance (running only): planned 2.50 km / actual 1.50 km (0%)\nPace vs plan: 0s/km faster\nAdherence score: 0/100"
    );
}

#[tokio::test]
async fn taken_insights_are_gone_at_once_and_a_failed_job_puts_them_back() {
    let pool = db().await;
    for (user, trigger, text) in [(1, 7, "mine"), (1, 8, "other activity"), (2, 7, "other user")] {
        sqlx::query(
            "INSERT INTO insights (user_id, created_at, trigger_type, trigger_id, content, summary, category) \
             VALUES (?, '2026-06-23 10:00:00.000000', 'activity', ?, ?, ?, 'workout_analysis')",
        )
        .bind(user)
        .bind(trigger)
        .bind(text)
        .bind(text)
        .execute(&pool)
        .await
        .expect("seed");
    }
    let saved = take_insights(&pool, 1, 7).await.expect("take");
    assert_eq!(saved.len(), 1);
    let left: Vec<String> = sqlx::query_scalar("SELECT content FROM insights ORDER BY id").fetch_all(&pool).await.expect("left");
    assert_eq!(left, ["other activity", "other user"], "only the activity's insight of that user is taken");
    restore_insights(&pool, &saved).await;
    let back = sqlx::query("SELECT id, created_at FROM insights WHERE content = 'mine'").fetch_one(&pool).await.expect("restored");
    assert_eq!((back.get::<i64, _>("id"), back.get::<String, _>("created_at")), (1, "2026-06-23 10:00:00.000000".to_string()));
    restore_insights(&pool, &saved).await; // idempotent
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM insights").fetch_one(&pool).await.expect("count"), 3);
}
