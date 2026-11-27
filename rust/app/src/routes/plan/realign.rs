//! `GET /training-plan/realignment-status` (`app/routers/plan.py:344`), which wraps
//! `detect_plan_realignment` (`app/coach/plans.py:665`).

use chrono::{Duration, NaiveDate};
use serde_json::{Value, json};

use crate::error::ApiError;
use crate::state::AppState;

/// `_RECOVERY_WEEKS_BY_CATEGORY[_race_distance_category(distance_m)]` (plans.py:333, 366).
pub fn recovery_weeks(distance_m: Option<f64>) -> i64 {
    match distance_m {
        Some(d) if d != 0.0 && d >= 30000.0 => 2,
        Some(d) if d != 0.0 && d >= 18000.0 => 2,
        _ => 1,
    }
}

/// A stored `DATE` column as SQLAlchemy reads it.
pub fn stored_date(text: &str) -> Result<NaiveDate, ApiError> {
    NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d").map_err(|e| ApiError::Internal(format!("bad date {text:?}: {e}")))
}

/// SQLAlchemy's bind format for a `DATE`.
pub fn bind_date(day: NaiveDate) -> String {
    day.format("%Y-%m-%d").to_string()
}

/// SQLAlchemy's bind format for the start of a day as a `DATETIME`.
pub fn bind_day_start(day: NaiveDate) -> String {
    format!("{} 00:00:00.000000", bind_date(day))
}

/// `date.fromisoformat(value) > reference_date`, `false` when the text is not a date.
fn snoozed_past(value: &str, reference_date: NaiveDate) -> bool {
    let parsed = if value.len() == 8 && value.bytes().all(|b| b.is_ascii_digit()) {
        NaiveDate::parse_from_str(value, "%Y%m%d").ok()
    } else if value.len() == 10 {
        NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()
    } else {
        None
    };
    parsed.is_some_and(|d| d > reference_date)
}

pub struct Realignment {
    pub should_prompt: bool,
    pub missed_count: usize,
    pub total_scheduled: usize,
    pub missed_sessions: Vec<Value>,
    pub race_note: Option<String>,
}

pub async fn detect(state: &AppState, reference_date: NaiveDate, user_id: i64) -> Result<Realignment, ApiError> {
    let plan: Option<(i64, Option<String>)> = sqlx::query_as(
        "SELECT id, CAST(generated_at AS TEXT) FROM training_plans WHERE user_id = ? ORDER BY generated_at DESC LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(&state.db)
    .await?;
    let Some((plan_id, generated_at)) = plan else {
        return Ok(Realignment { should_prompt: false, missed_count: 0, total_scheduled: 0, missed_sessions: vec![], race_note: None });
    };

    let dismissed_until: Option<Option<String>> = sqlx::query_scalar(
        "SELECT value FROM sync_status WHERE user_id = ? AND key = 'plan_realignment_dismissed_until' LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(&state.db)
    .await?;
    let dismissed = dismissed_until.flatten().is_some_and(|v| !v.is_empty() && snoozed_past(&v, reference_date));

    let past_days: Vec<(String, String, Option<f64>)> = sqlx::query_as(
        "SELECT CAST(day_date AS TEXT), workout_type, target_distance_m FROM training_plan_days \
         WHERE plan_id = ? AND day_date < ? AND workout_type != 'rest' ORDER BY day_date ASC",
    )
    .bind(plan_id)
    .bind(bind_date(reference_date))
    .fetch_all(&state.db)
    .await?;

    let mut missed_sessions = Vec::new();
    for (day_text, workout_type, target_m) in &past_days {
        let day = stored_date(day_text)?;
        let found: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM activities WHERE user_id = ? AND started_at >= ? AND started_at < ? LIMIT 1",
        )
        .bind(user_id)
        .bind(bind_day_start(day))
        .bind(bind_day_start(day + Duration::days(1)))
        .fetch_optional(&state.db)
        .await?;
        if found.is_none() {
            let km = target_m.filter(|m| *m != 0.0).map_or(Value::Null, |m| json!(m / 1000.0));
            missed_sessions.push(json!({"date": bind_date(day), "workout_type": workout_type, "target_distance_km": km}));
        }
    }

    // A race that completed after this plan was generated: the plan has no recovery block.
    let generated = generated_at
        .as_deref()
        .and_then(|g| g.get(..10))
        .ok_or_else(|| ApiError::Internal("plan has no generated_at".into()))
        .and_then(stored_date)?;
    let race: Option<(String, Option<String>, Option<f64>)> = sqlx::query_as(
        "SELECT CAST(date AS TEXT), title, distance_m FROM garmin_calendar_events \
         WHERE user_id = ? AND event_type = 'race' AND date >= ? AND date < ? ORDER BY date DESC LIMIT 1",
    )
    .bind(user_id)
    .bind(bind_date(generated))
    .bind(bind_date(reference_date))
    .fetch_optional(&state.db)
    .await?;
    let mut race_note = None;
    if let Some((race_date, title, distance_m)) = race {
        let race_day = stored_date(&race_date)?;
        if (reference_date - race_day).num_days() <= recovery_weeks(distance_m) * 7 {
            let name = title.filter(|t| !t.is_empty()).unwrap_or_else(|| "your race".to_string());
            race_note = Some(format!("Your plan predates {name} on {race_date} — regenerate to apply a recovery block."));
        }
    }

    let missed_count = missed_sessions.len();
    Ok(Realignment {
        should_prompt: (missed_count >= 2 || race_note.is_some()) && !dismissed,
        missed_count,
        total_scheduled: past_days.len(),
        missed_sessions,
        race_note,
    })
}

impl Realignment {
    pub fn to_json(&self) -> Value {
        json!({
            "should_prompt": self.should_prompt,
            "missed_count": self.missed_count,
            "total_scheduled": self.total_scheduled,
            "missed_sessions": self.missed_sessions,
            "race_note": self.race_note,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_weeks_by_distance() {
        assert_eq!([None, Some(0.0), Some(5000.0), Some(8000.0), Some(17999.0)].map(recovery_weeks), [1; 5]);
        assert_eq!([Some(18000.0), Some(21097.0), Some(29999.0), Some(30000.0), Some(42195.0)].map(recovery_weeks), [2; 5]);
    }

    #[test]
    fn snooze_dates() {
        let today = NaiveDate::from_ymd_opt(2026, 6, 23).unwrap_or_default();
        assert!(snoozed_past("2026-06-24", today));
        assert!(!snoozed_past("2026-06-23", today));
        assert!(snoozed_past("20260630", today));
        assert!(!snoozed_past("tomorrow", today));
        assert!(!snoozed_past("2026-13-40", today));
    }

    #[test]
    fn stored_dates_and_binds() {
        let d = stored_date("2026-06-22").unwrap_or_default();
        assert_eq!(bind_day_start(d), "2026-06-22 00:00:00.000000");
        assert!(stored_date("nope").is_err());
    }
}
