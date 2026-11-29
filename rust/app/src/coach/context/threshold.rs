//! `app/threshold.py` as `context.py` uses it: `estimate_thresholds` (with its SyncStatus-backed
//! cache, the incremental frontier merge and the curve self-heal, all of which WRITE) and
//! `format_threshold_estimate_context`.
//!
//! Python semantics kept: `round(x, n)` is half-to-even, `sum()` is compensated, `min`/`max` keep
//! the first of equal values, an `int` stays an `int` (`round(int, 0)` is the int itself, which
//! shows in the cached JSON), and an `AttributeError`/`TypeError` the original does not catch is
//! an `Err(Fail::Py)` that `build_context` swallows.

use chrono::{Duration, NaiveDateTime};
use serde_json::{Map, Value, json};
use sqlx::SqlitePool;

use super::load::parse_watermark;
use super::model::{Activity, Profile, i, s};
use super::pyfmt::{Fail, Num, R, fixed, int_of, py_err, round_int, swallow, truthy};
use super::pyval::{dt_param, json_dumps, py_float, py_int_str, py_sum, round_to};
use super::streams::{compute_curves_from_details, parse_streams};
use crate::clock;
use crate::fmt;

const CACHE_KEY: &str = "threshold_estimate";
pub const DEFAULT_LOOKBACK_DAYS: i64 = 90;
const FIT_MIN_S: i64 = 120;
const FIT_MAX_S: i64 = 2400;
const SHORT_ANCHOR_S: i64 = 300;
const LONG_ANCHOR_S: i64 = 1200;
const RECENCY_TAU_DAYS: f64 = 45.0;
const W_PRIME_MIN: f64 = 3000.0;
const W_PRIME_MAX: f64 = 40000.0;
const D_PRIME_MIN: f64 = 20.0;
const D_PRIME_MAX: f64 = 600.0;
const LTHR_MAX_HR_FRACTION: f64 = 0.90;
const HARD_EFFORT_HR_FRACTION: f64 = 0.85;
const HARD_EFFORT_MIN_SEC: f64 = 20.0 * 60.0;
const NEAR_THRESHOLD_LO: f64 = 0.95;
const NEAR_THRESHOLD_HI: f64 = 1.08;
const SEGMENT_MIN_SEC: f64 = 600.0;

/// `FieldEstimate` (threshold.py:82).
#[derive(Clone, Debug, PartialEq)]
pub struct FieldEstimate {
    pub value: Option<Num>,
    pub method: Option<String>,
    pub confidence: Option<String>,
    pub sample_size: i64,
    pub note: Option<String>,
}

fn empty(note: Option<&str>) -> FieldEstimate {
    FieldEstimate {
        value: None,
        method: None,
        confidence: None,
        sample_size: 0,
        note: note.map(str::to_string),
    }
}

/// `ThresholdEstimate` (threshold.py:95).
#[derive(Clone, Debug, PartialEq)]
pub struct ThresholdEstimate {
    pub critical_power: FieldEstimate,
    pub w_prime: Option<Num>,
    pub threshold_pace_min_km: FieldEstimate,
    pub threshold_hr: FieldEstimate,
    pub max_hr: FieldEstimate,
    pub lookback_days: i64,
    pub activities_analyzed: i64,
}

/// `_FrontierPoint` (threshold.py:110).
#[derive(Clone, Debug, PartialEq)]
struct FrontierPoint {
    duration: i64,
    value: f64,
    weight: f64,
    sample_size: i64,
}

// ---- JSON <-> estimate (dataclasses.asdict / `**d`) ----------------------------------------------

fn num_json(n: Num) -> Value {
    match n {
        Num::Int(i) => json!(i),
        Num::Float(f) => json!(f),
    }
}

fn opt_num_json(n: Option<Num>) -> Value {
    n.map_or(Value::Null, num_json)
}

fn field_json(f: &FieldEstimate) -> Value {
    json!({
        "value": opt_num_json(f.value),
        "method": f.method,
        "confidence": f.confidence,
        "sample_size": f.sample_size,
        "note": f.note,
    })
}

fn estimate_json(e: &ThresholdEstimate) -> Value {
    json!({
        "critical_power": field_json(&e.critical_power),
        "w_prime": opt_num_json(e.w_prime),
        "threshold_pace_min_km": field_json(&e.threshold_pace_min_km),
        "threshold_hr": field_json(&e.threshold_hr),
        "max_hr": field_json(&e.max_hr),
        "lookback_days": e.lookback_days,
        "activities_analyzed": e.activities_analyzed,
    })
}

fn frontier_json(frontier: &[FrontierPoint]) -> Value {
    Value::Array(
        frontier
            .iter()
            .map(
                |p| json!({"duration": p.duration, "value": p.value, "weight": p.weight, "sample_size": p.sample_size}),
            )
            .collect(),
    )
}

/// `FieldEstimate(**d)`: unknown or missing keys are a `TypeError`.
fn field_from(d: &Value) -> Option<FieldEstimate> {
    let m = d.as_object()?;
    const KEYS: [&str; 5] = ["value", "method", "confidence", "sample_size", "note"];
    if m.keys().any(|k| !KEYS.contains(&k.as_str())) {
        return None;
    }
    // `note` has a default; the other keys are required.
    let text = |k: &str| match m.get(k) {
        None if k == "note" => Some(None),
        Some(Value::Null) => Some(None),
        Some(Value::String(t)) => Some(Some(t.clone())),
        _ => None,
    };
    let value = match m.get("value")? {
        Value::Null => None,
        v => Some(Num::of(v).filter(|_| !v.is_boolean())?),
    };
    Some(FieldEstimate {
        value,
        method: text("method")?,
        confidence: text("confidence")?,
        sample_size: m.get("sample_size")?.as_i64()?,
        note: text("note")?,
    })
}

/// `_deserialize_estimate` (threshold.py:481): `None` where the original raises.
fn estimate_from(d: &Value) -> Option<ThresholdEstimate> {
    let m = d.as_object()?;
    let w_prime = match m.get("w_prime")? {
        Value::Null => None,
        v => Some(Num::of(v).filter(|_| !v.is_boolean())?),
    };
    Some(ThresholdEstimate {
        critical_power: field_from(m.get("critical_power")?)?,
        w_prime,
        threshold_pace_min_km: field_from(m.get("threshold_pace_min_km")?)?,
        threshold_hr: field_from(m.get("threshold_hr")?)?,
        max_hr: field_from(m.get("max_hr")?)?,
        lookback_days: m.get("lookback_days")?.as_i64()?,
        activities_analyzed: m.get("activities_analyzed")?.as_i64()?,
    })
}

