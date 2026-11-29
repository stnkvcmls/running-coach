//! The Rust port of `app/streams.py`.
//!
//! Python semantics kept here: `round(x, n)` is half-to-even on the exact binary value, `sort`
//! only ever asks `<` (so NaN keys order like CPython's timsort), `min`/`max` keep the first of
//! equal-or-incomparable values, NaN comparisons are false, and `isinstance(x, (int, float))`
//! is true for bools. The `backfill_*` functions take a DB session and stay in Python.

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};
use std::cmp::Ordering;

const STANDARD_DURATIONS: [i64; 16] = [
    5, 15, 30, 60, 120, 180, 300, 480, 600, 720, 1200, 1800, 2400, 3000, 3600, 5400,
];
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
const FLAT_COST: f64 = 3.6;
const GRADE_CLAMP: f64 = 0.30;
const GRADE_WINDOW_M: f64 = 20.0;
/// Column order of the parsed stream dict.
const COLUMNS: [&str; 6] = ["time", "power", "speed", "hr", "elevation", "distance"];

type Col = Vec<Option<f64>>;

// ---- Python value helpers -------------------------------------------------------------------

/// A float as the JSON the bridge decodes back to a Python float (NaN, inf and -0 are markers).
fn fnum(x: f64) -> Value {
    if x.is_nan() {
        json!({"$num": "NaN"})
    } else if x.is_infinite() {
        json!({"$num": if x > 0.0 { "Infinity" } else { "-Infinity" }}) // recorded-literal: the bridge's marker text for non-finite floats
    } else if x == 0.0 && x.is_sign_negative() {
        json!({"$num": "-0"})
    } else {
        json!(x)
    }
}

fn opt(x: Option<f64>) -> Value {
    x.map_or(Value::Null, fnum)
}

/// `isinstance(v, (int, float))` and the value as a float; `None` for everything else.
fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::Object(o) if o.len() == 1 => match (o.get("$num"), o.get("$int")) {
            (Some(Value::String(s)), _) => Some(match s.as_str() {
                "Infinity" => f64::INFINITY,      // recorded-literal: bridge marker text
                "-Infinity" => f64::NEG_INFINITY, // recorded-literal: bridge marker text
                "-0" => -0.0,
                _ => f64::NAN,
            }),
            (_, Some(Value::String(s))) => s.parse::<f64>().ok(),
            _ => None,
        },
        _ => None,
    }
}

/// Python's `type(v).__name__` for a decoded argument.
fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(o) if o.len() == 1 => match o.keys().next().map(String::as_str) {
            Some("$num") => "float",
            Some("$int") => "int",
            Some("$tuple") => "tuple",
            Some("$set") => "set",
            Some("$bytes") => "bytes",
            _ => "dict",
        },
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

/// `round(x, digits)`: correctly rounded, ties to even (Rust's exact formatting does the same).
fn round_to(x: f64, digits: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{x:.digits$}").parse::<f64>().unwrap_or(x)
}

/// `max(values)` / `min(values)` over floats: the first value no later value beats.
fn pick(values: impl Iterator<Item = f64>, beats: fn(f64, f64) -> bool) -> Option<f64> {
    values.fold(None, |best, x| match best {
        Some(b) if !beats(x, b) => Some(b),
        _ => Some(x),
    })
}

/// `list.sort(key=...)` for float keys. Without NaN any stable sort agrees; with NaN the
/// order depends on the algorithm, so run CPython's `count_run` + binary insertion (exact
/// below 64 elements, which is where timsort does nothing else).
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

// ---- parse_streams --------------------------------------------------------------------------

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
        Some(f)
            if matches!(idx, Value::Number(_) | Value::Object(_)) && type_name(idx) == "float" =>
        {
            if f < len as f64 {
                Err("TypeError: list indices must be integers or slices, not float".to_string())
            } else {
                Ok(None)
            }
        }
        Some(_) => Ok(None), // a huge int: never below `len`
        None => Err(format!(
            "TypeError: '<' not supported between instances of '{}' and 'int'",
            type_name(idx)
        )),
    }
}

