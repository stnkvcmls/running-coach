//! Port of `app/coach/chat.py`: the conversational coach. Builds the chat context, picks the provider like
//! `chat_stream`, streams tokens, and dispatches at most one tool call per turn (the follow-up stream after a
//! tool result included).
//!
//! The streaming functions push `ChatEvent`s into a channel; `routes/coach.rs` turns them into the SSE
//! response and persists the assistant message (routers/chat.py:62).

use chrono::NaiveDate;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};
use tokio::sync::mpsc::UnboundedSender;

use super::context::{SYSTEM_PROMPT, build_context, format_activity_context_for};
use super::jobs::enqueue_job;
use super::providers::{self, AiError, FunctionCall};
use super::pytext::{repr_str, round2, str_value};
use crate::clock;
use crate::config::Settings;
use crate::routes::activities::pyval::dumps_py;
use crate::routes::daily::validate::strptime_ymd;

/// The text `CHAT_SYSTEM_PROMPT` appends to `SYSTEM_PROMPT` (chat.py:35-61), byte for byte.
pub const CHAT_PROMPT_TAIL: &str = concat!(
    "\n",
    "\n",
    "You are now in **conversational mode**. The athlete can ask you anything about\n",
    "their training, upcoming races, recovery, or specific workouts. You have full\n",
    "access to their recent training context below.\n",
    "\n",
    "Guidelines for chat responses:\n",
    "- Be conversational but precise — no need for a rigid 3-5 bullet format\n",
    "- Answer the specific question asked, then offer one follow-up insight if relevant\n",
    "- Reference specific data from their context when it supports your point\n",
    "- Keep responses concise (2-4 short paragraphs max) unless they ask for detail\n",
    "- Use markdown sparingly — only headers/bullets when they genuinely help clarity\n",
    "\n",
    "You also have tools to act on the conversation, not just talk about it:\n",
    "- Use regenerate_plan or adjust_upcoming_week when the athlete asks you to redo,\n",
    "  rework, or reschedule their plan — don't just describe what you would do, call\n",
    "  the tool. adjust_upcoming_week is for a specific stated reason (travel, illness,\n",
    "  a busy week); regenerate_plan is for a general \"start over\" request.\n",
    "- Use mark_setback when the athlete mentions a niggle, injury, or life constraint\n",
    "  worth remembering, even mid-conversation about something else.\n",
    "- Use explain_workout when asked about a specific scheduled day — look it up\n",
    "  rather than guessing from memory.\n",
    "- For everything else, just answer normally. Only call a tool when the athlete's\n",
    "  message clearly calls for one of these actions."
);

/// `CHAT_SYSTEM_PROMPT` (chat.py:35): `SYSTEM_PROMPT` plus the conversational-mode instructions.
pub fn chat_system_prompt() -> String {
    format!("{SYSTEM_PROMPT}{CHAT_PROMPT_TAIL}")
}

/// What the generator of `chat_stream` yields.
#[derive(Debug, Clone, PartialEq)]
pub enum ChatEvent {
    /// `{"type": "token", "text": ...}`
    Token(String),
    /// `{"type": "action", "action": {...}}`
    Action(Value),
}

/// Why a stream stopped early.
#[derive(Debug)]
pub enum StreamError {
    /// The exception the Python generator would raise (the route turns it into an SSE `error` event).
    Ai(AiError),
    /// The client went away: stop quietly, persist nothing (Starlette closes the generator).
    Disconnected,
}

impl From<AiError> for StreamError {
    fn from(e: AiError) -> Self {
        Self::Ai(e)
    }
}

fn emit(tx: &UnboundedSender<ChatEvent>, event: ChatEvent) -> Result<(), StreamError> {
    tx.send(event).map_err(|_| StreamError::Disconnected)
}

fn db_err(e: sqlx::Error) -> AiError {
    AiError::Other(e.to_string())
}

// ---------------------------------------------------------------------------------------------
// Context (chat.py:56-95)

