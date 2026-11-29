//! The critical-velocity race predictions the pacing route reads from
//! `threshold.get_performance_curve_data(db, user_id=...)` (`app/threshold.py:1129`): the
//! gap-speed frontier over the last 90 days, the weighted `speed(t) = CV + D'/t` fit, and
//! `_predict_race_times`. Nothing else of the performance curve is needed here.
//!
//! Python swallows any exception from this call (`except Exception`), so every failure that would
//! raise there (a non-object curve document, an `.items()` on a non-dict, an unreadable
//! `started_at`) is reported as `None` ("no prediction"), not as an HTTP error.

use std::collections::BTreeMap;

use chrono::{Duration, NaiveDateTime};
use serde_json::Value;

use crate::clock;
use crate::error::ApiError;
use crate::routes::plan::pyparse::{py_float, py_sum, round_n, truthy};
use crate::state::AppState;

const LOOKBACK_DAYS: i64 = 90;
const FIT_MIN_S: i64 = 120;
const FIT_MAX_S: i64 = 2400;
const RIEGEL_FATIGUE_EXPONENT: f64 = 1.06;
const RECENCY_TAU_DAYS: f64 = 45.0;
const D_PRIME_MIN: f64 = 20.0;
const D_PRIME_MAX: f64 = 600.0;
const RACE_DISTANCES: [(&str, f64); 4] =
    [("5K", 5000.0), ("10K", 10000.0), ("Half Marathon", 21097.5), ("Marathon", 42195.0)];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prediction {
    pub distance_m: f64,
    pub predicted_time_sec: f64,
}

#[derive(Clone, Copy, Debug)]
struct FrontierPoint {
    duration: i64,
    value: f64,
    weight: f64,
}

/// `_is_run` (threshold.py:692).
fn is_run(activity_type: Option<&str>) -> bool {
    activity_type.is_some_and(|t| {
        let t = t.to_lowercase();
        t.contains("run") || t.contains("treadmill")
    })
}

/// Python `int(str)`: trimmed, optional sign, digits with single underscores.
fn py_int_key(text: &str) -> Option<i64> {
    let text = text.trim();
    let (negative, body) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let mut digits = String::new();
    let mut prev_digit = false;
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() {
            digits.push(c);
            prev_digit = true;
        } else if c == '_' && prev_digit && chars.peek().is_some_and(char::is_ascii_digit) {
            prev_digit = false;
        } else {
            return None;
        }
    }
    let value: i64 = digits.parse().ok()?;
    Some(if negative { -value } else { value })
}

/// `_build_frontier` for one metric (threshold.py:121): best value per duration, with the
/// recency weight of the activity that set it. `Err` is the exception on a non-dict sub-curve.
fn build_frontier(curves: &[(f64, &Value)], metric: &str) -> Result<Vec<FrontierPoint>, ()> {
    let mut best: BTreeMap<i64, (f64, f64)> = BTreeMap::new();
    for (age_days, curve) in curves {
        let sub = match curve.get(metric) {
            Some(v) if truthy(v) => v,
            _ => continue,
        };
        let Value::Object(entries) = sub else { return Err(()) };
        for (dur_str, val) in entries {
            let (Some(dur), Some(v)) = (py_int_key(dur_str), py_float(val)) else { continue };
            let replace = best.get(&dur).is_none_or(|(b, _)| v > *b);
            if replace {
                best.insert(dur, (v, (-age_days.max(0.0) / RECENCY_TAU_DAYS).exp()));
            }
        }
    }
    Ok(best.into_iter().map(|(duration, (value, weight))| FrontierPoint { duration, value, weight }).collect())
}

/// `_weighted_linear_fit` (threshold.py:154): `y = slope * x + intercept`.
fn weighted_linear_fit(points: &[(f64, f64)], weights: &[f64]) -> Option<(f64, f64)> {
    let sw = py_sum(weights.iter().copied());
    if sw <= 0.0 || points.len() < 2 {
        return None;
    }
    let pairs = || points.iter().zip(weights);
    let sx = py_sum(pairs().map(|(&(x, _), &w)| w * x));
    let sy = py_sum(pairs().map(|(&(_, y), &w)| w * y));
    let sxx = py_sum(pairs().map(|(&(x, _), &w)| w * x * x));
    let sxy = py_sum(pairs().map(|(&(x, y), &w)| w * x * y));
    let denom = sw * sxx - sx * sx;
    if denom == 0.0 {
        return None;
    }
    let slope = (sw * sxy - sx * sy) / denom;
    Some((slope, (sy - slope * sx) / sw))
}

