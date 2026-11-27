//! The current user, as `app/auth.py::get_current_user` resolves it with auth disabled.
//! With `AUTH_ENABLED=true` no ported route is mounted (the Python original keeps answering
//! until the Cloudflare Access JWT check is ported), so this never sees a token.

use axum::extract::FromRequestParts;
use axum::http::request::Parts;

use crate::clock;
use crate::error::ApiError;
use crate::state::AppState;

#[derive(Clone, Debug)]
pub struct CurrentUser {
    pub id: i64,
    pub email: String,
    pub full_name: Option<String>,
}

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = ApiError;

    async fn from_request_parts(_parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let s = &state.settings;
        let email = [&s.dev_user_email, &s.garmin_email]
            .into_iter()
            .find(|e| !e.is_empty())
            .map_or("dev@localhost", String::as_str);
        upsert_user(state, email).await
    }
}

async fn upsert_user(state: &AppState, email: &str) -> Result<CurrentUser, ApiError> {
    let found: Option<(i64, String, Option<String>)> =
        sqlx::query_as("SELECT id, email, full_name FROM users WHERE email = ? LIMIT 1")
            .bind(email)
            .fetch_optional(&state.db)
            .await?;
    if let Some((id, email, full_name)) = found {
        return Ok(CurrentUser { id, email, full_name });
    }
    let created = clock::db_timestamp(clock::utc_now());
    let id = sqlx::query("INSERT INTO users (email, created_at) VALUES (?, ?)")
        .bind(email)
        .bind(created)
        .execute(&state.db)
        .await?
        .last_insert_rowid();
    Ok(CurrentUser { id, email: email.to_string(), full_name: None })
}
