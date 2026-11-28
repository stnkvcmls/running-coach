//! Training load, wellness/intensity/aerobic trends, performance curve and personal records
//! (`app/routers/trends.py`).
//!
//! The Python modules behind the routes (training_load, threshold, intensity, streams, records)
//! are ported privately in the submodules, with their source lines cited. Their cache and
//! backfill writes are reproduced too, because later reads depend on them.

mod curve;
mod intensity;
mod load;
mod pyval;
pub(crate) mod records;
pub(crate) use records as records_api;
mod streams;

use axum::extract::{RawQuery, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{Duration, NaiveDate, NaiveDateTime, TimeZone, Timelike, Utc};
use serde_json::{Value, json};
use sqlx::Row;

use super::or_original;
use crate::clock;
use crate::error::ApiError;
use crate::state::AppState;
use crate::user::CurrentUser;
use pyval::{Query, date_iso, dt_param, int_param, parse_dt, unprocessable};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/training-load", or_original(get(training_load)))
        .route("/api/v1/wellness-trends", or_original(get(wellness_trends)))
        .route("/api/v1/intensity-trends", or_original(get(intensity_trends)))
        .route("/api/v1/performance-curve", or_original(get(performance_curve)))
        .route("/api/v1/personal-records", or_original(get(personal_records)))
        .route("/api/v1/aerobic-trends", or_original(get(aerobic_trends)))
}

/// `app.utils.local_today` (app/utils.py:27): today's date in the configured TIMEZONE, or the
/// (UTC) system date when the name is not a known zone.
pub fn local_today(state: &AppState) -> NaiveDate {
    let now = clock::utc_now();
    match state.settings.timezone.parse::<chrono_tz::Tz>() {
        Ok(tz) => Utc.from_utc_datetime(&now).with_timezone(&tz).date_naive(),
        Err(_) => now.date(),
    }
}

/// `datetime.utcnow()` at Python's microsecond precision.
pub fn utcnow_micros() -> NaiveDateTime {
    let now = clock::utc_now();
    now.with_nanosecond(now.nanosecond() / 1000 * 1000).unwrap_or(now)
}

/// `app.routers._shared._parse_date`: a bad date falls back to today.
fn parse_date(state: &AppState, raw: Option<&str>) -> NaiveDate {
    match raw {
        Some(s) if !s.is_empty() => pyval::strptime_date(s).unwrap_or_else(|| local_today(state)),
        _ => local_today(state),
    }
}

fn first_error(errors: Vec<Value>) -> Response {
    unprocessable(errors)
}

// ---- GET /training-load ------------------------------------------------------------------------

async fn training_load(
    State(state): State<AppState>,
    user: CurrentUser,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let query = Query::parse(raw.as_deref());
    let days = match int_param(&query, "days", 90, 7, 365) {
        Ok(d) => d,
        Err(e) => return Ok(first_error(vec![e])),
    };
    let end_date = match query.get("date") {
        Some(s) if !s.is_empty() => parse_date(&state, Some(s)),
        _ => local_today(&state),
    };
    let points = load::compute_load_series(&state, end_date, days, user.id).await?;
    let current = points.last().map(load::Point::to_json);
    let body = json!({ "points": points.iter().map(load::Point::to_json).collect::<Vec<_>>(), "current": current });
    Ok(Json(body).into_response())
}

// ---- GET /wellness-trends ----------------------------------------------------------------------

