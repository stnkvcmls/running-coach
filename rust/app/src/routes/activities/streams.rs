//! The parts of `app/streams.py` the activity detail runs: `parse_streams` (line 91),
//! `compute_aerobic_metrics_from_details` (497/586) and `compute_curves_from_details` (432) with
//! the mean-maximal curve and distance-effort helpers. Typed port; the function-level reference
//! is `rust/streams-rs/src/port.rs`.
//!
//! Approximation: a non-numeric, non-null stream cell is read as missing (the source would raise
//! when its arithmetic reaches it).

use serde_json::{Map, Value, json};

use super::utils::{minetti_factor, num};

const STANDARD_DURATIONS: [i64; 16] = [5, 15, 30, 60, 120, 180, 300, 480, 600, 720, 1200, 1800, 2400, 3000, 3600, 5400];
const RACE_DISTANCES_M: [(&str, f64); 13] = [
    ("400m", 400.0),
    ("1/2 mile", 804.672),
    ("1K", 1000.0),
    ("1 mile", 1609.344),
    ("2 mile", 3218.688),
    ("5K", 5000.0),
    ("10K", 10000.0),
    ("15K", 15000.0),
    ("10 mile", 16093.44),
    ("20K", 20000.0),
    ("Half Marathon", 21097.5),
    ("30K", 30000.0),
    ("Marathon", 42195.0),
];
const MAX_POWER_W: f64 = 2000.0;
const MAX_SPEED_MS: f64 = 9.0;
const MAX_HR: f64 = 240.0;
const MIN_HR: f64 = 20.0;
const GRADE_WINDOW_M: f64 = 20.0;

type Col = Vec<Option<f64>>;

pub struct Streams {
    pub time: Col,
    /// Whether each time sample is a Python int (it decides the type of the curve's `duration`).
    time_int: Vec<bool>,
    pub power: Col,
    pub speed: Col,
    pub hr: Col,
    pub elevation: Col,
    pub distance: Col,
}

/// `round(x, n)`: correctly rounded, ties to even.
fn round_to(x: f64, digits: usize) -> f64 {
    if x.is_finite() { format!("{x:.digits$}").parse().unwrap_or(x) } else { x }
}

fn normalize_key(key: &str) -> &'static str {
    let k = key.to_lowercase();
    if k.contains("elapsedduration") || k == "directtimestamp" || k.contains("sumduration") {
        "time"
    } else if k.contains("power") {
        "power"
    } else if k.contains("speed") {
        "speed"
    } else if k.contains("heartrate") {
        "hr"
    } else if k.contains("elevation") || k.contains("altitude") {
        "elevation"
    } else if k.contains("sumdistance") || k == "distance" {
        "distance"
    } else {
        ""
    }
}

fn clamp(v: Option<f64>, lo: f64, hi: f64) -> Option<f64> {
    v.filter(|x| *x >= lo && *x <= hi)
}

fn cell(metrics: &[Value], idx: usize) -> Option<&Value> {
    metrics.get(idx)
}