/// `_list_to_frontier`: `_FrontierPoint(**d)`.
fn frontier_from(data: &Value) -> Option<Vec<FrontierPoint>> {
    let Value::Array(items) = data else { return None };
    let mut out = Vec::new();
    for d in items {
        let m = d.as_object()?;
        if m.len() != 4 {
            return None;
        }
        out.push(FrontierPoint {
            duration: m.get("duration")?.as_i64()?,
            value: py_float(m.get("value")?)?,
            weight: py_float(m.get("weight")?)?,
            sample_size: m.get("sample_size")?.as_i64()?,
        });
    }
    Some(out)
}

// ---- frontier and fits -------------------------------------------------------------------------

fn recency_weight(age_days: f64) -> f64 {
    // `max(0.0, age_days)`: NaN keeps 0.0
    let age = if age_days > 0.0 { age_days } else { 0.0 };
    (-age / RECENCY_TAU_DAYS).exp()
}

/// `curve.get(metric) or {}` then `.items()` as `(dur, v)` pairs; `Err` is the `AttributeError`.
fn metric_items(curve: &Value, metric: &str) -> R<Vec<(i64, f64)>> {
    let Some(obj) = curve.as_object() else {
        return py_err("AttributeError: curve has no attribute 'get'");
    };
    let sub = match obj.get(metric) {
        None => return Ok(Vec::new()),
        Some(v) if !truthy(v) => return Ok(Vec::new()),
        Some(Value::Object(m)) => m,
        Some(_) => return py_err("AttributeError: object has no attribute 'items'"),
    };
    let mut out = Vec::new();
    for (dur_str, val) in sub {
        // `except (TypeError, ValueError): continue`
        let (Some(dur), Some(v)) = (py_int_str(dur_str), py_float(val)) else {
            continue;
        };
        out.push((dur, v));
    }
    Ok(out)
}

/// `_build_frontier` (threshold.py:121).
fn build_frontier(curves: &[(f64, Value)], metric: &str) -> R<Vec<FrontierPoint>> {
    let mut best: Vec<(i64, (f64, f64))> = Vec::new();
    let mut support: Vec<(i64, i64)> = Vec::new();
    for (age_days, curve) in curves {
        for (dur, v) in metric_items(curve, metric)? {
            match support.iter_mut().find(|(d, _)| *d == dur) {
                Some(slot) => slot.1 += 1,
                None => support.push((dur, 1)),
            }
            match best.iter_mut().find(|(d, _)| *d == dur) {
                None => best.push((dur, (v, recency_weight(*age_days)))),
                Some(slot) if v > slot.1.0 => slot.1 = (v, recency_weight(*age_days)),
                Some(_) => {}
            }
        }
    }
    Ok(assemble(&best, &support))
}

fn assemble(best: &[(i64, (f64, f64))], support: &[(i64, i64)]) -> Vec<FrontierPoint> {
    let mut durations: Vec<i64> = best.iter().map(|(d, _)| *d).collect();
    durations.sort_unstable();
    durations
        .into_iter()
        .filter_map(|d| {
            let (value, weight) = best.iter().find(|(k, _)| *k == d)?.1;
            let sample_size = support.iter().find(|(k, _)| *k == d)?.1;
            Some(FrontierPoint {
                duration: d,
                value,
                weight,
                sample_size,
            })
        })
        .collect()
}

/// `_merge_curves_into_frontier` (threshold.py:418): the updated frontier and whether a duration
/// gained a new best.
fn merge_curves_into_frontier(
    frontier: &[FrontierPoint],
    new_curves: &[(f64, &Value)],
    metric: &str,
) -> R<(Vec<FrontierPoint>, bool)> {
    let mut best: Vec<(i64, (f64, f64))> = frontier.iter().map(|p| (p.duration, (p.value, p.weight))).collect();
    let mut support: Vec<(i64, i64)> = frontier.iter().map(|p| (p.duration, p.sample_size)).collect();
    let mut changed = false;
    for (age_days, curve) in new_curves {
        for (dur, v) in metric_items(curve, metric)? {
            match support.iter_mut().find(|(d, _)| *d == dur) {
                Some(slot) => slot.1 += 1,
                None => support.push((dur, 1)),
            }
            let w = recency_weight(*age_days);
            match best.iter_mut().find(|(d, _)| *d == dur) {
                None => {
                    best.push((dur, (v, w)));
                    changed = true;
                }
                Some(slot) if v > slot.1.0 => {
                    slot.1 = (v, w);
                    changed = true;
                }
                Some(_) => {}
            }
        }
    }
    Ok((assemble(&best, &support), changed))
}

/// `_weighted_linear_fit` (threshold.py:154): `(slope, intercept)`.
fn weighted_linear_fit(points: &[(f64, f64)], weights: &[f64]) -> Option<(f64, f64)> {
    let sw = py_sum(weights).unwrap_or(0.0);
    if sw <= 0.0 || points.len() < 2 {
        return None;
    }
    let sum = |f: &dyn Fn(f64, f64, f64) -> f64| {
        let terms: Vec<f64> = points.iter().zip(weights).map(|(&(x, y), &w)| f(x, y, w)).collect();
        py_sum(&terms).unwrap_or(0.0)
    };
    let sx = sum(&|x, _, w| w * x);
    let sy = sum(&|_, y, w| w * y);
    let sxx = sum(&|x, _, w| w * x * x);
    let sxy = sum(&|x, y, w| w * x * y);
    let denom = sw * sxx - sx * sx;
    if denom == 0.0 {
        return None;
    }
    let slope = (sw * sxy - sx * sy) / denom;
    let intercept = (sy - slope * sx) / sw;
    Some((slope, intercept))
}

/// `_fit_two_param` (threshold.py:173): `(asymptote, work, used points)`.
fn fit_two_param(frontier: &[FrontierPoint]) -> Option<(f64, f64, Vec<&FrontierPoint>)> {
    let used: Vec<&FrontierPoint> = frontier
        .iter()
        .filter(|p| (FIT_MIN_S..=FIT_MAX_S).contains(&p.duration))
        .collect();
    if used.len() < 2 {
        return None;
    }
    let points: Vec<(f64, f64)> = used.iter().map(|p| (1.0 / p.duration as f64, p.value)).collect();
    let weights: Vec<f64> = used.iter().map(|p| p.weight).collect();
    let (work, asymptote) = weighted_linear_fit(&points, &weights)?;
    if asymptote <= 0.0 || work < 0.0 {
        return None;
    }
    Some((asymptote, work, used))
}