/// `_fit_two_param` (threshold.py:173): `(asymptote, work)`.
fn fit_two_param(frontier: &[FrontierPoint]) -> Option<(f64, f64)> {
    let used: Vec<&FrontierPoint> = frontier.iter().filter(|p| (FIT_MIN_S..=FIT_MAX_S).contains(&p.duration)).collect();
    if used.len() < 2 {
        return None;
    }
    let points: Vec<(f64, f64)> = used.iter().map(|p| (1.0 / p.duration as f64, p.value)).collect();
    let weights: Vec<f64> = used.iter().map(|p| p.weight).collect();
    let (work, asymptote) = weighted_linear_fit(&points, &weights)?;
    if asymptote <= 0.0 || work < 0.0 {
        return None;
    }
    Some((asymptote, work))
}

/// `_predict_race_times` (threshold.py:854).
fn predict_race_times(cv: f64, d_prime: f64) -> Vec<Prediction> {
    let anchor_t = FIT_MAX_S as f64;
    let anchor_d = cv * anchor_t + d_prime;
    let mut out = Vec::new();
    for (_, dist_m) in RACE_DISTANCES {
        if d_prime >= dist_m {
            continue;
        }
        let t_cv = (dist_m - d_prime) / cv;
        if t_cv <= 0.0 {
            continue;
        }
        let t_sec = if t_cv <= anchor_t { t_cv } else { anchor_t * (dist_m / anchor_d).powf(RIEGEL_FATIGUE_EXPONENT) };
        out.push(Prediction { distance_m: dist_m, predicted_time_sec: round_n(t_sec, 0) });
    }
    out
}

/// The predictions from a gap-speed frontier, as `get_performance_curve_data` rounds the fit
/// (CV to 4 places, D' clamped then 1 place) before predicting.
fn predictions_from(frontier: &[FrontierPoint]) -> Vec<Prediction> {
    let Some((cv, dp)) = fit_two_param(frontier) else { return vec![] };
    let clamped = {
        let low = if dp < D_PRIME_MAX { dp } else { D_PRIME_MAX };
        if low > D_PRIME_MIN { low } else { D_PRIME_MIN }
    };
    predict_race_times(round_n(cv, 4), round_n(clamped, 1))
}

