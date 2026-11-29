//! Port of `app/coach/plans.py`: training-plan generation, weekly review, briefings, realignment.
//!
//! `generate_training_plan`, `weekly_review` and `generate_briefing` are what the job worker calls (their signatures
//! are the contract of the `jobs` port). Proof: `rust/tools/plans_proof.py` runs the original and this port against
//! copies of one database and two `ai_stub.py` instances and diffs the upstream requests byte for byte and every
//! table row for row.
//!
//! Known gaps (also in the proof report): the SQLAlchemy tail of a database error
//! message (`[SQL: ...] [parameters: ...]`); ints beyond u64 inside an ANTHROPIC tool-use input (serde_json holds them
//! as floats; the Gemini text path is exact) and lone surrogates in a model reply; `int()` of digits of
//! supplementary-plane scripts in a pace string; the exact `RecursionError` / 4300-digit texts of `json.loads`.

#![allow(dead_code)] // the callers (the job worker) land with the `jobs` port

use chrono::{Duration, NaiveDate};
use serde_json::Value;
use sqlx::{Row, SqlitePool};

use crate::clock;
use crate::coach::context::{self, Zones};
use crate::coach::providers::{self, AiError, GEMINI_PLAN_TIMEOUTS};
use crate::config::Settings;
use crate::routes::activities::pyval::dumps_py;
use crate::routes::plan::local_today;
use crate::routes::plan::realign::{bind_date, bind_day_start};
use crate::routes::pyval::PyVal;

mod briefing;
mod athlete;
mod prompt;
mod py;
mod store;
#[cfg(test)]
mod tests;

pub use self::athlete::{next_monday, plan_context};
pub use crate::routes::plan::realign::Realignment;

const MAX_RETRIES: u32 = 3;
const BACKOFF_BASE: f64 = 2.0;
/// `DEFAULT_USER_ID` (models.py).
const DEFAULT_USER_ID: i64 = 1;

fn db_err(e: impl std::fmt::Display) -> AiError {
    AiError::Other(e.to_string())
}

/// `detect_plan_realignment(db, reference_date, user_id)` (plans.py:665), shared with `GET /training-plan/realignment-status`.
pub async fn detect_plan_realignment(
    db: &SqlitePool,
    reference_date: NaiveDate,
    user_id: i64,
) -> Result<Realignment, crate::error::ApiError> {
    crate::routes::plan::realign::detect(db, reference_date, user_id).await
}

/// A model-produced value as the plan code reads it.
fn to_pyval(v: &Value) -> PyVal {
    match v {
        Value::Null => PyVal::Null,
        Value::Bool(b) => PyVal::Bool(*b),
        Value::Number(n) if n.is_f64() => PyVal::Float(n.as_f64().unwrap_or(f64::NAN)),
        Value::Number(n) => PyVal::Int(n.to_string()),
        Value::String(s) => PyVal::Str(s.clone()),
        Value::Array(items) => PyVal::List(items.iter().map(to_pyval).collect()),
        Value::Object(map) => PyVal::Dict(map.iter().map(|(k, x)| (k.clone(), to_pyval(x))).collect()),
    }
}

/// What one attempt of the model call produced: `plan_data` (the tool-use input) and the raw text.
struct Answer {
    plan_data: Option<PyVal>,
    raw: Option<String>,
}

/// One pass of the `try:` body of the retry loop in `generate_training_plan` (plans.py:803-860).
async fn ask_model(settings: &Settings, provider: &str, model: &str, system: &str, prompt: &str) -> Result<Answer, AiError> {
    if provider == "gemini" {
        let body = prompt::gemini_request(system, prompt);
        let response = providers::gemini_generate(settings, model, &body, GEMINI_PLAN_TIMEOUTS).await?;
        return Ok(Answer { plan_data: None, raw: providers::gemini_response_text(&response) });
    }
    let body = prompt::claude_request(model, system, prompt);
    let response = providers::claude_create(settings, &body).await?;
    let blocks: &[Value] = response.get("content").and_then(Value::as_array).map_or(&[], Vec::as_slice);
    // The structured dict from the tool_use block ...
    for block in blocks {
        if block.get("type").and_then(Value::as_str) == Some("tool_use")
            && block.get("name").and_then(Value::as_str) == Some("generate_plan")
        {
            let input = block.get("input").cloned().unwrap_or(Value::Null);
            return Ok(Answer { plan_data: Some(to_pyval(&input)), raw: Some(dumps_py(&input)) });
        }
    }
    // ... or, when the model answered with text instead of a tool call, the first block that has text.
    let raw = blocks.iter().find_map(|b| b.get("text").map(|t| t.as_str().map(str::to_string)));
    Ok(Answer { plan_data: None, raw: raw.flatten() })
}