/// `_confidence_and_note` (threshold.py:196).
fn confidence_and_note(used: &[&FrontierPoint]) -> (&'static str, Option<String>) {
    let durations: Vec<i64> = used.iter().map(|p| p.duration).collect();
    let has_short = durations.iter().any(|d| *d <= SHORT_ANCHOR_S);
    let has_long = durations.iter().any(|d| *d >= LONG_ANCHOR_S);
    let max = durations.iter().copied().max().unwrap_or(0);
    let min = durations.iter().copied().min().unwrap_or(0);
    let ratio = if min > 0 { max as f64 / min as f64 } else { 1.0 };

    let mut notes: Vec<&str> = Vec::new();
    if !has_short {
        notes.push("add a hard ~3\u{2013}5 min effort to pin down the short end");
    }
    if !has_long {
        notes.push("add a sustained 20+ min effort to anchor threshold");
    }
    let note = (!notes.is_empty()).then(|| format!("To sharpen this estimate, {}.", notes.join(" and ")));

    let conf = if has_short && has_long && used.len() >= 4 && ratio >= 4.0 {
        "high"
    } else if used.len() >= 3 && (has_short || has_long) {
        "medium"
    } else {
        "low"
    };
    (conf, note)
}

/// `min(hi, max(lo, x))`-style clamp as Python evaluates `max(lo, min(hi, x))`.
fn clamp(lo: f64, hi: f64, x: f64) -> f64 {
    let m = if x < hi { x } else { hi };
    if m > lo { m } else { lo }
}

/// `_fit_critical_power_from_frontier` (threshold.py:228).
fn fit_critical_power(frontier: &[FrontierPoint]) -> (FieldEstimate, Option<Num>) {
    if frontier.is_empty() {
        return (empty(Some("No power data in recent activities.")), None);
    }
    let Some((cp, w_prime, used)) = fit_two_param(frontier) else {
        return (
            empty(Some(
                "Not enough power efforts across durations to model Critical Power.",
            )),
            None,
        );
    };
    let w_prime = clamp(W_PRIME_MIN, W_PRIME_MAX, w_prime);
    let (conf, note) = confidence_and_note(&used);
    let sample = used.iter().map(|p| p.sample_size).max().unwrap_or(0);
    (
        FieldEstimate {
            value: Some(Num::Float(round_to(cp, 0))),
            method: Some("critical_power_2p".into()),
            confidence: Some(conf.into()),
            sample_size: sample,
            note,
        },
        Some(Num::Float(round_to(w_prime, 0))),
    )
}

/// `_fit_threshold_pace_from_frontier` (threshold.py:255): the estimate and the CV (m/s).
fn fit_threshold_pace(frontier: &[FrontierPoint]) -> (FieldEstimate, Option<f64>) {
    if frontier.is_empty() {
        return (empty(Some("No pace/GPS data in recent activities.")), None);
    }
    let Some((cv, _d_prime, used)) = fit_two_param(frontier) else {
        return (
            empty(Some("Not enough efforts across durations to model threshold pace.")),
            None,
        );
    };
    let pace_min_km = (1000.0 / cv) / 60.0;
    let (conf, note) = confidence_and_note(&used);
    let sample = used.iter().map(|p| p.sample_size).max().unwrap_or(0);
    (
        FieldEstimate {
            value: Some(Num::Float(round_to(pace_min_km, 2))),
            method: Some("critical_velocity".into()),
            confidence: Some(conf.into()),
            sample_size: sample,
            note,
        },
        Some(cv),
    )
}

// ---- heart-rate estimates ------------------------------------------------------------------------

/// `_garmin_lactate_threshold_hr` (threshold.py:290).
fn garmin_lactate_threshold_hr(activities: &[Activity]) -> Option<i64> {
    let mut sorted: Vec<&Activity> = activities.iter().collect();
    // `sorted(key=started_at or datetime.min, reverse=True)`: stable, newest first
    sorted.sort_by_key(|a| std::cmp::Reverse(a.started_at));
    for a in sorted {
        let Some(raw) = a.raw_json.as_deref().filter(|r| !r.is_empty()) else {
            continue;
        };
        let Ok(Value::Object(data)) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        for (key, val) in &data {
            let kl = key.to_lowercase();
            if kl.contains("lactatethreshold")
                && (kl.contains("heart") || kl.contains("bpm"))
                && let Some(x) = Num::of(val).map(Num::as_f64).filter(|x| (100.0..=220.0).contains(x))
            {
                return Some(x.trunc() as i64);
            }
        }
    }
    None
}

/// `_steady_hr_near_cv` (threshold.py:309): one drift-corrected HR per qualifying activity.
fn steady_hr_near_cv(activities: &[Activity], cv: f64) -> R<Vec<i64>> {
    let (lo, hi) = (cv * NEAR_THRESHOLD_LO, cv * NEAR_THRESHOLD_HI);
    let mut results = Vec::new();
    for a in activities {
        let Some(laps) = a.laps_json.as_deref().filter(|l| !l.is_empty()) else {
            continue;
        };
        let Ok(details) = serde_json::from_str::<Value>(laps) else {
            continue;
        };
        let parsed = parse_streams(&details).map_err(Fail::Py)?;
        let Some(parsed) = parsed else { continue };
        let (time, speed, hr) = (parsed.col("time"), parsed.col("speed"), parsed.col("hr"));
        let mut seg_start_t: Option<f64> = None;
        let mut seg_hr: Vec<(f64, f64)> = Vec::new();
        let mut best_seg: Vec<(f64, f64)> = Vec::new();
        let closes = |start: Option<f64>, seg: &[(f64, f64)]| {
            start.is_some_and(|s0| seg.last().is_some_and(|l| l.0 - s0 >= SEGMENT_MIN_SEC))
        };
        for ((t, sp), h) in time.iter().zip(&speed).zip(&hr) {
            let in_band = sp.is_some_and(|s| lo <= s && s <= hi);
            if in_band && let Some(t) = t {
                if seg_start_t.is_none() {
                    seg_start_t = Some(*t);
                }
                if let Some(h) = h {
                    seg_hr.push((*t, *h));
                }
            } else {
                if closes(seg_start_t, &seg_hr) && seg_hr.len() > best_seg.len() {
                    best_seg = std::mem::take(&mut seg_hr);
                }
                seg_start_t = None;
                seg_hr = Vec::new();
            }
        }
        if closes(seg_start_t, &seg_hr) && seg_hr.len() > best_seg.len() {
            best_seg = seg_hr;
        }
        if !best_seg.is_empty() {
            let half = &best_seg[best_seg.len() / 2..];
            let values: Vec<f64> = half.iter().map(|(_, h)| *h).collect();
            let mean = py_sum(&values).unwrap_or(0.0) / half.len() as f64;
            results.push(round_int(mean)?);
        }
    }
    Ok(results)
}

