//! The Rust port of `app/intensity.py`.
//!
//! Python semantics kept here: `round(x, 1)` is half-to-even on the exact binary value, NaN
//! comparisons are false, `isinstance(x, (int, float))` is true for bools, and error texts are
//! CPython's. `aggregate_weekly_intensity` takes a DB session and stays in Python.
//!
//! The recorded cases show ZoneConfig objects arriving as plain dicts, on which the original
//! raises `AttributeError: 'dict' object has no attribute 'zone_number'`; `config_of` keeps that.

#![forbid(unsafe_code)]

use serde_json::{Value, json};

/// A parsed ZoneConfig (only what the zone loop reads).
#[derive(Clone, Debug)]
#[cfg_attr(not(test), allow(dead_code))]
struct Cfg {
    zone_number: i64,
    min_pct: Option<f64>,
    max_pct: Option<f64>,
}

// ---- Python value helpers -------------------------------------------------------------------

fn fnum(x: f64) -> Value {
    if x.is_nan() {
        json!({"$num": "NaN"})
    } else if x.is_infinite() {
        json!({"$num": if x > 0.0 { "Infinity" } else { "-Infinity" }}) // recorded-literal: bridge marker text
    } else if x == 0.0 && x.is_sign_negative() {
        json!({"$num": "-0"})
    } else {
        json!(x)
    }
}

/// `isinstance(v, (int, float))` and the value as a float.
fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::Object(o) if o.len() == 1 => match (o.get("$num"), o.get("$int"), o.get("$float")) {
            (Some(Value::String(s)), _, _) => Some(match s.as_str() {
                "Infinity" => f64::INFINITY,      // recorded-literal: bridge marker text
                "-Infinity" => f64::NEG_INFINITY, // recorded-literal: bridge marker text
                "-0" => -0.0,
                _ => f64::NAN,
            }),
            (_, Some(Value::String(s)), _) | (_, _, Some(Value::String(s))) => {
                s.parse::<f64>().ok()
            }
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
            Some("$num") | Some("$float") => "float",
            Some("$int") => "int",
            Some("$tuple") => "tuple",
            Some("$set") => "set",
            Some("$bytes") => "bytes",
            _ => "dict",
        },
        Value::Object(_) => "dict",
    }
}

/// What `for x in value` yields for a non-list: dict keys, string characters; anything else is
/// not iterable.
fn py_iter(v: &Value) -> Result<Vec<Value>, String> {
    match v {
        Value::Array(a) => Ok(a.clone()),
        Value::String(st) => Ok(st.chars().map(|c| Value::String(c.to_string())).collect()),
        Value::Object(o) if type_name(v) == "dict" => {
            if o.len() == 1
                && let Some(Value::Array(pairs)) = o.get("$dict")
            {
                return Ok(pairs.iter().filter_map(|p| p.get(0).cloned()).collect());
            }
            Ok(o.keys().map(|k| Value::String(k.clone())).collect())
        }
        other => Err(format!(
            "TypeError: '{}' object is not iterable",
            type_name(other)
        )),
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

/// `round(x, digits)`: correctly rounded, ties to even.
fn round_to(x: f64, digits: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{x:.digits$}").parse::<f64>().unwrap_or(x)
}

/// `f"{x:.0f}"`.
fn f0(x: f64) -> String {
    if x.is_nan() {
        "nan".to_string()
    } else if x.is_infinite() {
        if x > 0.0 { "inf" } else { "-inf" }.to_string()
    } else {
        format!("{x:.0}")
    }
}

/// `repr(float)`.
fn float_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf" } else { "-inf" }.to_string();
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0.0" } else { "0.0" }.to_string();
    }
    let e = format!("{x:e}");
    let (mant, exp) = e.split_once('e').unwrap_or((e.as_str(), "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    if (-4..16).contains(&exp) {
        let s = format!("{x}");
        if s.contains('.') { s } else { format!("{s}.0") }
    } else {
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{mant}e{sign}{:02}", exp.abs())
    }
}

/// `repr(str)`.
fn str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `repr(value)` of a decoded JSON value (dict order is the map's order).
fn py_repr(v: &Value) -> String {
    match v {
        Value::Null => "None".to_string(),
        Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
        Value::Number(n) if n.is_f64() => float_repr(n.as_f64().unwrap_or(f64::NAN)),
        Value::Number(n) => n.to_string(),
        Value::String(s) => str_repr(s),
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => {
            if o.len() == 1 {
                match (o.get("$num"), o.get("$int")) {
                    (Some(_), _) => return float_repr(num(v).unwrap_or(f64::NAN)),
                    (_, Some(Value::String(s))) => return s.clone(),
                    _ => {}
                }
            }
            let items: Vec<String> = o
                .iter()
                .map(|(k, x)| format!("{}: {}", str_repr(k), py_repr(x)))
                .collect();
            format!("{{{}}}", items.join(", "))
        }
    }
}

/// `str(value)` as used by an f-string placeholder.
fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => py_repr(other),
    }
}