async fn wellness_trends(
    State(state): State<AppState>,
    user: CurrentUser,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let query = Query::parse(raw.as_deref());
    let days = match int_param(&query, "days", 90, 7, 365) {
        Ok(d) => d,
        Err(e) => return Ok(first_error(vec![e])),
    };
    let cutoff = local_today(&state) - Duration::days(days);
    let rows = sqlx::query(
        "SELECT id, date, CAST(steps AS INTEGER) AS steps, CAST(total_calories AS INTEGER) AS total_calories, \
         CAST(active_calories AS INTEGER) AS active_calories, CAST(resting_hr AS INTEGER) AS resting_hr, \
         CAST(max_hr AS INTEGER) AS max_hr, CAST(stress_avg AS INTEGER) AS stress_avg, \
         CAST(sleep_seconds AS INTEGER) AS sleep_seconds, CAST(sleep_score AS REAL) AS sleep_score, \
         CAST(body_battery_high AS INTEGER) AS body_battery_high, CAST(body_battery_low AS INTEGER) AS body_battery_low, \
         CAST(intensity_minutes AS INTEGER) AS intensity_minutes, CAST(floors_climbed AS REAL) AS floors_climbed, \
         CAST(hrv_avg AS REAL) AS hrv_avg, CAST(hrv_weekly_avg AS REAL) AS hrv_weekly_avg, hrv_status, \
         CAST(hrv_baseline_low AS REAL) AS hrv_baseline_low, CAST(hrv_baseline_high AS REAL) AS hrv_baseline_high \
         FROM daily_summaries WHERE user_id = ? AND date >= ? ORDER BY date ASC",
    )
    .bind(user.id)
    .bind(date_iso(cutoff))
    .fetch_all(&state.db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let date: String = r.try_get("date")?;
        let date = crate::fmt::iso_date(&date).ok_or_else(|| ApiError::Internal("bad date".into()))?;
        let int = |c: &str| -> Result<Value, ApiError> { Ok(json!(r.try_get::<Option<i64>, _>(c)?)) };
        let float = |c: &str| -> Result<Value, ApiError> { Ok(json!(r.try_get::<Option<f64>, _>(c)?)) };
        out.push(json!({
            "id": r.try_get::<i64, _>("id")?,
            "date": date,
            "steps": int("steps")?,
            "total_calories": int("total_calories")?,
            "active_calories": int("active_calories")?,
            "resting_hr": int("resting_hr")?,
            "max_hr": int("max_hr")?,
            "stress_avg": int("stress_avg")?,
            "sleep_seconds": int("sleep_seconds")?,
            "sleep_score": float("sleep_score")?,
            "body_battery_high": int("body_battery_high")?,
            "body_battery_low": int("body_battery_low")?,
            "intensity_minutes": int("intensity_minutes")?,
            "floors_climbed": float("floors_climbed")?,
            "hrv_avg": float("hrv_avg")?,
            "hrv_weekly_avg": float("hrv_weekly_avg")?,
            "hrv_status": r.try_get::<Option<String>, _>("hrv_status")?,
            "hrv_baseline_low": float("hrv_baseline_low")?,
            "hrv_baseline_high": float("hrv_baseline_high")?,
        }));
    }
    Ok(Json(Value::Array(out)).into_response())
}

// ---- GET /intensity-trends ---------------------------------------------------------------------

async fn intensity_trends(
    State(state): State<AppState>,
    user: CurrentUser,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let query = Query::parse(raw.as_deref());
    let days = match int_param(&query, "days", 90, 7, 365) {
        Ok(d) => d,
        Err(e) => return Ok(first_error(vec![e])),
    };
    let zone_type = match query.get("zone_type") {
        Some("power") => "power",
        _ => "hr",
    };
    let weeks = intensity::aggregate_weekly_intensity(&state, days, zone_type, local_today(&state), user.id).await?;
    Ok(Json(json!({ "weeks": weeks, "zone_type": zone_type, "days": days })).into_response())
}

// ---- GET /aerobic-trends -----------------------------------------------------------------------