/// `_estimate_max_hr` (threshold.py:355).
fn estimate_max_hr(activities: &[Activity]) -> FieldEstimate {
    let maxes: Vec<i64> = activities.iter().filter_map(|a| a.max_hr.filter(|m| *m > 0)).collect();
    let Some(max) = maxes.iter().copied().max() else {
        return empty(None);
    };
    FieldEstimate {
        value: Some(Num::Float(max as f64)),
        method: Some("observed_max".into()),
        confidence: Some(if maxes.len() >= 5 { "high" } else { "medium" }.into()),
        sample_size: maxes.len() as i64,
        note: None,
    }
}

/// The median of an int list as Python computes it: an int for an odd count, else a float.
fn median(sorted: &[i64]) -> Num {
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        Num::Int(sorted[mid])
    } else {
        Num::Float((sorted[mid - 1] + sorted[mid]) as f64 / 2.0)
    }
}

/// `round(median, 0)`: an int stays an int.
fn round0(n: Num) -> Num {
    match n {
        Num::Int(i) => Num::Int(i),
        Num::Float(f) => Num::Float(round_to(f, 0)),
    }
}

/// `_estimate_threshold_hr` (threshold.py:367).
fn estimate_threshold_hr(activities: &[Activity], max_hr: Option<f64>, cv: Option<f64>) -> R<FieldEstimate> {
    if let Some(lthr) = garmin_lactate_threshold_hr(activities) {
        return Ok(FieldEstimate {
            value: Some(Num::Float(lthr as f64)),
            method: Some("garmin_lactate_threshold".into()),
            confidence: Some("high".into()),
            sample_size: 1,
            note: None,
        });
    }
    if let Some(cv) = cv.filter(|c| *c > 0.0) {
        let mut steady = steady_hr_near_cv(activities, cv)?;
        if !steady.is_empty() {
            steady.sort_unstable();
            return Ok(FieldEstimate {
                value: Some(round0(median(&steady))),
                method: Some("near_threshold_segment".into()),
                confidence: Some(if steady.len() >= 3 { "high" } else { "medium" }.into()),
                sample_size: steady.len() as i64,
                note: None,
            });
        }
    }
    if let Some(max_hr) = max_hr.filter(|m| *m > 0.0) {
        let mut hard: Vec<i64> = activities
            .iter()
            .filter(|a| {
                a.avg_hr.is_some_and(|h| h > 0)
                    && a.duration_sec.is_some_and(|d| d != 0.0 && d >= HARD_EFFORT_MIN_SEC)
                    && a.avg_hr.is_some_and(|h| h as f64 >= max_hr * HARD_EFFORT_HR_FRACTION)
            })
            .filter_map(|a| a.avg_hr)
            .collect();
        if !hard.is_empty() {
            hard.sort_unstable();
            return Ok(FieldEstimate {
                value: Some(round0(median(&hard))),
                method: Some("sustained_effort".into()),
                confidence: Some("medium".into()),
                sample_size: hard.len() as i64,
                note: None,
            });
        }
        return Ok(FieldEstimate {
            value: Some(Num::Float(round_to(max_hr * LTHR_MAX_HR_FRACTION, 0))),
            method: Some("pct_max_hr".into()),
            confidence: Some("low".into()),
            sample_size: 0,
            note: Some("Estimated from max HR; do a sustained threshold effort for a real LTHR.".into()),
        });
    }
    Ok(empty(None))
}

// ---- cache ---------------------------------------------------------------------------------------

/// `_threshold_fingerprint` (threshold.py:458).
async fn fingerprint(db: &SqlitePool, lookback_days: i64, cutoff: NaiveDateTime, user_id: i64) -> R<String> {
    let cutoff = dt_param(cutoff);
    let run_count: i64 = sqlx::query_scalar("SELECT count(id) FROM activities WHERE user_id = ? AND started_at >= ?")
        .bind(user_id)
        .bind(&cutoff)
        .fetch_one(db)
        .await?;
    let curve_count: i64 = sqlx::query_scalar(
        "SELECT count(id) FROM activities WHERE user_id = ? AND started_at >= ? AND mean_max_json IS NOT NULL",
    )
    .bind(user_id)
    .bind(&cutoff)
    .fetch_one(db)
    .await?;
    let max_sync: Option<String> =
        sqlx::query_scalar("SELECT max(synced_at) FROM activities WHERE user_id = ? AND started_at >= ?")
            .bind(user_id)
            .bind(&cutoff)
            .fetch_one(db)
            .await?;
    let max_sync = max_sync.as_deref().and_then(fmt::iso_datetime).unwrap_or_default();
    Ok(format!("{lookback_days}|{run_count}|{curve_count}|{max_sync}"))
}

/// `_load_cached_threshold_raw` (threshold.py:493): the cache JSON, `None` when absent or invalid.
async fn load_cached_raw(db: &SqlitePool, user_id: i64) -> R<Option<Value>> {
    let value: Option<Option<String>> =
        sqlx::query_scalar("SELECT value FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1")
            .bind(user_id)
            .bind(CACHE_KEY)
            .fetch_optional(db)
            .await?;
    Ok(value
        .flatten()
        .filter(|v| !v.is_empty())
        .and_then(|v| serde_json::from_str::<Value>(&v).ok()))
}

/// `data.get(key)` on the cache JSON: anything but a dict is the original's `AttributeError`.
fn cache_dict(data: &Value) -> R<&Map<String, Value>> {
    match data {
        Value::Object(m) => Ok(m),
        _ => py_err("AttributeError: cache payload has no attribute 'get'"),
    }
}

/// `_save_cached_threshold` (threshold.py:525).
async fn save_cached(
    db: &SqlitePool,
    estimate: &ThresholdEstimate,
    lookback_days: i64,
    cutoff: NaiveDateTime,
    user_id: i64,
    frontiers: Option<(&[FrontierPoint], &[FrontierPoint])>,
) -> R<()> {
    let mut payload = Map::new();
    payload.insert(
        "fp".into(),
        Value::String(fingerprint(db, lookback_days, cutoff, user_id).await?),
    );
    payload.insert("estimate".into(), estimate_json(estimate));
    if let Some((power, pace)) = frontiers {
        payload.insert("power_frontier".into(), frontier_json(power));
        payload.insert("pace_frontier".into(), frontier_json(pace));
    }
    let json_payload = json_dumps(&Value::Object(payload));
    let now = clock::db_timestamp(clock::utc_now());
    let existing: Option<i64> = sqlx::query_scalar("SELECT id FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1")
        .bind(user_id)
        .bind(CACHE_KEY)
        .fetch_optional(db)
        .await?;
    match existing {
        Some(id) => {
            sqlx::query("UPDATE sync_status SET value = ?, updated_at = ? WHERE id = ?")
                .bind(&json_payload)
                .bind(&now)
                .bind(id)
                .execute(db)
                .await?;
        }
        None => {
            sqlx::query("INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (?, ?, ?, ?)")
                .bind(user_id)
                .bind(CACHE_KEY)
                .bind(&json_payload)
                .bind(&now)
                .execute(db)
                .await?;
        }
    }
    Ok(())
}

