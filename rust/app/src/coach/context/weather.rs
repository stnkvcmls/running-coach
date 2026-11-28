//! `app/weather.py`: heat/humidity pace penalty from the stored Garmin weather (Fahrenheit).

use serde_json::{Map, Value};

use super::pyfmt::{R, fixed, round_int};
use super::pyval::py_float;

/// `parse_weather` (weather.py:26) for the text column: a JSON object, else `None`.
pub fn parse_weather(text: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(m)) => Some(m),
        _ => None,
    }
}

/// `_get_field` (weather.py:38): the first key that is present and not `None`.
fn get_field<'a>(data: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| data.get(*k).filter(|v| !v.is_null()))
}

/// `extract_temp_dewpoint_c` (weather.py:63): `(temp_c, dew_point_c)`; a value Python's `float()`
/// rejects makes both `None`.
pub fn extract_temp_dewpoint_c(weather: &Map<String, Value>) -> (Option<f64>, Option<f64>) {
    if weather.is_empty() {
        return (None, None);
    }
    let raw_temp = get_field(weather, &["temp", "temperature", "apparentTemperature"]);
    let raw_dp = get_field(weather, &["dewPoint", "dew_point"]);
    let to_c = |raw: Option<&Value>| -> Result<Option<f64>, ()> {
        match raw {
            None => Ok(None),
            Some(v) => py_float(v).map(|f| Some((f - 32.0) * 5.0 / 9.0)).ok_or(()),
        }
    };
    match (to_c(raw_temp), to_c(raw_dp)) {
        (Ok(t), Ok(d)) => (t, d),
        _ => (None, None),
    }
}

/// `max(a, b)` as Python evaluates it: `b` only when `b > a` (NaN keeps `a`).
fn py_max(a: f64, b: f64) -> f64 {
    if b > a { b } else { a }
}

/// `heat_pace_adjustment` (weather.py:46): the slowdown factor (>= 1.0).
pub fn heat_pace_factor(temp_c: Option<f64>, dew_point_c: Option<f64>) -> f64 {
    let temp = temp_c.unwrap_or(10.0);
    let dp = dew_point_c.unwrap_or(5.0);
    let temp_penalty = py_max(0.0, (temp - 10.0) * 0.4);
    let dp_penalty = py_max(0.0, (dp - 10.0) * 0.6);
    let total_pct = temp_penalty + dp_penalty;
    1.0 + total_pct / 100.0
}

/// What `weather_pace_info` returns when conditions are not neutral.
pub struct PaceInfo {
    pub penalty_sec: f64,
    pub description: String,
}

/// `weather_pace_info` (weather.py:84): `Ok(None)` is the all-`None` triple. `Err` is the
/// `ValueError`/`OverflowError` of `round()` on a non-finite penalty.
pub fn weather_pace_info(weather: Option<&Map<String, Value>>, avg_pace_min_km: Option<f64>) -> R<Option<PaceInfo>> {
    let (Some(weather), Some(avg)) = (weather.filter(|w| !w.is_empty()), avg_pace_min_km) else {
        return Ok(None);
    };
    let (temp, dp) = extract_temp_dewpoint_c(weather);
    if temp.is_none() && dp.is_none() {
        return Ok(None);
    }
    let factor = heat_pace_factor(temp, dp);
    let adjusted = avg / factor;
    let penalty_sec = (avg - adjusted) * 60.0;
    if penalty_sec < 2.0 {
        return Ok(None);
    }
    let rounded = round_int(penalty_sec)?;
    let temp_str = match temp {
        Some(t) => format!("{}\u{b0}C", fixed(t, 0)),
        None => "hot conditions".to_string(),
    };
    let conditions = match dp {
        Some(d) if d > 10.0 => format!("{temp_str} / dew point {}\u{b0}C", fixed(d, 0)),
        _ => temp_str,
    };
    let description = format!("{conditions} \u{2014} ~{rounded} s/km heat penalty, effort was stronger than the clock");
    Ok(Some(PaceInfo {
        penalty_sec: rounded as f64,
        description,
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn w(v: Value) -> Option<Map<String, Value>> {
        match v {
            Value::Object(m) => Some(m),
            _ => None,
        }
    }

    #[test]
    fn hot_run_reports_a_rounded_penalty() {
        let weather = w(json!({"temp": 88, "dewPoint": 72}));
        let info = weather_pace_info(weather.as_ref(), Some(5.0)).ok().flatten();
        let info = info.expect("penalty above 2 s/km");
        assert_eq!(info.penalty_sec, 41.0);
        assert_eq!(
            info.description,
            "31\u{b0}C / dew point 22\u{b0}C \u{2014} ~41 s/km heat penalty, effort was stronger than the clock"
        );
    }

    #[test]
    fn cool_missing_and_odd_weather_give_nothing() {
        assert!(
            weather_pace_info(w(json!({"temp": 50})).as_ref(), Some(5.0))
                .ok()
                .flatten()
                .is_none()
        );
        assert!(
            weather_pace_info(w(json!({})).as_ref(), Some(5.0))
                .ok()
                .flatten()
                .is_none()
        );
        assert!(
            weather_pace_info(w(json!({"temp": 95})).as_ref(), None)
                .ok()
                .flatten()
                .is_none()
        );
        assert!(
            weather_pace_info(w(json!({"temp": "abc"})).as_ref(), Some(5.0))
                .ok()
                .flatten()
                .is_none()
        );
        assert!(
            weather_pace_info(w(json!({"temp": [1]})).as_ref(), Some(5.0))
                .ok()
                .flatten()
                .is_none()
        );
        assert!(
            weather_pace_info(w(json!({"temp": null, "temperature": 95})).as_ref(), Some(5.0))
                .ok()
                .flatten()
                .is_some()
        );
    }

    #[test]
    fn dew_point_only_and_string_numbers() {
        let info = weather_pace_info(w(json!({"dew_point": "80"})).as_ref(), Some(5.5))
            .ok()
            .flatten();
        assert!(info.is_some_and(|i| i.description.starts_with("hot conditions")));
        let info = weather_pace_info(w(json!({"temp": " 90 "})).as_ref(), Some(5.0))
            .ok()
            .flatten();
        assert!(info.is_some());
    }

    #[test]
    fn non_finite_penalty_is_an_exception() {
        // an infinite pace makes the penalty NaN, which `round()` rejects
        assert!(weather_pace_info(w(json!({"temp": 95})).as_ref(), Some(f64::INFINITY)).is_err());
        // an infinite temperature only makes the penalty large
        assert!(
            weather_pace_info(w(json!({"temp": "inf"})).as_ref(), Some(5.0))
                .is_ok_and(|i| i.is_some_and(|i| i.penalty_sec == 300.0))
        );
    }
}
