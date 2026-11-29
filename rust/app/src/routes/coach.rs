//! Chat and coach memory (`app/routers/chat.py`). `POST /api/v1/chat` streams the AI coach's answer as
//! server-sent events (`coach/chat.rs`); the Python worker behind the front door still executes the jobs
//! its tools enqueue (`coach/jobs.rs`).

use std::convert::Infallible;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::Response;
use axum::routing::{get, put};
use axum::Router;
use serde_json::{Value, json};
use sqlx::Row;
use tokio::sync::mpsc;

use super::activities::pyval::dumps_py;
use super::pyval::{
    BigInt, Ctx, Fail, Loc, PyVal, VErr, field, int_bound_errors, int_error, invalid, json_ok, key, missing,
    model_body, parse, parse_int_str, serve, v_bool, v_int, v_str,
};
use crate::clock;
use crate::coach::chat::{self, ChatEvent, StreamError};
use crate::error::ApiError;
use crate::fmt;
use crate::state::AppState;
use crate::user::CurrentUser;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/chat", get(chat_history).delete(clear_chat).post(post_chat))
        .route("/api/v1/coach-memory", get(list_memory).post(create_memory))
        .route(
            "/api/v1/coach-memory/{memory_id}",
            put(update_memory).delete(delete_memory),
        )
}

async fn chat_history(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, chat_history_inner).await
}

async fn clear_chat(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, clear_chat_inner).await
}

async fn post_chat(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, post_chat_inner).await
}

async fn list_memory(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, list_memory_inner).await
}

async fn create_memory(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, create_memory_inner).await
}

async fn update_memory(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, update_memory_inner).await
}

async fn delete_memory(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, delete_memory_inner).await
}

fn timestamp(stored: Option<String>) -> Result<Value, ApiError> {
    match stored {
        None => Ok(Value::Null),
        Some(text) => fmt::iso_datetime(&text)
            .map(Value::String)
            .ok_or_else(|| ApiError::Internal(format!("unreadable timestamp {text:?}"))),
    }
}

// --- chat -------------------------------------------------------------------------------------

/// `ChatAction` list from the stored `actions_json` (`list[ChatAction] | None`, the response model): a stored document the
/// model rejects makes the original's response validation fail, a bare 500 (the app itself never stores one).
fn actions(stored: Option<String>) -> Result<Value, Fail> {
    let Some(text) = stored.filter(|t| !t.is_empty()) else { return Ok(Value::Null) };
    let broken = || Fail::Api(ApiError::Internal("actions_json does not fit the ChatAction model".into()));
    let (parsed, surrogate) = match parse(&text) {
        Ok(ok) => ok,
        Err(_) => return Err(Fail::Api(ApiError::Internal("actions_json is not JSON".into()))),
    };
    if surrogate {
        return Err(broken()); // a lone surrogate cannot be written out as UTF-8
    }
    let PyVal::List(items) = parsed else { return Err(broken()) };
    let mut out = Vec::new();
    for item in &items {
        let (Some(PyVal::Str(kind)), Some(PyVal::Str(status)), Some(PyVal::Str(summary))) =
            (item.get("type"), item.get("status"), item.get("summary"))
        else {
            return Err(broken());
        };
        // `job_id: int | None`: pydantic's lax int (`"7"`, `7.0` and `true` are accepted)
        let job_id = match item.get("job_id") {
            None | Some(PyVal::Null) => Value::Null,
            Some(v) => match v_int(v, &[]) {
                Ok(Some(n)) => Value::from(n),
                _ => return Err(broken()),
            },
        };
        out.push(json!({ "type": kind, "status": status, "job_id": job_id, "summary": summary }));
    }
    Ok(Value::Array(out))
}