/// Seconds between two datetimes as `timedelta.total_seconds() / 86400.0`.
fn age_days(now: NaiveDateTime, started: Option<NaiveDateTime>) -> f64 {
    match started {
        Some(s) => {
            let micros = (now - s).num_microseconds().unwrap_or(i64::MAX);
            (micros as f64 / 1e6) / 86400.0
        }
        None => 9999.0,
    }
}

/// `_try_incremental_threshold` (threshold.py:562).
async fn try_incremental(
    db: &SqlitePool,
    lookback_days: i64,
    cutoff: NaiveDateTime,
    now: NaiveDateTime,
    user_id: i64,
) -> R<Option<ThresholdEstimate>> {
    let Some(cached) = load_cached_raw(db, user_id).await? else {
        return Ok(None);
    };
    let cached = cache_dict(&cached)?;
    if !cached.contains_key("power_frontier") && !cached.contains_key("pace_frontier") {
        return Ok(None); // Old cache entry without frontier; fall back to full rebuild.
    }
    // `old_fp = cached_data.get("fp", "")`; `.split("|")` is an AttributeError for a non-string
    let old_fp = match cached.get("fp") {
        None => String::new(),
        Some(Value::String(t)) => t.clone(),
        Some(_) => return py_err("AttributeError: fp has no attribute 'split'"),
    };
    let parts: Vec<&str> = old_fp.split('|').collect();
    if parts.len() < 4 {
        return Ok(None);
    }
    let Some(old_run_count) = py_int_str(parts[1]) else {
        return Ok(None);
    };
    let old_max_sync = if parts[3].is_empty() {
        None
    } else {
        match parse_watermark(parts[3]) {
            Some(t) => Some(t),
            None => return Ok(None),
        }
    };

    let new_run_count: i64 =
        sqlx::query_scalar("SELECT count(id) FROM activities WHERE user_id = ? AND started_at >= ?")
            .bind(user_id)
            .bind(dt_param(cutoff))
            .fetch_one(db)
            .await?;
    if new_run_count < old_run_count {
        return Ok(None); // Activities dropped from window - full rebuild needed.
    }

    // New run activities with curves synced after the last cache.
    let rows = match old_max_sync {
        Some(t) => {
            sqlx::query(
                "SELECT * FROM activities WHERE user_id = ? AND started_at >= ? AND started_at IS NOT NULL \
                 AND mean_max_json IS NOT NULL AND synced_at > ?",
            )
            .bind(user_id)
            .bind(dt_param(cutoff))
            .bind(clock::db_timestamp(t))
            .fetch_all(db)
            .await?
        }
        None => {
            sqlx::query(
                "SELECT * FROM activities WHERE user_id = ? AND started_at >= ? AND started_at IS NOT NULL \
                 AND mean_max_json IS NOT NULL",
            )
            .bind(user_id)
            .bind(dt_param(cutoff))
            .fetch_all(db)
            .await?
        }
    };
    let mut new_curves: Vec<(f64, Value)> = Vec::new();
    for row in &rows {
        let a = Activity::from_row(row)?;
        if !super::load::is_run(a.activity_type.as_deref()) {
            continue;
        }
        let Some(Ok(curve)) = a.mean_max_json.as_deref().map(serde_json::from_str::<Value>) else {
            continue;
        };
        new_curves.push((age_days(now, a.started_at), curve));
    }

    let power_frontier = cached.get("power_frontier").map_or(Some(Vec::new()), |v| {
        if v.is_null() {
            Some(Vec::new())
        } else {
            frontier_from(v)
        }
    });
    let pace_frontier = cached.get("pace_frontier").map_or(Some(Vec::new()), |v| {
        if v.is_null() {
            Some(Vec::new())
        } else {
            frontier_from(v)
        }
    });
    // `_FrontierPoint(**d)` failing is an uncaught TypeError in the original
    let (Some(power_frontier), Some(pace_frontier)) = (power_frontier, pace_frontier) else {
        return py_err("TypeError: bad cached frontier");
    };

    let cached_estimate = cached.get("estimate").and_then(estimate_from);
    if new_curves.is_empty() {
        // No new curve data - just refresh the fingerprint and return the cached estimate.
        let Some(est) = cached_estimate else { return Ok(None) };
        save_cached(
            db,
            &est,
            lookback_days,
            cutoff,
            user_id,
            Some((&power_frontier, &pace_frontier)),
        )
        .await?;
        return Ok(Some(est));
    }

    // Merge new curves into frontiers.
    let mut non_treadmill: Vec<(f64, &Value)> = Vec::new();
    for (age, c) in &new_curves {
        let Some(obj) = c.as_object() else {
            return py_err("AttributeError: curve has no attribute 'get'");
        };
        if !obj.get("is_treadmill").is_some_and(truthy) {
            non_treadmill.push((*age, c));
        }
    }
    let all: Vec<(f64, &Value)> = new_curves.iter().map(|(a, c)| (*a, c)).collect();
    let (power_new, power_changed) = merge_curves_into_frontier(&power_frontier, &all, "power")?;
    let (pace_new, pace_changed) = merge_curves_into_frontier(&pace_frontier, &non_treadmill, "gap_speed")?;

    if !power_changed && !pace_changed {
        // No new PRs: return the cached estimate with an updated fingerprint.
        let Some(est) = cached_estimate else { return Ok(None) };
        save_cached(db, &est, lookback_days, cutoff, user_id, Some((&power_new, &pace_new))).await?;
        return Ok(Some(est));
    }

    // Frontier changed: refit from the updated frontier (no full activity re-scan). Everything in
    // this block sits inside `try: ... except Exception: return None`.
    let refit: R<ThresholdEstimate> = async {
        let (cp, w_prime) = fit_critical_power(&power_new);
        let (pace, cv) = fit_threshold_pace(&pace_new);
        let all_runs = load_runs(db, user_id, cutoff, false).await?;
        let max_hr_est = estimate_max_hr(&all_runs);
        let thr_hr = estimate_threshold_hr(&all_runs, max_hr_est.value.map(Num::as_f64), cv)?;
        let estimate = ThresholdEstimate {
            critical_power: cp,
            w_prime,
            threshold_pace_min_km: pace,
            threshold_hr: thr_hr,
            max_hr: max_hr_est,
            lookback_days,
            activities_analyzed: all_runs.len() as i64,
        };
        save_cached(
            db,
            &estimate,
            lookback_days,
            cutoff,
            user_id,
            Some((&power_new, &pace_new)),
        )
        .await?;
        Ok(estimate)
    }
    .await;
    swallow(refit).map_err(Fail::Sql)
}

