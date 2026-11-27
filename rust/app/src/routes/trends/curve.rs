//! `app/threshold.py`: the power-duration / pace-duration curves, the Critical Power and
//! Critical Velocity fits, race predictions and the comparison window behind
//! `GET /performance-curve` (`get_performance_curve_data` line 1129).

use std::collections::BTreeMap;

use chrono::{Duration, NaiveDateTime};
use serde_json::{Value, json};
use sqlx::Row;

use super::pyval::{dt_isoformat, dt_param, json_dumps, parse_dt, py_float, py_int_str, py_sum, round_to, str_repr, total_seconds};
use super::records::is_run;
use super::utcnow_micros;
use crate::error::ApiError;
use crate::state::AppState;

const FIT_MIN_S: i64 = 120;
const FIT_MAX_S: i64 = 2400;
const RIEGEL_FATIGUE_EXPONENT: f64 = 1.06;
const RECENCY_TAU_DAYS: f64 = 45.0;
const W_PRIME_MIN: f64 = 3000.0;
const W_PRIME_MAX: f64 = 40000.0;
const D_PRIME_MIN: f64 = 20.0;
const D_PRIME_MAX: f64 = 600.0;
const RACE_DISTANCES: [(&str, f64); 4] =
    [("5K", 5000.0), ("10K", 10000.0), ("Half Marathon", 21097.5), ("Marathon", 42195.0)];
const COMPARE_MODES: &str = "('previous_period', 'year_ago', 'custom')";

/// `_FrontierPoint` (line 110).
#[derive(Clone, Copy)]
struct Frontier {
    duration: i64,
    value: f64,
    weight: f64,
}

#[derive(Clone)]
struct CurvePoint {
    duration_sec: i64,
    actual_value: f64,
    model_value: Option<f64>,
}

/// `PerformanceCurveWindow` (line 815).
#[derive(Clone)]
struct Window {
    label: String,
    start: NaiveDateTime,
    end: NaiveDateTime,
    power_points: Vec<CurvePoint>,
    pace_points: Vec<CurvePoint>,
    critical_power: Option<f64>,
    w_prime: Option<f64>,
    critical_velocity: Option<f64>,
    d_prime: Option<f64>,
    activities_analyzed: i64,
}

fn points_json(points: &[CurvePoint]) -> Value {
    Value::Array(
        points
            .iter()
            .map(|p| json!({"duration_sec": p.duration_sec, "actual_value": p.actual_value, "model_value": p.model_value}))
            .collect(),
    )
}

/// `_recency_weight` (line 117).
fn recency_weight(age_days: f64) -> f64 {
    let clamped = if 0.0 > age_days { 0.0 } else { age_days };
    (-clamped / RECENCY_TAU_DAYS).exp()
}

/// `(age_days, curve)` for one run, as `_curve_for_window` builds it.
type AgedCurve = (f64, serde_json::Map<String, Value>);

/// `curve.get(metric) or {}` then `.items()` with `int(key)`, `float(value)` (line 121).
fn sub_items(curve: &serde_json::Map<String, Value>, metric: &str) -> Result<Vec<(i64, f64)>, ApiError> {
    let sub = match curve.get(metric) {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(o)) => o,
        Some(Value::Array(a)) if a.is_empty() => return Ok(Vec::new()),
        Some(Value::String(s)) if s.is_empty() => return Ok(Vec::new()),
        Some(_) => return Err(ApiError::Internal("AttributeError: no attribute 'items'".into())),
    };
    Ok(sub.iter().filter_map(|(k, v)| Some((py_int_str(k)?, py_float(v)?))).collect())
}

/// `_build_frontier` (line 121): the best value per duration, its recency weight, by duration.
fn build_frontier(curves: &[AgedCurve], metric: &str) -> Result<Vec<Frontier>, ApiError> {
    let mut best: BTreeMap<i64, (f64, f64)> = BTreeMap::new();
    for (age_days, curve) in curves {
        for (dur, v) in sub_items(curve, metric)? {
            if best.get(&dur).is_none_or(|b| v > b.0) {
                best.insert(dur, (v, recency_weight(*age_days)));
            }
        }
    }
    Ok(best.into_iter().map(|(duration, (value, weight))| Frontier { duration, value, weight }).collect())
}

