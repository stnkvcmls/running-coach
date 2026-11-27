//! Race pacing (`app/routers/races.py`): `GET /races/{race_id}/pacing`.
//!
//! `POST /races/{race_id}/pacing/push` pushes to Garmin and stays proxied to the original.

use axum::extract::{RawQuery, State};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use super::or_original;
use super::plan::pyparse::{self, IntParse};
use super::plan::{local_today, realign, weather};
use crate::error::ApiError;
use crate::state::AppState;
use crate::user::CurrentUser;

pub mod curve;
pub mod pacing;

const CONDITIONS_LOOKBACK_DAYS: i64 = 14;
const CONDITIONS_SAMPLE_LIMIT: i64 = 5;
const STRATEGY_PATTERN: &str = "^(even|negative_split)$";
const SPLIT_UNIT_PATTERN: &str = "^(km|mile)$";

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/v1/races/{race_id}/pacing", or_original(get(race_pacing)))
}

/// A query value that is an optional pydantic `int`/`float`: absent is `None`.
enum Param<T> {
    Absent,
    Value(T),
    Bad(Value),
}

fn int_param(raw: Option<&String>, name: &str) -> Param<IntParse> {
    let Some(raw) = raw else { return Param::Absent };
    match pyparse::parse_int(raw) {
        IntParse::Invalid => Param::Bad(pyparse::int_error(["query", name], raw, false)),
        IntParse::TooLong => Param::Bad(pyparse::int_error(["query", name], raw, true)),
        ok => Param::Value(ok),
    }
}

fn float_param(raw: Option<&String>, name: &str) -> Param<f64> {
    let Some(raw) = raw else { return Param::Absent };
    match pyparse::parse_float(raw) {
        Some(v) => Param::Value(v),
        None => Param::Bad(pyparse::float_error(["query", name], raw)),
    }
}

fn pattern_param<'a>(raw: Option<&'a String>, name: &str, pattern: &str, allowed: &[&str]) -> Result<&'a str, Option<Value>> {
    match raw {
        None => Err(None),
        Some(v) if allowed.contains(&v.as_str()) => Ok(v.as_str()),
        Some(v) => Err(Some(pyparse::pattern_error(["query", name], pattern, v))),
    }
}

/// The `race_id` path segment, as Starlette would have decoded it; `None` for a `%2F` that
/// would have split the segment (the original answers 404 `Not found`).
fn race_segment(uri: &Uri) -> Option<String> {
    let rest = uri.path().strip_prefix("/api/v1/races/")?;
    let segment = rest.split('/').next()?;
    let decoded = pyparse::percent_decode(segment, false);
    (!decoded.contains('/')).then_some(decoded)
}

fn estimated_median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let n = values.len();
    Some(if n % 2 == 1 { values[n / 2] } else { (values[n / 2 - 1] + values[n / 2]) / 2.0 })
}

/// `_estimated_race_conditions` (races.py:25): median temp and dew point of recent weathered runs.
async fn estimated_race_conditions(state: &AppState, user_id: i64) -> Result<(Option<f64>, Option<f64>), ApiError> {
    let cutoff = local_today(&state.settings) - chrono::Duration::days(CONDITIONS_LOOKBACK_DAYS);
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT weather_json FROM activities WHERE user_id = ? AND weather_json IS NOT NULL AND started_at >= ? \
         ORDER BY started_at DESC LIMIT ?",
    )
    .bind(user_id)
    .bind(realign::bind_day_start(cutoff))
    .bind(CONDITIONS_SAMPLE_LIMIT)
    .fetch_all(&state.db)
    .await?;
    let (mut temps, mut dews) = (Vec::new(), Vec::new());
    for text in rows {
        let parsed = weather::parse_weather(&text);
        let (t, d) = weather::extract_temp_dewpoint_c(parsed.as_ref());
        temps.extend(t);
        dews.extend(d);
    }
    Ok((estimated_median(temps), estimated_median(dews)))
}