async fn chat_history_inner(ctx: Ctx) -> Result<Response, Fail> {
    let at = [key("query"), key("limit")];
    let limit = match ctx.query("limit") {
        None => 50,
        Some(raw) => {
            let value = parse_int_str(&raw).map_err(|f| invalid(&[int_error(&f, &at, &raw)]))?;
            if let Some(e) = int_bound_errors(&value, 1, 200, &at, &raw) {
                return Err(invalid(&[e]));
            }
            value.to_i64().unwrap_or(50)
        }
    };
    let rows = sqlx::query(
        "SELECT id, role, content, created_at, activity_id, actions_json FROM chat_messages \
         WHERE user_id = ? ORDER BY created_at DESC, id DESC LIMIT ?",
    )
    .bind(ctx.user.id)
    .bind(limit)
    .fetch_all(&ctx.state.db)
    .await?;
    let mut messages = Vec::new();
    for row in rows.iter().rev() {
        messages.push(json!({
            "id": row.try_get::<i64, _>("id")?,
            "role": row.try_get::<String, _>("role")?,
            "content": row.try_get::<String, _>("content")?,
            "created_at": timestamp(row.try_get("created_at")?)?,
            "activity_id": row.try_get::<Option<i64>, _>("activity_id")?,
            "actions": actions(row.try_get("actions_json")?)?,
        }));
    }
    Ok(json_ok(&json!({ "messages": messages })))
}

async fn clear_chat_inner(ctx: Ctx) -> Result<Response, Fail> {
    sqlx::query("DELETE FROM chat_messages WHERE user_id = ?").bind(ctx.user.id).execute(&ctx.state.db).await?;
    Ok(json_ok(&json!({ "cleared": true })))
}

// --- POST /chat (routers/chat.py:62) ------------------------------------------------------------

/// `ChatRequest.activity_id: int | None`.
#[derive(Debug, PartialEq)]
enum ActivityId {
    None,
    Id(i64),
    /// A valid Python int SQLite cannot hold: the insert raises `OverflowError` (a bare 500).
    Overflow,
}

/// pydantic lax `int | None` for one body value.
fn v_activity_id(v: &PyVal, at: &[Loc]) -> Result<ActivityId, VErr> {
    let from_big = |b: &BigInt| b.to_i64().map_or(ActivityId::Overflow, ActivityId::Id);
    match v {
        PyVal::Null => Ok(ActivityId::None),
        PyVal::Bool(b) => Ok(ActivityId::Id(i64::from(*b))),
        PyVal::Int(digits) => Ok(digits.parse::<i64>().map_or(ActivityId::Overflow, ActivityId::Id)),
        PyVal::Float(f) if !f.is_finite() => {
            Err(VErr::new("finite_number", at, "Input should be a finite number", v.clone()))
        }
        PyVal::Float(f) if f.fract() != 0.0 => Err(VErr::new(
            "int_from_float",
            at,
            "Input should be a valid integer, got a number with a fractional part",
            v.clone(),
        )),
        PyVal::Float(f) if (i64::MIN as f64..-(i64::MIN as f64)).contains(f) => {
            Ok(ActivityId::Id(*f as i64))
        }
        // pydantic-core cannot turn a float beyond i64 into an int (a Python int of that size is fine).
        PyVal::Float(_) => Err(VErr::new(
            "int_parsing_size",
            at,
            "Unable to parse input string as an integer, exceeded maximum size",
            v.clone(),
        )),
        PyVal::Str(raw) => parse_int_str(raw).map(|b| from_big(&b)).map_err(|f| int_error(&f, at, raw)),
        PyVal::List(_) | PyVal::Dict(_) => Err(VErr::new("int_type", at, "Input should be a valid integer", v.clone())),
    }
}

/// `ChatRequest`: `message: str` (required), `activity_id: int | None = None`.
fn validate_chat(items: &[(String, PyVal)]) -> Result<(String, ActivityId), Vec<VErr>> {
    let at = [key("body")];
    let mut errors = Vec::new();
    let message = match field(items, "message") {
        Some(v) => v_str(v, &at, "message").map_err(|e| errors.push(e)).ok(),
        None => {
            errors.push(missing(&at, "message", items));
            None
        }
    };
    let activity = match field(items, "activity_id") {
        Some(v) => v_activity_id(v, &[key("body"), key("activity_id")]).map_err(|e| errors.push(e)).ok(),
        None => Some(ActivityId::None),
    };
    match (message, activity) {
        (Some(m), Some(a)) if errors.is_empty() => Ok((m, a)),
        _ => Err(errors),
    }
}

