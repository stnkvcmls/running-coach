//! The parts of `app/streams.py` the trends routes use: stream parsing, grade-adjusted speed,
//! mean-maximal and distance-effort curves, aerobic decoupling. Private copy of the finished
//! `rust/streams-rs/src/port.rs` (proven there against the original) without the bridge shims.
//!
//! Python semantics kept: `round(x, n)` is half-to-even on the exact value, `sort` only ever asks
//! `<` (so NaN keys order like CPython's timsort), `min`/`max` keep the first of equal values,
//! NaN comparisons are false and `isinstance(x, (int, float))` is true for bools. An `Err` is
//! the Python exception the original would raise (the callers decide what that means).

use std::cmp::Ordering;

use serde_json::{Map, Value, json};

use super::pyval::round_to;

const STANDARD_DURATIONS: [i64; 16] = [5, 15, 30, 60, 120, 180, 300, 480, 600, 720, 1200, 1800, 2400, 3000, 3600, 5400];
/// `RACE_DISTANCES_M` (app/streams.py:36): Strava's best-effort distances.
pub const RACE_DISTANCES_M: [(&str, f64); 13] = [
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
const FLAT_COST: f64 = 3.6;
const GRADE_CLAMP: f64 = 0.30;
const GRADE_WINDOW_M: f64 = 20.0;
/// Column order of the parsed stream dict.
const COLUMNS: [&str; 6] = ["time", "power", "speed", "hr", "elevation", "distance"];

pub type Col = Vec<Option<f64>>;

// ---- Python value helpers ------------------------------------------------------------------

/// `isinstance(v, (int, float))` and the value as a float; `None` for everything else.
fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

/// Python's `type(v).__name__` for a decoded JSON value.
fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `max(values)` / `min(values)` over floats: the first value no later value beats.
fn pick(values: impl Iterator<Item = f64>, beats: fn(f64, f64) -> bool) -> Option<f64> {
    values.fold(None, |best, x| match best {
        Some(b) if !beats(x, b) => Some(b),
        _ => Some(x),
    })
}

/// `list.sort(key=...)` for float keys. Without NaN any stable sort agrees; with NaN the order
/// depends on the algorithm, so run CPython's `count_run` + binary insertion (exact below 64
/// elements, where timsort does nothing else).
fn py_sort<T>(v: &mut [T], key: impl Fn(&T) -> f64) {
    if v.iter().all(|x| !key(x).is_nan()) {
        v.sort_by(|a, b| key(a).partial_cmp(&key(b)).unwrap_or(Ordering::Equal));
        return;
    }
    let n = v.len();
    if n < 2 {
        return;
    }
    let lt = |a: &T, b: &T| key(a) < key(b);
    let descending = lt(&v[1], &v[0]);
    let mut run = 2;
    while run < n && lt(&v[run], &v[run - 1]) == descending {
        run += 1;
    }
    if descending {
        v[..run].reverse();
    }
    for start in run..n {
        let (mut l, mut r) = (0, start);
        while l < r {
            let p = l + ((r - l) >> 1);
            if lt(&v[start], &v[p]) {
                r = p;
            } else {
                l = p + 1;
            }
        }
        v[l..=start].rotate_right(1);
    }
}

// ---- parse_streams (app/streams.py:91) -------------------------------------------------------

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

/// `idx < len(metrics)` then `metrics[idx]`: `Ok(None)` when the index is out of the row.
fn cell<'a>(metrics: &'a [Value], idx: &Value) -> Result<Option<&'a Value>, String> {
    let len = metrics.len();
    let int = match idx {
        Value::Bool(b) => Some(i64::from(*b)),
        v => v.as_i64(),
    };
    if let Some(i) = int {
        let at = if i >= 0 {
            usize::try_from(i).ok().filter(|&u| u < len)
        } else {
            len.checked_sub(usize::try_from(i.unsigned_abs()).unwrap_or(usize::MAX))
        };
        return match (at, i < i64::try_from(len).unwrap_or(i64::MAX)) {
            (Some(u), _) => Ok(metrics.get(u)),
            (None, true) => Err("IndexError: list index out of range".to_string()),
            (None, false) => Ok(None),
        };
    }
    match num(idx) {
        Some(f) if type_name(idx) == "float" => {
            if f < len as f64 {
                Err("TypeError: list indices must be integers or slices, not float".to_string())
            } else {
                Ok(None)
            }
        }
        Some(_) => Ok(None),
        None => Err(format!("TypeError: '<' not supported between instances of '{}' and 'int'", type_name(idx))),
    }
}