/// `_format_upcoming_plan_context(db, user_id)`: the next 7 days of the latest plan.
pub async fn format_upcoming_plan_context(
    db: &SqlitePool,
    user_id: i64,
    today: NaiveDate,
) -> Result<String, sqlx::Error> {
    let plan = sqlx::query("SELECT id FROM training_plans WHERE user_id = ? ORDER BY generated_at DESC, id DESC LIMIT 1")
        .bind(user_id)
        .fetch_optional(db)
        .await?;
    let Some(plan) = plan else { return Ok(String::new()) };
    let plan_id: i64 = plan.try_get(0)?;
    let rows = sqlx::query(
        "SELECT CAST(day_date AS TEXT), day_of_week, workout_type, description FROM training_plan_days \
         WHERE plan_id = ? AND day_date >= ? AND day_date < ? ORDER BY day_date ASC, id ASC",
    )
    .bind(plan_id)
    .bind(today.format("%Y-%m-%d").to_string())
    .bind((today + chrono::Duration::days(7)).format("%Y-%m-%d").to_string())
    .fetch_all(db)
    .await?;
    if rows.is_empty() {
        return Ok(String::new());
    }
    let mut lines = Vec::new();
    for row in &rows {
        let date: String = row.try_get(0)?;
        let weekday: String = row.try_get(1)?;
        let workout: String = row.try_get(2)?;
        let description: Option<String> = row.try_get(3)?;
        let description = description.filter(|d| !d.is_empty()).unwrap_or_else(|| "No description".to_string());
        lines.push(format!("- {date} ({weekday}): {workout} — {description}"));
    }
    Ok(format!("\n\n## Upcoming Plan This Week\n{}", lines.join("\n")))
}

/// `_build_chat_context(db, user_id, activity_id)`.
pub async fn build_chat_context(
    db: &SqlitePool,
    settings: &Settings,
    user_id: i64,
    activity_id: Option<i64>,
) -> Result<String, sqlx::Error> {
    let today = crate::routes::plan::local_today(settings);
    if let Some(id) = activity_id.filter(|id| *id != 0)
        && let Some(activity_context) = format_activity_context_for(db, user_id, id).await?
    {
        let trigger_data = format!("The athlete is asking about a specific activity:\n\n{activity_context}");
        let context = build_context(db, "chat", &trigger_data, None, user_id).await?;
        return Ok(context + &format_upcoming_plan_context(db, user_id, today).await?);
    }
    let trigger_data = "The athlete is conversing with the AI running coach.";
    let context = build_context(db, "chat", trigger_data, None, user_id).await?;
    Ok(context + &format_upcoming_plan_context(db, user_id, today).await?)
}

// ---------------------------------------------------------------------------------------------
// Tool schemas (chat.py:98-180)

/// `_CHAT_TOOL_SCHEMAS`: the Anthropic tool-use schemas.
pub fn chat_tool_schemas() -> Value {
    json!([
        {
            "name": "regenerate_plan",
            "description": "Regenerate the athlete's rolling training plan from scratch using their current training data. Use when the athlete asks you to redo, reset, or fully rebuild their plan.",
            "input_schema": {"type": "object", "properties": {}},
        },
        {
            "name": "adjust_upcoming_week",
            "description": "Rework the upcoming training plan to account for a stated life constraint (e.g. travel, illness, a busy week, reduced time). Regenerates the plan with that reason factored in.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "reason": {"type": "string", "description": "The athlete's stated reason, in their own words."},
                },
                "required": ["reason"],
            },
        },
        {
            "name": "mark_setback",
            "description": "Record a niggle, injury, or life constraint the athlete mentions so future coaching context remembers it, even if no plan change is requested yet.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "tag": {"type": "string", "description": "A short label, e.g. 'knee pain', 'low energy', 'travel'."},
                    "note": {"type": "string", "description": "A brief note in the athlete's words."},
                },
                "required": ["tag", "note"],
            },
        },
        {
            "name": "explain_workout",
            "description": "Look up a specific scheduled training day by date and return its full prescription so you can explain it to the athlete.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "date": {"type": "string", "description": "ISO date (YYYY-MM-DD) of the scheduled day to explain."},
                },
                "required": ["date"],
            },
        },
    ])
}

/// genai's `Schema` model as it prints: fields in definition order (`description`, `properties`, `required`, `type`
/// are the ones these tools use), `type` upper-cased, `properties` keeping the caller's order.
fn gemini_schema(schema: &Value) -> Value {
    let Some(map) = schema.as_object() else { return schema.clone() };
    let mut out = serde_json::Map::new();
    for field in ["description", "properties", "required", "type"] {
        let Some(v) = map.get(field) else { continue };
        let converted = match field {
            "properties" => Value::Object(
                v.as_object()
                    .map(|props| props.iter().map(|(k, s)| (k.clone(), gemini_schema(s))).collect())
                    .unwrap_or_default(),
            ),
            "type" => Value::String(v.as_str().unwrap_or("").to_uppercase()),
            _ => v.clone(),
        };
        out.insert(field.to_string(), converted);
    }
    Value::Object(out)
}

