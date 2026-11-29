//! `app/utils.py` pieces the activity detail uses: `safe_json_loads`, `parse_activity_charts`
//! (line 60) and `parse_activity_route` (line 145). Adapted from `rust/utils-rs/src/port.rs`
//! (differentially proven there), with the harness's `$num`/`$int` markers dropped: values here
//! come straight from `serde_json`.
//!
//! Known gaps against `json.loads`: NaN/Infinity literals and ints beyond u64 are not read
//! exactly (a document holding them is treated as unparseable / rounded).

use std::collections::HashMap;

use serde_json::{Value, json};

const GRADE_CLAMP: f64 = 0.30;
const GRADE_WINDOW_M: f64 = 20.0;
const FLAT_COST: f64 = 3.6;
const SERIES: [(&str, &str, &str, &str); 11] = [
    ("heart_rate", "directHeartRate", "Heart Rate", "bpm"),
    ("elevation", "directElevation", "Elevation", "m"),
    ("pace", "directSpeed", "Pace", "min/km"),
    ("cadence", "directRunCadence", "Cadence", "spm"),
    ("power", "directPower", "Power", "W"),
    ("gct", "directGroundContactTime", "GCT", "ms"),
    ("vert_osc", "directVerticalOscillation", "Vert. Osc.", "cm"),
    ("vert_ratio", "directVerticalRatio", "Vert. Ratio", "%"),
    ("stride", "directStrideLength", "Stride", "m"),
    ("perf_cond", "directPerformanceCondition", "Perf. Cond.", ""),
    ("stamina", "directCurrentStamina", "Stamina", "%"),
];
static EMPTY: Value = Value::Array(Vec::new());

/// Python truthiness of a decoded JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `isinstance(v, (int, float))` (bools included) and the value.
pub fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

/// `safe_json_loads`: `None` for empty text or text that does not parse.
pub fn safe_json_loads(raw: Option<&str>) -> Option<Value> {
    let raw = raw.filter(|r| !r.is_empty())?;
    serde_json::from_str(raw).ok()
}

/// `round(x, 2)`: correctly rounded, ties to even (Rust's exact formatting does the same).
fn round2(x: f64) -> f64 {
    if x.is_finite() { format!("{x:.2}").parse().unwrap_or(x) } else { x }
}

type Loaded<'a> = Option<(HashMap<String, usize>, &'a [Value])>;

/// The shared head of the two parsers: metric columns by Garmin key and the raw rows.
fn load(laps: &Value) -> Result<Loaded<'_>, String> {
    let Value::Object(o) = laps else { return Ok(None) };
    let (Some(descriptors), Some(metrics)) = (o.get("metricDescriptors"), o.get("activityDetailMetrics")) else {
        return Ok(None);
    };
    if !truthy(descriptors) || !truthy(metrics) {
        return Ok(None);
    }
    let (Value::Array(descriptors), Value::Array(metrics)) = (descriptors, metrics) else {
        return Err("unsupported detail shape".to_string());
    };
    let mut cols = HashMap::new();
    for d in descriptors {
        let Value::Object(d) = d else { return Err("descriptor is not a dict".to_string()) };
        let key = d.get("key").map_or("", |k| k.as_str().unwrap_or(""));
        match d.get("metricsIndex") {
            None | Some(Value::Null) => {}
            Some(Value::Number(n)) => {
                let idx = n.as_u64().ok_or("odd metricsIndex")?;
                cols.insert(key.to_string(), usize::try_from(idx).map_err(|e| e.to_string())?);
            }
            Some(_) => return Err("odd metricsIndex".to_string()),
        }
    }
    Ok(Some((cols, metrics)))
}

/// `metrics[::max(1, len(metrics) // per)]`.
fn sample(metrics: &[Value], per: usize) -> Vec<&Value> {
    metrics.iter().step_by((metrics.len() / per).max(1)).collect()
}