/// `_weighted_linear_fit` (line 154): `(slope, intercept)`.
fn weighted_linear_fit(points: &[(f64, f64)], weights: &[f64]) -> Option<(f64, f64)> {
    let sw = py_sum(weights)?;
    if sw <= 0.0 || points.len() < 2 {
        return None;
    }
    let term = |f: &dyn Fn(f64, f64, f64) -> f64| -> f64 {
        let items: Vec<f64> = points.iter().zip(weights).map(|(&(x, y), &w)| f(w, x, y)).collect();
        py_sum(&items).unwrap_or(0.0)
    };
    let sx = term(&|w, x, _| w * x);
    let sy = term(&|w, _, y| w * y);
    let sxx = term(&|w, x, _| w * x * x);
    let sxy = term(&|w, x, y| w * x * y);
    let denom = sw * sxx - sx * sx;
    if denom == 0.0 {
        return None;
    }
    let slope = (sw * sxy - sx * sy) / denom;
    let intercept = (sy - slope * sx) / sw;
    Some((slope, intercept))
}

/// `_fit_two_param` (line 173): `(asymptote, work)` over the 2-40 minute window, or `None` for a
/// degenerate or non-physical fit.
fn fit_two_param(frontier: &[Frontier]) -> Option<(f64, f64)> {
    let used: Vec<&Frontier> = frontier.iter().filter(|p| (FIT_MIN_S..=FIT_MAX_S).contains(&p.duration)).collect();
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

/// `max(lo, min(hi, x))` the way Python evaluates it (NaN lands on the bound).
fn clamp(x: f64, lo: f64, hi: f64) -> f64 {
    let m = if x < hi { x } else { hi };
    if m > lo { m } else { lo }
}

/// `_fit_window_curves` (line 886).
fn fit_window_curves(power: &[Frontier], pace: &[Frontier]) -> (Vec<CurvePoint>, Vec<CurvePoint>, [Option<f64>; 4]) {
    let power_fit = fit_two_param(power).map(|(cp, w)| (cp, clamp(w, W_PRIME_MIN, W_PRIME_MAX)));
    let pace_fit = fit_two_param(pace).map(|(cv, d)| (cv, clamp(d, D_PRIME_MIN, D_PRIME_MAX)));
    let points = |frontier: &[Frontier], fit: Option<(f64, f64)>, digits: usize| -> Vec<CurvePoint> {
        frontier
            .iter()
            .map(|p| CurvePoint {
                duration_sec: p.duration,
                actual_value: round_to(p.value, digits),
                model_value: fit.map(|(a, w)| round_to(a + w / p.duration as f64, digits)),
            })
            .collect()
    };
    (
        points(power, power_fit, 1),
        points(pace, pace_fit, 4),
        [
            power_fit.map(|f| round_to(f.0, 0)),
            power_fit.map(|f| round_to(f.1, 0)),
            pace_fit.map(|f| round_to(f.0, 4)),
            pace_fit.map(|f| round_to(f.1, 1)),
        ],
    )
}

/// `_curve_for_window` (line 943): frontiers and the CP/CV fit for the activities in `[start, end)`.
async fn curve_for_window(
    state: &AppState,
    start: NaiveDateTime,
    end: NaiveDateTime,
    user_id: i64,
    label: &str,
) -> Result<Window, ApiError> {
    let rows = sqlx::query(
        "SELECT activity_type, started_at, mean_max_json FROM activities \
         WHERE user_id = ? AND started_at IS NOT NULL AND started_at >= ? AND started_at < ?",
    )
    .bind(user_id)
    .bind(dt_param(start))
    .bind(dt_param(end))
    .fetch_all(&state.db)
    .await?;
    let mut all: Vec<AgedCurve> = Vec::new();
    let mut runs = 0_i64;
    for r in &rows {
        let activity_type: Option<String> = r.try_get("activity_type")?;
        if !is_run(activity_type.as_deref()) {
            continue;
        }
        runs += 1;
        let started: String = r.try_get("started_at")?;
        let age = parse_dt(&started).map_or(9999.0, |s| total_seconds(end, s) / 86400.0);
        let mean_max: Option<String> = r.try_get("mean_max_json")?;
        let Some(text) = mean_max.filter(|t| !t.is_empty()) else { continue };
        match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(curve)) => all.push((age, curve)),
            Ok(_) => return Err(ApiError::Internal("AttributeError: curve has no attribute 'get'".into())),
            Err(_) => {}
        }
    }
    let is_treadmill = |c: &serde_json::Map<String, Value>| match c.get("is_treadmill") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    };
    let power_frontier = build_frontier(&all, "power")?;
    let outdoor: Vec<AgedCurve> = all.iter().filter(|(_, c)| !is_treadmill(c)).cloned().collect();
    let pace_frontier = build_frontier(&outdoor, "gap_speed")?;
    let (power_points, pace_points, [cp, w_prime, cv, d_prime]) = fit_window_curves(&power_frontier, &pace_frontier);
    Ok(Window {
        label: label.to_string(),
        start,
        end,
        power_points,
        pace_points,
        critical_power: cp,
        w_prime,
        critical_velocity: cv,
        d_prime,
        activities_analyzed: runs,
    })
}

