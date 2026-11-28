//! Port of `app/coach/providers.py`: provider/model config, Anthropic + Gemini REST calls, retry.
//! Owner: the `providers` port.

use sqlx::SqlitePool;

use crate::config::Settings;

#[derive(Debug)]
pub enum AiError {
    /// `AITransientError`: rate limit, timeout, 5xx.
    Transient(String),
    /// `AIFatalError`: bad credentials, invalid model, bad request.
    Fatal(String),
}

/// `_get_ai_config(db, user_id)` (providers.py:130): `(provider, model)`.
pub async fn get_ai_config(
    _db: &SqlitePool,
    _settings: &Settings,
    _user_id: i64,
) -> Result<(String, String), sqlx::Error> {
    todo!("providers port")
}
