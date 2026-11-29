
use sqlx::sqlite::SqlitePoolOptions;
use tokio::sync::mpsc::unbounded_channel;

use super::*;
use crate::coach::providers::{SLEEPS, call_ai_with};
use crate::routes::activities::pyval::dumps;

/// The same fake the Python driver patches over `_dispatch_chat_tool` (rust/tools/provider_driver.py).
struct Fake;

impl ToolDispatcher for Fake {
    async fn dispatch(&self, name: &str, input: &Value) -> Result<(Value, Option<Value>), AiError> {
        let action = (name != "explain_workout")
            .then(|| json!({"type": name, "status": "fake", "job_id": 7, "summary": format!("did {name}")}));
        Ok((json!({"status": "fake", "name": name, "input": input}), action))
    }
}

fn events_json(events: &[ChatEvent]) -> Value {
    Value::Array(
        events
            .iter()
            .map(|e| match e {
                ChatEvent::Token(t) => json!({"type": "token", "text": t}),
                ChatEvent::Action(a) => json!({"type": "action", "action": a}),
            })
            .collect(),
    )
}

fn error_json(e: &AiError) -> Value {
    let kind = match e {
        AiError::Transient(_) => "transient",
        AiError::Fatal(_) => "fatal",
        AiError::Other(_) => "other",
    };
    json!({"err": kind, "msg": e.message()})
}

/// The Rust twin of `rust/tools/provider_driver.py`: `RC_PROVIDER_SCENARIO` holds the scenario JSON, the provider
/// SDK URLs/keys come from the environment. Run by `rust/tools/provider_proof.py`, which diffs the printed
/// `RESULT:` line and what the stub saw against the Python original.
#[tokio::test]
#[ignore = "driven by rust/tools/provider_proof.py"]
async fn drive() {
    let Ok(raw) = std::env::var("RC_PROVIDER_SCENARIO") else { return };
    let sc: Value = serde_json::from_str(&raw).expect("scenario json");
    let text = |k: &str| sc.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let settings = Settings::from_env();
    SLEEPS.with(|log| *log.borrow_mut() = Some(Vec::new()));
    // `coach/context.rs` may still be a skeleton: the proof hands over the original's SYSTEM_PROMPT.
    if let Some(text) = sc.get("default_system").and_then(Value::as_str) {
        providers::SYSTEM_PROMPT_OVERRIDE.with(|o| *o.borrow_mut() = Some(text.to_string()));
    }
    let system_prompt = sc.get("system_prompt").and_then(Value::as_str);
    let mut out = serde_json::Map::new();
    let call = |r: Result<(String, String, String), AiError>, out: &mut serde_json::Map<String, Value>| match r {
        Ok((a, b, c)) => {
            out.insert("ok".into(), json!([a, b, c]));
        }
        Err(e) => {
            let Value::Object(map) = error_json(&e) else { return };
            out.extend(map);
        }
    };
    match text("fn").as_str() {
        "call_claude" => call(
            providers::call_claude(&settings, &text("context"), &text("trigger"), &text("model"), system_prompt).await,
            &mut out,
        ),
        "call_gemini" => call(
            providers::call_gemini(&settings, &text("context"), &text("trigger"), &text("model"), system_prompt).await,
            &mut out,
        ),
        "call_ai" => call(
            call_ai_with(&settings, &text("provider"), &text("model"), &text("context"), &text("trigger"), system_prompt).await,
            &mut out,
        ),
        which @ ("stream_claude" | "stream_gemini") => {
            let history: Vec<Value> = sc["history"].as_array().cloned().unwrap_or_default();
            let (tx, mut rx) = unbounded_channel();
            let result = if which == "stream_claude" {
                stream_claude(&settings, &history, &text("system"), &text("model"), &Fake, &tx).await
            } else {
                stream_gemini(&settings, &history, &text("system"), &text("model"), &Fake, &tx).await
            };
            drop(tx);
            let mut events = Vec::new();
            while let Some(e) = rx.recv().await {
                events.push(e);
            }
            out.insert("events".into(), events_json(&events));
            out.insert(
                "err".into(),
                match result {
                    Ok(()) => Value::Null,
                    Err(StreamError::Ai(e)) => error_json(&e),
                    Err(StreamError::Disconnected) => json!({"err": "disconnected"}),
                },
            );
        }
        "chat_tail" => {
            out.insert("ok".into(), json!([CHAT_PROMPT_TAIL]));
        }
        // The real constant (never overridden): equals the original's once the context port has merged.
        "system_prompt" => {
            out.insert("ok".into(), json!([SYSTEM_PROMPT]));
        }
        other => panic!("unknown fn {other}"),
    }
    let sleeps = SLEEPS.with(|log| log.borrow_mut().take().unwrap_or_default());
    out.insert("sleeps".into(), json!(sleeps.iter().map(|s| (s * 1000.0).round() / 1000.0).collect::<Vec<_>>()));
    println!("RESULT:{}", Value::Object(out));
}