/// One SSE frame: `data: {payload}\n\n`.
fn sse(payload: &Value) -> String {
    format!("data: {}\n\n", dumps_py(payload))
}

async fn post_chat_inner(ctx: Ctx) -> Result<Response, Fail> {
    let body = ctx.body()?;
    let items = model_body(&body).map_err(|e| invalid(&e))?;
    let (message, activity) = validate_chat(items).map_err(|e| invalid(&e))?;
    let activity_id = match activity {
        ActivityId::None => None,
        ActivityId::Id(id) => Some(id),
        ActivityId::Overflow => return Err(ApiError::Internal("activity_id out of range".into()).into()),
    };
    let user_id = ctx.user.id;
    let db = &ctx.state.db;
    // Save the user message immediately.
    let now = clock::db_timestamp(clock::utc_now());
    let message_id = sqlx::query(
        "INSERT INTO chat_messages (user_id, role, content, created_at, activity_id) VALUES (?, 'user', ?, ?, ?)",
    )
    .bind(user_id)
    .bind(&message)
    .bind(&now)
    .bind(activity_id)
    .execute(db)
    .await?
    .last_insert_rowid();
    // Up to 20 prior turns, oldest first.
    let rows = sqlx::query(
        "SELECT role, content FROM chat_messages WHERE user_id = ? AND id < ? \
         ORDER BY created_at DESC, id DESC LIMIT 20",
    )
    .bind(user_id)
    .bind(message_id)
    .fetch_all(db)
    .await?;
    let mut history = Vec::new();
    for row in rows.iter().rev() {
        history.push((row.try_get::<String, _>("role")?, row.try_get::<String, _>("content")?));
    }
    let (frames, rx) = mpsc::unbounded_channel::<String>();
    tokio::spawn(run_chat(ctx.state.clone(), user_id, message, history, activity_id, frames));
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|frame| (Ok::<Bytes, Infallible>(Bytes::from(frame)), rx))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(stream))
        .map_err(|e| ApiError::Internal(e.to_string()).into())
}

/// `generate()` of `api_post_chat`: stream the events as frames, persist the assistant message, always end
/// with `[DONE]`. A closed `frames` channel means the client left: stop and persist nothing.
async fn run_chat(
    state: AppState,
    user_id: i64,
    message: String,
    history: Vec<(String, String)>,
    activity_id: Option<i64>,
    frames: mpsc::UnboundedSender<String>,
) {
    let (events, mut incoming) = mpsc::unbounded_channel::<ChatEvent>();
    let producer = async {
        let result =
            chat::chat_stream(&state.db, &state.settings, &message, &history, user_id, activity_id, &events).await;
        drop(events);
        result
    };
    // `async move`: when the client leaves, dropping `incoming` makes the producer's next `emit` fail and stop.
    let consumer_frames = frames.clone();
    let consumer = async move {
        let mut full_response = String::new();
        let mut actions: Vec<Value> = Vec::new();
        while let Some(event) = incoming.recv().await {
            let frame = match event {
                ChatEvent::Token(text) => {
                    let frame = sse(&json!({ "token": text }));
                    full_response.push_str(&text);
                    frame
                }
                ChatEvent::Action(action) => {
                    let frame = sse(&json!({ "action": action }));
                    actions.push(action);
                    frame
                }
            };
            if consumer_frames.send(frame).is_err() {
                return None;
            }
        }
        Some((full_response, actions))
    };
    let (result, collected) = tokio::join!(producer, consumer);
    let Some((full_response, actions)) = collected else { return };
    let outcome = match result {
        Ok(()) => persist_assistant(&state, user_id, &full_response, &actions).await.map_err(|e| e.to_string()),
        Err(StreamError::Ai(e)) => Err(e.message().to_string()),
        Err(StreamError::Disconnected) => return,
    };
    if let Err(message) = outcome {
        eprintln!("Chat streaming error: {message}");
        let _ = frames.send(sse(&json!({ "error": message })));
    }
    let _ = frames.send("data: [DONE]\n\n".to_string());
}