/// The runs of the window: `Activity.started_at >= cutoff` (and not NULL), filtered by `_is_run`.
async fn load_runs(db: &SqlitePool, user_id: i64, cutoff: NaiveDateTime, _ordered: bool) -> R<Vec<Activity>> {
    let rows = sqlx::query("SELECT * FROM activities WHERE user_id = ? AND started_at IS NOT NULL AND started_at >= ?")
        .bind(user_id)
        .bind(dt_param(cutoff))
        .fetch_all(db)
        .await?;
    let mut runs = Vec::new();
    for r in &rows {
        let a = Activity::from_row(r)?;
        if super::load::is_run(a.activity_type.as_deref()) {
            runs.push(a);
        }
    }
    Ok(runs)
}

/// `streams.backfill_missing_curves(db, user_id=user_id)` (streams.py:664): compute `mean_max_json`
/// for activities that have streams but no curve. An exception half-way keeps the earlier updates
/// (the original's session flushes them on its next query).
async fn backfill_missing_curves(db: &SqlitePool, user_id: i64) -> R<i64> {
    let rows = sqlx::query(
        "SELECT id, activity_type, laps_json FROM activities WHERE mean_max_json IS NULL AND laps_json IS NOT NULL \
         AND user_id = ? ORDER BY started_at DESC LIMIT 500",
    )
    .bind(user_id)
    .fetch_all(db)
    .await?;
    let mut updated = 0;
    for r in &rows {
        let laps = s(r, "laps_json")?.unwrap_or_default();
        let Ok(details) = serde_json::from_str::<Value>(&laps) else {
            continue;
        };
        let activity_type = s(r, "activity_type")?;
        let curves = compute_curves_from_details(&details, activity_type.as_deref()).map_err(Fail::Py)?;
        if let Some(curves) = curves {
            let id = i(r, "id")?.unwrap_or(0);
            sqlx::query("UPDATE activities SET mean_max_json = ? WHERE id = ?")
                .bind(json_dumps(&curves))
                .bind(id)
                .execute(db)
                .await?;
            updated += 1;
        }
    }
    Ok(updated)
}

/// `estimate_thresholds(db, lookback_days, user_id)` (threshold.py:699).
pub async fn estimate_thresholds(db: &SqlitePool, lookback_days: i64, user_id: i64) -> R<ThresholdEstimate> {
    let now = clock::utc_now();
    let now = now.with_nanosecond_micros();
    let cutoff = now - Duration::days(lookback_days);

    // `_load_cached_threshold`: the fingerprint must match.
    if let Some(data) = load_cached_raw(db, user_id).await? {
        let dict = cache_dict(&data)?;
        if dict.get("fp") == Some(&Value::String(fingerprint(db, lookback_days, cutoff, user_id).await?))
            && let Some(est) = dict.get("estimate").and_then(estimate_from)
        {
            return Ok(est);
        }
    }

    // Try incremental update: merge only new activities into the cached frontier.
    if let Some(est) = try_incremental(db, lookback_days, cutoff, now, user_id).await? {
        return Ok(est);
    }

    // Full recompute: self-heal missing curves, then rebuild frontier from scratch.
    swallow(backfill_missing_curves(db, user_id).await).map_err(Fail::Sql)?;

    let runs = load_runs(db, user_id, cutoff, true).await?;
    let curves_of = |include_treadmill: bool| -> R<Vec<(f64, Value)>> {
        let mut out = Vec::new();
        for a in &runs {
            let Some(text) = a.mean_max_json.as_deref().filter(|t| !t.is_empty()) else {
                continue;
            };
            let Ok(curve) = serde_json::from_str::<Value>(text) else {
                continue;
            };
            if !include_treadmill {
                let Some(obj) = curve.as_object() else {
                    return py_err("AttributeError: curve has no attribute 'get'");
                };
                if obj.get("is_treadmill").is_some_and(truthy) {
                    continue;
                }
            }
            out.push((age_days(now, a.started_at), curve));
        }
        Ok(out)
    };
    // Power tolerates treadmill (footpod power is valid indoors); pace does not.
    let power_curves = curves_of(true)?;
    let pace_curves = curves_of(false)?;

    let power_frontier = build_frontier(&power_curves, "power")?;
    let pace_frontier = build_frontier(&pace_curves, "gap_speed")?;

    let (cp, w_prime) = fit_critical_power(&power_frontier);
    let (pace, cv) = fit_threshold_pace(&pace_frontier);
    let max_hr = estimate_max_hr(&runs);
    let thr_hr = estimate_threshold_hr(&runs, max_hr.value.map(Num::as_f64), cv)?;

    let estimate = ThresholdEstimate {
        critical_power: cp,
        w_prime,
        threshold_pace_min_km: pace,
        threshold_hr: thr_hr,
        max_hr,
        lookback_days,
        activities_analyzed: runs.len() as i64,
    };
    // `except Exception: logger.debug(...)`
    swallow(
        save_cached(
            db,
            &estimate,
            lookback_days,
            cutoff,
            user_id,
            Some((&power_frontier, &pace_frontier)),
        )
        .await,
    )
    .map_err(Fail::Sql)?;
    Ok(estimate)
}

// ---- prompt block --------------------------------------------------------------------------------

/// `_format_pace` (threshold.py:1203).
fn format_pace(pace_min_km: f64) -> R<String> {
    let mut p_min = int_of(pace_min_km)?;
    let mut p_sec = round_int((pace_min_km - p_min as f64) * 60.0)?;
    if p_sec == 60 {
        p_min += 1;
        p_sec = 0;
    }
    Ok(format!("{p_min}:{p_sec:02}/km"))
}

fn shown(v: &Option<String>) -> String {
    v.clone().unwrap_or_else(|| "None".to_string())
}