async fn memory_db() -> SqlitePool {
    let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.expect("pool");
    for ddl in [
        "CREATE TABLE ai_jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, user_id INTEGER, task_type TEXT, payload_json TEXT, status TEXT, attempts INTEGER, max_attempts INTEGER, error_message TEXT, created_at TEXT, updated_at TEXT, started_at TEXT, completed_at TEXT)",
        "CREATE TABLE insights (id INTEGER PRIMARY KEY AUTOINCREMENT, user_id INTEGER, created_at TEXT, trigger_type TEXT, trigger_id INTEGER, content TEXT, summary TEXT, category TEXT)",
        "CREATE TABLE coach_memories (id INTEGER PRIMARY KEY AUTOINCREMENT, user_id INTEGER, category TEXT, tag TEXT NOT NULL, note TEXT NOT NULL, active BOOLEAN, created_at TEXT, updated_at TEXT)",
        "CREATE TABLE training_plans (id INTEGER PRIMARY KEY AUTOINCREMENT, user_id INTEGER, generated_at TEXT, week_start DATE)",
        "CREATE TABLE training_plan_days (id INTEGER PRIMARY KEY AUTOINCREMENT, user_id INTEGER, plan_id INTEGER, day_date DATE, day_of_week TEXT, workout_type TEXT, target_distance_m REAL, target_pace_display TEXT, description TEXT, notes TEXT)",
        "INSERT INTO training_plans (user_id, generated_at, week_start) VALUES (1, '2026-06-01 00:00:00.000000', '2026-06-01'), (1, '2026-06-20 00:00:00.000000', '2026-06-22')",
        "INSERT INTO training_plan_days (user_id, plan_id, day_date, day_of_week, workout_type, target_distance_m, target_pace_display, description, notes) VALUES \
         (1, 1, '2026-06-24', 'Wednesday', 'old', 1000, NULL, NULL, NULL), \
         (1, 2, '2026-06-24', 'Wednesday', 'tempo', 10000.0, '5:15/km', 'Tempo 3x10', 'warm up'), \
         (1, 2, '2026-06-25', 'Thursday', 'rest', 0, NULL, '', NULL), \
         (1, 2, '2026-06-30', 'Tuesday', 'easy', 5555, NULL, 'Easy run', NULL), \
         (1, 2, '2026-07-01', 'Wednesday', 'easy', 5000, NULL, 'out of the window', NULL)",
    ] {
        sqlx::query(ddl).execute(&pool).await.expect("ddl");
    }
    pool
}