/// `Some(predictions)` for the last 90 days of runs, `None` when Python's call would raise.
pub async fn race_predictions(state: &AppState, user_id: i64) -> Result<Option<Vec<Prediction>>, ApiError> {
    let end = clock::utc_now();
    let start = end - Duration::days(LOOKBACK_DAYS);
    let rows: Vec<(Option<String>, String, Option<String>)> = sqlx::query_as(
        "SELECT activity_type, CAST(started_at AS TEXT), mean_max_json FROM activities \
         WHERE user_id = ? AND started_at IS NOT NULL AND started_at >= ? AND started_at < ?",
    )
    .bind(user_id)
    .bind(clock::db_timestamp(start))
    .bind(clock::db_timestamp(end))
    .fetch_all(&state.db)
    .await?;

    let mut power_curves: Vec<(f64, Value)> = Vec::new();
    for (activity_type, started_at, mean_max) in rows {
        if !is_run(activity_type.as_deref()) {
            continue;
        }
        let Ok(started) = NaiveDateTime::parse_from_str(&started_at, "%Y-%m-%d %H:%M:%S%.f") else { return Ok(None) };
        let Some(text) = mean_max.filter(|t| !t.is_empty()) else { continue };
        let Ok(curve) = serde_json::from_str::<Value>(&text) else { continue };
        let micros = (end - started).num_microseconds().unwrap_or(0);
        power_curves.push((micros as f64 / 1e6 / 86400.0, curve));
    }
    // Both the power and the pace frontier are built in Python; either raising voids the call.
    let all: Vec<(f64, &Value)> = power_curves.iter().map(|(age, c)| (*age, c)).collect();
    if all.iter().any(|(_, c)| !c.is_object()) || build_frontier(&all, "power").is_err() {
        return Ok(None);
    }
    let pace: Vec<(f64, &Value)> = all.into_iter().filter(|(_, c)| !c.get("is_treadmill").is_some_and(truthy)).collect();
    Ok(build_frontier(&pace, "gap_speed").ok().map(|f| predictions_from(&f)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn linear_fit_recovers_a_line() {
        // speed = 4.0 + 300 / t, exact points, equal weights
        let pts: Vec<(f64, f64)> = [300.0_f64, 600.0, 1200.0].iter().map(|t| (1.0 / t, 4.0 + 300.0 / t)).collect();
        let (slope, intercept) = weighted_linear_fit(&pts, &[1.0, 1.0, 1.0]).unwrap_or((0.0, 0.0));
        assert!((slope - 300.0).abs() < 1e-9 && (intercept - 4.0).abs() < 1e-12);
        assert!(weighted_linear_fit(&pts[..1], &[1.0]).is_none());
        assert!(weighted_linear_fit(&[(1.0, 1.0), (1.0, 2.0)], &[1.0, 1.0]).is_none());
    }

    #[test]
    fn frontier_keeps_the_best_and_skips_junk() {
        let a = json!({"gap_speed": {"300": 4.0, "600": "3.5", "bad": 9, "1_200": 3.0, "30": null}});
        let b = json!({"gap_speed": {"300": 4.5, "600": 3.0}});
        let c = json!({"power": {"300": 1}});
        let frontier = build_frontier(&[(0.0, &a), (45.0, &b), (1.0, &c)], "gap_speed").unwrap_or_default();
        let at = |d: i64| frontier.iter().find(|p| p.duration == d).map(|p| (p.value, (p.weight * 1e6).round() / 1e6));
        assert_eq!(at(300), Some((4.5, 0.367879)));
        assert_eq!(at(600), Some((3.5, 1.0)));
        assert_eq!(at(1200), Some((3.0, 1.0)));
        assert!(at(30).is_none() && frontier.len() == 3);
        assert!(build_frontier(&[(0.0, &json!({"gap_speed": [1]}))], "gap_speed").is_err());
    }

    #[test]
    fn predictions_use_cv_inside_the_window_and_riegel_beyond() {
        // CV 4 m/s, D' 100 m: 5K = (5000-100)/4 = 1225 s; the marathon extrapolates from 2400 s
        let p = predict_race_times(4.0, 100.0);
        assert_eq!(p.len(), 4);
        assert_eq!(p[0], Prediction { distance_m: 5000.0, predicted_time_sec: 1225.0 });
        let anchor_d: f64 = 4.0 * 2400.0 + 100.0;
        assert_eq!(p[3].predicted_time_sec, round_n(2400.0 * (42195.0 / anchor_d).powf(1.06), 0));
        assert!(predict_race_times(4.0, 6000.0).iter().all(|x| x.distance_m > 6000.0));
    }

    #[test]
    fn two_points_are_enough_for_a_fit() {
        let f = [
            FrontierPoint { duration: 300, value: 5.0, weight: 1.0 },
            FrontierPoint { duration: 1200, value: 4.5, weight: 1.0 },
            FrontierPoint { duration: 60, value: 9.0, weight: 1.0 },
        ];
        let (cv, work) = fit_two_param(&f).unwrap_or((0.0, 0.0));
        assert!((cv - 4.3333333).abs() < 1e-6 && (work - 200.0).abs() < 1e-6);
        assert!(fit_two_param(&f[..1]).is_none());
        assert_eq!(predictions_from(&f[..1]), vec![]);
    }

    #[test]
    fn runs_and_keys() {
        assert!(is_run(Some("Treadmill_Running")) && is_run(Some("trail_RUN")) && !is_run(Some("cycling")) && !is_run(None));
        assert_eq!([py_int_key(" 30 "), py_int_key("3_0"), py_int_key("3.0"), py_int_key("x")], [Some(30), Some(30), None, None]);
    }
}