/// The complete AI response, with `actions_json = json.dumps(actions) if actions else None`.
async fn persist_assistant(state: &AppState, user_id: i64, content: &str, actions: &[Value]) -> Result<(), sqlx::Error> {
    let actions_json = (!actions.is_empty()).then(|| dumps_py(&Value::Array(actions.to_vec())));
    sqlx::query(
        "INSERT INTO chat_messages (user_id, role, content, created_at, actions_json) VALUES (?, 'assistant', ?, ?, ?)",
    )
    .bind(user_id)
    .bind(content)
    .bind(clock::db_timestamp(clock::utc_now()))
    .bind(actions_json)
    .execute(&state.db)
    .await?;
    Ok(())
}

// --- coach memory -----------------------------------------------------------------------------

const MEMORY_COLUMNS: &str = "id, category, tag, note, active, created_at, updated_at";

fn memory_json(row: &sqlx::sqlite::SqliteRow) -> Result<Value, ApiError> {
    Ok(json!({
        "id": row.try_get::<i64, _>("id")?,
        "category": row.try_get::<String, _>("category")?,
        "tag": row.try_get::<String, _>("tag")?,
        "note": row.try_get::<String, _>("note")?,
        "active": row.try_get::<i64, _>("active")? != 0,
        "created_at": timestamp(row.try_get("created_at")?)?,
        "updated_at": timestamp(row.try_get("updated_at")?)?,
    }))
}

async fn list_memory_inner(ctx: Ctx) -> Result<Response, Fail> {
    let rows = sqlx::query(&format!(
        "SELECT {MEMORY_COLUMNS} FROM coach_memories WHERE user_id = ? ORDER BY created_at DESC, id DESC"
    ))
    .bind(ctx.user.id)
    .fetch_all(&ctx.state.db)
    .await?;
    let items: Result<Vec<Value>, ApiError> = rows.iter().map(memory_json).collect();
    Ok(json_ok(&Value::Array(items?)))
}

/// `CoachMemoryRequest`: category (default "note"), tag, note.
fn validate_create(items: &[(String, PyVal)]) -> Result<(String, String, String), Vec<VErr>> {
    let at = [key("body")];
    let mut errors = Vec::new();
    let mut take = |name: &str, default: Option<&str>| match field(items, name) {
        Some(v) => v_str(v, &at, name).map_err(|e| errors.push(e)).ok(),
        None => match default {
            Some(d) => Some(d.to_string()),
            None => {
                errors.push(missing(&at, name, items));
                None
            }
        },
    };
    let category = take("category", Some("note"));
    let tag = take("tag", None);
    let note = take("note", None);
    match (category, tag, note) {
        (Some(c), Some(t), Some(n)) if errors.is_empty() => Ok((c, t, n)),
        _ => Err(errors),
    }
}

async fn create_memory_inner(ctx: Ctx) -> Result<Response, Fail> {
    let body = ctx.body()?;
    let items = model_body(&body).map_err(|e| invalid(&e))?;
    let (category, tag, note) = validate_create(items).map_err(|e| invalid(&e))?;
    let now = clock::db_timestamp(clock::utc_now());
    let id = sqlx::query(
        "INSERT INTO coach_memories (user_id, category, tag, note, active, created_at, updated_at) \
         VALUES (?, ?, ?, ?, 1, ?, ?)",
    )
    .bind(ctx.user.id)
    .bind(category)
    .bind(tag)
    .bind(note)
    .bind(&now)
    .bind(&now)
    .execute(&ctx.state.db)
    .await?
    .last_insert_rowid();
    let row = sqlx::query(&format!("SELECT {MEMORY_COLUMNS} FROM coach_memories WHERE id = ?"))
        .bind(id)
        .fetch_one(&ctx.state.db)
        .await?;
    Ok(json_ok(&memory_json(&row)?))
}

