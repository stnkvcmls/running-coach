//! Web Push subscription storage and notification preferences (`app/routers/notifications.py`,
//! `app/notifications.py`). Only storing and reading: sending a push is out of scope.

use axum::Router;
use axum::extract::{Request, State};
use axum::response::Response;
use axum::routing::{get, post};
use serde_json::{Value, json};
use sqlx::Row;

use super::or_original;
use super::pyval::{
    Ctx, Fail, Loc, PyVal, VErr, field, invalid, json_ok, key, missing, model_body, parse, serve, v_bool, v_str,
};
use crate::clock;
use crate::error::ApiError;
use crate::state::AppState;
use crate::user::CurrentUser;

/// Every push category with its label, in `app/notifications.py::CATEGORIES` order.
const CATEGORIES: [(&str, &str); 8] = [
    ("insight", "New coaching insights"),
    ("weekly_review", "Weekly reviews"),
    ("plan_adaptation", "Plan adaptation suggestions"),
    ("personal_record", "Personal records"),
    ("reauth", "Garmin connection issues"),
    ("race_reminder", "Race-week reminders"),
    ("briefing", "Pre-workout briefings"),
    ("system_health", "System health alerts"),
];

const PREFS_KEY: &str = "notification_preferences";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/push/vapid-public-key", or_original(get(vapid_public_key)))
        .route("/api/v1/push-subscriptions", or_original(post(subscribe).delete(unsubscribe)))
        .route(
            "/api/v1/notification-preferences",
            or_original(get(get_preferences).put(set_preferences)),
        )
}

async fn vapid_public_key(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, vapid_inner).await
}

async fn subscribe(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, subscribe_inner).await
}

async fn unsubscribe(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, unsubscribe_inner).await
}

async fn get_preferences(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, get_preferences_inner).await
}

async fn set_preferences(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, set_preferences_inner).await
}

/// `settings.vapid_public_key` / `vapid_private_key`: plain environment variables for
/// pydantic-settings (names are case-insensitive there). The `.env` file is not read (see config.rs).
fn vapid_setting(name: &str) -> String {
    std::env::var(name.to_uppercase()).or_else(|_| std::env::var(name)).unwrap_or_default()
}

async fn vapid_inner(_: Ctx) -> Result<Response, Fail> {
    let public = vapid_setting("vapid_public_key");
    let configured = !public.is_empty() && !vapid_setting("vapid_private_key").is_empty();
    Ok(json_ok(&json!({ "public_key": public, "configured": configured })))
}

// --- subscriptions ----------------------------------------------------------------------------

struct Subscription {
    endpoint: String,
    p256dh: String,
    auth: String,
    user_agent: Option<String>,
}

/// `PushSubscriptionRequest`: endpoint, keys {p256dh, auth}, user_agent (optional).
fn validate_subscription(items: &[(String, PyVal)]) -> Result<Subscription, Vec<VErr>> {
    let at = [key("body")];
    let mut errors = Vec::new();
    let endpoint = match field(items, "endpoint") {
        None => {
            errors.push(missing(&at, "endpoint", items));
            None
        }
        Some(v) => v_str(v, &at, "endpoint").map_err(|e| errors.push(e)).ok(),
    };
    let keys_at = [key("body"), key("keys")];
    let (mut p256dh, mut auth) = (None, None);
    match field(items, "keys") {
        None => errors.push(missing(&at, "keys", items)),
        Some(PyVal::Dict(inner)) => {
            for (name, slot) in [("p256dh", &mut p256dh), ("auth", &mut auth)] {
                *slot = match field(inner, name) {
                    None => {
                        errors.push(missing(&keys_at, name, inner));
                        None
                    }
                    Some(v) => v_str(v, &keys_at, name).map_err(|e| errors.push(e)).ok(),
                };
            }
        }
        Some(other) => errors.push(VErr::new(
            "model_attributes_type",
            &keys_at,
            "Input should be a valid dictionary or object to extract fields from",
            other.clone(),
        )),
    }
    let user_agent = match field(items, "user_agent") {
        None | Some(PyVal::Null) => Some(None),
        Some(v) => v_str(v, &at, "user_agent").map_err(|e| errors.push(e)).ok().map(Some),
    };
    match (endpoint, p256dh, auth, user_agent) {
        (Some(endpoint), Some(p256dh), Some(auth), Some(user_agent)) if errors.is_empty() => {
            Ok(Subscription { endpoint, p256dh, auth, user_agent })
        }
        _ => Err(errors),
    }
}

