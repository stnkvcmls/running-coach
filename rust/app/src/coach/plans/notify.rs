//! `notifications.notify(db, user_id, category, title, body, url)` (app/notifications.py:104) as the plan code calls it.
//!
//! NOT PORTED: the Web Push delivery itself (VAPID signing + `aes128gcm` payload encryption + the HTTP POST, and the
//! pruning of subscriptions the push service reports gone). It is its own phase-2 item. This function reproduces
//! everything before the send: the category check, "not configured is a no-op" (no VAPID keys in the environment, the
//! state of every deployment and of the proof), the user's opt-outs and the subscription lookup. With keys, an enabled
//! category and at least one subscription it returns 0 sent and says so on stderr instead of pretending.

use serde_json::Value;
use sqlx::SqlitePool;

const CATEGORIES: [&str; 8] =
    ["insight", "weekly_review", "plan_adaptation", "personal_record", "reauth", "race_reminder", "briefing", "system_health"];

fn env_set(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| !v.is_empty())
}

/// `is_configured()`: both VAPID keys set.
pub fn is_configured() -> bool {
    env_set("VAPID_PUBLIC_KEY") && env_set("VAPID_PRIVATE_KEY")
}

/// `bool(value)` of a decoded JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Number of subscriptions pushed to (always 0 here: see the module comment).
pub async fn notify(db: &SqlitePool, user_id: i64, category: &str, title: &str) -> Result<usize, sqlx::Error> {
    assert!(CATEGORIES.contains(&category), "Unknown notification category: {category}");
    if !is_configured() {
        return Ok(0);
    }
    // `get_notification_preferences`: every category defaults to enabled; a stored dict opts out.
    let stored: Option<Option<String>> =
        sqlx::query_scalar("SELECT value FROM sync_status WHERE user_id = ? AND key = 'notification_preferences' LIMIT 1")
            .bind(user_id)
            .fetch_optional(db)
            .await?;
    let enabled = stored
        .flatten()
        .filter(|v| !v.is_empty())
        .and_then(|v| serde_json::from_str::<Value>(&v).ok())
        .and_then(|prefs| prefs.get(category).map(truthy))
        .unwrap_or(true);
    if !enabled {
        return Ok(0);
    }
    let subscriptions: i64 = sqlx::query_scalar("SELECT count(*) FROM push_subscriptions WHERE user_id = ?")
        .bind(user_id)
        .fetch_one(db)
        .await?;
    if subscriptions > 0 {
        eprintln!("web push is not ported: {subscriptions} subscription(s) not notified of {title:?}");
    }
    Ok(0)
}