/// `CoachMemoryUpdateRequest` fields that were sent (`exclude_unset`); `Some(None)` is an explicit null.
#[derive(Default)]
struct MemoryUpdate {
    category: Option<Option<String>>,
    tag: Option<Option<String>>,
    note: Option<Option<String>>,
    active: Option<Option<bool>>,
}

fn validate_update(items: &[(String, PyVal)], errors: &mut Vec<VErr>) -> MemoryUpdate {
    let at = [key("body")];
    let mut text = |name: &str| match field(items, name) {
        None => None,
        Some(PyVal::Null) => Some(None),
        Some(v) => v_str(v, &at, name).map_err(|e| errors.push(e)).ok().map(Some),
    };
    let category = text("category");
    let tag = text("tag");
    let note = text("note");
    let active = match field(items, "active") {
        None => None,
        Some(PyVal::Null) => Some(None),
        Some(v) => {
            let loc = [key("body"), key("active")];
            v_bool(v, &loc).map_err(|e| errors.push(e)).ok().map(Some)
        }
    };
    MemoryUpdate { category, tag, note, active }
}

/// The memory id from the path: `Err` carries the pydantic error, `Ok(None)` an int beyond SQLite's range.
fn memory_id(ctx: &Ctx) -> Result<Result<Option<i64>, VErr>, Fail> {
    let raw = ctx.last_segment();
    if raw.contains('/') {
        // An encoded slash: `route_like_starlette` (routes/head.rs) has already answered such paths from the original's
        // route table, so this is only a safety net.
        return Err(ApiError::not_found("Not Found").into());
    }
    let at = [key("path"), key("memory_id")];
    Ok(parse_int_str(&raw).map(|b| b.to_i64()).map_err(|f| int_error(&f, &at, &raw)))
}

async fn find_memory(ctx: &Ctx, id: Option<i64>) -> Result<sqlx::sqlite::SqliteRow, Fail> {
    // An id SQLite cannot hold raises OverflowError in Python: a bare 500.
    let id = id.ok_or_else(|| ApiError::Internal("memory id out of range".into()))?;
    let row = sqlx::query(&format!("SELECT {MEMORY_COLUMNS} FROM coach_memories WHERE id = ? AND user_id = ? LIMIT 1"))
        .bind(id)
        .bind(ctx.user.id)
        .fetch_optional(&ctx.state.db)
        .await?;
    row.ok_or_else(|| ApiError::not_found("Memory not found").into())
}

async fn update_memory_inner(ctx: Ctx) -> Result<Response, Fail> {
    let body = ctx.body()?;
    let mut errors = Vec::new();
    let id = match memory_id(&ctx)? {
        Ok(id) => id,
        Err(e) => {
            errors.push(e);
            None
        }
    };
    let update = match model_body(&body) {
        Ok(items) => validate_update(items, &mut errors),
        Err(e) => {
            errors.extend(e);
            MemoryUpdate::default()
        }
    };
    if !errors.is_empty() {
        return Err(invalid(&errors));
    }
    let row = find_memory(&ctx, id).await?;
    let current_active = row.try_get::<i64, _>("active")? != 0;
    let mut sets: Vec<&str> = Vec::new();
    let mut texts: Vec<Option<String>> = Vec::new();
    for (column, sent) in [("category", &update.category), ("tag", &update.tag), ("note", &update.note)] {
        if let Some(value) = sent
            && value.as_deref() != Some(row.try_get::<String, _>(column)?.as_str())
        {
            sets.push(column);
            texts.push(value.clone());
        }
    }
    let active_change = update.active.filter(|v| *v != Some(current_active));
    // SQLAlchemy only writes attributes whose value changed (and then bumps `updated_at`).
    if !sets.is_empty() || active_change.is_some() {
        let mut assignments: Vec<String> = sets.iter().map(|c| format!("{c} = ?")).collect();
        if active_change.is_some() {
            assignments.push("active = ?".into());
        }
        assignments.push("updated_at = ?".into());
        let sql = format!("UPDATE coach_memories SET {} WHERE id = ?", assignments.join(", "));
        let mut query = sqlx::query(&sql);
        for text in texts {
            query = query.bind(text);
        }
        if let Some(active) = active_change {
            query = query.bind(active.map(i64::from));
        }
        query
            .bind(clock::db_timestamp(clock::utc_now()))
            .bind(row.try_get::<i64, _>("id")?)
            .execute(&ctx.state.db)
            .await?;
    }
    let row = find_memory(&ctx, id).await?;
    Ok(json_ok(&memory_json(&row)?))
}