/// `_predict_race_times` (line 854).
fn predict_race_times(cv: f64, d_prime: f64) -> Vec<Value> {
    let anchor_t = FIT_MAX_S as f64;
    let anchor_d = cv * anchor_t + d_prime;
    let mut out = Vec::new();
    for (label, dist_m) in RACE_DISTANCES {
        if d_prime >= dist_m {
            continue;
        }
        let t_cv = (dist_m - d_prime) / cv;
        if t_cv <= 0.0 {
            continue;
        }
        let t_sec = if t_cv <= anchor_t { t_cv } else { anchor_t * (dist_m / anchor_d).powf(RIEGEL_FATIGUE_EXPONENT) };
        let pace_min_km = (t_sec / dist_m) * 1000.0 / 60.0;
        out.push(json!({
            "distance_label": label,
            "distance_m": dist_m,
            "predicted_time_sec": round_to(t_sec, 0),
            "predicted_pace_min_km": round_to(pace_min_km, 2),
        }));
    }
    out
}

/// `resolve_comparison_window` (line 1002): `(start, end, label)` or the ValueError text.
fn resolve_comparison_window(
    current_start: NaiveDateTime,
    current_end: NaiveDateTime,
    compare: &str,
    custom: (Option<NaiveDateTime>, Option<NaiveDateTime>),
) -> Result<(NaiveDateTime, NaiveDateTime, String), String> {
    match compare {
        "previous_period" => {
            let span = current_end - current_start;
            Ok((current_start - span, current_start, format!("Previous {}d", span.num_days())))
        }
        "year_ago" => Ok((
            current_start - Duration::days(365),
            current_end - Duration::days(365),
            "Same period last year".to_string(),
        )),
        "custom" => match custom {
            (Some(s), Some(e)) if e <= s => Err("custom_end must be after custom_start".to_string()),
            (Some(s), Some(e)) => Ok((s, e, "Custom range".to_string())),
            _ => Err("custom_start and custom_end are required for a custom comparison window".to_string()),
        },
        other => Err(format!("Unknown comparison mode: {} (expected one of {COMPARE_MODES})", str_repr(other))),
    }
}

// ---- the SyncStatus memo (line 1028-1103) -------------------------------------------------------------