async fn subscribe_inner(ctx: Ctx) -> Result<Response, Fail> {
    let body = ctx.body()?;
    let items = model_body(&body).map_err(|e| invalid(&e))?;
    let sub = validate_subscription(items).map_err(|e| invalid(&e))?;
    let existing: Option<i64> = sqlx::query_scalar("SELECT id FROM push_subscriptions WHERE endpoint = ? LIMIT 1")
        .bind(&sub.endpoint)
        .fetch_optional(&ctx.state.db)
        .await?;
    match existing {
        Some(id) => {
            sqlx::query("UPDATE push_subscriptions SET user_id = ?, p256dh = ?, auth = ?, user_agent = ? WHERE id = ?")
                .bind(ctx.user.id)
                .bind(&sub.p256dh)
                .bind(&sub.auth)
                .bind(&sub.user_agent)
                .bind(id)
                .execute(&ctx.state.db)
                .await?;
        }
        None => {
            sqlx::query(
                "INSERT INTO push_subscriptions (user_id, endpoint, p256dh, auth, user_agent, created_at) \
                 VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(ctx.user.id)
            .bind(&sub.endpoint)
            .bind(&sub.p256dh)
            .bind(&sub.auth)
            .bind(&sub.user_agent)
            .bind(clock::db_timestamp(clock::utc_now()))
            .execute(&ctx.state.db)
            .await?;
        }
    }
    Ok(json_ok(&json!({ "status": "subscribed" })))
}

async fn unsubscribe_inner(ctx: Ctx) -> Result<Response, Fail> {
    let body = ctx.body()?;
    let items = model_body(&body).map_err(|e| invalid(&e))?;
    let at = [key("body")];
    let endpoint = match field(items, "endpoint") {
        None => return Err(invalid(&[missing(&at, "endpoint", items)])),
        Some(v) => v_str(v, &at, "endpoint").map_err(|e| invalid(&[e]))?,
    };
    sqlx::query("DELETE FROM push_subscriptions WHERE user_id = ? AND endpoint = ?")
        .bind(ctx.user.id)
        .bind(endpoint)
        .execute(&ctx.state.db)
        .await?;
    Ok(json_ok(&json!({ "status": "unsubscribed" })))
}

// --- preferences ------------------------------------------------------------------------------

/// `get_notification_preferences`: every category defaults to enabled; unreadable JSON counts as none.
async fn stored_preferences(state: &AppState, user_id: i64) -> Result<Vec<(&'static str, bool)>, Fail> {
    let row: Option<Option<String>> =
        sqlx::query_scalar("SELECT value FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1")
            .bind(user_id)
            .bind(PREFS_KEY)
            .fetch_optional(&state.db)
            .await?;
    let stored = match row.flatten().filter(|v| !v.is_empty()).map(|v| parse(&v)) {
        None | Some(Err(_)) => PyVal::Dict(Vec::new()),
        Some(Ok((value, _))) => value,
    };
    if !matches!(stored, PyVal::Dict(_)) {
        // `stored.get(...)` on a list, number or string raises AttributeError: a bare 500.
        return Err(ApiError::Internal("stored notification preferences are not an object".into()).into());
    }
    Ok(CATEGORIES.iter().map(|(name, _)| (*name, stored.get(name).is_none_or(PyVal::truthy))).collect())
}

async fn push_count(state: &AppState, user_id: i64) -> Result<i64, Fail> {
    Ok(sqlx::query_scalar("SELECT COUNT(id) FROM push_subscriptions WHERE user_id = ?")
        .bind(user_id)
        .fetch_one(&state.db)
        .await?)
}

/// `NotificationPreferencesResponse`.
async fn preferences_body(state: &AppState, user_id: i64, categories: &[(&str, bool)]) -> Result<Response, Fail> {
    let cats: serde_json::Map<String, Value> = categories.iter().map(|(k, v)| ((*k).to_string(), Value::Bool(*v))).collect();
    let labels: serde_json::Map<String, Value> =
        CATEGORIES.iter().map(|(k, label)| ((*k).to_string(), Value::String((*label).to_string()))).collect();
    let configured = !vapid_setting("vapid_public_key").is_empty() && !vapid_setting("vapid_private_key").is_empty();
    Ok(json_ok(&json!({
        "categories": cats,
        "labels": labels,
        "push_configured": configured,
        "push_subscriptions": push_count(state, user_id).await?,
    })))
}

async fn get_preferences_inner(ctx: Ctx) -> Result<Response, Fail> {
    let categories = stored_preferences(&ctx.state, ctx.user.id).await?;
    preferences_body(&ctx.state, ctx.user.id, &categories).await
}

/// `NotificationPreferencesRequest.categories`: a dict of bools, in the order sent.
fn validate_preferences(items: &[(String, PyVal)]) -> Result<Vec<(String, bool)>, Vec<VErr>> {
    let at = [key("body")];
    match field(items, "categories") {
        None => Err(vec![missing(&at, "categories", items)]),
        Some(PyVal::Dict(entries)) => {
            let mut errors = Vec::new();
            let mut updates = Vec::new();
            for (name, value) in entries {
                let loc = [key("body"), key("categories"), Loc::Key(name.clone())];
                match v_bool(value, &loc) {
                    Ok(b) => updates.push((name.clone(), b)),
                    Err(e) => errors.push(e),
                }
            }
            if errors.is_empty() { Ok(updates) } else { Err(errors) }
        }
        Some(other) => Err(vec![VErr::new(
            "dict_type",
            &[key("body"), key("categories")],
            "Input should be a valid dictionary",
            other.clone(),
        )]),
    }
}

async fn set_preferences_inner(ctx: Ctx) -> Result<Response, Fail> {
    let body = ctx.body()?;
    let items = model_body(&body).map_err(|e| invalid(&e))?;
    let updates = validate_preferences(items).map_err(|e| invalid(&e))?;
    let mut current = stored_preferences(&ctx.state, ctx.user.id).await?;
    for (name, value) in &updates {
        if let Some(slot) = current.iter_mut().find(|(k, _)| k == name) {
            slot.1 = *value;
        }
    }
    // `json.dumps(current)`: Python's default separators.
    let value = format!(
        "{{{}}}",
        current.iter().map(|(k, v)| format!("\"{k}\": {v}")).collect::<Vec<_>>().join(", ")
    );
    let row = sqlx::query("SELECT id, value FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1")
        .bind(ctx.user.id)
        .bind(PREFS_KEY)
        .fetch_optional(&ctx.state.db)
        .await?;
    let now = clock::db_timestamp(clock::utc_now());
    match row {
        Some(row) if row.try_get::<Option<String>, _>("value")?.as_deref() == Some(value.as_str()) => {}
        Some(row) => {
            sqlx::query("UPDATE sync_status SET value = ?, updated_at = ? WHERE id = ?")
                .bind(&value)
                .bind(&now)
                .bind(row.try_get::<i64, _>("id")?)
                .execute(&ctx.state.db)
                .await?;
        }
        None => {
            sqlx::query("INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (?, ?, ?, ?)")
                .bind(ctx.user.id)
                .bind(PREFS_KEY)
                .bind(&value)
                .bind(&now)
                .execute(&ctx.state.db)
                .await?;
        }
    }
    preferences_body(&ctx.state, ctx.user.id, &current).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict(text: &str) -> Vec<(String, PyVal)> {
        match parse(text).map(|(v, _)| v) {
            Ok(PyVal::Dict(items)) => items,
            other => panic!("not a dict: {other:?}"),
        }
    }

    #[test]
    fn preferences_validate_each_value() {
        let ok = validate_preferences(&dict("{\"categories\":{\"insight\":\"no\",\"x\":1}}")).unwrap();
        assert_eq!(ok, [("insight".to_string(), false), ("x".to_string(), true)]);
        let bad = validate_preferences(&dict("{\"categories\":{\"a\":2,\"b\":null}}")).unwrap_err();
        assert_eq!((bad[0].typ, bad[1].typ), ("bool_parsing", "bool_type"));
        assert_eq!(validate_preferences(&dict("{\"categories\":[]}")).unwrap_err()[0].typ, "dict_type");
        assert_eq!(validate_preferences(&dict("{}")).unwrap_err()[0].typ, "missing");
    }

    #[test]
    fn subscriptions_report_every_field() {
        let ok = validate_subscription(&dict("{\"endpoint\":\"e\",\"keys\":{\"p256dh\":\"p\",\"auth\":\"a\"}}")).unwrap();
        assert_eq!((ok.endpoint.as_str(), ok.user_agent), ("e", None));
        let types: Vec<_> = validate_subscription(&dict("{\"endpoint\":1,\"keys\":{\"auth\":null},\"user_agent\":5}"))
            .err()
            .unwrap()
            .iter()
            .map(|e| e.typ)
            .collect();
        assert_eq!(types, ["string_type", "missing", "string_type", "string_type"]);
        let keys_loc = validate_subscription(&dict("{\"endpoint\":\"e\",\"keys\":[]}")).err().unwrap();
        assert_eq!(keys_loc[0].typ, "model_attributes_type");
    }
}