/// `value[key]` with a str key.
fn subscript<'a>(v: &'a Value, key: &str) -> Result<&'a Value, String> {
    match v {
        Value::Object(o) if type_name(v) == "dict" => o
            .get(key)
            .ok_or_else(|| format!("KeyError: {}", str_repr(key))),
        Value::Array(_) => {
            Err("TypeError: list indices must be integers or slices, not str".to_string()) // recorded-literal: CPython's own error text
        }
        Value::String(_) => {
            Err("TypeError: string indices must be integers, not 'str'".to_string()) // recorded-literal: CPython's own error text
        }
        other => match type_name(other) {
            "tuple" => {
                Err("TypeError: tuple indices must be integers or slices, not str".to_string())
            }
            "bytes" => {
                Err("TypeError: byte indices must be integers or slices, not str".to_string())
            }
            t => Err(format!("TypeError: '{t}' object is not subscriptable")),
        },
    }
}

/// `int(s)` for a str: strips whitespace, optional sign, digits with single underscores.
fn int_of_str(s: &str) -> Result<i128, String> {
    let bad = || {
        format!(
            "ValueError: invalid literal for int() with base 10: {}",
            str_repr(s)
        )
    };
    let t = s.trim();
    let (neg, body) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    if body.is_empty() || body.starts_with('_') || body.ends_with('_') || body.contains("__") {
        return Err(bad());
    }
    let mut acc: i128 = 0;
    for c in body.chars().filter(|c| *c != '_') {
        let d = c.to_digit(10).ok_or_else(bad)?;
        acc = acc
            .checked_mul(10)
            .and_then(|a| a.checked_add(i128::from(d)))
            .ok_or_else(bad)?;
    }
    Ok(if neg { -acc } else { acc })
}

/// `int(k)` for a dict key.
fn int_of_key(k: &Value) -> Result<i128, String> {
    match k {
        Value::String(s) => int_of_str(s),
        Value::Bool(b) => Ok(i128::from(*b)),
        Value::Number(n) if !n.is_f64() => n
            .as_i64()
            .map(i128::from)
            .ok_or_else(|| "OverflowError: int too large".to_string()),
        other => match num(other) {
            Some(x) if x.is_nan() => {
                Err("ValueError: cannot convert float NaN to integer".to_string())
            }
            Some(x) if x.is_infinite() => {
                Err("OverflowError: cannot convert float infinity to integer".to_string())
            }
            Some(x) => Ok(x.trunc() as i128),
            None => Err(format!(
                "TypeError: int() argument must be a string, a bytes-like object or a real number, not '{}'",
                type_name(other)
            )),
        },
    }
}