/// `_CHAT_GEMINI_TOOLS` as the SDK serialises it (`tools` of the request body).
pub fn chat_gemini_tools() -> Value {
    let declarations: Vec<Value> = chat_tool_schemas()
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            json!({
                "description": t["description"],
                "name": t["name"],
                "parameters": gemini_schema(&t["input_schema"]),
            })
        })
        .collect();
    json!([{"functionDeclarations": declarations}])
}

// ---------------------------------------------------------------------------------------------
// Tool dispatch (chat.py:183-282)

/// Executes one chat tool call: `(tool_result, action)`. The result goes back to the model; the action (if any)
/// is streamed to the client and persisted with the message.
pub trait ToolDispatcher {
    fn dispatch(
        &self,
        name: &str,
        input: &Value,
    ) -> impl std::future::Future<Output = Result<(Value, Option<Value>), AiError>> + Send;
}

/// The real dispatcher: the app's database.
pub struct DbDispatcher<'a> {
    pub db: &'a SqlitePool,
    pub user_id: i64,
}

fn py_type_name(v: &Value) -> &'static str {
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

/// Python truthiness of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// A value bound to a TEXT column by the sqlite3 driver. Scalars the driver stores natively come back as
/// their text; lists/dicts are a `ProgrammingError` in Python (approximated: text of the error is not).
fn bind_text(v: &Value) -> Result<Option<String>, AiError> {
    match v {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.clone())),
        Value::Bool(b) => Ok(Some(if *b { "1" } else { "0" }.to_string())),
        Value::Number(n) => Ok(Some(n.to_string())),
        other => Err(AiError::Other(format!("Error binding parameter: type '{}' is not supported", py_type_name(other)))),
    }
}

