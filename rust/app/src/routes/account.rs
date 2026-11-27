//! Account info, settings counts and AI config reads (`app/routers/settings.py`).

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use serde_json::{Value, json};

use super::or_original;
use crate::error::ApiError;
use crate::state::AppState;
use crate::user::CurrentUser;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/me", or_original(get(me)))
        .route("/api/v1/settings", or_original(get(settings)))
        .route("/api/v1/ai-config", or_original(get(get_ai_config)))
}

#[derive(Serialize)]
struct UserResponse {
    email: String,
    full_name: Option<String>,
}

async fn me(user: CurrentUser) -> Json<UserResponse> {
    Json(UserResponse { email: user.email, full_name: user.full_name })
}

async fn count(state: &AppState, table: &str, user_id: i64) -> Result<i64, ApiError> {
    // `table` is one of four literals below, never user input.
    let sql = format!("SELECT COUNT(id) FROM {table} WHERE user_id = ?");
    Ok(sqlx::query_scalar::<_, i64>(&sql).bind(user_id).fetch_one(&state.db).await?)
}

async fn settings(State(state): State<AppState>, user: CurrentUser) -> Result<Json<Value>, ApiError> {
    let counts = json!({
        "activities": count(&state, "activities", user.id).await?,
        "daily_summaries": count(&state, "daily_summaries", user.id).await?,
        "insights": count(&state, "insights", user.id).await?,
        "calendar_events": count(&state, "garmin_calendar_events", user.id).await?,
    });
    Ok(Json(json!({ "counts": counts })))
}

/// The value of a per-user `sync_status` key, if set.
pub async fn sync_status(state: &AppState, user_id: i64, key: &str) -> Result<Option<String>, ApiError> {
    let value: Option<Option<String>> =
        sqlx::query_scalar("SELECT value FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1")
            .bind(user_id)
            .bind(key)
            .fetch_optional(&state.db)
            .await?;
    Ok(value.flatten())
}

/// `AiConfigResponse` for a provider and model.
pub fn ai_config_body(state: &AppState, provider: &str, model: &str) -> Value {
    let models = &state.settings.available_models;
    let providers: Vec<Value> = models.keys().map(|k| Value::String(k.clone())).collect();
    json!({
        "provider": provider,
        "model": model,
        "available_providers": providers,
        "available_models": Value::Object(models.clone()),
    })
}

async fn get_ai_config(State(state): State<AppState>, user: CurrentUser) -> Result<Json<Value>, ApiError> {
    let provider = sync_status(&state, user.id, "ai_provider").await?.unwrap_or_else(|| "claude".to_string());
    let model = sync_status(&state, user.id, "ai_model")
        .await?
        .unwrap_or_else(|| state.settings.ai_model.clone());
    Ok(Json(ai_config_body(&state, &provider, &model)))
}