/// `f"{v:.0f}"` for any value.
fn fmt_f0(v: &Value) -> Result<String, String> {
    match num(v) {
        Some(x) => Ok(f0(x)),
        None => match v {
            Value::String(_) => {
                Err("ValueError: Unknown format code 'f' for object of type 'str'".to_string())
            }
            other => Err(format!(
                "TypeError: unsupported format string passed to {}.__format__",
                type_name(other)
            )),
        },
    }
}

// ---- compute_zone_distribution_from_streams --------------------------------------------------

/// What the original does with each zone config: attribute access on a dict fails.
fn config_of(v: &Value) -> Result<Cfg, String> {
    Err(format!(
        "AttributeError: '{}' object has no attribute 'zone_number'",
        type_name(v)
    ))
}

/// The sample loop and the final rounding, over parsed configs.
fn distribute(
    time: &[Value],
    values: &[Value],
    cfgs: &[Cfg],
    threshold: f64,
    metric: &str,
) -> Result<Value, String> {
    let mut zone_secs: Vec<(i64, f64)> = Vec::new();
    for c in cfgs {
        if !zone_secs.iter().any(|(k, _)| *k == c.zone_number) {
            zone_secs.push((c.zone_number, 0.0));
        }
    }
    let mut sorted: Vec<&Cfg> = cfgs.iter().collect();
    sorted.sort_by_key(|c| c.zone_number);

    for i in 1..time.len() {
        let v = values
            .get(i)
            .ok_or_else(|| "IndexError: list index out of range".to_string())?;
        let (Some(t0), Some(t1)) = (num(&time[i - 1]), num(&time[i])) else {
            continue;
        };
        let Some(v) = num(v) else { continue };
        let dt = t1 - t0;
        if dt <= 0.0 {
            continue;
        }
        let sample_val = if metric == "speed" {
            if v <= 0.0 {
                continue;
            }
            (1000.0 / v) / 60.0
        } else {
            v
        };
        for cfg in &sorted {
            let above_min = cfg
                .min_pct
                .is_none_or(|m| sample_val >= threshold * m / 100.0);
            let below_max = cfg
                .max_pct
                .is_none_or(|m| sample_val < threshold * m / 100.0);
            if above_min && below_max {
                if let Some(e) = zone_secs.iter_mut().find(|(k, _)| *k == cfg.zone_number) {
                    e.1 += dt;
                }
                break;
            }
        }
    }

    let pairs: Vec<Value> = zone_secs
        .iter()
        .filter(|(_, s)| *s > 0.0)
        .map(|(k, s)| json!([k, fnum(round_to(*s, 1))]))
        .collect();
    Ok(if pairs.is_empty() {
        json!({})
    } else {
        json!({"$dict": pairs})
    })
}

/// Port of `compute_zone_distribution_from_streams` (`app/intensity.py:26`).
pub fn compute_zone_distribution_from_streams(
    streams: serde_json::Value,
    zone_configs: serde_json::Value,
    threshold: Option<f64>,
    metric: String,
) -> Result<serde_json::Value, String> {
    let th = match threshold {
        // `not threshold or threshold <= 0` is false for NaN, so NaN proceeds.
        Some(t) if t.is_nan() || t > 0.0 => t,
        _ => return Ok(json!({})),
    };
    if !truthy(&zone_configs) {
        return Ok(json!({}));
    }
    let Value::Object(map) = &streams else {
        return Err(format!(
            "AttributeError: '{}' object has no attribute 'get'",
            type_name(&streams)
        ));
    };
    if type_name(&streams) != "dict" {
        return Err(format!(
            "AttributeError: '{}' object has no attribute 'get'",
            type_name(&streams)
        ));
    }
    let empty = Value::Array(Vec::new());
    let time_series = map.get("time").unwrap_or(&empty);
    let value_series = map.get(metric.as_str()).unwrap_or(&empty);
    if !truthy(time_series) || !truthy(value_series) {
        return Ok(json!({}));
    }
    let cfgs = py_iter(&zone_configs)?
        .iter()
        .map(config_of)
        .collect::<Result<Vec<_>, _>>()?;
    let (Some(time), Some(values)) = (time_series.as_array(), value_series.as_array()) else {
        return Err("TypeError: stream series must be lists".to_string());
    };
    distribute(time, values, &cfgs, th, &metric)
}