/// The parsed stream columns; `time`, `elevation` and `distance` keep the raw cells.
struct Streams {
    raw: [Vec<Value>; 6],
}

impl Streams {
    fn col(&self, name: &str) -> Col {
        let i = COLUMNS.iter().position(|c| *c == name).unwrap_or(0);
        self.raw[i].iter().map(num).collect()
    }

    fn to_value(&self) -> Value {
        Value::Object(
            COLUMNS
                .iter()
                .zip(&self.raw)
                .map(|(k, v)| ((*k).to_string(), Value::Array(v.clone())))
                .collect(),
        )
    }
}

/// `_clamp` over a column: out-of-range and non-numeric become `None`, NaN survives.
fn clamp_col(col: &[Value], lo: f64, hi: f64) -> Vec<Value> {
    col.iter()
        .map(|v| match num(v) {
            Some(x) if !(x < lo || x > hi) => fnum(x),
            _ => Value::Null,
        })
        .collect()
}

fn parse(details: &Value) -> Result<Option<Streams>, String> {
    let Some(obj) = details.as_object() else {
        return Ok(None);
    };
    let (Some(Value::Array(descriptors)), Some(Value::Array(rows))) = (
        obj.get("metricDescriptors"),
        obj.get("activityDetailMetrics"),
    ) else {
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
                return Err(format!(
                    "AttributeError: '{}' object has no attribute 'lower'",
                    type_name(k)
                ));
            }
            _ => "",
        };
        if !name.is_empty() && !index_to_name.iter().any(|(_, n)| *n == name) {
            if matches!(type_name(idx), "list" | "dict" | "set") {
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
            if let (Some(v), Some(slot)) =
                (cell(metrics, idx)?, COLUMNS.iter().position(|c| c == name))
            {
                sample[slot] = v.clone();
            }
        }
        if have_time {
            for (idx, _) in index_to_name.iter().filter(|(_, n)| *n == "time") {
                sample[0] = cell(metrics, idx)?.cloned().unwrap_or(Value::Null);
            }
        } else if let Some(v) = timestamp_index
            .map(|t| cell(metrics, t))
            .transpose()?
            .flatten()
        {
            sample[0] = v.clone();
        } else {
            sample[0] = fnum(i as f64);
        }
        for (column, v) in raw.iter_mut().zip(sample) {
            column.push(v);
        }
    }

    // Rebase an epoch-based time axis (ms or s) to elapsed seconds.
    let first_time = pick(raw[0].iter().filter_map(num), |x, b| x < b);
    if let Some(base) = first_time.filter(|m| *m > 1e6) {
        let scale = if base > 1e11 { 1000.0 } else { 1.0 };
        raw[0] = raw[0]
            .iter()
            .map(|t| num(t).map_or(Value::Null, |t| fnum((t - base) / scale)))
            .collect();
    }

    raw[1] = clamp_col(&raw[1], 0.0, MAX_POWER_W);
    raw[2] = clamp_col(&raw[2], 0.0, MAX_SPEED_MS);
    raw[3] = clamp_col(&raw[3], MIN_HR, MAX_HR);
    if raw[0].iter().all(|t| num(t).is_none()) {
        return Ok(None);
    }
    Ok(Some(Streams { raw }))
}

/// Port of `parse_streams` (`app/streams.py:91`).
pub fn parse_streams(
    details: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    let Some(details) = details else {
        return Ok(None);
    };
    Ok(parse(&details)?.map(|s| s.to_value()))
}

// ---- grade-adjusted speed -------------------------------------------------------------------