fn window_to_value(w: &Window) -> Value {
    let points = |ps: &[CurvePoint]| {
        Value::Array(
            ps.iter()
                .map(|p| json!({"duration_sec": p.duration_sec, "actual_value": p.actual_value, "model_value": p.model_value}))
                .collect(),
        )
    };
    json!({
        "label": w.label,
        "start": dt_isoformat(w.start),
        "end": dt_isoformat(w.end),
        "power_points": points(&w.power_points),
        "pace_points": points(&w.pace_points),
        "critical_power": w.critical_power,
        "w_prime": w.w_prime,
        "critical_velocity": w.critical_velocity,
        "d_prime": w.d_prime,
        "activities_analyzed": w.activities_analyzed,
    })
}

fn parse_iso(text: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S"))
        .ok()
}

/// `_window_from_dict` (line 1054); `None` where Python would raise (and the cache is ignored).
fn window_from_value(d: &Value) -> Option<Window> {
    let points = |key: &str| -> Option<Vec<CurvePoint>> {
        d.get(key)?
            .as_array()?
            .iter()
            .map(|p| {
                Some(CurvePoint {
                    duration_sec: p.get("duration_sec")?.as_i64()?,
                    actual_value: p.get("actual_value")?.as_f64()?,
                    model_value: match p.get("model_value")? {
                        Value::Null => None,
                        v => Some(v.as_f64()?),
                    },
                })
            })
            .collect()
    };
    let opt = |key: &str| -> Option<Option<f64>> {
        match d.get(key)? {
            Value::Null => Some(None),
            v => Some(Some(v.as_f64()?)),
        }
    };
    Some(Window {
        label: d.get("label")?.as_str()?.to_string(),
        start: parse_iso(d.get("start")?.as_str()?)?,
        end: parse_iso(d.get("end")?.as_str()?)?,
        power_points: points("power_points")?,
        pace_points: points("pace_points")?,
        critical_power: opt("critical_power")?,
        w_prime: opt("w_prime")?,
        critical_velocity: opt("critical_velocity")?,
        d_prime: opt("d_prime")?,
        activities_analyzed: d.get("activities_analyzed")?.as_i64()?,
    })
}

/// `_range_fingerprint` (line 1028).
async fn range_fingerprint(state: &AppState, start: NaiveDateTime, end: NaiveDateTime, user_id: i64) -> Result<String, ApiError> {
    let row = sqlx::query(
        "SELECT count(id) AS n, max(synced_at) AS m FROM activities \
         WHERE user_id = ? AND started_at >= ? AND started_at < ?",
    )
    .bind(user_id)
    .bind(dt_param(start))
    .bind(dt_param(end))
    .fetch_one(&state.db)
    .await?;
    let n: i64 = row.try_get("n")?;
    let m: Option<String> = row.try_get("m")?;
    Ok(format!("{n}|{}", m.and_then(|s| parse_dt(&s)).map(dt_isoformat).unwrap_or_default()))
}

/// `_curve_for_window_cached` (line 1069).
async fn curve_for_window_cached(
    state: &AppState,
    start: NaiveDateTime,
    end: NaiveDateTime,
    user_id: i64,
    label: &str,
) -> Result<Window, ApiError> {
    let key = format!("perfcurve_range:{}_{}", dt_isoformat(start), dt_isoformat(end));
    let fp = range_fingerprint(state, start, end, user_id).await?;
    let row: Option<Option<String>> =
        sqlx::query_scalar("SELECT value FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1")
            .bind(user_id)
            .bind(&key)
            .fetch_optional(&state.db)
            .await?;
    if let Some(Some(text)) = &row
        && !text.is_empty()
        && let Ok(cached) = serde_json::from_str::<Value>(text)
        && cached.get("fp").and_then(Value::as_str) == Some(fp.as_str())
        && let Some(mut window) = cached.get("window").and_then(window_from_value)
    {
        window.label = label.to_string();
        return Ok(window);
    }
    let window = curve_for_window(state, start, end, user_id, label).await?;
    let payload = json_dumps(&json!({"fp": fp, "window": window_to_value(&window)}));
    let now = dt_param(utcnow_micros());
    if row.is_some() {
        sqlx::query("UPDATE sync_status SET value = ?, updated_at = ? WHERE user_id = ? AND key = ?")
            .bind(&payload)
            .bind(&now)
            .bind(user_id)
            .bind(&key)
            .execute(&state.db)
            .await?;
    } else {
        sqlx::query("INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (?, ?, ?, ?)")
            .bind(user_id)
            .bind(&key)
            .bind(&payload)
            .bind(&now)
            .execute(&state.db)
            .await?;
    }
    Ok(window)
}