/// The parsed stream columns; the raw cells are kept until a column is read as floats.
pub struct Streams {
    raw: [Vec<Value>; 6],
}

impl Streams {
    pub fn col(&self, name: &str) -> Col {
        let i = COLUMNS.iter().position(|c| *c == name).unwrap_or(0);
        self.raw[i].iter().map(num).collect()
    }
}

/// `_clamp` over a column: out-of-range and non-numeric become `None`, NaN survives.
fn clamp_col(col: &[Value], lo: f64, hi: f64) -> Vec<Value> {
    col.iter()
        .map(|v| match num(v) {
            Some(x) if !(x < lo || x > hi) => json!(x),
            _ => Value::Null,
        })
        .collect()
}

/// `parse_streams` (app/streams.py:91): `Ok(None)` is Python's `None` (no usable stream data).
pub fn parse_streams(details: &Value) -> Result<Option<Streams>, String> {
    let Some(obj) = details.as_object() else {
        return Ok(None);
    };
    let (Some(Value::Array(descriptors)), Some(Value::Array(rows))) =
        (obj.get("metricDescriptors"), obj.get("activityDetailMetrics"))
    else {
        return Ok(None);
    };
    if rows.is_empty() {
        return Ok(None);
    }

    let mut index_to_name: Vec<(Value, &'static str)> = Vec::new();
    let mut timestamp_index: Option<&Value> = None;
    for d in descriptors {
        let Some(d) = d.as_object() else { continue };
        let idx = match d.get("metricsIndex") {
            None | Some(Value::Null) => continue,
            Some(i) => i,
        };
        let key = d.get("key");
        if key == Some(&Value::String("directTimestamp".into())) {
            timestamp_index = Some(idx);
        }
        let name = match key {
            Some(Value::String(s)) => normalize_key(s),
            Some(k) if truthy(k) => {
                return Err(format!("AttributeError: '{}' object has no attribute 'lower'", type_name(k)));
            }
            _ => "",
        };
        if !name.is_empty() && !index_to_name.iter().any(|(_, n)| *n == name) {
            if matches!(type_name(idx), "list" | "dict") {
                return Err(format!("TypeError: unhashable type: '{}'", type_name(idx)));
            }
            match index_to_name.iter_mut().find(|(i, _)| i == idx) {
                Some(slot) => slot.1 = name,
                None => index_to_name.push((idx.clone(), name)),
            }
        }
    }

    let have_time = index_to_name.iter().any(|(_, n)| *n == "time");
    let mut raw: [Vec<Value>; 6] = Default::default();
    for (i, row) in rows.iter().enumerate() {
        let Some(Value::Array(metrics)) = row.as_object().and_then(|r| r.get("metrics")) else {
            continue;
        };
        let mut sample = vec![Value::Null; 6];
        for (idx, name) in &index_to_name {
            if *name == "time" {
                continue;
            }
            if let (Some(v), Some(slot)) = (cell(metrics, idx)?, COLUMNS.iter().position(|c| c == name)) {
                sample[slot] = v.clone();
            }
        }
        if have_time {
            for (idx, _) in index_to_name.iter().filter(|(_, n)| *n == "time") {
                sample[0] = cell(metrics, idx)?.cloned().unwrap_or(Value::Null);
            }
        } else if let Some(v) = timestamp_index.map(|t| cell(metrics, t)).transpose()?.flatten() {
            sample[0] = v.clone();
        } else {
            sample[0] = json!(i as f64);
        }
        for (column, v) in raw.iter_mut().zip(sample) {
            column.push(v);
        }
    }

    // Rebase an epoch-based time axis (ms or s) to elapsed seconds.
    let first_time = pick(raw[0].iter().filter_map(num), |x, b| x < b);
    if let Some(base) = first_time.filter(|m| *m > 1e6) {
        let scale = if base > 1e11 { 1000.0 } else { 1.0 };
        raw[0] = raw[0].iter().map(|t| num(t).map_or(Value::Null, |t| json!((t - base) / scale))).collect();
    }

    raw[1] = clamp_col(&raw[1], 0.0, MAX_POWER_W);
    raw[2] = clamp_col(&raw[2], 0.0, MAX_SPEED_MS);
    raw[3] = clamp_col(&raw[3], MIN_HR, MAX_HR);
    if raw[0].iter().all(|t| num(t).is_none()) {
        return Ok(None);
    }
    Ok(Some(Streams { raw }))
}

// ---- grade-adjusted speed (app/streams.py:180, 195) ---------------------------------------------

fn minetti_factor(grade: f64) -> f64 {
    // `max(-0.3, min(0.3, grade))`: NaN loses both comparisons and lands on the clamp.
    let low = if grade < GRADE_CLAMP { grade } else { GRADE_CLAMP };
    let i = if low > -GRADE_CLAMP { low } else { -GRADE_CLAMP };
    let cost = 155.4 * i.powf(5.0) - 30.4 * i.powf(4.0) - 43.3 * i.powf(3.0) + 46.3 * i.powf(2.0) + 19.5 * i + 3.6;
    let factor = cost / FLAT_COST;
    if factor > 0.1 { factor } else { 0.1 }
}

fn grade_adjusted_speed(speed: &[Option<f64>], elevation: &[Option<f64>], distance: &[Option<f64>]) -> Col {
    let mut out = speed.to_vec();
    if elevation.is_empty() || distance.is_empty() {
        return out;
    }
    let mut valid: Vec<(f64, f64)> = Vec::new();
    let mut ptr: i64 = -1;
    for (i, s) in speed.iter().enumerate() {
        let (Some(Some(ei)), Some(Some(di))) = (elevation.get(i), distance.get(i)) else {
            continue;
        };
        while usize::try_from(ptr + 1).is_ok_and(|p| valid.get(p).is_some_and(|v| di - v.0 >= GRADE_WINDOW_M)) {
            ptr += 1;
        }
        if let (Some(s), Ok(p)) = (s, usize::try_from(ptr))
            && let Some(&(d0, e0)) = valid.get(p)
        {
            let dd = di - d0;
            if dd >= GRADE_WINDOW_M {
                out[i] = Some(s * minetti_factor((ei - e0) / dd));
            }
        }
        valid.push((*di, *ei));
    }
    out
}

// ---- mean-maximal curves (app/streams.py:238, 337) ----------------------------------------------

/// `_best_mean`: best time-weighted mean over any window of at least `duration`.
fn best_mean(time: &[Option<f64>], values: &[Option<f64>], duration: f64) -> Option<f64> {
    let mut pts: Vec<(f64, f64)> = time.iter().zip(values).filter_map(|(t, v)| Some(((*t)?, (*v)?))).collect();
    py_sort(&mut pts, |p| p.0);
    let n = pts.len();
    if n < 2 || pts[n - 1].0 - pts[0].0 < duration {
        return None;
    }
    let mut cum_t = vec![0.0; n];
    let mut cum_vt = vec![0.0; n];
    for i in 1..n {
        let dt = pts[i].0 - pts[i - 1].0;
        let dt = if dt <= 0.0 { 0.0 } else { dt };
        cum_t[i] = cum_t[i - 1] + dt;
        cum_vt[i] = cum_vt[i - 1] + pts[i - 1].1 * dt;
    }
    let mut best: Option<f64> = None;
    let mut j = 0;
    for i in 0..n {
        j = j.max(i);
        while j < n && cum_t[j] - cum_t[i] < duration {
            j += 1;
        }
        if j >= n {
            break;
        }
        let window_t = cum_t[j] - cum_t[i];
        if window_t <= 0.0 {
            continue;
        }
        let mean = (cum_vt[j] - cum_vt[i]) / window_t;
        if best.is_none_or(|b| mean > b) {
            best = Some(mean);
        }
    }
    best
}

/// `mean_max_curve`: `{duration: round(best, 2)}` in duration order.
fn curve(time: &[Option<f64>], values: &[Option<f64>]) -> Vec<(i64, f64)> {
    STANDARD_DURATIONS
        .iter()
        .filter_map(|&d| best_mean(time, values, d as f64).map(|b| (d, round_to(b, 2))))
        .collect()
}

/// The curve with `str(duration)` keys, as stored in `mean_max_json`.
fn str_dict(c: &[(i64, f64)]) -> Value {
    Value::Object(c.iter().map(|(k, v)| (k.to_string(), json!(v))).collect())
}

// ---- distance efforts (app/streams.py:355, 411) -------------------------------------------------

fn is_treadmill(activity_type: Option<&str>) -> bool {
    activity_type.is_some_and(|a| a.to_lowercase().contains("treadmill"))
}

/// Fastest time to cover `target_m` anywhere in the stream, interpolated between samples.
fn best_time_for_distance(time: &[Option<f64>], distance: &[Option<f64>], target_m: f64) -> Option<f64> {
    let mut pts: Vec<(f64, f64)> = time.iter().zip(distance).filter_map(|(t, d)| Some(((*t)?, (*d)?))).collect();
    py_sort(&mut pts, |p| p.0);
    // Drop samples where cumulative distance regressed.
    let mut cleaned: Vec<(f64, f64)> = Vec::new();
    let mut running_max: Option<f64> = None;
    for &(t, d) in &pts {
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
        j = j.max(i);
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
        let ((t0, d0), (t1, d1)) = (cleaned[j - 1], cleaned[j]);
        let t_at_target = if d1 == d0 { t1 } else { t0 + (target_dist - d0) / (d1 - d0) * (t1 - t0) };
        let elapsed = t_at_target - cleaned[i].0;
        if elapsed > 0.0 && best.is_none_or(|b| elapsed < b) {
            best = Some(elapsed);
        }
    }
    best
}

fn distance_efforts(time: &[Option<f64>], distance: &[Option<f64>], activity_type: Option<&str>) -> Value {
    let mut out = Map::new();
    if is_treadmill(activity_type) {
        return Value::Object(out);
    }
    for (label, target_m) in RACE_DISTANCES_M {
        if let Some(best) = best_time_for_distance(time, distance, target_m) {
            out.insert(label.to_string(), json!(round_to(best, 1)));
        }
    }
    Value::Object(out)
}

/// `round(max(times) - min(times), 1)`: an int when every time is an int, as in Python.
fn duration_of(time: &[Value]) -> Value {
    let ext = |beats: fn(f64, f64) -> bool| {
        time.iter().filter_map(|t| num(t).map(|x| (x, t))).fold(None, |best: Option<(f64, &Value)>, (x, t)| match best {
            Some((b, _)) if !beats(x, b) => best,
            _ => Some((x, t)),
        })
    };
    let (Some((hi, hv)), Some((lo, lv))) = (ext(|x, b| x > b), ext(|x, b| x < b)) else {
        return json!(0.0);
    };
    let int_of = |v: &Value| match v {
        Value::Bool(b) => Some(i64::from(*b)),
        v => v.as_i64(),
    };
    match (int_of(hv), int_of(lv)) {
        (Some(a), Some(b)) if a.checked_sub(b).is_some() => json!(a - b),
        _ => json!(round_to(hi - lo, 1)),
    }
}

/// `compute_curves_from_details` (app/streams.py:432): the `mean_max_json` document for one
/// activity, or `None` when the streams cannot be parsed.
pub fn compute_curves_from_details(details: &Value, activity_type: Option<&str>) -> Result<Option<Value>, String> {
    let Some(streams) = parse_streams(details)? else {
        return Ok(None);
    };
    let time = streams.col("time");
    let gap = grade_adjusted_speed(&streams.col("speed"), &streams.col("elevation"), &streams.col("distance"));
    let power = curve(&time, &streams.col("power"));
    let speed = curve(&time, &streams.col("speed"));
    let gap_speed = curve(&time, &gap);
    let hr = curve(&time, &streams.col("hr"));

    let mut result = Map::new();
    result.insert("power".into(), str_dict(&power));
    result.insert("speed".into(), str_dict(&speed));
    result.insert("gap_speed".into(), str_dict(&gap_speed));
    result.insert("hr".into(), str_dict(&hr));
    result.insert("is_treadmill".into(), Value::Bool(is_treadmill(activity_type)));
    result.insert("distance_efforts".into(), distance_efforts(&time, &streams.col("distance"), activity_type));
    result.insert("duration".into(), duration_of(&streams.raw[0]));
    if power.is_empty() && gap_speed.is_empty() && speed.is_empty() {
        return Ok(None);
    }
    Ok(Some(Value::Object(result)))
}

// ---- aerobic metrics (app/streams.py:497, 586) --------------------------------------------------

/// Time-weighted mean pace proxy and HR over consecutive samples of `(t, v, hr)`.
fn half_means(subset: &[(f64, f64, f64)]) -> Option<(f64, f64)> {
    if subset.len() < 2 {
        return None;
    }
    let (mut sum_vdt, mut sum_hdt, mut sum_dt) = (0.0, 0.0, 0.0);
    for w in subset.windows(2) {
        let dt = w[1].0 - w[0].0;
        if dt <= 0.0 {
            continue;
        }
        sum_vdt += w[0].1 * dt;
        sum_hdt += w[0].2 * dt;
        sum_dt += dt;
    }
    if sum_dt <= 0.0 {
        return None;
    }
    Some((sum_vdt / sum_dt, sum_hdt / sum_dt))
}

/// `compute_aerobic_metrics_from_details`: `(decoupling_pct, efficiency_factor)`.
pub fn aerobic_metrics_from_details(details: &Value) -> Result<(Option<f64>, Option<f64>), String> {
    let Some(streams) = parse_streams(details)? else {
        return Ok((None, None));
    };
    let time = streams.col("time");
    let hr = streams.col("hr");
    let speed = streams.col("speed");
    let gap = grade_adjusted_speed(&speed, &streams.col("elevation"), &streams.col("distance"));

    let mut pts: Vec<(f64, f64, f64)> = Vec::new();
    for (((t, s), g), h) in time.iter().zip(&speed).zip(&gap).zip(&hr) {
        let (Some(t), Some(h)) = (t, h) else { continue };
        if *h <= 0.0 {
            continue;
        }
        let positive = |x: &Option<f64>| x.filter(|x| *x > 0.0);
        if let Some(v) = positive(g).or_else(|| positive(s)) {
            pts.push((*t, v, *h));
        }
    }
    if pts.len() < 20 {
        return Ok((None, None));
    }
    py_sort(&mut pts, |p| p.0);
    let t0 = pts[0].0;
    let total_duration = pts[pts.len() - 1].0 - t0;
    if total_duration < 600.0 {
        return Ok((None, None));
    }
    let mid = t0 + total_duration / 2.0;
    let first: Vec<_> = pts.iter().copied().filter(|p| p.0 <= mid).collect();
    let second: Vec<_> = pts.iter().copied().filter(|p| p.0 > mid).collect();
    let (Some(f), Some(s)) = (half_means(&first), half_means(&second)) else {
        return Ok((None, None));
    };
    if f.1 <= 0.0 || s.1 <= 0.0 {
        return Ok((None, None));
    }
    let first_ratio = f.0 / f.1;
    let second_ratio = s.0 / s.1;
    let decoupling =
        (first_ratio > 0.0 || first_ratio.is_nan()).then(|| round_to((first_ratio - second_ratio) / first_ratio * 100.0, 2));
    let ef = half_means(&pts).filter(|m| m.1 > 0.0 || m.1.is_nan()).map(|m| round_to(m.0 / m.1, 6));
    Ok((decoupling, ef))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some(v: &[f64]) -> Col {
        v.iter().map(|x| Some(*x)).collect()
    }

    #[test]
    fn minetti_clamps_and_survives_nan() {
        assert_eq!(minetti_factor(0.0), 1.0);
        assert_eq!(minetti_factor(f64::NAN), minetti_factor(0.3));
        assert_eq!(minetti_factor(-5.0), minetti_factor(-0.3));
    }

    #[test]
    fn best_mean_finds_the_hot_window() {
        let t = some(&[0.0, 1.0, 2.0, 3.0, 4.0]);
        let v = some(&[1.0, 1.0, 5.0, 5.0, 1.0]);
        assert_eq!(best_mean(&t, &v, 2.0), Some(5.0));
        assert_eq!(best_mean(&t, &v, 10.0), None);
    }

    #[test]
    fn distance_effort_interpolates() {
        let t = some(&[0.0, 10.0, 20.0]);
        let d = some(&[0.0, 500.0, 1000.0]);
        assert_eq!(best_time_for_distance(&t, &d, 1000.0), Some(20.0));
        assert_eq!(best_time_for_distance(&t, &d, 2000.0), None);
        assert!(is_treadmill(Some("Treadmill Running")));
    }

    #[test]
    fn sort_with_nan_follows_timsort() {
        let mut v = vec![3.0, f64::NAN, 1.0];
        py_sort(&mut v, |x| *x);
        assert_eq!(v[0], 3.0);
        assert!(v[1].is_nan() && v[2] == 1.0);
    }

    #[test]
    fn parse_rebases_epoch_ms_and_clamps() {
        let details = json!({
            "metricDescriptors": [
                {"metricsIndex": 0, "key": "directTimestamp"},
                {"metricsIndex": 1, "key": "directPower"},
            ],
            "activityDetailMetrics": [
                {"metrics": [1_700_000_000_000_i64, 200]},
                {"metrics": [1_700_000_001_000_i64, 9999]},
            ],
        });
        let s = parse_streams(&details).ok().flatten().map(|s| (s.col("time"), s.col("power")));
        assert_eq!(s, Some((some(&[0.0, 1.0]), vec![Some(200.0), None])));
        assert!(parse_streams(&json!([])).ok().flatten().is_none());
    }

    #[test]
    fn duration_keeps_int_type() {
        assert_eq!(duration_of(&[json!(0), json!(59)]), json!(59));
        assert_eq!(duration_of(&[json!(0.0), json!(59.04)]), json!(59.0));
        assert_eq!(duration_of(&[]), json!(0.0));
    }

    #[test]
    fn steady_run_has_small_decoupling_and_a_curve() {
        // 40 minutes at 3 m/s and 150 bpm, one sample per 30 s: no drift at all.
        let rows: Vec<Value> = (0..80).map(|i| json!({"metrics": [i * 30, 3.0, 150.0]})).collect();
        let details = json!({
            "metricDescriptors": [
                {"metricsIndex": 0, "key": "sumElapsedDuration"},
                {"metricsIndex": 1, "key": "directSpeed"},
                {"metricsIndex": 2, "key": "directHeartRate"},
            ],
            "activityDetailMetrics": rows,
        });
        assert_eq!(aerobic_metrics_from_details(&details), Ok((Some(0.0), Some(0.02))));
        let curves = compute_curves_from_details(&details, Some("running")).ok().flatten();
        assert_eq!(curves.as_ref().and_then(|c| c["speed"]["1200"].as_f64()), Some(3.0));
        assert_eq!(curves.as_ref().map(|c| c["is_treadmill"].clone()), Some(json!(false)));
    }
}