/// `arr[idx] if idx < len(arr) else None` over a row's `metrics` list.
fn cell(row: &Value, idx: usize) -> Value {
    let metrics = match row {
        Value::Object(o) => o.get("metrics").unwrap_or(&EMPTY),
        _ => &EMPTY,
    };
    match metrics {
        Value::Array(a) => a.get(idx).cloned().unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

fn column(rows: &[&Value], idx: usize) -> Vec<Value> {
    rows.iter().map(|r| cell(r, idx)).collect()
}

/// A column that exists and holds at least one value (the source's `if any(v is not None ...)`).
fn series(cols: &HashMap<String, usize>, rows: &[&Value], key: &str) -> Option<Vec<Value>> {
    let col = column(rows, *cols.get(key)?);
    col.iter().any(|v| !v.is_null()).then_some(col)
}

fn finite(x: f64) -> Result<Value, String> {
    if x.is_finite() { Ok(json!(x)) } else { Err("non-finite float cannot be encoded".to_string()) }
}

/// `round(1000 / (60 * v), 2) if v and v > 0 else None`: speed (m/s) to pace (min/km).
fn pace(v: &Value) -> Result<Value, String> {
    if !truthy(v) {
        return Ok(Value::Null);
    }
    match num(v) {
        Some(x) if x > 0.0 => finite(round2(1000.0 / (60.0 * x))),
        Some(_) => Ok(Value::Null),
        None => Err("pace of a non-number".to_string()),
    }
}

/// `round(v * 2) if v is not None else None`: Garmin's half-cadence to full cadence.
fn cadence(v: &Value) -> Result<Value, String> {
    if v.is_null() {
        return Ok(Value::Null);
    }
    if let Some(i) = v.as_i64().and_then(|i| i.checked_mul(2)) {
        return Ok(json!(i));
    }
    let x = num(v).ok_or("cadence of a non-number")? * 2.0;
    if !x.is_finite() {
        return Err("cannot convert to integer".to_string());
    }
    Ok(format!("{:.0}", x.round_ties_even()).parse::<i64>().map_or(Value::Null, |i| json!(i)))
}

/// `minetti_factor` (`app/streams.py:180`).
pub fn minetti_factor(grade: f64) -> f64 {
    let pick = |keep: bool, a: f64, b: f64| if keep { a } else { b };
    let i = pick(grade < GRADE_CLAMP, grade, GRADE_CLAMP);
    let i = pick(i > -GRADE_CLAMP, i, -GRADE_CLAMP);
    let cost = 155.4 * i.powf(5.0) - 30.4 * i.powf(4.0) - 43.3 * i.powf(3.0) + 46.3 * i.powf(2.0) + 19.5 * i + 3.6;
    pick(cost / FLAT_COST > 0.1, cost / FLAT_COST, 0.1)
}

/// `grade_adjusted_speed` (`app/streams.py:195`) over raw cells.
fn gap_speed(speed: &[Value], elev: &[Value], dist: &[Value]) -> Result<Vec<Value>, String> {
    let n = |v: &Value| num(v).ok_or_else(|| "non-numeric stream cell".to_string());
    let mut out = speed.to_vec();
    let mut valid: Vec<(f64, f64)> = Vec::new();
    let mut reach = 0; // the source's `ptr + 1`
    for (i, (e, d)) in elev.iter().zip(dist).enumerate() {
        if e.is_null() || d.is_null() {
            continue;
        }
        let (ei, di) = (n(e)?, n(d)?);
        while valid.get(reach).is_some_and(|v| di - v.0 >= GRADE_WINDOW_M) {
            reach += 1;
        }
        let from = reach.checked_sub(1).and_then(|p| valid.get(p));
        if let (Some(s), Some(&(d0, e0))) = (speed.get(i).filter(|s| !s.is_null()), from)
            && di - d0 >= GRADE_WINDOW_M
        {
            out[i] = finite(n(s)? * minetti_factor((ei - e0) / (di - d0)))?;
        }
        valid.push((di, ei));
    }
    Ok(out)
}

/// `parse_activity_charts` (`app/utils.py:60`).
pub fn parse_activity_charts(laps: &Value) -> Result<Value, String> {
    let Some((cols, metrics)) = load(laps)? else { return Ok(json!({})) };
    let sampled = sample(metrics, 200);
    let mut charts: Vec<(&str, &str, &str, Vec<Value>)> = Vec::new();
    for (key, garmin, label, unit) in SERIES {
        if let Some(values) = series(&cols, &sampled, garmin) {
            charts.push((key, label, unit, values));
        }
    }
    for (key, _, _, data) in &mut charts {
        if *key == "pace" {
            *data = data.iter().map(pace).collect::<Result<_, _>>()?;
        } else if *key == "cadence" {
            *data = data.iter().map(cadence).collect::<Result<_, _>>()?;
        }
    }
    if let (Some(&s), Some(&e), Some(&d)) = (cols.get("directSpeed"), cols.get("directElevation"), cols.get("sumDistance")) {
        let gap = gap_speed(&column(&sampled, s), &column(&sampled, e), &column(&sampled, d))?;
        let gap_pace = gap.iter().map(pace).collect::<Result<Vec<_>, _>>()?;
        if gap_pace.iter().any(|v| !v.is_null()) {
            charts.push(("gap_pace", "GAP", "min/km", gap_pace));
        }
    }
    Ok(Value::Object(
        charts
            .into_iter()
            .map(|(k, label, unit, data)| (k.to_string(), json!({"label": label, "unit": unit, "data": data})))
            .collect(),
    ))
}

/// `parse_activity_route` (`app/utils.py:145`) with the default 300 points.
pub fn parse_activity_route(laps: &Value) -> Result<Option<Value>, String> {
    let Some((cols, metrics)) = load(laps)? else { return Ok(None) };
    let (Some(&lat), Some(&lng)) = (cols.get("directLatitude"), cols.get("directLongitude")) else {
        return Ok(None);
    };
    let sampled = sample(metrics, 300);
    let (lats, lngs) = (column(&sampled, lat), column(&sampled, lng));
    let route: Vec<Value> = lats
        .iter()
        .zip(&lngs)
        .map(|(a, b)| if num(a).is_some() && num(b).is_some() { json!([a, b]) } else { Value::Null })
        .collect();
    if route.iter().all(Value::is_null) {
        return Ok(None);
    }
    let pace_col = series(&cols, &sampled, "directSpeed")
        .map(|s| s.iter().map(pace).collect::<Result<Vec<_>, _>>())
        .transpose()?;
    Ok(Some(json!({
        "points": route,
        "hr": series(&cols, &sampled, "directHeartRate"),
        "pace": pace_col,
        "power": series(&cols, &sampled, "directPower"),
        "elevation": series(&cols, &sampled, "directElevation"),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(keys: &[&str], rows: Value) -> Value {
        let d: Vec<Value> = keys.iter().enumerate().map(|(i, k)| json!({"key": k, "metricsIndex": i})).collect();
        json!({"metricDescriptors": d, "activityDetailMetrics": rows})
    }

    #[test]
    fn json_text_is_optional() {
        assert_eq!(safe_json_loads(None), None);
        assert_eq!(safe_json_loads(Some("")), None);
        assert_eq!(safe_json_loads(Some("{")), None);
        assert_eq!(safe_json_loads(Some("[1, 2.0]")), Some(json!([1, 2.0])));
    }

    #[test]
    fn charts_convert_pace_and_cadence() {
        let d = doc(
            &["directSpeed", "directRunCadence", "directHeartRate"],
            json!([{"metrics": [3.0, 85, 150]}, {"metrics": [0, 86.5, null]}, {"metrics": [null, null, null]}]),
        );
        let c = parse_activity_charts(&d).unwrap_or_default();
        assert_eq!(c["pace"]["data"], json!([5.56, null, null]));
        assert_eq!(c["cadence"]["data"], json!([170, 173, null]));
        assert_eq!(c["heart_rate"]["data"], json!([150, null, null]));
        assert_eq!(parse_activity_charts(&json!({})).unwrap_or_default(), json!({}));
    }

    #[test]
    fn gap_pace_uses_a_twenty_metre_window() {
        let rows: Vec<Value> = (0..40).map(|i| json!({"metrics": [3.0, f64::from(i) * 0.5, f64::from(i) * 5.0]})).collect();
        let d = doc(&["directSpeed", "directElevation", "sumDistance"], Value::Array(rows));
        let c = parse_activity_charts(&d).unwrap_or_default();
        let gap = c["gap_pace"]["data"].as_array().cloned().unwrap_or_default();
        assert_eq!(gap[0], json!(5.56));
        assert!(gap[10].as_f64().unwrap_or(9.9) < 5.56);
    }

    #[test]
    fn route_needs_gps_and_samples() {
        let d = doc(&["directLatitude", "directLongitude", "directSpeed"], json!([{"metrics": [45.0, 19.0, 4.0]}, {"metrics": [null, 19.1, 4.0]}]));
        let r = parse_activity_route(&d).unwrap_or_default().unwrap_or_default();
        assert_eq!(r["points"], json!([[45.0, 19.0], null]));
        assert_eq!(r["pace"], json!([4.17, 4.17]));
        assert_eq!(r["hr"], Value::Null);
        let no_gps = doc(&["directSpeed"], json!([{"metrics": [3.0]}]));
        assert_eq!(parse_activity_route(&no_gps), Ok(None));
    }
}