/// `_compute_deltas` (line 1105): positive means improvement.
fn compute_deltas(current: &Window, comparison: &Window) -> Vec<Value> {
    let mut out = Vec::new();
    if let (Some(cur), Some(prev)) = (current.critical_power, comparison.critical_power) {
        out.push(json!({
            "metric": "critical_power", "label": "Critical Power", "current_value": cur,
            "previous_value": prev, "delta": round_to(cur - prev, 0), "unit": "W",
        }));
    }
    if let (Some(cur_v), Some(prev_v)) = (current.critical_velocity, comparison.critical_velocity) {
        let cur_pace = (1000.0 / cur_v) / 60.0;
        let prev_pace = (1000.0 / prev_v) / 60.0;
        let delta_sec_per_km = (prev_pace - cur_pace) * 60.0;
        out.push(json!({
            "metric": "threshold_pace_min_km", "label": "Threshold Pace", "current_value": round_to(cur_pace, 2),
            "previous_value": round_to(prev_pace, 2), "delta": round_to(delta_sec_per_km, 0), "unit": "s/km",
        }));
    }
    out
}

/// `get_performance_curve_data`, already shaped as the `PerformanceCurveResponse`.
pub async fn get_performance_curve_data(
    state: &AppState,
    lookback_days: i64,
    user_id: i64,
    compare: Option<&str>,
    custom_start: Option<NaiveDateTime>,
    custom_end: Option<NaiveDateTime>,
) -> Result<Value, ApiError> {
    let now = utcnow_micros();
    let cutoff = now - Duration::days(lookback_days);
    let current = curve_for_window(state, cutoff, now, user_id, "Current").await?;
    let race_predictions = match (current.critical_velocity, current.d_prime) {
        (Some(cv), Some(d)) => predict_race_times(cv, d),
        _ => Vec::new(),
    };
    let mut comparison = Value::Null;
    let mut deltas = Vec::new();
    if let Some(mode) = compare {
        let (s, e, label) =
            resolve_comparison_window(cutoff, now, mode, (custom_start, custom_end)).map_err(ApiError::bad_request)?;
        let window = curve_for_window_cached(state, s, e, user_id, &label).await?;
        deltas = compute_deltas(&current, &window);
        comparison = json!({
            "label": window.label,
            "start": dt_isoformat(window.start),
            "end": dt_isoformat(window.end),
            "power_points": points_json(&window.power_points),
            "pace_points": points_json(&window.pace_points),
            "critical_power": window.critical_power,
            "w_prime": window.w_prime,
            "critical_velocity": window.critical_velocity,
            "d_prime": window.d_prime,
            "activities_analyzed": window.activities_analyzed,
        });
    }
    Ok(json!({
        "power_points": points_json(&current.power_points),
        "pace_points": points_json(&current.pace_points),
        "critical_power": current.critical_power,
        "w_prime": current.w_prime,
        "critical_velocity": current.critical_velocity,
        "d_prime": current.d_prime,
        "race_predictions": race_predictions,
        "lookback_days": lookback_days,
        "activities_analyzed": current.activities_analyzed,
        "comparison": comparison,
        "deltas": deltas,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> NaiveDateTime {
        parse_dt(s).unwrap_or_default()
    }

    fn curve(p: &[(i64, f64)]) -> AgedCurve {
        let mut m = serde_json::Map::new();
        m.insert("power".into(), Value::Object(p.iter().map(|(k, v)| (k.to_string(), json!(v))).collect()));
        (0.0, m)
    }

    #[test]
    fn frontier_keeps_the_first_best_and_sorts_by_duration() {
        let f = build_frontier(&[curve(&[(300, 320.0), (120, 340.0)]), curve(&[(300, 320.0), (1200, 300.0)])], "power");
        let f = f.ok().unwrap_or_default();
        assert_eq!(f.iter().map(|p| p.duration).collect::<Vec<_>>(), vec![120, 300, 1200]);
        assert_eq!(f[1].value, 320.0);
    }

    #[test]
    fn two_parameter_fit_recovers_cp_and_w_prime() {
        // P(t) = 300 + 30000 / t, exactly.
        let frontier: Vec<Frontier> =
            [120, 300, 600, 1200].iter().map(|&d| Frontier { duration: d, value: 300.0 + 30000.0 / d as f64, weight: 1.0 }).collect();
        let (cp, w) = fit_two_param(&frontier).unwrap_or_default();
        assert_eq!((round_to(cp, 3), round_to(w, 1)), (300.0, 30000.0));
        assert!(fit_two_param(&frontier[..1]).is_none());
        // Non-physical (power rising with duration): negative work.
        let rising: Vec<Frontier> = [120, 300, 600].iter().map(|&d| Frontier { duration: d, value: d as f64, weight: 1.0 }).collect();
        assert!(fit_two_param(&rising).is_none());
    }

    #[test]
    fn race_predictions_use_riegel_beyond_the_fit_window() {
        let p = predict_race_times(4.0, 100.0);
        assert_eq!(p.len(), 4);
        assert_eq!(p[0]["predicted_time_sec"], json!(1225.0));
        assert!(p[3]["predicted_pace_min_km"].as_f64().unwrap_or(0.0) > 4.1);
        assert!(predict_race_times(4.0, 6000.0).len() == 2);
    }

    #[test]
    fn comparison_windows_resolve_like_python() {
        let (cs, ce) = (at("2026-03-25 18:30:00.000001"), at("2026-06-23 18:30:00.000001"));
        let (s, e, l) = resolve_comparison_window(cs, ce, "previous_period", (None, None)).unwrap_or_default();
        assert_eq!((dt_isoformat(s), dt_isoformat(e), l.as_str()), ("2025-12-25T18:30:00.000001".into(), dt_isoformat(cs), "Previous 90d"));
        let (s, _, l) = resolve_comparison_window(cs, ce, "year_ago", (None, None)).unwrap_or_default();
        assert_eq!((dt_isoformat(s), l.as_str()), ("2025-03-25T18:30:00.000001".into(), "Same period last year"));
        assert_eq!(
            resolve_comparison_window(cs, ce, "prev", (None, None)).err().as_deref(),
            Some("Unknown comparison mode: 'prev' (expected one of ('previous_period', 'year_ago', 'custom'))")
        );
        assert_eq!(
            resolve_comparison_window(cs, ce, "custom", (Some(ce), Some(cs))).err().as_deref(),
            Some("custom_end must be after custom_start")
        );
    }

    #[test]
    fn cached_windows_round_trip() {
        let w = Window {
            label: "x".into(),
            start: at("2026-01-01 00:00:00"),
            end: at("2026-02-01 00:00:00.5"),
            power_points: vec![CurvePoint { duration_sec: 5, actual_value: 400.0, model_value: None }],
            pace_points: vec![],
            critical_power: Some(300.0),
            w_prime: None,
            critical_velocity: None,
            d_prime: None,
            activities_analyzed: 3,
        };
        let back = window_from_value(&window_to_value(&w));
        assert_eq!(back.map(|b| (dt_isoformat(b.end), b.critical_power, b.activities_analyzed)), Some(("2026-02-01T00:00:00.500000".into(), Some(300.0), 3)));
    }
}