/// `parse_streams`: per-sample arrays, or `None` when there is no usable stream data.
pub fn parse_streams(details: &Value) -> Option<Streams> {
    let Value::Object(d) = details else { return None };
    let (Some(Value::Array(descriptors)), Some(Value::Array(rows))) =
        (d.get("metricDescriptors"), d.get("activityDetailMetrics"))
    else {
        return None;
    };
    if rows.is_empty() {
        return None;
    }
    let mut index_to_name: Vec<(usize, &'static str)> = Vec::new();
    let mut timestamp_index = None;
    for desc in descriptors {
        let Value::Object(desc) = desc else { continue };
        let Some(idx) = desc.get("metricsIndex").and_then(Value::as_u64).and_then(|i| usize::try_from(i).ok()) else {
            continue;
        };
        let key = desc.get("key").and_then(Value::as_str).unwrap_or("");
        if key == "directTimestamp" {
            timestamp_index = Some(idx);
        }
        let name = normalize_key(key);
        if !name.is_empty() && !index_to_name.iter().any(|(_, n)| *n == name) {
            match index_to_name.iter_mut().find(|(i, _)| *i == idx) {
                Some(slot) => slot.1 = name,
                None => index_to_name.push((idx, name)),
            }
        }
    }
    let have_time = index_to_name.iter().any(|(_, n)| *n == "time");
    let mut s = Streams {
        time: vec![],
        time_int: vec![],
        power: vec![],
        speed: vec![],
        hr: vec![],
        elevation: vec![],
        distance: vec![],
    };
    for (i, row) in rows.iter().enumerate() {
        let Some(Value::Array(metrics)) = (match row {
            Value::Object(o) => o.get("metrics"),
            _ => None,
        }) else {
            continue;
        };
        let mut sample: [Option<f64>; 5] = [None; 5]; // power, speed, hr, elevation, distance
        for (idx, name) in &index_to_name {
            let slot = match *name {
                "power" => 0,
                "speed" => 1,
                "hr" => 2,
                "elevation" => 3,
                "distance" => 4,
                _ => continue,
            };
            sample[slot] = cell(metrics, *idx).and_then(num);
        }
        let t: Option<&Value> = if have_time {
            index_to_name.iter().filter(|(_, n)| *n == "time").fold(None, |acc, (idx, _)| cell(metrics, *idx).or(acc))
        } else if let Some(ti) = timestamp_index.filter(|ti| *ti < metrics.len()) {
            cell(metrics, ti)
        } else {
            None
        };
        let (tv, is_int) = match t {
            Some(v) => (num(v), v.is_i64() || v.is_u64()),
            None if !have_time && !timestamp_index.is_some_and(|ti| ti < metrics.len()) => (Some(i as f64), false),
            None => (None, false),
        };
        s.time.push(tv);
        s.time_int.push(is_int);
        s.power.push(sample[0]);
        s.speed.push(sample[1]);
        s.hr.push(sample[2]);
        s.elevation.push(sample[3]);
        s.distance.push(sample[4]);
    }
    let times: Vec<f64> = s.time.iter().flatten().copied().collect();
    let min = times.iter().copied().fold(f64::INFINITY, f64::min);
    if !times.is_empty() && min > 1e6 {
        let scale = if min > 1e11 { 1000.0 } else { 1.0 };
        s.time = s.time.iter().map(|t| t.map(|t| (t - min) / scale)).collect();
        s.time_int = vec![false; s.time.len()];
    }
    s.power = s.power.iter().map(|v| clamp(*v, 0.0, MAX_POWER_W)).collect();
    s.speed = s.speed.iter().map(|v| clamp(*v, 0.0, MAX_SPEED_MS)).collect();
    s.hr = s.hr.iter().map(|v| clamp(*v, MIN_HR, MAX_HR)).collect();
    if s.time.iter().all(Option::is_none) {
        return None;
    }
    Some(s)
}

/// `grade_adjusted_speed` (`app/streams.py:195`).
fn grade_adjusted_speed(speed: &[Option<f64>], elevation: &[Option<f64>], distance: &[Option<f64>]) -> Col {
    let mut out = speed.to_vec();
    if elevation.is_empty() || distance.is_empty() {
        return out;
    }
    let mut valid: Vec<(f64, f64)> = Vec::new();
    let mut reach = 0; // ptr + 1
    for i in 0..speed.len() {
        let (Some(ei), Some(di)) = (elevation.get(i).copied().flatten(), distance.get(i).copied().flatten()) else {
            continue;
        };
        while valid.get(reach).is_some_and(|v| di - v.0 >= GRADE_WINDOW_M) {
            reach += 1;
        }
        if let (Some(s), Some(&(d0, e0))) = (speed[i], reach.checked_sub(1).and_then(|p| valid.get(p)))
            && di - d0 >= GRADE_WINDOW_M
        {
            out[i] = Some(s * minetti_factor((ei - e0) / (di - d0)));
        }
        valid.push((di, ei));
    }
    out
}

/// `_best_mean`: best time-weighted average of `values` over any window of at least `duration`.
fn best_mean(time: &[Option<f64>], values: &[Option<f64>], duration: f64) -> Option<f64> {
    let mut pts: Vec<(f64, f64)> = time.iter().zip(values).filter_map(|(t, v)| Some(((*t)?, (*v)?))).collect();
    pts.sort_by(|a, b| a.0.total_cmp(&b.0));
    let n = pts.len();
    if n < 2 || pts[n - 1].0 - pts[0].0 < duration {
        return None;
    }
    let mut cum_t = vec![0.0; n];
    let mut cum_vt = vec![0.0; n];
    for i in 1..n {
        let dt = (pts[i].0 - pts[i - 1].0).max(0.0);
        cum_t[i] = cum_t[i - 1] + dt;
        cum_vt[i] = cum_vt[i - 1] + pts[i - 1].1 * dt;
    }
    let mut best: Option<f64> = None;
    let mut j = 0;
    for i in 0..n {
        if j < i {
            j = i;
        }
        while j < n && cum_t[j] - cum_t[i] < duration {
            j += 1;
        }
        if j >= n {
            break;
        }
        let window = cum_t[j] - cum_t[i];
        if window <= 0.0 {
            continue;
        }
        let mean = (cum_vt[j] - cum_vt[i]) / window;
        if best.is_none_or(|b| mean > b) {
            best = Some(mean);
        }
    }
    best
}

/// `mean_max_curve` as the JSON object `{str(duration): value}`.
fn mean_max_curve(time: &[Option<f64>], values: &[Option<f64>]) -> Value {
    let mut m = Map::new();
    for d in STANDARD_DURATIONS {
        if let Some(b) = best_mean(time, values, d as f64) {
            m.insert(d.to_string(), json!(round_to(b, 2)));
        }
    }
    Value::Object(m)
}

/// `_best_time_for_distance`: fastest time over any contiguous `target_m` meters.
fn best_time_for_distance(time: &[Option<f64>], distance: &[Option<f64>], target_m: f64) -> Option<f64> {
    let mut pts: Vec<(f64, f64)> = time.iter().zip(distance).filter_map(|(t, d)| Some(((*t)?, (*d)?))).collect();
    pts.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut cleaned: Vec<(f64, f64)> = Vec::new();
    let mut running_max: Option<f64> = None;
    for (t, d) in pts {
        if running_max.is_none_or(|m| d >= m) {
            running_max = Some(d);
            cleaned.push((t, d));
        }
    }
    let n = cleaned.len();
    if n < 2 || cleaned[n - 1].1 - cleaned[0].1 < target_m {
        return None;
    }
    let mut best: Option<f64> = None;
    let mut j = 0;
    for i in 0..n {
        if j < i {
            j = i;
        }
        let target_dist = cleaned[i].1 + target_m;
        while j < n && cleaned[j].1 < target_dist {
            j += 1;
        }
        if j >= n {
            break;
        }
        if j == i {
            continue;
        }
        let ((d0, t0), (d1, t1)) = ((cleaned[j - 1].1, cleaned[j - 1].0), (cleaned[j].1, cleaned[j].0));
        let t_at = if d1 == d0 { t1 } else { t0 + (target_dist - d0) / (d1 - d0) * (t1 - t0) };
        let elapsed = t_at - cleaned[i].0;
        if elapsed > 0.0 && best.is_none_or(|b| elapsed < b) {
            best = Some(elapsed);
        }
    }
    best
}

fn is_treadmill(activity_type: Option<&str>) -> bool {
    activity_type.is_some_and(|t| t.to_lowercase().contains("treadmill"))
}

/// `compute_curves_from_details`: the activity's mean-maximal curves, in the stored key order.
pub fn compute_curves_from_details(details: &Value, activity_type: Option<&str>) -> Option<Value> {
    let s = parse_streams(details)?;
    let gap = grade_adjusted_speed(&s.speed, &s.elevation, &s.distance);
    let treadmill = is_treadmill(activity_type);
    let (power, speed, gap_speed, hr) = (
        mean_max_curve(&s.time, &s.power),
        mean_max_curve(&s.time, &s.speed),
        mean_max_curve(&s.time, &gap),
        mean_max_curve(&s.time, &s.hr),
    );
    let mut efforts = Map::new();
    if !treadmill {
        for (label, target) in RACE_DISTANCES_M {
            if let Some(b) = best_time_for_distance(&s.time, &s.distance, target) {
                efforts.insert(label.to_string(), json!(round_to(b, 1)));
            }
        }
    }
    // max()/min() keep the first of equal values; the duration is an int only when both are ints.
    let first_best = |better: fn(f64, f64) -> bool| {
        s.time.iter().enumerate().filter_map(|(i, t)| t.map(|t| (i, t))).fold(None, |acc: Option<(usize, f64)>, (i, t)| match acc {
            Some((_, b)) if !better(t, b) => acc,
            _ => Some((i, t)),
        })
    };
    let (hi, lo) = (first_best(|a, b| a > b)?, first_best(|a, b| a < b)?);
    let spread = hi.1 - lo.1;
    let duration = if s.time_int[hi.0] && s.time_int[lo.0] { json!(spread as i64) } else { json!(round_to(spread, 1)) };
    let empty = |v: &Value| v.as_object().is_some_and(Map::is_empty);
    if empty(&power) && empty(&gap_speed) && empty(&speed) {
        return None;
    }
    Some(json!({
        "power": power,
        "speed": speed,
        "gap_speed": gap_speed,
        "hr": hr,
        "is_treadmill": treadmill,
        "distance_efforts": Value::Object(efforts),
        "duration": duration,
    }))
}

/// Time-weighted means over one half of the run (`_half_means`).
fn half_means(subset: &[(f64, f64, f64)]) -> Option<(f64, f64)> {
    if subset.len() < 2 {
        return None;
    }
    let (mut vdt, mut hdt, mut dts) = (0.0, 0.0, 0.0);
    for i in 1..subset.len() {
        let dt = subset[i].0 - subset[i - 1].0;
        if dt <= 0.0 {
            continue;
        }
        vdt += subset[i - 1].1 * dt;
        hdt += subset[i - 1].2 * dt;
        dts += dt;
    }
    (dts > 0.0).then(|| (vdt / dts, hdt / dts))
}

/// `compute_aerobic_metrics_from_details`: `(decoupling_pct, efficiency_factor)`.
pub fn compute_aerobic_metrics_from_details(details: &Value) -> (Option<f64>, Option<f64>) {
    let Some(s) = parse_streams(details) else { return (None, None) };
    let gap = grade_adjusted_speed(&s.speed, &s.elevation, &s.distance);
    let mut pts: Vec<(f64, f64, f64)> = Vec::new();
    for (((t, sp), g), h) in s.time.iter().zip(&s.speed).zip(&gap).zip(&s.hr) {
        let (Some(t), Some(h)) = (*t, h.filter(|h| *h > 0.0)) else { continue };
        let v = g.filter(|g| *g > 0.0).or_else(|| sp.filter(|x| *x > 0.0));
        let Some(v) = v else { continue };
        pts.push((t, v, h));
    }
    if pts.len() < 20 {
        return (None, None);
    }
    pts.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (t0, t1) = (pts[0].0, pts[pts.len() - 1].0);
    let total = t1 - t0;
    if total < 600.0 {
        return (None, None);
    }
    let mid = t0 + total / 2.0;
    let first: Vec<_> = pts.iter().copied().filter(|p| p.0 <= mid).collect();
    let second: Vec<_> = pts.iter().copied().filter(|p| p.0 > mid).collect();
    let (Some(f), Some(sec)) = (half_means(&first), half_means(&second)) else { return (None, None) };
    if f.1 <= 0.0 || sec.1 <= 0.0 {
        return (None, None);
    }
    let (first_ratio, second_ratio) = (f.0 / f.1, sec.0 / sec.1);
    let decoupling = (first_ratio > 0.0).then(|| round_to((first_ratio - second_ratio) / first_ratio * 100.0, 2));
    let ef = half_means(&pts).filter(|m| m.1 > 0.0).map(|m| round_to(m.0 / m.1, 6));
    (decoupling, ef)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(rows: usize, hr: impl Fn(usize) -> f64) -> Value {
        let metrics: Vec<Value> = (0..rows)
            .map(|i| json!({"metrics": [i as i64 * 5, 3.0, hr(i), i as f64 * 15.0]}))
            .collect();
        json!({
            "metricDescriptors": [
                {"key": "sumElapsedDuration", "metricsIndex": 0},
                {"key": "directSpeed", "metricsIndex": 1},
                {"key": "directHeartRate", "metricsIndex": 2},
                {"key": "sumDistance", "metricsIndex": 3},
            ],
            "activityDetailMetrics": metrics,
        })
    }

    #[test]
    fn parse_clamps_and_keeps_int_time() {
        let d = json!({
            "metricDescriptors": [{"key": "sumElapsedDuration", "metricsIndex": 0}, {"key": "directSpeed", "metricsIndex": 1}],
            "activityDetailMetrics": [{"metrics": [0, 12.0]}, {"metrics": [5, 3.0]}, {"metrics": 7}],
        });
        let s = parse_streams(&d);
        assert_eq!(s.as_ref().map(|s| s.speed.clone()), Some(vec![None, Some(3.0)]));
        assert_eq!(s.map(|s| s.time_int), Some(vec![true, true]));
        assert!(parse_streams(&json!({"metricDescriptors": [], "activityDetailMetrics": []})).is_none());
    }

    #[test]
    fn epoch_milliseconds_are_rebased() {
        let d = json!({
            "metricDescriptors": [{"key": "directTimestamp", "metricsIndex": 0}],
            "activityDetailMetrics": [{"metrics": [1.7e12]}, {"metrics": [1.7e12 + 5000.0]}],
        });
        assert_eq!(parse_streams(&d).map(|s| s.time), Some(vec![Some(0.0), Some(5.0)]));
    }

    #[test]
    fn steady_run_has_no_decoupling() {
        let d = run(200, |_| 150.0);
        let (dec, ef) = compute_aerobic_metrics_from_details(&d);
        assert_eq!(dec, Some(0.0));
        assert_eq!(ef, Some(0.02));
        assert_eq!(compute_aerobic_metrics_from_details(&run(10, |_| 150.0)), (None, None));
    }

    #[test]
    fn drifting_heart_rate_gives_positive_decoupling() {
        let (dec, _) = compute_aerobic_metrics_from_details(&run(200, |i| 140.0 + i as f64 * 0.1));
        assert!(dec.is_some_and(|d| d > 0.0));
    }

    #[test]
    fn curves_carry_distance_efforts_and_int_duration() {
        let c = compute_curves_from_details(&run(400, |_| 150.0), Some("running")).unwrap_or_default();
        assert_eq!(c["speed"]["60"], json!(3.0));
        assert_eq!(c["distance_efforts"]["1K"], json!(333.3));
        assert_eq!(c["duration"], json!(1995));
        assert_eq!(c["is_treadmill"], json!(false));
        let t = compute_curves_from_details(&run(400, |_| 150.0), Some("Treadmill Running")).unwrap_or_default();
        assert_eq!(t["distance_efforts"], json!({}));
    }

    #[test]
    fn best_mean_picks_the_hot_window() {
        let time: Col = (0..10).map(|i| Some(f64::from(i))).collect();
        let vals: Col = [1.0, 1.0, 5.0, 5.0, 5.0, 1.0, 1.0, 1.0, 1.0, 1.0].iter().map(|v| Some(*v)).collect();
        assert_eq!(best_mean(&time, &vals, 3.0), Some(5.0));
        assert_eq!(best_mean(&time, &vals, 30.0), None);
    }
}
