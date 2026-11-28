//! Structured-workout push (`app/garmin_sync.py:1563-1702`): upload the translated workout, then schedule it.
//! Failures map to the exceptions the routes branch on: `ValueError` (422), `RuntimeError` (502 with the text),
//! anything else (502 `Garmin error: ...`).

use chrono::NaiveDate;
use serde_json::{Value, json};
use sqlx::Row;

use super::account::{GUser, get_garmin_client};
use super::pyval::{py_repr, truthy, type_name};
use super::sidecar::GarminClient;
use super::translator::{self, PlanDayIn, SplitIn};
use super::{Fault, GarminError};
use crate::crypto::CryptoError;
use crate::state::AppState;

#[derive(Debug, PartialEq)]
pub enum PushError {
    /// `ValueError`.
    Value(String),
    /// `RuntimeError`.
    Runtime(String),
    /// Any other `Exception`.
    Other(String),
}

impl PushError {
    /// An exception that escaped `get_garmin_client` (or the DB), classified by its Python class.
    fn from_fault(f: Fault) -> Self {
        let text = f.text();
        match &f {
            Fault::Garmin(GarminError::Other { ty, .. }) if matches!(ty.as_str(), "ValueError" | "UnicodeDecodeError" | "JSONDecodeError") => Self::Value(text),
            Fault::Garmin(GarminError::Other { ty, .. }) if matches!(ty.as_str(), "RuntimeError" | "NotImplementedError" | "RecursionError") => Self::Runtime(text),
            Fault::Crypto(CryptoError::BadKey | CryptoError::NotUtf8) => Self::Value(text),
            Fault::Crypto(CryptoError::NotConfigured) => Self::Runtime(text),
            Fault::Py { ty: "ValueError", .. } => Self::Value(text),
            _ => Self::Other(text),
        }
    }
}

/// What the push routes answer (`PushWorkoutResponse`).
#[derive(Debug)]
pub struct Pushed {
    pub workout_name: String,
    pub garmin_workout_id: Value,
    pub scheduled_date: String,
}

impl Pushed {
    pub fn to_json(&self) -> Value {
        // `garmin_workout_id: int | str`: an integral float validates as an int.
        let id = match &self.garmin_workout_id {
            Value::Number(n) if n.is_f64() => n.as_f64().filter(|f| f.fract() == 0.0).map_or_else(|| self.garmin_workout_id.clone(), |f| json!(f as i64)),
            other => other.clone(),
        };
        json!({"workout_name": self.workout_name, "garmin_workout_id": id, "scheduled_date": self.scheduled_date})
    }
}

/// Steps 1-2 shared by both pushes: create the workout, then schedule it (a scheduling failure is not fatal).
async fn upload_and_schedule(client: &GarminClient<'_>, payload: &Value, date: &str, create_msg: &str) -> Result<Value, PushError> {
    let created = client.upload_workout(payload).await.map_err(|e| PushError::Runtime(format!("{create_msg}: {}", e.text())))?;
    if !created.is_object() {
        return Err(PushError::Runtime(format!("Garmin returned unexpected response type: {} \u{2014} {}", py_repr(&json!(type_name(&created))), py_repr(&created))));
    }
    let id = created.get("workoutId").cloned().unwrap_or(Value::Null);
    if !truthy(&id) {
        return Err(PushError::Runtime(format!("Garmin did not return a workoutId. Response: {}", py_repr(&created))));
    }
    if let Err(e) = client.schedule_workout(&id, date).await {
        eprintln!("garmin: workout {id} created but scheduling failed for date {date}: {}", e.text());
    }
    Ok(id)
}

/// `push_workout_to_garmin` (:1563).
pub async fn push_workout_to_garmin(state: &AppState, user: &GUser, plan_day_id: i64) -> Result<Pushed, PushError> {
    let db_err = |e: sqlx::Error| PushError::Other(e.to_string());
    let day = sqlx::query(
        "SELECT CAST(day_date AS TEXT) AS day_date, workout_type, target_distance_m, target_pace_min_km, description \
         FROM training_plan_days WHERE id = ? AND user_id = ? LIMIT 1",
    )
    .bind(plan_day_id)
    .bind(user.id)
    .fetch_optional(&state.db)
    .await
    .map_err(db_err)?
    .ok_or_else(|| PushError::Value(format!("TrainingPlanDay {plan_day_id} not found")))?;
    let threshold: Option<f64> = sqlx::query_scalar("SELECT threshold_pace_min_km FROM athlete_profiles WHERE user_id = ? LIMIT 1")
        .bind(user.id)
        .fetch_optional(&state.db)
        .await
        .map_err(db_err)?
        .flatten();

    let workout_type: Option<String> = day.try_get("workout_type").map_err(db_err)?;
    let description: Option<String> = day.try_get("description").map_err(db_err)?;
    let input = PlanDayIn {
        workout_type: workout_type.as_deref().unwrap_or(""),
        target_distance_m: day.try_get_unchecked("target_distance_m").map_err(db_err)?,
        target_pace_min_km: day.try_get_unchecked("target_pace_min_km").map_err(db_err)?,
        description: description.as_deref(),
    };
    let payload = translator::translate_plan_day(&input, threshold).ok_or_else(|| {
        PushError::Value(format!("Workout type '{}' is not pushable to Garmin (not a run workout)", workout_type.as_deref().unwrap_or("None")))
    })?;
    let day_date: String = day.try_get("day_date").map_err(db_err)?;
    let scheduled_date = day_date.get(..10).unwrap_or(&day_date).to_string();
    let workout_name = payload["workoutName"].as_str().unwrap_or_default().to_string();

    let client = get_garmin_client(state, Some(user)).await.map_err(PushError::from_fault)?;
    let id = upload_and_schedule(&client, &payload, &scheduled_date, "Failed to create workout on Garmin").await?;
    Ok(Pushed { workout_name, garmin_workout_id: id, scheduled_date })
}

/// `push_race_pacing_to_garmin` (:1647).
pub async fn push_race_pacing_to_garmin(
    state: &AppState,
    user: &GUser,
    race_name: &str,
    race_date: NaiveDate,
    splits: &[SplitIn],
) -> Result<Pushed, PushError> {
    let scheduled_date = race_date.format("%Y-%m-%d").to_string();
    let payload = translator::translate_race_pacing(race_name, &scheduled_date, splits);
    let workout_name = payload["workoutName"].as_str().unwrap_or_default().to_string();
    let client = get_garmin_client(state, Some(user)).await.map_err(PushError::from_fault)?;
    let id = upload_and_schedule(&client, &payload, &scheduled_date, "Failed to create race pacing workout on Garmin").await?;
    Ok(Pushed { workout_name, garmin_workout_id: id, scheduled_date })
}