impl ToolDispatcher for DbDispatcher<'_> {
    async fn dispatch(&self, name: &str, input: &Value) -> Result<(Value, Option<Value>), AiError> {
        let (db, user_id) = (self.db, self.user_id);
        // `tool_input.get(...)` on anything but a dict is an AttributeError.
        let object = || {
            input.as_object().ok_or_else(|| AiError::Other(format!("'{}' object has no attribute 'get'", py_type_name(input))))
        };
        match name {
            "regenerate_plan" => {
                let job_id = enqueue_job(db, "generate_plan", &json!({}), user_id).await.map_err(db_err)?;
                Ok((
                    json!({"status": "queued", "job_id": job_id}),
                    Some(json!({
                        "type": "regenerate_plan",
                        "status": "queued",
                        "job_id": job_id,
                        "summary": "Regenerating your training plan.",
                    })),
                ))
            }
            "adjust_upcoming_week" => {
                let args = object()?;
                let reason = args.get("reason").cloned().unwrap_or_else(|| json!(""));
                let job_id = enqueue_job(db, "generate_plan", &json!({"note": reason}), user_id).await.map_err(db_err)?;
                Ok((
                    json!({"status": "queued", "job_id": job_id}),
                    Some(json!({
                        "type": "adjust_upcoming_week",
                        "status": "queued",
                        "job_id": job_id,
                        "summary": format!("Reworking your plan: {}", str_value(&reason)),
                    })),
                ))
            }
            "mark_setback" => {
                let args = object()?;
                let tag = args.get("tag").filter(|t| truthy(t)).cloned().unwrap_or_else(|| json!("setback"));
                let note = args.get("note").cloned().unwrap_or_else(|| json!(""));
                let (tag_text, note_text) = (bind_text(&tag)?, bind_text(&note)?);
                let Some(note_for_memory) = note_text.clone() else {
                    return Err(AiError::Other("NOT NULL constraint failed: coach_memories.note".to_string()));
                };
                let now = clock::db_timestamp(clock::utc_now());
                let mut tx = db.begin().await.map_err(db_err)?;
                sqlx::query(
                    "INSERT INTO insights (user_id, created_at, trigger_type, content, summary, category) \
                     VALUES (?, ?, 'chat_setback', ?, ?, 'setback')",
                )
                .bind(user_id)
                .bind(&now)
                .bind(&note_text)
                .bind(&tag_text)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                sqlx::query(
                    "INSERT INTO coach_memories (user_id, category, tag, note, active, created_at, updated_at) \
                     VALUES (?, 'niggle', ?, ?, 1, ?, ?)",
                )
                .bind(user_id)
                .bind(tag_text.clone().unwrap_or_default())
                .bind(note_for_memory)
                .bind(&now)
                .bind(&now)
                .execute(&mut *tx)
                .await
                .map_err(db_err)?;
                tx.commit().await.map_err(db_err)?;
                Ok((
                    json!({"status": "recorded"}),
                    Some(json!({
                        "type": "mark_setback",
                        "status": "recorded",
                        "job_id": null,
                        "summary": format!("Remembered: {}.", str_value(&tag)),
                    })),
                ))
            }
            "explain_workout" => {
                let args = object()?;
                let date_value = args.get("date").cloned().unwrap_or_else(|| json!(""));
                let Some(date_str) = date_value.as_str() else {
                    return Err(AiError::Other(format!(
                        "strptime() argument 1 must be str, not {}",
                        py_type_name(&date_value)
                    )));
                };
                let Some(day_date) = strptime_ymd(date_str) else {
                    return Ok((json!({"status": "invalid_date", "date": date_str}), None));
                };
                let plan = sqlx::query(
                    "SELECT id FROM training_plans WHERE user_id = ? ORDER BY generated_at DESC, id DESC LIMIT 1",
                )
                .bind(user_id)
                .fetch_optional(db)
                .await
                .map_err(db_err)?;
                let day = match plan {
                    Some(plan) => {
                        let plan_id: i64 = plan.try_get(0).map_err(db_err)?;
                        sqlx::query(
                            "SELECT workout_type, target_distance_m, target_pace_display, description, notes \
                             FROM training_plan_days WHERE plan_id = ? AND day_date = ? ORDER BY id LIMIT 1",
                        )
                        .bind(plan_id)
                        .bind(day_date.format("%Y-%m-%d").to_string())
                        .fetch_optional(db)
                        .await
                        .map_err(db_err)?
                    }
                    None => None,
                };
                let Some(day) = day else {
                    return Ok((json!({"status": "not_found", "date": date_str}), None));
                };
                let distance_m: Option<f64> = day.try_get_unchecked(1).map_err(db_err)?;
                let distance_km = distance_m.filter(|m| *m != 0.0).map(|m| round2(m / 1000.0));
                let workout_type: String = day.try_get(0).map_err(db_err)?;
                let pace: Option<String> = day.try_get(2).map_err(db_err)?;
                let description: Option<String> = day.try_get(3).map_err(db_err)?;
                let notes: Option<String> = day.try_get(4).map_err(db_err)?;
                Ok((
                    json!({
                        "status": "ok",
                        "date": date_str,
                        "workout_type": workout_type,
                        "target_distance_km": distance_km,
                        "target_pace_display": pace,
                        "description": description,
                        "notes": notes,
                    }),
                    None,
                ))
            }
            _ => Err(AiError::Other(format!("Unknown chat tool: {}", repr_str(name)))),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Claude (chat.py:285-341)

fn claude_body(model: &str, system: &str, messages: &[Value], tools: bool) -> Value {
    let mut body = json!({
        "max_tokens": 2048,
        "messages": messages,
        "model": model,
        "system": system,
    });
    if tools && let Some(map) = body.as_object_mut() {
        map.insert("tools".to_string(), chat_tool_schemas());
    }
    if let Some(map) = body.as_object_mut() {
        map.insert("stream".to_string(), Value::Bool(true));
    }
    body
}

/// `_stream_claude(history, system, model, db, user_id)`.
pub async fn stream_claude<D: ToolDispatcher>(
    settings: &Settings,
    history: &[Value],
    system: &str,
    model: &str,
    dispatcher: &D,
    tx: &UnboundedSender<ChatEvent>,
) -> Result<(), StreamError> {
    let mut stream = providers::claude_stream(settings, &claude_body(model, system, history, true)).await?;
    while let Some(text) = stream.next_token().await? {
        emit(tx, ChatEvent::Token(text))?;
    }
    let content = stream.final_content()?;
    let Some(tool_use) = content.iter().find(|b| b.get("type").and_then(Value::as_str) == Some("tool_use")) else {
        return Ok(());
    };
    let name = tool_use.get("name").and_then(Value::as_str).unwrap_or("");
    let input = tool_use.get("input").cloned().unwrap_or(Value::Null);
    let (result, action) = dispatcher.dispatch(name, &input).await?;
    if let Some(action) = action {
        emit(tx, ChatEvent::Action(action))?;
    }
    let mut messages = history.to_vec();
    messages.push(json!({"role": "assistant", "content": content}));
    messages.push(json!({
        "role": "user",
        "content": [{
            "type": "tool_result",
            "tool_use_id": tool_use.get("id").cloned().unwrap_or(Value::Null),
            "content": dumps_py(&result),
        }],
    }));
    let mut follow = providers::claude_stream(settings, &claude_body(model, system, &messages, false)).await?;
    while let Some(text) = follow.next_token().await? {
        emit(tx, ChatEvent::Token(text))?;
    }
    follow.final_content()?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Gemini (chat.py:344-404)

/// `_gemini_contents(history)`.
fn gemini_contents(history: &[Value]) -> Vec<Value> {
    history
        .iter()
        .map(|m| {
            let role = if m.get("role").and_then(Value::as_str) == Some("user") { "user" } else { "model" };
            json!({"parts": [{"text": m.get("content").cloned().unwrap_or(Value::Null)}], "role": role})
        })
        .collect()
}

fn gemini_body(system: &str, contents: &[Value], tools: bool) -> Value {
    let mut body = json!({
        "contents": contents,
        "systemInstruction": {"parts": [{"text": system}], "role": "user"},
    });
    if let Some(map) = body.as_object_mut() {
        if tools {
            map.insert("tools".to_string(), chat_gemini_tools());
        }
        map.insert("generationConfig".to_string(), json!({}));
    }
    body
}

/// `_gemini_stream_tokens`: forwards the text of each chunk; returns the last function call seen.
async fn gemini_tokens(
    settings: &Settings,
    model: &str,
    body: &Value,
    tx: &UnboundedSender<ChatEvent>,
) -> Result<Option<FunctionCall>, StreamError> {
    let mut stream = providers::gemini_stream(settings, model, body).await?;
    let mut function_call = None;
    while let Some(chunk) = stream.next_chunk().await? {
        if let Some(text) = chunk.text.filter(|t| !t.is_empty()) {
            emit(tx, ChatEvent::Token(text))?;
        }
        if let Some(last) = chunk.function_calls.into_iter().last() {
            function_call = Some(last);
        }
    }
    Ok(function_call)
}

/// `_stream_gemini(history, system, model, db, user_id)`.
pub async fn stream_gemini<D: ToolDispatcher>(
    settings: &Settings,
    history: &[Value],
    system: &str,
    model: &str,
    dispatcher: &D,
    tx: &UnboundedSender<ChatEvent>,
) -> Result<(), StreamError> {
    let contents = gemini_contents(history);
    let Some(call) = gemini_tokens(settings, model, &gemini_body(system, &contents, true), tx).await? else {
        return Ok(());
    };
    let args = match call.args {
        Some(Value::Object(map)) => Value::Object(map),
        _ => json!({}),
    };
    let Some(name) = call.name else {
        return Err(AiError::Other("Unknown chat tool: None".to_string()).into());
    };
    let (result, action) = dispatcher.dispatch(&name, &args).await?;
    if let Some(action) = action {
        emit(tx, ChatEvent::Action(action))?;
    }
    let mut follow_up = contents;
    follow_up.push(json!({"parts": [{"functionCall": {"args": args, "name": name}}], "role": "model"}));
    follow_up.push(json!({"parts": [{"functionResponse": {"name": name, "response": result}}], "role": "user"}));
    gemini_tokens(settings, model, &gemini_body(system, &follow_up, false), tx).await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Entry point (chat.py:407)

/// `chat_stream(db, new_message, history, user_id, activity_id)`: context, provider switch, the event stream.
pub async fn chat_stream(
    db: &SqlitePool,
    settings: &Settings,
    new_message: &str,
    history: &[(String, String)],
    user_id: i64,
    activity_id: Option<i64>,
    tx: &UnboundedSender<ChatEvent>,
) -> Result<(), StreamError> {
    let (provider, model) = providers::get_ai_config(db, settings, user_id).await.map_err(db_err)?;
    let context = build_chat_context(db, settings, user_id, activity_id).await.map_err(db_err)?;
    let system = format!("{}\n\n---\n\n{context}", chat_system_prompt());
    let mut messages: Vec<Value> = history.iter().map(|(role, content)| json!({"role": role, "content": content})).collect();
    messages.push(json!({"role": "user", "content": new_message}));
    let dispatcher = DbDispatcher { db, user_id };
    if provider == "gemini" {
        stream_gemini(settings, &messages, &system, &model, &dispatcher, tx).await
    } else {
        stream_claude(settings, &messages, &system, &model, &dispatcher, tx).await
    }
}

#[cfg(test)]
mod tests;