/// `format_threshold_estimate_context(estimate, profile)` (threshold.py:1212): the auto-derived
/// thresholds the athlete has not set.
pub fn format_threshold_estimate_context(estimate: &ThresholdEstimate, profile: Option<&Profile>) -> R<String> {
    let mut lines: Vec<String> = Vec::new();

    let has_power = profile.is_some_and(|p| p.threshold_power.is_some_and(|v| v != 0));
    if !has_power && let Some(cp) = estimate.critical_power.value {
        let mut detail = format!(" (confidence: {}", shown(&estimate.critical_power.confidence));
        if let Some(w) = estimate.w_prime {
            detail += &format!(", W' {} J", fixed(w.as_f64(), 0));
        }
        detail.push(')');
        lines.push(format!(
            "- Critical Power (\u{2248}FTP): {} W{detail}",
            fixed(cp.as_f64(), 0)
        ));
    }

    let has_pace = profile.is_some_and(|p| p.threshold_pace_min_km.is_some_and(|v| v != 0.0));
    if !has_pace && let Some(v) = estimate.threshold_pace_min_km.value {
        lines.push(format!(
            "- Threshold Pace: {} (grade-adjusted; confidence: {})",
            format_pace(v.as_f64())?,
            shown(&estimate.threshold_pace_min_km.confidence)
        ));
    }

    let has_hr = profile.is_some_and(|p| p.threshold_hr.is_some_and(|v| v != 0));
    if !has_hr && let Some(v) = estimate.threshold_hr.value {
        lines.push(format!(
            "- Threshold HR (LTHR): {} bpm (confidence: {})",
            fixed(v.as_f64(), 0),
            shown(&estimate.threshold_hr.confidence)
        ));
    }

    let has_max = profile.is_some_and(|p| p.max_hr.is_some_and(|v| v != 0));
    if !has_max && let Some(v) = estimate.max_hr.value {
        lines.push(format!("- Max HR (observed): {} bpm", fixed(v.as_f64(), 0)));
    }

    if lines.is_empty() {
        return Ok(String::new());
    }
    Ok(format!(
        "## Estimated Thresholds (auto-derived from recent training)\n\
         Computed from power-/velocity-duration curves; not yet saved to the profile.\n{}",
        lines.join("\n")
    ))
}

/// `datetime.utcnow()` has microsecond precision: drop the nanoseconds chrono keeps.
trait Micros {
    fn with_nanosecond_micros(self) -> Self;
}