#[tokio::test]
async fn dispatch_follows_chat_py() {
    let pool = memory_db().await;
    let d = DbDispatcher { db: &pool, user_id: 1 };
    let (result, action) = d.dispatch("regenerate_plan", &json!({})).await.expect("ok");
    assert_eq!(dumps_py(&result), r#"{"status": "queued", "job_id": 1}"#);
    assert_eq!(
        dumps_py(&action.expect("action")),
        r#"{"type": "regenerate_plan", "status": "queued", "job_id": 1, "summary": "Regenerating your training plan."}"#
    );
    let (result, action) = d.dispatch("adjust_upcoming_week", &json!({"reason": "travel é"})).await.expect("ok");
    assert_eq!(result["job_id"], 2);
    assert_eq!(action.expect("action")["summary"], "Reworking your plan: travel é");
    let jobs: Vec<(String, String, String, i64)> =
        sqlx::query_as("SELECT task_type, payload_json, status, max_attempts FROM ai_jobs ORDER BY id")
            .fetch_all(&pool)
            .await
            .expect("jobs");
    assert_eq!(jobs[0], ("generate_plan".into(), "{}".into(), "pending".into(), 3));
    assert_eq!(jobs[1].1, "{\"note\": \"travel \\u00e9\"}");

    let (result, action) = d.dispatch("mark_setback", &json!({"tag": "", "note": "n"})).await.expect("ok");
    assert_eq!(result, json!({"status": "recorded"}));
    assert_eq!(dumps_py(&action.expect("action")), r#"{"type": "mark_setback", "status": "recorded", "job_id": null, "summary": "Remembered: setback."}"#);
    let memory: (String, String, String, bool) = sqlx::query_as("SELECT category, tag, note, active FROM coach_memories")
        .fetch_one(&pool)
        .await
        .expect("memory");
    assert_eq!(memory, ("niggle".into(), "setback".into(), "n".into(), true));
    let insight: (String, String, String, String) =
        sqlx::query_as("SELECT trigger_type, content, summary, category FROM insights").fetch_one(&pool).await.expect("insight");
    assert_eq!(insight, ("chat_setback".into(), "n".into(), "setback".into(), "setback".into()));
    assert!(d.dispatch("mark_setback", &json!({"tag": "x", "note": null})).await.is_err());

    let (result, action) = d.dispatch("explain_workout", &json!({"date": "2026-06-24"})).await.expect("ok");
    assert!(action.is_none());
    assert_eq!(
        dumps_py(&result),
        r#"{"status": "ok", "date": "2026-06-24", "workout_type": "tempo", "target_distance_km": 10.0, "target_pace_display": "5:15/km", "description": "Tempo 3x10", "notes": "warm up"}"#
    );
    let (result, _) = d.dispatch("explain_workout", &json!({"date": "2026-6-30"})).await.expect("ok");
    assert_eq!(result["target_distance_km"], 5.55);
    let (result, _) = d.dispatch("explain_workout", &json!({"date": "2026-06-25"})).await.expect("ok");
    assert_eq!(result["target_distance_km"], Value::Null, "0 m is falsy in Python");
    for (input, want) in [
        (json!({"date": "tomorrow"}), json!({"status": "invalid_date", "date": "tomorrow"})),
        (json!({}), json!({"status": "invalid_date", "date": ""})),
        (json!({"date": "2026-07-04"}), json!({"status": "not_found", "date": "2026-07-04"})),
    ] {
        assert_eq!(d.dispatch("explain_workout", &input).await.expect("ok").0, want);
    }
    assert_eq!(
        d.dispatch("explain_workout", &json!({"date": 5})).await,
        Err(AiError::Other("strptime() argument 1 must be str, not int".to_string()))
    );
    assert_eq!(
        d.dispatch("frobnicate", &json!({})).await,
        Err(AiError::Other("Unknown chat tool: 'frobnicate'".to_string()))
    );
}

#[tokio::test]
async fn upcoming_plan_lists_the_next_seven_days() {
    let pool = memory_db().await;
    let today = NaiveDate::from_ymd_opt(2026, 6, 24).expect("date");
    let text = format_upcoming_plan_context(&pool, 1, today).await.expect("context");
    assert_eq!(
        text,
        "\n\n## Upcoming Plan This Week\n- 2026-06-24 (Wednesday): tempo — Tempo 3x10\n- 2026-06-25 (Thursday): rest — No description\n- 2026-06-30 (Tuesday): easy — Easy run"
    );
    let later = NaiveDate::from_ymd_opt(2026, 8, 1).expect("date");
    assert_eq!(format_upcoming_plan_context(&pool, 1, later).await.expect("context"), "");
    assert_eq!(format_upcoming_plan_context(&pool, 2, today).await.expect("context"), "");
}

#[test]
fn tool_schemas_and_gemini_translation() {
    let tools = chat_tool_schemas();
    assert_eq!(tools.as_array().map(Vec::len), Some(4));
    assert_eq!(
        dumps(&tools[1]),
        r#"{"name":"adjust_upcoming_week","description":"Rework the upcoming training plan to account for a stated life constraint (e.g. travel, illness, a busy week, reduced time). Regenerates the plan with that reason factored in.","input_schema":{"type":"object","properties":{"reason":{"type":"string","description":"The athlete's stated reason, in their own words."}},"required":["reason"]}}"#
    );
    let gemini = dumps_py(&chat_gemini_tools());
    assert!(gemini.starts_with(r#"[{"functionDeclarations": [{"description": "Regenerate the athlete's rolling"#));
    assert!(gemini.contains(r#""name": "regenerate_plan", "parameters": {"properties": {}, "type": "OBJECT"}}"#));
    assert!(gemini.contains(r#""parameters": {"properties": {"tag": {"description": "A short label, e.g. 'knee pain', 'low energy', 'travel'.", "type": "STRING"}, "note": {"#));
}

#[test]
fn gemini_bodies_follow_the_sdk_order() {
    let contents = gemini_contents(&[json!({"role": "user", "content": "hi"}), json!({"role": "assistant", "content": "yo"})]);
    assert_eq!(
        dumps_py(&gemini_body("SYS", &contents, false)),
        r#"{"contents": [{"parts": [{"text": "hi"}], "role": "user"}, {"parts": [{"text": "yo"}], "role": "model"}], "systemInstruction": {"parts": [{"text": "SYS"}], "role": "user"}, "generationConfig": {}}"#
    );
    let with_tools = dumps_py(&gemini_body("SYS", &contents, true));
    assert!(with_tools.contains(r#""systemInstruction": {"parts": [{"text": "SYS"}], "role": "user"}, "tools": [{"functionDeclarations""#));
    assert!(with_tools.ends_with(r#""generationConfig": {}}"#));
}

#[test]
fn claude_bodies_follow_the_sdk_order() {
    let messages = [json!({"role": "user", "content": "hi"})];
    assert_eq!(
        dumps(&claude_body("m", "S", &messages, false)),
        r#"{"max_tokens":2048,"messages":[{"role":"user","content":"hi"}],"model":"m","system":"S","stream":true}"#
    );
    let with_tools = dumps(&claude_body("m", "S", &messages, true));
    assert!(with_tools.contains(r#""system":"S","tools":[{"name":"regenerate_plan""#));
    assert!(with_tools.ends_with(r#""required":["date"]}}],"stream":true}"#));
}

#[test]
fn chat_prompt_is_the_system_prompt_plus_the_tail() {
    assert!(chat_system_prompt().ends_with("message clearly calls for one of these actions."));
    assert!(CHAT_PROMPT_TAIL.starts_with("\n\nYou are now in **conversational mode**."));
    assert!(!CHAT_PROMPT_TAIL.contains('\r'));
}