/// `generate_training_plan(reference_date, user_id, note)` (plans.py:769). Returns the new plan id.
pub async fn generate_training_plan(
    db: &SqlitePool,
    settings: &Settings,
    reference_date: Option<NaiveDate>,
    user_id: i64,
    note: Option<&str>,
) -> Result<i64, AiError> {
    let reference = reference_date.unwrap_or_else(|| local_today(settings));
    let week_start = next_monday(reference);

    let athlete_context = plan_context(db, reference, user_id, Some(week_start), 4).await.map_err(db_err)?;
    let (provider, model) = providers::get_ai_config(db, settings, user_id).await.map_err(db_err)?;

    let mut prompt = format!(
        "Generate a 4-week running training plan starting Monday {}.\n\nAthlete context:\n{athlete_context}",
        bind_date(week_start)
    );
    if let Some(note) = note.filter(|n| !n.is_empty()) {
        prompt.push_str(&format!(
            "\n\nAthlete note for this regeneration: {note}\nPrioritize accommodating this above the default rolling adherence logic."
        ));
    }
    let system = prompt::plan_system_prompt();

    // `for attempt in range(_MAX_RETRIES)`: only a transient error is retried (waits of 1 s and 2 s).
    let mut last = AiError::Other("no attempts made".to_string());
    let mut answer = None;
    for attempt in 0..MAX_RETRIES {
        match ask_model(settings, &provider, &model, &system, &prompt).await {
            Ok(a) => {
                answer = Some(a);
                break;
            }
            Err(AiError::Transient(msg)) => {
                last = AiError::Transient(msg);
                if attempt < MAX_RETRIES - 1 {
                    providers::sleep(BACKOFF_BASE.powi(attempt as i32)).await;
                }
            }
            Err(other) => return Err(other),
        }
    }
    let Some(Answer { plan_data, raw }) = answer else { return Err(last) };

    let plan_data = match plan_data {
        Some(data) => data,
        None => store::parse_plan_json(raw.as_deref()).map_err(AiError::Other)?,
    };
    let (plan_id, _plan_weeks) = store::store_training_plan(db, &plan_data, week_start, raw.as_deref(), user_id)
        .await
        .map_err(AiError::Other)?;
    Ok(plan_id)
}

/// `weekly_review(user_id)` (plans.py:888).
pub async fn weekly_review(db: &SqlitePool, settings: &Settings, user_id: i64) -> Result<(), AiError> {
    let today = local_today(settings);
    let week_start = today - Duration::days(7);
    let rows = sqlx::query("SELECT * FROM activities WHERE user_id = ? AND started_at >= ? ORDER BY started_at ASC")
        .bind(user_id)
        .bind(bind_day_start(week_start))
        .fetch_all(db)
        .await
        .map_err(db_err)?;
    if rows.is_empty() {
        return Ok(()); // "No activities this week, skipping weekly review"
    }

    let by_metric = context::load_zones(db).await.map_err(db_err)?;
    let zc = context::load_zone_configs(db, user_id).await.map_err(db_err)?;
    let zones = Zones {
        by_metric: Some(&by_metric),
        hr: &zc.hr,
        pace: &zc.pace,
        threshold_hr: zc.threshold_hr,
        threshold_pace: zc.threshold_pace,
    };
    let mut summaries = Vec::with_capacity(rows.len());
    for row in &rows {
        let activity = context::Activity::from_row(row).map_err(db_err)?;
        summaries.push(context::format_activity_context(&activity, &zones, Some(db)).await.map_err(db_err)?);
    }
    let trigger_data =
        format!("## Weekly Review ({} to {})\n\n{}", bind_date(week_start), bind_date(today), summaries.join("\n\n"));
    let full_context = context::build_context(db, "weekly_review", &trigger_data, None, user_id).await.map_err(db_err)?;
    let (content, summary, _category) =
        providers::call_ai(db, settings, &full_context, "weekly_review", user_id, None).await?;

    insert_insight(db, user_id, "weekly_review", None, &content, &summary, "training_plan").await.map_err(db_err)?;
    crate::push::notify_pool(db, settings, user_id, "weekly_review", "Your weekly review is ready", &summary, Some("/")).await.map_err(db_err)?;
    Ok(())
}

async fn insert_insight<'e, E>(
    exec: E,
    user_id: i64,
    trigger_type: &str,
    trigger_id: Option<i64>,
    content: &str,
    summary: &str,
    category: &str,
) -> Result<(), sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    sqlx::query(
        "INSERT INTO insights (user_id, created_at, trigger_type, trigger_id, content, summary, category) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(user_id)
    .bind(clock::db_timestamp(clock::utc_now()))
    .bind(trigger_type)
    .bind(trigger_id)
    .bind(content)
    .bind(summary)
    .bind(category)
    .execute(exec)
    .await?;
    Ok(())
}

/// `db.query(Insight).filter(user, trigger_type == "briefing", trigger_id == day).delete()`.
async fn delete_old_briefings<'e, E>(exec: E, user_id: i64, plan_day_id: i64) -> Result<(), sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    sqlx::query("DELETE FROM insights WHERE user_id = ? AND trigger_type = 'briefing' AND trigger_id = ?")
        .bind(user_id)
        .bind(plan_day_id)
        .execute(exec)
        .await?;
    Ok(())
}

