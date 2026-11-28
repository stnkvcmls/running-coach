//! Tests of the plan code that need the whole call (`drive`) and a few that need only the database.

use std::str::FromStr;

use chrono::NaiveDate;
use serde_json::{Map, Value, json};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

use super::*;
use crate::coach::providers::SLEEPS;

/// The Rust twin of `rust/tools/plans_driver.py`: `RC_PLANS_SCENARIO` holds the scenario JSON, `DB_PATH` the throwaway
/// database, the provider SDK URLs and keys come from the environment (they point at `ai_stub.py`), and the clock is
/// pinned by `RC_FAKE_NOW` + `RC_FAKE_NOW_FROZEN=1`. Run by `rust/tools/plans_proof.py`, which diffs the printed
/// `RESULT:` line, what the stub saw and every table of the database against the Python original.
#[tokio::test]
#[ignore = "driven by rust/tools/plans_proof.py"]
async fn drive() {
    let Ok(raw) = std::env::var("RC_PLANS_SCENARIO") else { return };
    let sc: Value = serde_json::from_str(&raw).expect("scenario json");
    let settings = Settings::from_env();
    let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", settings.db_path))
        .expect("db path")
        .create_if_missing(false)
        .busy_timeout(std::time::Duration::from_secs(30));
    let db = SqlitePoolOptions::new().max_connections(4).connect_with(options).await.expect("db");
    SLEEPS.with(|log| *log.borrow_mut() = Some(Vec::new()));

    let reference = sc.get("reference_date").and_then(Value::as_str).map(|d| NaiveDate::from_str(d).expect("date"));
    let user_id = sc.get("user_id").and_then(Value::as_i64).unwrap_or(1);
    let mut out = Map::new();
    let finish = |r: Result<Value, AiError>, out: &mut Map<String, Value>| match r {
        Ok(v) => {
            out.insert("ok".into(), v);
        }
        Err(e) => {
            let (kind, msg) = match &e {
                AiError::Transient(m) => ("transient", m),
                AiError::Fatal(m) => ("fatal", m),
                AiError::Other(m) => ("other", m),
            };
            out.insert("err".into(), json!(kind));
            out.insert("msg".into(), json!(msg));
        }
    };
    match sc["fn"].as_str().unwrap_or("") {
        "generate" => {
            let note = sc.get("note").and_then(Value::as_str);
            finish(generate_training_plan(&db, &settings, reference, user_id, note).await.map(Value::from), &mut out);
        }
        "weekly_review" => finish(weekly_review(&db, &settings, user_id).await.map(|()| Value::Null), &mut out),
        "briefing" => {
            let id = sc["plan_day_id"].as_i64().unwrap_or(0);
            finish(generate_briefing(&db, &settings, id).await.map(|()| Value::Null), &mut out);
        }
        "realign" => {
            let on = reference.unwrap_or_else(|| local_today(&settings));
            let status = detect_plan_realignment(&db, on, user_id).await.expect("realignment");
            out.insert("ok".into(), status.to_json());
        }
        "prompts" => {
            out.insert(
                "ok".into(),
                json!({
                    "system": prompt::plan_system_prompt(),
                    "tool": prompt::tool_schema(),
                    "briefing": prompt::BRIEFING_SYSTEM_PROMPT,
                    "max_tokens": prompt::PLAN_MAX_TOKENS,
                }),
            );
        }
        other => panic!("unknown fn {other}"),
    }
    let sleeps = SLEEPS.with(|log| log.borrow_mut().take().unwrap_or_default());
    out.insert("sleeps".into(), json!(sleeps.iter().map(|s| (s * 1000.0).round() / 1000.0).collect::<Vec<_>>()));
    println!("RESULT:{}", Value::Object(out));
}