async fn delete_memory_inner(ctx: Ctx) -> Result<Response, Fail> {
    let id = match memory_id(&ctx)? {
        Ok(id) => id,
        Err(e) => return Err(invalid(&[e])),
    };
    let row = find_memory(&ctx, id).await?;
    sqlx::query("DELETE FROM coach_memories WHERE id = ?")
        .bind(row.try_get::<i64, _>("id")?)
        .execute(&ctx.state.db)
        .await?;
    Ok(json_ok(&json!({ "deleted": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shaped(text: &str) -> Result<Value, &'static str> {
        match actions(Some(text.to_string())) {
            Ok(v) => Ok(v),
            Err(_) => Err("error"),
        }
    }

    #[test]
    fn activity_id_follows_pydantic_lax_int_or_none() {
        let at = [key("body"), key("activity_id")];
        let ok = |v: PyVal| v_activity_id(&v, &at).map_err(|e| e.typ);
        assert_eq!(ok(PyVal::Null), Ok(ActivityId::None));
        assert_eq!(ok(PyVal::Int("7".into())), Ok(ActivityId::Id(7)));
        assert_eq!(ok(PyVal::Bool(true)), Ok(ActivityId::Id(1)));
        assert_eq!(ok(PyVal::Float(5.0)), Ok(ActivityId::Id(5)));
        assert_eq!(ok(PyVal::Float(9.2e18)), Ok(ActivityId::Id(9_200_000_000_000_000_000)));
        assert_eq!(ok(PyVal::Float(5.5)), Err("int_from_float"));
        assert_eq!(ok(PyVal::Float(1e19)), Err("int_parsing_size"));
        assert_eq!(ok(PyVal::Float(f64::NAN)), Err("finite_number"));
        assert_eq!(ok(PyVal::Str(" 1_0 ".into())), Ok(ActivityId::Id(10)));
        assert_eq!(ok(PyVal::Str("x".into())), Err("int_parsing"));
        assert_eq!(ok(PyVal::Int("99999999999999999999".into())), Ok(ActivityId::Overflow));
        assert_eq!(ok(PyVal::List(vec![])), Err("int_type"));
    }

    #[test]
    fn actions_follow_the_chat_action_model() {
        assert_eq!(actions(None).ok(), Some(Value::Null));
        assert_eq!(actions(Some(String::new())).ok(), Some(Value::Null));
        let one = shaped("[{\"summary\":\"s\",\"type\":\"t\",\"status\":\"ok\",\"extra\":1}]").unwrap();
        assert_eq!(one.to_string(), "[{\"type\":\"t\",\"status\":\"ok\",\"job_id\":null,\"summary\":\"s\"}]");
        let job = shaped("[{\"type\":\"t\",\"status\":\"s\",\"job_id\":7,\"summary\":\"x\"}]").unwrap();
        assert_eq!(job[0]["job_id"], 7);
        let coerced = shaped("[{\"type\":\"t\",\"status\":\"s\",\"job_id\":\"7\",\"summary\":\"x\"}]").unwrap();
        assert_eq!(coerced[0]["job_id"], 7);
        assert_eq!(shaped("[{\"type\":\"t\"}]"), Err("error"));
        assert_eq!(shaped("{\"type\":\"t\"}"), Err("error"));
        assert_eq!(shaped("not json"), Err("error"));
    }
}