async fn data_version(conn: &mut sqlx::SqliteConnection) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("PRAGMA data_version").fetch_one(conn).await
}

/// `generate_briefing(plan_day_id)` (plans.py:1019).
///
/// The original deletes the day's old briefing FIRST but only commits it with the new one, so a failure later rolls the
/// delete back; unless something committed in between (the context code commits when it extends the load series or
/// refreshes the threshold cache), in which case the delete went through with that commit. Here the delete is real at
/// once; `PRAGMA data_version` on a spare connection tells whether any other connection committed since, and when none
/// did, the failed run puts the old rows back (same ids and values).
pub async fn generate_briefing(db: &SqlitePool, settings: &Settings, plan_day_id: i64) -> Result<(), AiError> {
    let Some(plan_day) = sqlx::query("SELECT * FROM training_plan_days WHERE id = ?")
        .bind(plan_day_id)
        .fetch_optional(db)
        .await
        .map_err(db_err)?
    else {
        return Ok(()); // "Plan day not found for briefing"
    };
    let user_id = plan_day
        .try_get_unchecked::<Option<i64>, _>("user_id")
        .map_err(db_err)?
        .filter(|u| *u != 0)
        .unwrap_or(DEFAULT_USER_ID);
    let day_id: i64 = plan_day.try_get_unchecked("id").map_err(db_err)?;

    // The delete is visible to everything the context builds afterwards (the old briefing is not among the "recent
    // insights"), so it runs now; the rows are kept to put back when the original's rollback would have restored them.
    let old_rows = sqlx::query(
        "SELECT id, user_id, CAST(created_at AS TEXT) AS created_at, trigger_type, trigger_id, content, summary, category \
         FROM insights WHERE user_id = ? AND trigger_type = 'briefing' AND trigger_id = ?",
    )
    .bind(user_id)
    .bind(day_id)
    .fetch_all(db)
    .await
    .map_err(db_err)?;
    delete_old_briefings(db, user_id, day_id).await.map_err(db_err)?;
    let mut probe = db.acquire().await.map_err(db_err)?;
    let version_before = data_version(&mut probe).await.map_err(db_err)?;

    let produced = async {
        let plan_id: Option<i64> = plan_day.try_get_unchecked("plan_id").map_err(db_err)?;
        let plan = sqlx::query("SELECT * FROM training_plans WHERE id = ? LIMIT 1")
            .bind(plan_id)
            .fetch_optional(db)
            .await
            .map_err(db_err)?;
        let trigger_data = briefing::briefing_trigger_data(db, plan.as_ref(), &plan_day, user_id).await.map_err(db_err)?;
        let day_date = crate::routes::plan::realign::stored_date(
            &plan_day.try_get_unchecked::<Option<String>, _>("day_date").map_err(db_err)?.unwrap_or_default(),
        )
        .map_err(db_err_api)?;
        let full_context = context::build_context(db, "briefing", &trigger_data, Some(day_date), user_id).await.map_err(db_err)?;
        providers::call_ai(db, settings, &full_context, "briefing", user_id, Some(prompt::BRIEFING_SYSTEM_PROMPT)).await
    }
    .await;

    let (content, summary, category) = match produced {
        Ok(done) => done,
        Err(e) => {
            if data_version(&mut probe).await.map_err(db_err)? == version_before {
                drop(probe);
                for row in &old_rows {
                    sqlx::query(
                        "INSERT INTO insights (id, user_id, created_at, trigger_type, trigger_id, content, summary, category) \
                         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                    )
                    .bind(row.try_get_unchecked::<i64, _>("id").map_err(db_err)?)
                    .bind(row.try_get_unchecked::<Option<i64>, _>("user_id").map_err(db_err)?)
                    .bind(row.try_get_unchecked::<Option<String>, _>("created_at").map_err(db_err)?)
                    .bind(row.try_get_unchecked::<Option<String>, _>("trigger_type").map_err(db_err)?)
                    .bind(row.try_get_unchecked::<Option<i64>, _>("trigger_id").map_err(db_err)?)
                    .bind(row.try_get_unchecked::<Option<String>, _>("content").map_err(db_err)?)
                    .bind(row.try_get_unchecked::<Option<String>, _>("summary").map_err(db_err)?)
                    .bind(row.try_get_unchecked::<Option<String>, _>("category").map_err(db_err)?)
                    .execute(db)
                    .await
                    .map_err(db_err)?;
                }
            }
            return Err(e);
        }
    };
    drop(probe);
    insert_insight(db, user_id, "briefing", Some(day_id), &content, &summary, &category).await.map_err(db_err)?;
    crate::push::notify_pool(db, settings, user_id, "briefing", "Today's briefing is ready", &summary, Some("/")).await.map_err(db_err)?;
    Ok(())
}

fn db_err_api(e: crate::error::ApiError) -> AiError {
    AiError::Other(format!("{e:?}"))
}