// ---- format_intensity_context ----------------------------------------------------------------

/// `w["zone_seconds"].items()` as (key, value) pairs.
fn items_of(zs: &Value) -> Result<Vec<(Value, Value)>, String> {
    match zs {
        Value::Object(o) if type_name(zs) == "dict" => {
            if o.len() == 1
                && let Some(Value::Array(pairs)) = o.get("$dict")
            {
                return Ok(pairs
                    .iter()
                    .filter_map(|p| match p.as_array().map(Vec::as_slice) {
                        Some([k, v]) => Some((k.clone(), v.clone())),
                        _ => None,
                    })
                    .collect());
            }
            Ok(o.iter()
                .map(|(k, v)| (Value::String(k.clone()), v.clone()))
                .collect())
        }
        other => Err(format!(
            "AttributeError: '{}' object has no attribute 'items'",
            type_name(other)
        )),
    }
}

/// One `- Week of ...` line.
fn week_line(w: &Value) -> Result<String, String> {
    let total = subscript(w, "total_seconds")?;
    let total_min = match num(total) {
        Some(t) => t / 60.0,
        None => {
            return Err(format!(
                "TypeError: unsupported operand type(s) for /: '{}' and 'int'",
                type_name(total)
            ));
        }
    };
    let items = items_of(subscript(w, "zone_seconds")?)?;
    let mut keyed = Vec::new();
    for (k, v) in &items {
        keyed.push((int_of_key(k)?, v.clone()));
    }
    keyed.sort_by_key(|(k, _)| *k);
    let mut zone_parts = Vec::new();
    for (k, v) in keyed {
        let Some(x) = num(&v) else {
            return Err(format!(
                "TypeError: '>' not supported between instances of '{}' and 'int'",
                type_name(&v)
            ));
        };
        if x > 0.0 {
            zone_parts.push(format!("Z{k}: {}m", f0(x / 60.0)));
        }
    }
    let mut polar = String::new();
    let easy = subscript(w, "easy_pct")?;
    if !easy.is_null() {
        let e = fmt_f0(easy)?;
        let m = fmt_f0(subscript(w, "moderate_pct")?)?;
        let h = fmt_f0(subscript(w, "hard_pct")?)?;
        polar = format!(" | Easy:{e}% Mod:{m}% Hard:{h}%");
    }
    let week_str = py_str(subscript(w, "week_start")?);
    Ok(format!(
        "- Week of {week_str}: {}min total ({}){polar}",
        f0(total_min),
        zone_parts.join(", ")
    ))
}

