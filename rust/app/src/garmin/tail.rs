//! What `run_daily_sync_for_user` does after the Garmin part (`app/main.py:331-345` and the four helpers):
//! plan-adaptation push, race-week reminder, briefing job, canary alarm. All of them write `sync_status` rows
//! (dedupe keys) and call `notify`, which does nothing without Web Push (a separate port; see `account::notify`).

use chrono::Duration;
use serde_json::{Value, json};

use super::account::notify;
use super::canary;
use super::sync::DailyOut;
use crate::clock;
use crate::routes::trends::local_today;
use crate::state::AppState;

fn log(msg: &str) {
    eprintln!("garmin: {msg}");
}

async fn dedupe_exists(state: &AppState, uid: i64, key: &str) -> Result<bool, sqlx::Error> {
    let found: Option<i64> =
        sqlx::query_scalar("SELECT id FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1").bind(uid).bind(key).fetch_optional(&state.db).await?;
    Ok(found.is_some())
}

async fn add_status(state: &AppState, uid: i64, key: &str, value: &str) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (?, ?, ?, ?)")
        .bind(uid)
        .bind(key)
        .bind(value)
        .bind(clock::db_timestamp(clock::utc_now()))
        .execute(&state.db)
        .await?;
    Ok(())
}

/// `_push_race_week_reminders` (main.py:446). Unproven edge: Python holds the dedupe rows of the loop in one
/// transaction (a raising push loses them all); here each is stored right after its push.
async fn push_race_week_reminders(state: &AppState, uid: i64, days_out: i64) -> Result<(), String> {
    let today = local_today(state);
    let target = today + Duration::days(days_out);
    let races: Vec<(i64, Option<String>)> =
        sqlx::query_as("SELECT id, title FROM garmin_calendar_events WHERE user_id = ? AND event_type = 'race' AND date = ?")
            .bind(uid)
            .bind(target.format("%Y-%m-%d").to_string())
            .fetch_all(&state.db)
            .await
            .map_err(|e| e.to_string())?;
    for (id, title) in races {
        let key = format!("push_sent:race_reminder:{id}");
        if dedupe_exists(state, uid, &key).await.map_err(|e| e.to_string())? {
            continue;
        }
        let name = title.filter(|t| !t.is_empty()).unwrap_or_else(|| "Your race".to_string());
        let body = format!("{name} is one week away ({}).", target.format("%Y-%m-%d"));
        notify(state, uid, "race_reminder", "Race week!", &body, Some("/")).await.map_err(|e| e.text())?;
        add_status(state, uid, &key, &today.format("%Y-%m-%d").to_string()).await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// `_generate_briefing_if_needed` (main.py:419): one `generate_briefing` job per plan day.
async fn generate_briefing_if_needed(state: &AppState, uid: i64) -> Result<(), String> {
    let today = local_today(state);
    let plan_day = crate::routes::daily::active_plan_day_id(state, uid, today).await?;
    let Some(plan_day_id) = plan_day else { return Ok(()) };
    let key = format!("briefing_generated:{plan_day_id}");
    if dedupe_exists(state, uid, &key).await.map_err(|e| e.to_string())? {
        return Ok(());
    }
    add_status(state, uid, &key, &today.format("%Y-%m-%d").to_string()).await.map_err(|e| e.to_string())?;
    crate::coach::jobs::enqueue_job(&state.db, "generate_briefing", &json!({"plan_day_id": plan_day_id}), uid).await.map_err(|e| e.to_string())?;
    Ok(())
}

/// `_push_canary_alarms_if_needed` (main.py:496): alert once when a Garmin contract newly drifts.
async fn push_canary_alarms_if_needed(state: &AppState, uid: i64) -> Result<(), String> {
    const KEY: &str = "canary_alarm_active";
    let mut bad: Vec<String> = canary::get_canary_status().into_iter().filter(|e| !e.ok).map(|e| e.source).collect();
    bad.sort();
    let row: Option<(i64, Option<String>)> =
        sqlx::query_as("SELECT id, value FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1").bind(uid).bind(KEY).fetch_optional(&state.db).await.map_err(|e| e.to_string())?;
    let previously: Vec<String> = match row.as_ref().and_then(|(_, v)| v.as_deref()).filter(|v| !v.is_empty()) {
        Some(text) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
            _ => return Err("canary_alarm_active is not a JSON list".into()),
        },
        None => Vec::new(),
    };
    let newly_bad: Vec<&String> = bad.iter().filter(|s| !previously.contains(s)).collect();
    if !newly_bad.is_empty() {
        let body = format!(
            "Missing expected fields in: {}. Synced data may be incomplete until this is fixed.",
            newly_bad.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
        );
        notify(state, uid, "system_health", "Garmin API schema drift detected", &body, Some("/settings")).await.map_err(|e| e.text())?;
    }
    let value = crate::routes::activities::pyval::dumps_py(&json!(bad));
    match row {
        // SQLAlchemy emits no UPDATE (and `onupdate` does not fire) when the value is unchanged.
        Some((_, Some(stored))) if stored == value => {}
        Some((id, _)) => {
            sqlx::query("UPDATE sync_status SET value = ?, updated_at = ? WHERE id = ?")
                .bind(&value)
                .bind(clock::db_timestamp(clock::utc_now()))
                .bind(id)
                .execute(&state.db)
                .await
                .map_err(|e| e.to_string())?;
        }
        None => add_status(state, uid, KEY, &value).await.map_err(|e| e.to_string())?,
    }
    Ok(())
}

/// The tail of `run_daily_sync_for_user`; each step's failure is logged and does not stop the next.
pub async fn after_daily_sync(state: &AppState, user_id: i64, today_summary: Option<&DailyOut>) {
    if let Err(e) = crate::routes::daily::push_plan_adaptation_if_needed(state, user_id, today_summary.is_some()).await {
        log(&format!("Plan-adaptation push check failed for user {user_id}: {e}"));
    }
    if let Err(e) = push_race_week_reminders(state, user_id, 7).await {
        log(&format!("Race-week reminder push check failed for user {user_id}: {e}"));
    }
    if let Err(e) = generate_briefing_if_needed(state, user_id).await {
        log(&format!("Briefing generation check failed for user {user_id}: {e}"));
    }
    if let Err(e) = push_canary_alarms_if_needed(state, user_id).await {
        log(&format!("Canary alarm push check failed for user {user_id}: {e}"));
    }
}
