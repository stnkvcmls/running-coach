//! Port of `app/coach/plans.py`: training-plan generation, weekly review, briefings, realignment.
//! Owner: the `plans` port. Skeleton: the signatures other ports (the job worker) code against.

use chrono::NaiveDate;
use sqlx::SqlitePool;

use crate::coach::providers::AiError;
use crate::config::Settings;

/// `generate_training_plan(reference_date, user_id, note)` (plans.py:769). Returns the new plan id.
#[allow(dead_code)] // skeleton: no caller until the plans/jobs ports land
pub async fn generate_training_plan(
    _db: &SqlitePool,
    _settings: &Settings,
    _reference_date: Option<NaiveDate>,
    _user_id: i64,
    _note: Option<&str>,
) -> Result<i64, AiError> {
    todo!("plans port")
}

/// `weekly_review(user_id)` (plans.py:888).
#[allow(dead_code)] // skeleton
pub async fn weekly_review(_db: &SqlitePool, _settings: &Settings, _user_id: i64) -> Result<(), AiError> {
    todo!("plans port")
}

/// `generate_briefing(plan_day_id)` (plans.py:1019).
#[allow(dead_code)] // skeleton
pub async fn generate_briefing(_db: &SqlitePool, _settings: &Settings, _plan_day_id: i64) -> Result<(), AiError> {
    todo!("plans port")
}
