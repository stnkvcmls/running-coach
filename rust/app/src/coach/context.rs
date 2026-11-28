//! Port of `app/coach/context.py`: the prompt text the coach sends to a model.
//! Owner: the `context` port. Everything here must reproduce the original's text byte for byte.

use chrono::NaiveDate;
use sqlx::SqlitePool;

/// `SYSTEM_PROMPT` (context.py:35).
pub const SYSTEM_PROMPT: &str = "";

/// `_build_context(db, trigger_type, trigger_data, reference_date, user_id)` (context.py:521).
/// `reference_date` None = `local_today()`.
pub async fn build_context(
    _db: &SqlitePool,
    _trigger_type: &str,
    _trigger_data: &str,
    _reference_date: Option<NaiveDate>,
    _user_id: i64,
) -> Result<String, sqlx::Error> {
    todo!("context port")
}

/// `_load_zones` + `_load_zone_configs` + `_format_activity_context` for one activity
/// (what `_build_chat_context` does for an `activity_id`, chat.py:79-92). `None` = no such activity
/// for this user.
pub async fn format_activity_context_for(
    _db: &SqlitePool,
    _user_id: i64,
    _activity_id: i64,
) -> Result<Option<String>, sqlx::Error> {
    todo!("context port")
}

// `recent_heat_stress(...)` (context.py:508), used by the calendar and plan routes: out of scope for
// the first cut, listed so the owner knows the original exports it.