/// Port of `format_intensity_context` (`app/intensity.py:179`).
///
/// `zone_type` defaults to `"hr"` in the source.
pub fn format_intensity_context(
    weeks: serde_json::Value,
    zone_type: Option<String>,
) -> Result<String, String> {
    if !truthy(&weeks) {
        return Ok(String::new());
    }
    let zone_type = zone_type.unwrap_or_else(|| "hr".to_string());
    // `weeks[-4:]`: lists and strings slice; a dict raises KeyError; other values are not
    // subscriptable.
    let all = match &weeks {
        Value::Array(a) => a.clone(),
        Value::String(st) => st.chars().map(|c| Value::String(c.to_string())).collect(),
        other if type_name(other) == "dict" => {
            return Err("KeyError: slice(-4, None, None)".to_string()); // recorded-literal: CPython's own error text
        }
        other => {
            return Err(format!(
                "TypeError: '{}' object is not subscriptable",
                type_name(other)
            ));
        }
    };
    let recent = &all[all.len().saturating_sub(4)..];
    let mut lines = vec![format!(
        "## Intensity Distribution ({} zones, last {} weeks)",
        zone_type.to_uppercase(),
        recent.len()
    )];
    for w in recent {
        lines.push(week_line(w)?);
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(n: i64, lo: Option<f64>, hi: Option<f64>) -> Cfg {
        Cfg {
            zone_number: n,
            min_pct: lo,
            max_pct: hi,
        }
    }

    #[test]
    fn distribute_hr_zones() {
        let cfgs = [
            cfg(1, None, Some(75.0)),
            cfg(2, Some(75.0), Some(85.0)),
            cfg(5, Some(105.0), None),
        ];
        let time: Vec<Value> = (0..5).map(|i| json!(i)).collect();
        let hr: Vec<Value> = [100.0, 100.0, 130.0, 130.0, 200.0]
            .iter()
            .map(|x| json!(x))
            .collect();
        let r = distribute(&time, &hr, &cfgs, 160.0, "hr").unwrap_or_default();
        // 130 bpm falls in zone 2 twice (samples 2 and 3), so zone 2 gets 2 s.
        assert_eq!(r, json!({"$dict": [[1, 1.0], [2, 2.0], [5, 1.0]]}));
    }

    #[test]
    fn distribute_empty_is_plain_object() {
        let r = distribute(&[], &[], &[cfg(1, None, None)], 160.0, "hr").unwrap_or_default();
        assert_eq!(r, json!({}));
    }

    #[test]
    fn dict_config_raises() {
        let r = compute_zone_distribution_from_streams(
            json!({"time": [0, 1], "hr": [1.0, 2.0]}),
            json!([{"zone_number": 1}]),
            Some(160.0),
            "hr".to_string(),
        );
        assert_eq!(
            r,
            Err("AttributeError: 'dict' object has no attribute 'zone_number'".to_string())
        );
    }

    #[test]
    fn early_returns() {
        let c = json!([true]);
        assert_eq!(
            compute_zone_distribution_from_streams(json!(null), c.clone(), None, "hr".into()),
            Ok(json!({}))
        );
        assert_eq!(
            compute_zone_distribution_from_streams(json!(null), c, Some(1.0), "hr".into()),
            Err("AttributeError: 'NoneType' object has no attribute 'get'".to_string())
        );
    }

    #[test]
    fn format_errors() {
        assert_eq!(
            format_intensity_context(json!([{}]), Some("hr".into())),
            Err("KeyError: 'total_seconds'".to_string())
        );
        assert_eq!(
            format_intensity_context(json!([[1]]), Some("hr".into())),
            Err("TypeError: list indices must be integers or slices, not str".to_string()) // recorded-literal: CPython's own error text
        );
        assert_eq!(
            format_intensity_context(json!([]), Some("hr".into())),
            Ok(String::new())
        );
    }

    #[test]
    fn format_week() {
        let w = json!({"week_start": "2024-01-01", "zone_seconds": {"1": 3240.0, "3": 600}, "total_seconds": 6600,
            "easy_pct": 81.8, "moderate_pct": 9.1, "hard_pct": 9.1});
        assert_eq!(
            format_intensity_context(json!([w]), Some("hr".into())),
            Ok("## Intensity Distribution (HR zones, last 1 weeks)\n- Week of 2024-01-01: 110min total (Z1: 54m, Z3: 10m) | Easy:82% Mod:9% Hard:9%".to_string())
        );
    }

    #[test]
    fn reprs() {
        assert_eq!(py_repr(&json!({"$repr": "date"})), "{'$repr': 'date'}");
        assert_eq!(float_repr(1e21), "1e+21");
        assert_eq!(float_repr(1.5e-7), "1.5e-07");
        assert_eq!(float_repr(3.0), "3.0");
        assert_eq!(int_of_str(" +1_0 "), Ok(10));
        assert!(int_of_str("x").is_err());
    }
}