/// Port of `minetti_factor` (`app/streams.py:180`).
pub fn minetti_factor(grade: f64) -> Result<f64, String> {
    // `max(-0.3, min(0.3, grade))`: NaN loses both comparisons and lands on the clamp.
    let low = if grade < GRADE_CLAMP {
        grade
    } else {
        GRADE_CLAMP
    };
    let i = if low > -GRADE_CLAMP {
        low
    } else {
        -GRADE_CLAMP
    };
    let cost = 155.4 * i.powf(5.0) - 30.4 * i.powf(4.0) - 43.3 * i.powf(3.0)
        + 46.3 * i.powf(2.0)
        + 19.5 * i
        + 3.6;
    let factor = cost / FLAT_COST;
    Ok(if factor > 0.1 { factor } else { 0.1 })
}

/// Port of `grade_adjusted_speed` (`app/streams.py:195`).
pub fn grade_adjusted_speed(
    speed: Vec<Option<f64>>,
    elevation: Vec<Option<f64>>,
    distance: Vec<Option<f64>>,
) -> Result<Vec<Option<f64>>, String> {
    let mut out = speed.clone();
    if elevation.is_empty() || distance.is_empty() {
        return Ok(out);
    }
    let mut valid: Vec<(f64, f64)> = Vec::new();
    let mut ptr: i64 = -1;
    for (i, s) in speed.iter().enumerate() {
        let (Some(Some(ei)), Some(Some(di))) = (elevation.get(i), distance.get(i)) else {
            continue;
        };
        while usize::try_from(ptr + 1)
            .is_ok_and(|p| valid.get(p).is_some_and(|v| di - v.0 >= GRADE_WINDOW_M))
        {
            ptr += 1;
        }
        if let (Some(s), Ok(p)) = (s, usize::try_from(ptr))
            && let Some(&(d0, e0)) = valid.get(p)
        {
            let dd = di - d0;
            if dd >= GRADE_WINDOW_M {
                out[i] = Some(s * minetti_factor((ei - e0) / dd)?);
            }
        }
        valid.push((*di, *ei));
    }
    Ok(out)
}

// ---- mean-maximal curves --------------------------------------------------------------------

/// `_best_mean_with_position`: best time-weighted mean over any window of at least `duration`,
/// with the start time of that window. `_best_mean` is its first element.
fn best_mean_with_position(
    time: &[Option<f64>],
    values: &[Option<f64>],
    duration: f64,
) -> Option<(f64, f64)> {
    let mut pts: Vec<(f64, f64)> = time
        .iter()
        .zip(values)
        .filter_map(|(t, v)| Some(((*t)?, (*v)?)))
        .collect();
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
    let mut best: Option<(f64, f64)> = None;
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
        if best.is_none_or(|(b, _)| mean > b) {
            best = Some((mean, pts[i].0));
        }
    }
    best
}

fn best_mean(time: &[Option<f64>], values: &[Option<f64>], duration: f64) -> Option<f64> {
    best_mean_with_position(time, values, duration).map(|b| b.0)
}

/// `{d: round(best, 2)}` in insertion order; a repeated duration keeps its first position.
fn curve(
    time: &[Option<f64>],
    values: &[Option<f64>],
    durations: Option<&[i64]>,
) -> Vec<(i64, f64)> {
    let mut out: Vec<(i64, f64)> = Vec::new();
    for &d in durations.unwrap_or(&STANDARD_DURATIONS) {
        if let Some(best) = best_mean(time, values, d as f64) {
            let v = round_to(best, 2);
            match out.iter_mut().find(|(k, _)| *k == d) {
                Some(slot) => slot.1 = v,
                None => out.push((d, v)),
            }
        }
    }
    out
}

/// An int-keyed Python dict as the bridge's `$dict` marker (`{}` when empty).
fn int_dict(c: &[(i64, f64)]) -> Value {
    if c.is_empty() {
        return json!({});
    }
    json!({"$dict": c.iter().map(|(k, v)| json!([k, fnum(*v)])).collect::<Vec<_>>()})
}