async fn aerobic_trends(
    State(state): State<AppState>,
    user: CurrentUser,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let query = Query::parse(raw.as_deref());
    let days = match int_param(&query, "days", 90, 30, 365) {
        Ok(d) => d,
        Err(e) => return Ok(first_error(vec![e])),
    };
    // The original swallows any exception from the backfill; its uncommitted updates still
    // reach the query below through the session's autoflush and are rolled back afterwards.
    let mut tx = state.db.begin().await?;
    let updates = records::aerobic_backfill_updates(&mut tx, user.id).await?;
    let committed = updates.is_ok();
    let (Ok(list) | Err((list, _))) = &updates;
    for (id, dec, ef) in list {
        sqlx::query("UPDATE activities SET decoupling_pct = ?, efficiency_factor = ? WHERE id = ?")
            .bind(dec)
            .bind(ef)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    if committed {
        tx.commit().await?;
        tx = state.db.begin().await?;
    }
    let cutoff = utcnow_micros() - Duration::days(days);
    let rows = sqlx::query(
        "SELECT started_at, name, CAST(duration_sec AS REAL) AS duration_sec, \
         CAST(decoupling_pct AS REAL) AS decoupling_pct, CAST(efficiency_factor AS REAL) AS efficiency_factor \
         FROM activities WHERE user_id = ? AND started_at >= ? \
         AND lower(activity_type) IN ('running', 'trail_running', 'treadmill_running', 'indoor_running') \
         AND coalesce(decoupling_pct, efficiency_factor) IS NOT NULL ORDER BY started_at",
    )
    .bind(user.id)
    .bind(dt_param(cutoff))
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    let mut points = Vec::with_capacity(rows.len());
    for r in &rows {
        let started: String = r.try_get("started_at")?;
        let date = parse_dt(&started).map_or_else(|| started.chars().take(10).collect(), |d| date_iso(d.date()));
        let name: Option<String> = r.try_get("name")?;
        let duration: Option<f64> = r.try_get("duration_sec")?;
        points.push(json!({
            "date": date,
            "activity_name": name.unwrap_or_default(),
            "duration_sec": duration.unwrap_or(0.0),
            "decoupling_pct": r.try_get::<Option<f64>, _>("decoupling_pct")?,
            "efficiency_factor": r.try_get::<Option<f64>, _>("efficiency_factor")?,
        }));
    }
    Ok(Json(json!({ "points": points, "days": days })).into_response())
}

// ---- GET /performance-curve --------------------------------------------------------------------

async fn performance_curve(
    State(state): State<AppState>,
    user: CurrentUser,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let query = Query::parse(raw.as_deref());
    let days = match int_param(&query, "days", 90, 30, 365) {
        Ok(d) => d,
        Err(e) => return Ok(first_error(vec![e])),
    };
    let compare = query.get("compare");
    let (mut custom_start, mut custom_end) = (None, None);
    if compare == Some("custom") {
        let (start, end) = (query.get("compareStart").unwrap_or(""), query.get("compareEnd").unwrap_or(""));
        if start.is_empty() || end.is_empty() {
            return Err(ApiError::bad_request("compareStart and compareEnd are required for compare=custom"));
        }
        let bad = || ApiError::bad_request("compareStart/compareEnd must be ISO dates (YYYY-MM-DD)");
        let s = pyval::strptime_date(start).ok_or_else(bad)?;
        let e = pyval::strptime_date(end).ok_or_else(bad)?;
        // `+ timedelta(days=1)` overflows on 9999-12-31: an uncaught OverflowError (500).
        let e_next = e
            .succ_opt()
            .filter(|d| chrono::Datelike::year(d) <= 9999)
            .ok_or_else(|| ApiError::Internal("OverflowError: date value out of range".into()))?;
        custom_start = s.and_hms_opt(0, 0, 0);
        custom_end = e_next.and_hms_opt(0, 0, 0);
    }
    let data = curve::get_performance_curve_data(
        &state,
        days,
        user.id,
        compare.filter(|c| !c.is_empty()),
        custom_start,
        custom_end,
    )
    .await?;
    Ok(Json(data).into_response())
}

// ---- GET /personal-records ---------------------------------------------------------------------

async fn personal_records(
    State(state): State<AppState>,
    user: CurrentUser,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let query = Query::parse(raw.as_deref());
    let days = match int_param(&query, "days", 90, 1, 3650) {
        Ok(d) => d,
        Err(e) => return Ok(first_error(vec![e])),
    };
    Ok(Json(records::personal_records_body(&state, user.id, days).await?).into_response())
}
