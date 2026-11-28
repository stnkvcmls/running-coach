//! Training plan routes (`app/routers/plan.py`): the plan, realignment status, the season plan, the strength routine
//! catalogue, and the writes `POST /training-plan/{generate,adapt-day,realign}` and
//! `POST /training-plan/days/{id}/briefing` (`plan/actions.rs`; generating a plan or a briefing only enqueues the job
//! `coach::plans` runs).
//!
//! Stays proxied to the original (Garmin): `POST /training-plan/days/{id}/push-to-garmin`.

//! Known approximations (none is reachable from the seed data or from anything the app writes):
//! stored JSON text holding `NaN`/`Infinity` literals (Python's `json.loads` reads them, serde
//! does not), JSON integers beyond 4300 digits, a non-string/number `intensityType` printed with
//! Python's `repr`, and `TIMEZONE` values other than the recorded `UTC` (the date arithmetic is
//! unit-tested; the differential runs pin UTC).

use axum::extract::{Request, State};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use chrono::NaiveDate;
use serde_json::Value;

use super::or_original;
use super::pyval::serve;
use crate::clock;
use crate::config::Settings;
use crate::error::ApiError;
use crate::user::CurrentUser;
use crate::state::AppState;

pub mod actions;
pub mod adherence;
pub mod pyparse;
pub mod realign;
pub mod season;
pub mod strength;
pub mod training_plan;
pub mod translate;
pub mod weather;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/strength-routines", or_original(get(strength_routines)))
        .route("/api/v1/training-plan/realignment-status", or_original(get(realignment_status)))
        .route("/api/v1/season-plan", or_original(get(season_plan)))
        .route("/api/v1/training-plan", or_original(get(training_plan)))
        .route("/api/v1/training-plan/generate", or_original(post(generate_plan)))
        .route("/api/v1/training-plan/days/{day_id}/briefing", or_original(post(day_briefing)))
        .route("/api/v1/training-plan/adapt-day", or_original(post(adapt_day)))
        .route("/api/v1/training-plan/realign", or_original(post(realign)))
}

async fn generate_plan(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, actions::generate_plan).await
}

async fn day_briefing(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, actions::day_briefing).await
}

async fn adapt_day(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, actions::adapt_day).await
}

async fn realign(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, actions::realign).await
}

async fn training_plan(State(state): State<AppState>, user: CurrentUser) -> Result<Response, ApiError> {
    let today = local_today(&state.settings);
    Ok(pyparse::json_response(&training_plan::latest_plan(&state, user.id, today).await?))
}

async fn season_plan(State(state): State<AppState>, user: CurrentUser) -> Result<Response, ApiError> {
    let today = local_today(&state.settings);
    Ok(pyparse::json_response(&season::season_plan(&state.db, user.id, today).await?))
}

async fn realignment_status(State(state): State<AppState>, user: CurrentUser) -> Result<Response, ApiError> {
    let today = local_today(&state.settings);
    let status = realign::detect(&state.db, today, user.id).await?;
    Ok(pyparse::json_response(&status.to_json()))
}

/// `app/utils.py::local_today`: today's date in the configured `TIMEZONE`; an unknown zone
/// falls back to the system date (UTC here, as the clock is pinned in UTC).
pub fn local_today(settings: &Settings) -> NaiveDate {
    let now = clock::utc_now();
    match settings.timezone.parse::<chrono_tz::Tz>() {
        Ok(tz) => now.and_utc().with_timezone(&tz).date_naive(),
        Err(_) => now.date(),
    }
}

// Python's endpoint depends on `get_current_user` too: with auth on it answers 401 without a verified token (and
// upserts the user), so the extractor must run even though the answer is a static catalogue.
async fn strength_routines(State(_state): State<AppState>, _user: CurrentUser) -> Response {
    pyparse::json_response(&Value::Array(strength::catalogue()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_today_uses_the_zone() {
        let mut settings = Settings::from_env();
        settings.timezone = "UTC".into();
        let utc = local_today(&settings);
        settings.timezone = "Pacific/Kiritimati".into();
        assert!(local_today(&settings) >= utc);
        settings.timezone = "Not/AZone".into();
        assert_eq!(local_today(&settings), utc);
    }
}