/// The same curve with `str(duration)` keys, as stored in `mean_max_json`.
fn str_dict(c: &[(i64, f64)]) -> Value {
    Value::Object(c.iter().map(|(k, v)| (k.to_string(), fnum(*v))).collect())
}

/// The optional `durations` list (`None` means `STANDARD_DURATIONS`). It travels as a JSON
/// value because the generated binding cannot take an `Option<Vec<i64>>` default.
fn durations_arg(durations: Option<Value>) -> Result<Option<Vec<i64>>, String> {
    let Some(v) = durations.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let Value::Array(items) = &v else {
        return Err(format!(
            "TypeError: '{}' object is not iterable",
            type_name(&v)
        ));
    };
    items
        .iter()
        .map(|d| match d {
            Value::Bool(b) => Ok(i64::from(*b)),
            d => d
                .as_i64()
                .ok_or_else(|| format!("TypeError: unsupported duration type {}", type_name(d))),
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

/// Port of `mean_max_curve` (`app/streams.py:337`).
///
/// `durations` defaults to `STANDARD_DURATIONS` in the source.
pub fn mean_max_curve(
    time: Vec<Option<f64>>,
    values: Vec<Option<f64>>,
    durations: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    Ok(int_dict(&curve(
        &time,
        &values,
        durations_arg(durations)?.as_deref(),
    )))
}

// ---- distance efforts -----------------------------------------------------------------------

fn is_treadmill(activity_type: Option<&str>) -> bool {
    activity_type.is_some_and(|a| a.to_lowercase().contains("treadmill"))
}

/// Fastest time to cover `target_m` anywhere in the stream, interpolated between samples.
fn best_time_for_distance(
    time: &[Option<f64>],
    distance: &[Option<f64>],
    target_m: f64,
) -> Option<f64> {
    let mut pts: Vec<(f64, f64)> = time
        .iter()
        .zip(distance)
        .filter_map(|(t, d)| Some(((*t)?, (*d)?)))
        .collect();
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
        let t_at_target = if d1 == d0 {
            t1
        } else {
            t0 + (target_dist - d0) / (d1 - d0) * (t1 - t0)
        };
        let elapsed = t_at_target - cleaned[i].0;
        if elapsed > 0.0 && best.is_none_or(|b| elapsed < b) {
            best = Some(elapsed);
        }
    }
    best
}

fn distance_efforts(
    time: &[Option<f64>],
    distance: &[Option<f64>],
    activity_type: Option<&str>,
) -> Value {
    let mut out = Map::new();
    if is_treadmill(activity_type) {
        return Value::Object(out);
    }
    for (label, target_m) in RACE_DISTANCES_M {
        if let Some(best) = best_time_for_distance(time, distance, target_m) {
            out.insert(label.to_string(), fnum(round_to(best, 1)));
        }
    }
    Value::Object(out)
}

/// `streams.get(key, [])` as a float column: a missing key is empty, `streams` must be a dict.
fn stream_col(streams: &Value, key: &str) -> Result<Col, String> {
    let Some(obj) = streams.as_object() else {
        return Err(format!(
            "AttributeError: '{}' object has no attribute 'get'",
            type_name(streams)
        ));
    };
    match obj.get(key) {
        None => Ok(Vec::new()),
        Some(Value::Array(a)) => Ok(a.iter().map(num).collect()),
        Some(other) => Err(format!(
            "TypeError: '{}' object is not iterable",
            type_name(other)
        )),
    }
}

/// Port of `compute_distance_efforts` (`app/streams.py:411`).
///
/// `activity_type` defaults to `None` in the source.
pub fn compute_distance_efforts(
    streams: serde_json::Value,
    activity_type: Option<String>,
) -> Result<serde_json::Value, String> {
    if is_treadmill(activity_type.as_deref()) {
        return Ok(json!({}));
    }
    let time = stream_col(&streams, "time")?;
    let distance = stream_col(&streams, "distance")?;
    Ok(distance_efforts(&time, &distance, activity_type.as_deref()))
}

// ---- curves from details --------------------------------------------------------------------

/// `round(max(times) - min(times), 1)`: an int when every time is an int, as in Python.
fn duration_of(time: &[Value]) -> Value {
    let ext = |beats: fn(f64, f64) -> bool| {
        time.iter().filter_map(|t| num(t).map(|x| (x, t))).fold(
            None,
            |best: Option<(f64, &Value)>, (x, t)| match best {
                Some((b, _)) if !beats(x, b) => best,
                _ => Some((x, t)),
            },
        )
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
        _ => fnum(round_to(hi - lo, 1)),
    }
}

/// Port of `compute_curves_from_details` (`app/streams.py:432`).
///
/// `activity_type` defaults to `None` in the source.
pub fn compute_curves_from_details(
    details: Option<serde_json::Value>,
    activity_type: Option<String>,
) -> Result<Option<serde_json::Value>, String> {
    let Some(details) = details else {
        return Ok(None);
    };
    let Some(streams) = parse(&details)? else {
        return Ok(None);
    };
    let time = streams.col("time");
    let gap = grade_adjusted_speed(
        streams.col("speed"),
        streams.col("elevation"),
        streams.col("distance"),
    )?;
    let power = curve(&time, &streams.col("power"), None);
    let speed = curve(&time, &streams.col("speed"), None);
    let gap_speed = curve(&time, &gap, None);
    let hr = curve(&time, &streams.col("hr"), None);

    let mut result = Map::new();
    result.insert("power".into(), str_dict(&power));
    result.insert("speed".into(), str_dict(&speed));
    result.insert("gap_speed".into(), str_dict(&gap_speed));
    result.insert("hr".into(), str_dict(&hr));
    result.insert(
        "is_treadmill".into(),
        Value::Bool(is_treadmill(activity_type.as_deref())),
    );
    result.insert(
        "distance_efforts".into(),
        distance_efforts(&time, &streams.col("distance"), activity_type.as_deref()),
    );
    result.insert("duration".into(), duration_of(&streams.raw[0]));
    if power.is_empty() && gap_speed.is_empty() && speed.is_empty() {
        return Ok(None);
    }
    Ok(Some(Value::Object(result)))
}

// ---- early / late curves --------------------------------------------------------------------

/// The four channel curves over `[from, to)` of every column, as `{channel: {dur: value}}`.
fn window_curves(
    streams: &Value,
    from: usize,
    to: Option<usize>,
    durations: Option<&[i64]>,
) -> Result<Value, String> {
    let cut = |key: &str| -> Result<Col, String> {
        let col = stream_col(streams, key)?;
        let end = to.unwrap_or(col.len()).min(col.len());
        Ok(col.get(from..end).unwrap_or_default().to_vec())
    };
    let time = cut("time")?;
    let power = cut("power")?;
    let speed = cut("speed")?;
    let elevation = cut("elevation")?;
    let distance = cut("distance")?;
    let hr = cut("hr")?;
    let gap = grade_adjusted_speed(speed.clone(), elevation, distance)?;
    let mut out = Map::new();
    for (name, values) in [
        ("power", &power),
        ("speed", &speed),
        ("gap_speed", &gap),
        ("hr", &hr),
    ] {
        out.insert(name.into(), int_dict(&curve(&time, values, durations)));
    }
    Ok(Value::Object(out))
}

/// Index of the first sample at or past `fatigue_offset_sec`.
fn offset_index(streams: &Value, fatigue_offset_sec: f64) -> Result<Option<usize>, String> {
    let time = stream_col(streams, "time")?;
    Ok(time
        .iter()
        .position(|t| t.is_some_and(|t| t >= fatigue_offset_sec)))
}

/// Port of `compute_early_mean_max_curve` (`app/streams.py:465`).
///
/// `durations` defaults to `STANDARD_DURATIONS` in the source.
pub fn compute_early_mean_max_curve(
    streams: serde_json::Value,
    fatigue_offset_sec: f64,
    durations: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let len = stream_col(&streams, "time")?.len();
    let end = offset_index(&streams, fatigue_offset_sec)?.unwrap_or(len);
    window_curves(&streams, 0, Some(end), durations_arg(durations)?.as_deref())
}

/// Port of `compute_late_mean_max_curve` (`app/streams.py:596`).
///
/// `durations` defaults to `STANDARD_DURATIONS` in the source.
pub fn compute_late_mean_max_curve(
    streams: serde_json::Value,
    fatigue_offset_sec: f64,
    durations: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    match offset_index(&streams, fatigue_offset_sec)? {
        None => Ok(json!({})),
        Some(start) => window_curves(&streams, start, None, durations_arg(durations)?.as_deref()),
    }
}

// ---- aerobic metrics ------------------------------------------------------------------------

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

fn aerobic(
    time: &[Option<f64>],
    hr: &[Option<f64>],
    speed: &Col,
    gap: &Col,
) -> (Option<f64>, Option<f64>) {
    let mut pts: Vec<(f64, f64, f64)> = Vec::new();
    for (((t, s), g), h) in time.iter().zip(speed).zip(gap).zip(hr) {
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
        return (None, None);
    }
    py_sort(&mut pts, |p| p.0);
    let t0 = pts[0].0;
    let total_duration = pts[pts.len() - 1].0 - t0;
    if total_duration < 600.0 {
        return (None, None);
    }
    let mid = t0 + total_duration / 2.0;
    let first: Vec<_> = pts.iter().copied().filter(|p| p.0 <= mid).collect();
    let second: Vec<_> = pts.iter().copied().filter(|p| p.0 > mid).collect();
    let (Some(f), Some(s)) = (half_means(&first), half_means(&second)) else {
        return (None, None);
    };
    if f.1 <= 0.0 || s.1 <= 0.0 {
        return (None, None);
    }
    let first_ratio = f.0 / f.1;
    let second_ratio = s.0 / s.1;
    let decoupling = (first_ratio > 0.0 || first_ratio.is_nan())
        .then(|| round_to((first_ratio - second_ratio) / first_ratio * 100.0, 2));
    let ef = half_means(&pts)
        .filter(|m| m.1 > 0.0 || m.1.is_nan())
        .map(|m| round_to(m.0 / m.1, 6));
    (decoupling, ef)
}

/// Port of `compute_aerobic_metrics` (`app/streams.py:497`).
pub fn compute_aerobic_metrics(streams: serde_json::Value) -> Result<serde_json::Value, String> {
    let time = stream_col(&streams, "time")?;
    let hr = stream_col(&streams, "hr")?;
    let speed = stream_col(&streams, "speed")?;
    let elevation = stream_col(&streams, "elevation")?;
    let distance = stream_col(&streams, "distance")?;
    let gap = grade_adjusted_speed(speed.clone(), elevation, distance)?;
    let (decoupling, ef) = aerobic(&time, &hr, &speed, &gap);
    Ok(json!({"$tuple": [opt(decoupling), opt(ef)]}))
}

/// Port of `compute_aerobic_metrics_from_details` (`app/streams.py:586`).
pub fn compute_aerobic_metrics_from_details(
    details: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let parsed = match details {
        Some(d) => parse(&d)?,
        None => None,
    };
    match parsed {
        Some(s) => compute_aerobic_metrics(s.to_value()),
        None => Ok(json!({"$tuple": [null, null]})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some(v: &[f64]) -> Col {
        v.iter().map(|x| Some(*x)).collect()
    }

    #[test]
    fn rounding_is_half_to_even() {
        assert_eq!(round_to(0.125, 2), 0.12);
        assert_eq!(round_to(0.375, 2), 0.38);
        assert_eq!(round_to(2.675, 2), 2.67); // the binary value is below the tie
        assert!(round_to(f64::NAN, 2).is_nan());
    }

    #[test]
    fn minetti_clamps_and_survives_nan() {
        assert_eq!(minetti_factor(0.0), Ok(1.0));
        assert_eq!(minetti_factor(f64::NAN), minetti_factor(0.3));
        assert_eq!(minetti_factor(-5.0), minetti_factor(-0.3));
    }

    #[test]
    fn normalize_key_maps_garmin_names() {
        assert_eq!(normalize_key("sumElapsedDuration"), "time");
        assert_eq!(normalize_key("directTimestamp"), "time");
        assert_eq!(normalize_key("directHeartRate"), "hr");
        assert_eq!(normalize_key("sumDistance"), "distance");
        assert_eq!(normalize_key("cadence"), "");
    }

    #[test]
    fn best_mean_finds_the_hot_window() {
        let t = some(&[0.0, 1.0, 2.0, 3.0, 4.0]);
        let v = some(&[1.0, 1.0, 5.0, 5.0, 1.0]);
        // Each interval's value is attributed to its start: [2,4) averages 5.
        assert_eq!(best_mean_with_position(&t, &v, 2.0), Some((5.0, 2.0)));
        assert_eq!(best_mean(&t, &v, 10.0), None);
    }

    #[test]
    fn mean_max_curve_drops_empty_and_dedupes() {
        let t = some(&[0.0, 1.0, 2.0]);
        let v = some(&[2.0, 2.0, 2.0]);
        let c = curve(&t, &v, Some(&[1, 5, 1]));
        assert_eq!(c, vec![(1, 2.0)]);
        assert_eq!(int_dict(&[]), json!({}));
    }

    #[test]
    fn sort_with_nan_follows_timsort() {
        // count_run sees 3 > NaN as not-descending, then binary insertion places 1.
        let mut v = vec![3.0, f64::NAN, 1.0];
        py_sort(&mut v, |x| *x);
        assert_eq!(v[0], 3.0);
        assert!(v[1].is_nan() && v[2] == 1.0);
        let mut w = vec![3.0, 1.0, 2.0];
        py_sort(&mut w, |x| *x);
        assert_eq!(w, vec![1.0, 2.0, 3.0]);
    }

    #[test]
    fn distance_effort_interpolates() {
        let t = some(&[0.0, 10.0, 20.0]);
        let d = some(&[0.0, 500.0, 1000.0]);
        assert_eq!(best_time_for_distance(&t, &d, 1000.0), Some(20.0));
        assert_eq!(best_time_for_distance(&t, &d, 2000.0), None);
        assert!(is_treadmill(Some("Treadmill Running")));
        assert!(!is_treadmill(Some("")));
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
        let out = parse_streams(Some(details)).unwrap().unwrap();
        assert_eq!(out["time"], json!([0.0, 1.0]));
        assert_eq!(out["power"], json!([200.0, null]));
        assert_eq!(parse_streams(Some(json!([]))), Ok(None));
    }

    #[test]
    fn non_dict_streams_raise_attribute_error() {
        assert_eq!(
            compute_distance_efforts(json!([1]), None),
            Err("AttributeError: 'list' object has no attribute 'get'".to_string())
        );
        // A treadmill activity returns before the streams are touched.
        assert_eq!(
            compute_distance_efforts(json!(5), Some("treadmill".into())),
            Ok(json!({}))
        );
    }

    #[test]
    fn late_curve_is_empty_when_offset_unreached() {
        let s = json!({"time": [0, 1, 2], "power": [1.0, 2.0, 3.0]});
        assert_eq!(compute_late_mean_max_curve(s, 100.0, None), Ok(json!({})));
    }

    #[test]
    fn duration_keeps_int_type() {
        assert_eq!(duration_of(&[json!(0), json!(59)]), json!(59));
        assert_eq!(duration_of(&[json!(0.0), json!(59.04)]), json!(59.0));
        assert_eq!(duration_of(&[]), json!(0.0));
    }
}
