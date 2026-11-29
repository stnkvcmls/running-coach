//! The parts of `app/weather.py` the plan and races routes use: parsing stored weather,
//! temperature/dew point extraction, the heat pace model, and the "recent heat stress" signal
//! (`app/coach/context.py::_recent_hot_runs`).

use chrono::{Duration, NaiveDate};
use serde_json::{Map, Value};

use super::pyparse::{py_float, round_n};
use super::realign::bind_day_start;
use crate::error::ApiError;
use crate::state::AppState;

/// `parse_weather` (weather.py:23): a JSON object, else `None`.
pub fn parse_weather(text: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// `_get_field`: the first key present with a non-null value.
fn get_field<'a>(data: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| data.get(*k).filter(|v| !v.is_null()))
}

fn fahrenheit_to_celsius(value: f64) -> f64 {
    (value - 32.0) * 5.0 / 9.0
}

/// `extract_temp_dewpoint_c` (weather.py:67): Garmin sends Fahrenheit. A value `float()` cannot
/// read discards both.
pub fn extract_temp_dewpoint_c(weather: Option<&Map<String, Value>>) -> (Option<f64>, Option<f64>) {
    let Some(data) = weather.filter(|w| !w.is_empty()) else { return (None, None) };
    let raw_temp = get_field(data, &["temp", "temperature", "apparentTemperature"]);
    let raw_dp = get_field(data, &["dewPoint", "dew_point"]);
    let convert = |raw: Option<&Value>| match raw {
        None => Ok(None),
        Some(v) => py_float(v).map(|f| Some(fahrenheit_to_celsius(f))).ok_or(()),
    };
    match (convert(raw_temp), convert(raw_dp)) {
        (Ok(t), Ok(d)) => (t, d),
        _ => (None, None),
    }
}

/// `max(0.0, x)`: `x` only when strictly greater (NaN gives 0.0).
fn max0(x: f64) -> f64 {
    if x > 0.0 { x } else { 0.0 }
}

/// `heat_pace_adjustment` (weather.py:48): (factor, penalty_pct).
pub fn heat_pace_adjustment(temp_c: Option<f64>, dew_point_c: Option<f64>) -> (f64, f64) {
    let temp = temp_c.unwrap_or(10.0);
    let dp = dew_point_c.unwrap_or(5.0);
    let total_pct = max0((temp - 10.0) * 0.4) + max0((dp - 10.0) * 0.6);
    (1.0 + total_pct / 100.0, total_pct)
}

/// The heat penalty in s/km from `weather_pace_info` (weather.py:89), `None` when neutral or when
/// Python would raise (a non-finite penalty cannot be rounded).
pub fn heat_penalty_sec(weather: Option<&Map<String, Value>>, avg_pace_min_km: Option<f64>) -> Option<f64> {
    let avg = avg_pace_min_km?;
    if weather.is_none_or(Map::is_empty) {
        return None;
    }
    let (temp, dp) = extract_temp_dewpoint_c(weather);
    if temp.is_none() && dp.is_none() {
        return None;
    }
    let (factor, _) = heat_pace_adjustment(temp, dp);
    let adjusted = avg / factor;
    let penalty = (avg - adjusted) * 60.0;
    if penalty < 2.0 {
        return None;
    }
    penalty.is_finite().then(|| round_n(penalty, 0))
}

/// `recent_heat_stress` (context.py:508): did any of the last 3 weathered activities in the past
/// 7 days carry a heat penalty of at least 5 s/km?
pub async fn recent_heat_stress(state: &AppState, reference: NaiveDate, user_id: i64) -> Result<bool, ApiError> {
    let rows: Vec<(String, Option<f64>)> = sqlx::query_as(
        "SELECT weather_json, avg_pace_min_km FROM activities \
         WHERE user_id = ? AND started_at >= ? AND weather_json IS NOT NULL ORDER BY started_at DESC LIMIT 3",
    )
    .bind(user_id)
    .bind(bind_day_start(reference - Duration::days(7)))
    .fetch_all(&state.db)
    .await?;
    Ok(rows.iter().any(|(weather, pace)| {
        let parsed = parse_weather(weather);
        heat_penalty_sec(parsed.as_ref(), *pace).is_some_and(|p| p >= 5.0)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn weather(v: Value) -> Option<Map<String, Value>> {
        match v {
            Value::Object(m) => Some(m),
            _ => None,
        }
    }

    #[test]
    fn extraction_converts_fahrenheit() {
        let w = weather(json!({"temp": 86, "dewPoint": "68"}));
        assert_eq!(extract_temp_dewpoint_c(w.as_ref()), (Some(30.0), Some(20.0)));
        let w = weather(json!({"apparentTemperature": 50, "dew_point": null}));
        assert_eq!(extract_temp_dewpoint_c(w.as_ref()), (Some(10.0), None));
        assert_eq!(extract_temp_dewpoint_c(weather(json!({"temp": "abc", "dewPoint": 50})).as_ref()), (None, None));
        assert_eq!(extract_temp_dewpoint_c(weather(json!({})).as_ref()), (None, None));
        assert_eq!(extract_temp_dewpoint_c(None), (None, None));
    }

    #[test]
    fn heat_model() {
        let (factor, pct) = heat_pace_adjustment(Some(30.0), Some(20.0));
        assert_eq!(pct, 14.0);
        assert!((factor - 1.14).abs() < 1e-12);
        assert_eq!(heat_pace_adjustment(None, None), (1.0, 0.0));
        assert_eq!(heat_pace_adjustment(Some(f64::NAN), Some(0.0)), (1.0, 0.0));
    }

    #[test]
    fn penalty_needs_two_seconds_and_rounds_to_even() {
        let hot = weather(json!({"temp": 95, "dewPoint": 68}));
        // 35 C and 20 C: 10 + 6 = 16% -> 5.0 min/km loses (1 - 1/1.16) * 300 s = 41.4 s, rounded
        assert_eq!(heat_penalty_sec(hot.as_ref(), Some(5.0)), Some(41.0));
        assert_eq!(heat_penalty_sec(weather(json!({"temp": 50})).as_ref(), Some(5.0)), None);
        assert_eq!(heat_penalty_sec(hot.as_ref(), None), None);
        assert_eq!(heat_penalty_sec(None, Some(5.0)), None);
    }

    #[test]
    fn parse_keeps_objects_only() {
        assert!(parse_weather("{\"temp\": 1}").is_some());
        assert!(parse_weather("[1]").is_none());
        assert!(parse_weather("nope").is_none());
    }
}
