//! Chat history and coach memory (`app/routers/chat.py`). `POST /api/v1/chat` calls an AI
//! provider and stays with the original (the method falls through `or_original`).

use axum::extract::{Request, State};
use axum::response::Response;
use axum::routing::{get, put};
use axum::Router;
use serde_json::{Value, json};
use sqlx::Row;

use super::pyval::{
    Ctx, Fail, PyVal, VErr, field, int_bound_errors, int_error, invalid, json_ok, key, missing,
    model_body, parse, parse_int_str, serve, v_bool, v_str,
};
use super::or_original;
use crate::clock;
use crate::error::ApiError;
use crate::fmt;
use crate::state::AppState;
use crate::user::CurrentUser;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/chat", or_original(get(chat_history).delete(clear_chat)))
        .route("/api/v1/coach-memory", or_original(get(list_memory).post(create_memory)))
        .route(
            "/api/v1/coach-memory/{memory_id}",
            or_original(put(update_memory).delete(delete_memory)),
        )
}

async fn chat_history(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, chat_history_inner).await
}

async fn clear_chat(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, clear_chat_inner).await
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

/// `ChatAction` list from the stored `actions_json`; shapes pydantic would coerce (strings as
/// ints, bools, ...) are left to the original.
fn actions(stored: Option<String>) -> Result<Value, Fail> {
    let Some(text) = stored.filter(|t| !t.is_empty()) else { return Ok(Value::Null) };
    let (parsed, surrogate) = match parse(&text) {
        Ok(ok) => ok,
        Err(_) => return Err(Fail::Api(ApiError::Internal("actions_json is not JSON".into()))),
    };
    if surrogate {
        return Err(Fail::Delegate);
    }
    let PyVal::List(items) = parsed else { return Err(Fail::Delegate) };
    let mut out = Vec::new();
    for item in &items {
        let (Some(PyVal::Str(kind)), Some(PyVal::Str(status)), Some(PyVal::Str(summary))) =
            (item.get("type"), item.get("status"), item.get("summary"))
        else {
            return Err(Fail::Delegate);
        };
        let job_id = match item.get("job_id") {
            None | Some(PyVal::Null) => Value::Null,
            Some(PyVal::Int(digits)) => digits.parse::<i64>().map(Value::from).map_err(|_| Fail::Delegate)?,
            Some(_) => return Err(Fail::Delegate),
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
        // An encoded slash: Starlette decodes it before routing and answers 404 "Not Found".
        return Err(Fail::Delegate);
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
            Err(Fail::Delegate) => Err("delegate"),
            Err(_) => Err("error"),
        }
    }

    #[test]
    fn actions_follow_the_chat_action_model() {
        assert_eq!(actions(None).ok(), Some(Value::Null));
        assert_eq!(actions(Some(String::new())).ok(), Some(Value::Null));
        let one = shaped("[{\"summary\":\"s\",\"type\":\"t\",\"status\":\"ok\",\"extra\":1}]").unwrap();
        assert_eq!(one.to_string(), "[{\"type\":\"t\",\"status\":\"ok\",\"job_id\":null,\"summary\":\"s\"}]");
        let job = shaped("[{\"type\":\"t\",\"status\":\"s\",\"job_id\":7,\"summary\":\"x\"}]").unwrap();
        assert_eq!(job[0]["job_id"], 7);
        assert_eq!(shaped("[{\"type\":\"t\"}]"), Err("delegate"));
        assert_eq!(shaped("{\"type\":\"t\"}"), Err("delegate"));
        assert_eq!(shaped("not json"), Err("error"));
    }
}

