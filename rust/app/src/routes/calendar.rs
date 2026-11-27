//! Calendar month/week views and calendar event detail (`app/routers/calendar.py`).

use axum::Json;
use axum::extract::{Request, State};
use axum::http::Uri;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use chrono::{Datelike, Duration, NaiveDate};
use serde_json::{Value, json};
use sqlx::sqlite::SqliteRow;

use super::daily::data::{Act, date_str, event_value, f, fuelling_guidance, i, midnight, parse_date_col, recent_heat_stress, s};
use super::daily::validate::{
    Reject, add_days, check_range, int_param, internal, local_today, parse_query, percent_decode, query_last,
    strptime_ym, strptime_ymd, unprocessable,
};
use super::or_original;
use crate::error::ApiError;
use crate::state::AppState;
use crate::user::CurrentUser;

pub fn routes() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/api/v1/calendar", or_original(get(calendar_month)))
        .route("/api/v1/calendar/week", or_original(get(calendar_week)))
        .route("/api/v1/calendar-events/{event_id}", or_original(get(calendar_event)))
}

/// Group rows by the calendar day of a datetime/date column, keeping the query order.
fn by_day<'a>(rows: &'a [SqliteRow], column: &str) -> Vec<(NaiveDate, &'a SqliteRow)> {
    rows.iter()
        .filter_map(|r| s(r, column).as_deref().and_then(|t| t.get(..10)).and_then(parse_date_col).map(|d| (d, r)))
        .collect()
}

fn day_value(
    day: NaiveDate,
    activities: &[(NaiveDate, &SqliteRow)],
    events: &[(NaiveDate, &SqliteRow)],
) -> Result<Value, Reject> {
    let acts = activities
        .iter()
        .filter(|(d, _)| *d == day)
        .map(|(_, r)| Act::from_row(r).to_value())
        .collect::<Result<Vec<_>, _>>()?;
    let evs = events
        .iter()
        .filter(|(d, _)| *d == day)
        .map(|(_, r)| event_value(r, None))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({ "date": date_str(day), "activities": acts, "events": evs }))
}

async fn calendar_month(State(state): State<AppState>, user: CurrentUser, uri: Uri) -> Result<Json<Value>, Reject> {
    let tz = state.settings.timezone.as_str();
    let pairs = parse_query(uri.query());
    let this_month = || {
        let t = local_today(tz);
        t.with_day(1).unwrap_or(t)
    };
    let view = match query_last(&pairs, "month").filter(|m| !m.is_empty()) {
        Some(m) => strptime_ym(m).unwrap_or_else(this_month),
        None => this_month(),
    };
    let next = if view.month() == 12 {
        check_range(NaiveDate::from_ymd_opt(view.year() + 1, 1, 1).ok_or_else(|| internal("year out of range"))?)?
    } else {
        NaiveDate::from_ymd_opt(view.year(), view.month() + 1, 1).ok_or_else(|| internal("bad month"))?
    };

    let activity_rows = sqlx::query(
        "SELECT * FROM activities WHERE user_id = ? AND started_at >= ? AND started_at < ? ORDER BY started_at ASC",
    )
    .bind(user.id)
    .bind(midnight(view))
    .bind(midnight(next))
    .fetch_all(&state.db)
    .await?;
    let event_rows = sqlx::query(
        "SELECT * FROM garmin_calendar_events WHERE user_id = ? AND date >= ? AND date < ? ORDER BY date ASC",
    )
    .bind(user.id)
    .bind(date_str(view))
    .bind(date_str(next))
    .fetch_all(&state.db)
    .await?;
    let (activities, events) = (by_day(&activity_rows, "started_at"), by_day(&event_rows, "date"));

    let days = (next - view).num_days();
    let result = (0..days)
        .map(|n| day_value(view + Duration::days(n), &activities, &events))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(Value::Array(result)))
}

async fn calendar_week(State(state): State<AppState>, user: CurrentUser, uri: Uri) -> Result<Json<Value>, Reject> {
    let today = local_today(&state.settings.timezone);
    let pairs = parse_query(uri.query());
    let target = match query_last(&pairs, "date").filter(|d| !d.is_empty()) {
        Some(d) => strptime_ymd(d).unwrap_or(today),
        None => today,
    };
    let week_start = add_days(target, -i64::from(target.weekday().num_days_from_monday()))?;
    let week_end = add_days(week_start, 7)?;

    let activity_rows = sqlx::query(
        "SELECT * FROM activities WHERE user_id = ? AND started_at >= ? AND started_at < ? ORDER BY started_at ASC",
    )
    .bind(user.id)
    .bind(midnight(week_start))
    .bind(midnight(week_end))
    .fetch_all(&state.db)
    .await?;
    let event_rows =
        sqlx::query("SELECT * FROM garmin_calendar_events WHERE user_id = ? AND date >= ? AND date < ?")
            .bind(user.id)
            .bind(date_str(week_start))
            .bind(date_str(week_end))
            .fetch_all(&state.db)
            .await?;
    let (activities, events) = (by_day(&activity_rows, "started_at"), by_day(&event_rows, "date"));
    let result = (0..7)
        .map(|n| day_value(week_start + Duration::days(n), &activities, &events))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(Value::Array(result)))
}

async fn calendar_event(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    let seg = percent_decode(req.uri().path().rsplit('/').next().unwrap_or(""), false);
    if seg.contains('/') {
        // Starlette decodes %2F before routing: no route matches, the API catch-all answers.
        return ApiError::not_found("Not found").into_response();
    }
    let id = match int_param("path", "event_id", &seg, None, None) {
        Err(e) => return unprocessable(&[e]).into_response(),
        Ok(v) => match v.as_i64() {
            Some(id) => id,
            None => return internal("OverflowError: Python int too large for SQLite").into_response(),
        },
    };
    event_detail(&state, user.id, id).await.map_or_else(IntoResponse::into_response, |v| Json(v).into_response())
}

async fn event_detail(state: &AppState, uid: i64, id: i64) -> Result<Value, Reject> {
    let db = &state.db;
    let Some(event) = sqlx::query("SELECT * FROM garmin_calendar_events WHERE id = ? AND user_id = ? LIMIT 1")
        .bind(id)
        .bind(uid)
        .fetch_optional(db)
        .await?
    else {
        return Err(ApiError::not_found("Calendar event not found").into());
    };
    let mut guidance = None;
    if s(&event, "event_type").as_deref() == Some("race") {
        let duration = [i(&event, "goal_time_sec"), i(&event, "projected_race_time_sec"), i(&event, "predicted_race_time_sec")]
            .into_iter()
            .flatten()
            .find(|d| *d != 0);
        if let Some(duration) = duration {
            let profile = sqlx::query("SELECT * FROM athlete_profiles WHERE user_id = ? LIMIT 1")
                .bind(uid)
                .fetch_optional(db)
                .await?;
            let heat = recent_heat_stress(db, local_today(&state.settings.timezone), uid).await?;
            guidance = fuelling_guidance(duration as f64, true, profile.as_ref().and_then(|p| f(p, "weight_kg")), heat);
        }
    }
    event_value(&event, guidance)
}