impl Micros for NaiveDateTime {
    fn with_nanosecond_micros(self) -> Self {
        use chrono::Timelike;
        self.with_nanosecond(self.nanosecond() / 1000 * 1000).unwrap_or(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(duration: i64, value: f64, weight: f64, sample_size: i64) -> FrontierPoint {
        FrontierPoint {
            duration,
            value,
            weight,
            sample_size,
        }
    }

    fn curves(v: &[(f64, Value)]) -> Vec<(f64, Value)> {
        v.to_vec()
    }

    #[test]
    fn frontier_keeps_best_and_counts_support() {
        let c = curves(&[
            (
                1.0,
                json!({"power": {"300": 300.0, "1200": 250.0, "x": 1, "60": "bad", "5": null}}),
            ),
            (10.0, json!({"power": {"300": 310.0, "1200": 240}})),
            (2.0, json!({"power": {}})),
        ]);
        let f = build_frontier(&c, "power").unwrap_or_default();
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].duration, f[0].value, f[0].sample_size), (300, 310.0, 2));
        assert_eq!(f[0].weight, recency_weight(10.0));
        assert_eq!((f[1].duration, f[1].value, f[1].sample_size), (1200, 250.0, 2));
        assert!(build_frontier(&curves(&[(1.0, json!([1]))]), "power").is_err());
        assert!(build_frontier(&curves(&[(1.0, json!({"power": [1]}))]), "power").is_err());
    }

    #[test]
    fn two_parameter_fit_recovers_cp_and_w_prime() {
        // P(t) = 250 + 20000 / t
        let frontier: Vec<FrontierPoint> = [120, 300, 600, 1200, 2400]
            .iter()
            .map(|&d| point(d, 250.0 + 20000.0 / d as f64, 1.0, 3))
            .collect();
        let (est, w) = fit_critical_power(&frontier);
        assert_eq!(est.value, Some(Num::Float(250.0)));
        assert_eq!(w, Some(Num::Float(20000.0)));
        assert_eq!(est.confidence.as_deref(), Some("high"));
        assert_eq!(est.sample_size, 3);
        assert!(est.note.is_none());
        let (none, w) = fit_critical_power(&[]);
        assert_eq!(none.note.as_deref(), Some("No power data in recent activities."));
        assert!(w.is_none());
        let (few, _) = fit_critical_power(&[point(300, 300.0, 1.0, 1)]);
        assert_eq!(
            few.note.as_deref(),
            Some("Not enough power efforts across durations to model Critical Power.")
        );
    }

    #[test]
    fn threshold_pace_from_critical_velocity() {
        // v(t) = 3.5 + 200 / t -> CV 3.5 m/s = 4:45.7/km
        let frontier: Vec<FrontierPoint> = [180, 300, 600, 1500]
            .iter()
            .map(|&d| point(d, 3.5 + 200.0 / d as f64, 0.9, 2))
            .collect();
        let (est, cv) = fit_threshold_pace(&frontier);
        assert_eq!(est.value, Some(Num::Float(4.76)));
        assert!(cv.is_some_and(|c| (c - 3.5).abs() < 1e-9));
        assert_eq!(est.method.as_deref(), Some("critical_velocity"));
        let (none, cv) = fit_threshold_pace(&[]);
        assert_eq!(none.note.as_deref(), Some("No pace/GPS data in recent activities."));
        assert!(cv.is_none());
    }

    #[test]
    fn confidence_notes_follow_coverage() {
        let long_only: Vec<FrontierPoint> = [1200, 1800, 2400].iter().map(|&d| point(d, 1.0, 1.0, 1)).collect();
        let used: Vec<&FrontierPoint> = long_only.iter().collect();
        let (conf, note) = confidence_and_note(&used);
        assert_eq!(conf, "medium");
        assert_eq!(
            note.as_deref(),
            Some("To sharpen this estimate, add a hard ~3\u{2013}5 min effort to pin down the short end.")
        );
        let two: Vec<&FrontierPoint> = long_only.iter().take(2).collect();
        assert_eq!(confidence_and_note(&two).0, "low");
        let mid: Vec<FrontierPoint> = [400, 800].iter().map(|&d| point(d, 1.0, 1.0, 1)).collect();
        let used: Vec<&FrontierPoint> = mid.iter().collect();
        assert!(confidence_and_note(&used).1.is_some_and(|n| n.contains(" and ")));
    }

    #[test]
    fn clamp_is_min_then_max() {
        assert_eq!(clamp(3000.0, 40000.0, 50000.0), 40000.0);
        assert_eq!(clamp(3000.0, 40000.0, 10.0), 3000.0);
        assert_eq!(clamp(3000.0, 40000.0, 9000.4), 9000.4);
        assert_eq!(clamp(3000.0, 40000.0, f64::NAN), 40000.0);
    }

    #[test]
    fn merge_reports_changes_only_for_new_bests() {
        let frontier = vec![point(300, 300.0, 0.5, 1)];
        let same = [(3.0, &json!({"power": {"300": 290.0}}))];
        let (f, changed) = merge_curves_into_frontier(&frontier, &same, "power").unwrap_or_default();
        assert!(!changed);
        assert_eq!((f[0].value, f[0].weight, f[0].sample_size), (300.0, 0.5, 2));
        let better = [(0.0, &json!({"power": {"300": 320.0, "600": 280.0}}))];
        let (f, changed) = merge_curves_into_frontier(&frontier, &better, "power").unwrap_or_default();
        assert!(changed);
        assert_eq!(f.iter().map(|p| p.duration).collect::<Vec<_>>(), [300, 600]);
        assert_eq!((f[0].value, f[0].weight), (320.0, 1.0));
    }

    #[test]
    fn hr_estimates_keep_python_number_types() {
        let act = |max_hr, avg_hr, dur| Activity {
            activity_type: Some("running".into()),
            max_hr: Some(max_hr),
            avg_hr: Some(avg_hr),
            duration_sec: Some(dur),
            ..Activity::default()
        };
        let runs = vec![
            act(190, 170, 1500.0),
            act(185, 150, 1500.0),
            act(195, 172, 3000.0),
            act(180, 100, 3000.0),
        ];
        let mx = estimate_max_hr(&runs);
        assert_eq!(mx.value, Some(Num::Float(195.0)));
        assert_eq!((mx.confidence.as_deref(), mx.sample_size), (Some("medium"), 4));
        // hard efforts: avg_hr >= 0.85 * 195 = 165.75 and >= 20 min: 170, 172 -> even count -> float median
        let hr = estimate_threshold_hr(&runs, mx.value.map(Num::as_f64), None).ok();
        let hr = hr.unwrap_or_else(|| empty(None));
        assert_eq!(hr.method.as_deref(), Some("sustained_effort"));
        assert_eq!(hr.value, Some(Num::Float(171.0)));
        // an odd count keeps an int
        assert_eq!(round0(median(&[150, 160, 170])), Num::Int(160));
        assert_eq!(round0(median(&[150, 161])), Num::Float(156.0));
        let none = estimate_threshold_hr(&[], None, None)
            .ok()
            .unwrap_or_else(|| empty(Some("x")));
        assert_eq!(none, empty(None));
        let pct = estimate_threshold_hr(&[act(190, 100, 100.0)], Some(190.0), None)
            .ok()
            .unwrap_or_else(|| empty(None));
        assert_eq!(
            (pct.method.as_deref(), pct.value),
            (Some("pct_max_hr"), Some(Num::Float(171.0)))
        );
    }

    #[test]
    fn garmin_lthr_is_read_from_raw_json() {
        let raw = |t: &str| Activity {
            raw_json: Some(t.into()),
            started_at: None,
            ..Activity::default()
        };
        assert_eq!(
            garmin_lactate_threshold_hr(&[raw(r#"{"lactateThresholdHeartRate": 171.6}"#)]),
            Some(171)
        );
        assert_eq!(
            garmin_lactate_threshold_hr(&[raw(
                r#"{"x": 1, "lactateThresholdBpm": 300, "LactateThresholdHeart": 150}"#
            )]),
            Some(150)
        );
        assert_eq!(
            garmin_lactate_threshold_hr(&[raw(r#"{"lactateThresholdSpeed": 150}"#), raw("[1]"), raw("")]),
            None
        );
    }

    #[test]
    fn cache_json_round_trips_with_int_float_kinds() {
        let est = ThresholdEstimate {
            critical_power: FieldEstimate {
                value: Some(Num::Float(285.0)),
                method: Some("critical_power_2p".into()),
                confidence: Some("high".into()),
                sample_size: 3,
                note: None,
            },
            w_prime: Some(Num::Float(15000.0)),
            threshold_pace_min_km: empty(Some("n")),
            threshold_hr: FieldEstimate {
                value: Some(Num::Int(152)),
                ..empty(None)
            },
            max_hr: empty(None),
            lookback_days: 90,
            activities_analyzed: 12,
        };
        let text = json_dumps(&estimate_json(&est));
        assert!(text.starts_with(r#"{"critical_power": {"value": 285.0, "method": "critical_power_2p""#));
        assert!(text.contains(r#""threshold_hr": {"value": 152, "#));
        let back = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| estimate_from(&v));
        assert_eq!(back, Some(est));
        assert!(estimate_from(&json!({"critical_power": {}})).is_none());
        let fr = vec![point(300, 301.5, 0.25, 2)];
        assert_eq!(frontier_from(&frontier_json(&fr)), Some(fr));
    }

    #[test]
    fn context_block_skips_what_the_athlete_has_set() {
        let est = ThresholdEstimate {
            critical_power: FieldEstimate {
                value: Some(Num::Float(285.0)),
                method: None,
                confidence: Some("medium".into()),
                sample_size: 2,
                note: None,
            },
            w_prime: Some(Num::Float(15100.0)),
            threshold_pace_min_km: FieldEstimate {
                value: Some(Num::Float(4.99)),
                confidence: Some("low".into()),
                ..empty(None)
            },
            threshold_hr: FieldEstimate {
                value: Some(Num::Int(171)),
                confidence: Some("high".into()),
                ..empty(None)
            },
            max_hr: FieldEstimate {
                value: Some(Num::Float(192.0)),
                ..empty(None)
            },
            lookback_days: 90,
            activities_analyzed: 5,
        };
        let full = format_threshold_estimate_context(&est, None).ok().unwrap_or_default();
        assert_eq!(
            full,
            "## Estimated Thresholds (auto-derived from recent training)\n\
             Computed from power-/velocity-duration curves; not yet saved to the profile.\n\
             - Critical Power (\u{2248}FTP): 285 W (confidence: medium, W' 15100 J)\n\
             - Threshold Pace: 4:59/km (grade-adjusted; confidence: low)\n\
             - Threshold HR (LTHR): 171 bpm (confidence: high)\n- Max HR (observed): 192 bpm"
        );
        let p = Profile {
            threshold_power: Some(280),
            threshold_pace_min_km: Some(4.5),
            threshold_hr: Some(170),
            max_hr: Some(190),
            ..Profile::default()
        };
        assert_eq!(
            format_threshold_estimate_context(&est, Some(&p)).ok().as_deref(),
            Some("")
        );
        assert_eq!(format_pace(4.999).ok().as_deref(), Some("5:00/km"));
    }

    #[test]
    fn age_is_total_seconds_over_a_day() {
        let at = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap_or_default();
        assert_eq!(
            age_days(at("2026-06-23 18:30:00"), Some(at("2026-06-22 18:30:00"))),
            1.0
        );
        assert_eq!(age_days(at("2026-06-23 18:30:00"), None), 9999.0);
    }
}