struct Race {
    title: Option<String>,
    date: String,
    distance_m: Option<f64>,
    distance_label: Option<String>,
    goal_time_sec: Option<i64>,
}

fn not_found(detail: &str) -> Response {
    (StatusCode::NOT_FOUND, Json(json!({ "detail": detail }))).into_response()
}

fn unprocessable(detail: &str) -> Response {
    (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({ "detail": detail }))).into_response()
}

async fn race_pacing(
    State(state): State<AppState>,
    user: CurrentUser,
    uri: Uri,
    RawQuery(query): RawQuery,
) -> Result<Response, ApiError> {
    let Some(segment) = race_segment(&uri) else { return Ok(not_found("Not found")) };
    let q = pyparse::query_params(query.as_deref());

    // Validation, in parameter order: race_id, strategy, split_unit, target_time_sec, temps.
    let mut errors = Vec::new();
    let race_id = match pyparse::parse_int(&segment) {
        IntParse::Invalid => {
            errors.push(pyparse::int_error(["path", "race_id"], &segment, false));
            IntParse::Invalid
        }
        IntParse::TooLong => {
            errors.push(pyparse::int_error(["path", "race_id"], &segment, true));
            IntParse::TooLong
        }
        ok => ok,
    };
    let strategy = match pattern_param(q.get("strategy"), "strategy", STRATEGY_PATTERN, &["even", "negative_split"]) {
        Ok(v) => v,
        Err(Some(e)) => {
            errors.push(e);
            "even"
        }
        Err(None) => "even",
    };
    let split_unit = match pattern_param(q.get("split_unit"), "split_unit", SPLIT_UNIT_PATTERN, &["km", "mile"]) {
        Ok(v) => v,
        Err(Some(e)) => {
            errors.push(e);
            "km"
        }
        Err(None) => "km",
    };
    let target = match int_param(q.get("target_time_sec"), "target_time_sec") {
        Param::Bad(e) => {
            errors.push(e);
            None
        }
        Param::Value(v) => Some(v),
        Param::Absent => None,
    };
    let mut floats = [None, None];
    for (slot, name) in floats.iter_mut().zip(["expected_temp_c", "expected_dew_point_c"]) {
        match float_param(q.get(name), name) {
            Param::Bad(e) => errors.push(e),
            Param::Value(v) => *slot = Some(v),
            Param::Absent => {}
        }
    }
    if !errors.is_empty() {
        return Ok(pyparse::validation_error(errors));
    }
    let [expected_temp_c, expected_dew_point_c] = floats;

    // A race id beyond SQLite's INTEGER raises OverflowError in the driver: a bare 500.
    let IntParse::Ok(race_id) = race_id else {
        return Err(ApiError::Internal("race_id out of range".into()));
    };
    let row: Option<(Option<String>, String, Option<f64>, Option<String>, Option<i64>)> = sqlx::query_as(
        "SELECT title, CAST(date AS TEXT), distance_m, distance_label, goal_time_sec FROM garmin_calendar_events \
         WHERE id = ? AND user_id = ? AND event_type = 'race' LIMIT 1",
    )
    .bind(race_id)
    .bind(user.id)
    .fetch_optional(&state.db)
    .await?;
    let Some((title, date, distance_m, distance_label, goal_time_sec)) = row else { return Ok(not_found("Race not found")) };
    let race = Race { title, date, distance_m, distance_label, goal_time_sec };
    let distance_m = match race.distance_m {
        Some(d) if d != 0.0 && d > 0.0 => d,
        _ => return Ok(unprocessable("Race has no distance set")),
    };

    // The CV model's prediction for this distance (None when the model call raised or has no fit).
    let predictions = curve::race_predictions(&state, user.id).await?;
    let matched = predictions.as_ref().and_then(|ps| ps.iter().find(|p| (p.distance_m - distance_m).abs() < 500.0));

    let mut source = "custom";
    let target_f = match target {
        Some(IntParse::Ok(v)) => v as f64,
        Some(IntParse::Big(v)) => v,
        _ => {
            if let Some(goal) = race.goal_time_sec.filter(|g| *g != 0) {
                source = "goal";
                goal as f64
            } else if let Some(m) = matched {
                source = "predicted";
                m.predicted_time_sec.trunc()
            } else {
                return Ok(unprocessable(
                    "No target time available: set a goal time on the race or connect enough training data for a CV model prediction.",
                ));
            }
        }
    };
    let predicted_time = if source == "predicted" { None } else { matched.map(|m| m.predicted_time_sec) };

    if !target_f.is_finite() {
        return Err(ApiError::Internal("float(target_time_sec) overflow".into()));
    }
    let plan = pacing::generate(distance_m, target_f, strategy == "negative_split", split_unit == "mile", expected_temp_c, expected_dew_point_c)
        .map_err(|why| ApiError::Internal(why.to_string()))?;
    let (estimated_temp_c, estimated_dew_point_c) = estimated_race_conditions(&state, user.id).await?;
    let echoed = [expected_temp_c, expected_dew_point_c, estimated_temp_c, estimated_dew_point_c];
    if !plan.is_finite() || echoed.iter().flatten().any(|v| !v.is_finite()) {
        return Err(ApiError::Internal("non-finite float in the response".into()));
    }

    let splits: Vec<Value> = plan
        .splits
        .iter()
        .map(|s| {
            json!({
                "split_number": s.number, "split_distance_m": s.distance_m,
                "cumulative_distance_m": s.cumulative_distance_m, "target_pace_min_km": s.target_pace_min_km,
                "split_time_sec": s.split_time_sec, "cumulative_time_sec": s.cumulative_time_sec,
            })
        })
        .collect();
    let body = json!({
        "race_id": race_id,
        "race_name": race.title,
        "distance_m": distance_m,
        "distance_label": race.distance_label,
        "race_date": realign::bind_date(realign::stored_date(&race.date)?),
        "target_time_sec": plan.target_time_sec,
        "target_pace_min_km": plan.target_pace_min_km,
        "strategy": strategy,
        "split_unit": split_unit,
        "splits": splits,
        "predicted_time_sec": predicted_time,
        "source": source,
        "conditions_temp_c": expected_temp_c,
        "conditions_dew_point_c": expected_dew_point_c,
        "conditions_penalty_pct": plan.conditions_penalty_pct,
        "adjusted_target_time_sec": plan.adjusted_target_time_sec,
        "estimated_temp_c": estimated_temp_c,
        "estimated_dew_point_c": estimated_dew_point_c,
    });
    Ok(pyparse::json_response(&body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_matches_statistics() {
        assert_eq!(estimated_median(vec![]), None);
        assert_eq!(estimated_median(vec![3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(estimated_median(vec![4.0, 1.0, 2.0, 3.0]), Some(2.5));
    }

    #[test]
    fn segments_decode_and_reject_slashes() {
        let seg = |p: &str| race_segment(&p.parse::<Uri>().unwrap_or_default());
        assert_eq!(seg("/api/v1/races/76/pacing").as_deref(), Some("76"));
        assert_eq!(seg("/api/v1/races/%2076/pacing").as_deref(), Some(" 76"));
        assert_eq!(seg("/api/v1/races/7%2F6/pacing"), None);
        assert_eq!(seg("/api/v1/races/%FF76/pacing").as_deref(), Some("\u{fffd}76"));
    }

    #[test]
    fn pattern_params() {
        let ok = "even".to_string();
        assert_eq!(pattern_param(Some(&ok), "strategy", STRATEGY_PATTERN, &["even"]), Ok("even"));
        assert!(matches!(pattern_param(None, "s", "p", &["a"]), Err(None)));
        let bad = "x".to_string();
        assert!(matches!(pattern_param(Some(&bad), "s", "p", &["a"]), Err(Some(_))));
    }
}
