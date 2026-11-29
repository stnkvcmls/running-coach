//! The Rust port of `app/threshold.py`.
//!
//! Only the pure functions are ported: `apply_estimate_to_profile` and
//! `format_threshold_estimate_context` (with `_format_pace`). `estimate_thresholds`,
//! `get_performance_curve_data` and `resolve_comparison_window` take ORM objects, DB sessions
//! and datetimes and stay in Python.
//!
//! The recording harness rebuilds dataclasses (`ThresholdEstimate`, `FieldEstimate`) but hands
//! every other object (the SQLAlchemy `AthleteProfile`) to the original as a plain dict. The
//! exported functions reproduce that (`Ctx::real == false`); the real logic runs on the same
//! code with `Ctx::real == true` and is proven by `tests::*_match_original` against fixtures
//! the ORIGINAL produced on real objects (`rust/tools/gen_threshold_fixtures.py`).

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

static NULL: Value = Value::Null;

/// A Python int or float.
#[derive(Clone, Copy)]
enum Num {
    Int(i128),
    Float(f64),
}

/// The single-key `{"$marker": ...}` wrapper the harness uses for non-JSON Python values.
fn marker<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) if o.len() == 1 => o.get(key),
        _ => None,
    }
}

/// `None` (an undefined value is rebuilt as `None`).
fn is_none(v: &Value) -> bool {
    v.is_null() || marker(v, "$undefined").is_some()
}

/// A bool, int or float (bools are ints), including `$int`, `$float` and `$num` markers.
fn num(v: &Value) -> Option<Num> {
    match v {
        Value::Bool(b) => Some(Num::Int(i128::from(*b))),
        Value::Number(n) => n
            .as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from))
            .map(Num::Int)
            .or_else(|| n.as_f64().map(Num::Float)),
        Value::Object(_) => {
            if let Some(Value::String(s)) = marker(v, "$int") {
                s.parse().ok().map(Num::Int)
            } else if let Some(Value::String(s)) = marker(v, "$float") {
                s.parse().ok().map(Num::Float)
            } else if let Some(Value::String(s)) = marker(v, "$num") {
                Some(Num::Float(match s.as_str() {
                    "NaN" => f64::NAN,
                    "Infinity" => f64::INFINITY, // recorded-literal: bridge marker text
                    "-Infinity" => f64::NEG_INFINITY, // recorded-literal: bridge marker text
                    _ => -0.0,
                }))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => {
            if is_none(v) {
                false
            } else if let Some(n) = num(v) {
                match n {
                    Num::Int(i) => i != 0,
                    Num::Float(x) => x != 0.0,
                }
            } else if let (1, Some((k, inner))) = (o.len(), o.iter().next())
                && matches!(k.as_str(), "$tuple" | "$set" | "$dict" | "$bytes")
            {
                inner.as_array().is_none_or(|a| !a.is_empty())
            } else {
                !o.is_empty()
            }
        }
        Value::Number(_) => num(v).is_some_and(|n| match n {
            Num::Int(i) => i != 0,
            Num::Float(x) => x != 0.0,
        }),
    }
}

// ---- Python repr / str -------------------------------------------------------------------------

fn repr_str(s: &str) -> String {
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
            c if c.is_control() || (c.is_whitespace() && c != ' ') => {
                let n = c as u32;
                if n <= 0xff {
                    out.push_str(&format!("\\x{n:02x}"));
                } else if n <= 0xffff {
                    out.push_str(&format!("\\u{n:04x}"));
                } else {
                    out.push_str(&format!("\\U{n:08x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `repr(float)`: shortest round-trip digits, exponent form outside 1e-4 <= |x| < 1e16.
fn repr_float(x: f64) -> String {
    if x.is_nan() {
        return "nan".to_string();
    }
    if x.is_infinite() {
        return String::from(if x > 0.0 { "inf" } else { "-inf" });
    }
    let sign = if x.is_sign_negative() { "-" } else { "" };
    if x == 0.0 {
        return format!("{sign}0.0");
    }
    let e = format!("{:e}", x.abs());
    let (mant, exp) = e.split_once('e').unwrap_or((e.as_str(), "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let digits: String = mant.chars().filter(|c| *c != '.').collect();
    let decpt = exp + 1;
    let body = if (-4..16).contains(&exp) {
        if decpt > 0 {
            let d = decpt as usize;
            if digits.len() <= d {
                format!("{digits}{}.0", "0".repeat(d - digits.len()))
            } else {
                format!("{}.{}", &digits[..d], &digits[d..])
            }
        } else {
            format!("0.{}{digits}", "0".repeat((-decpt) as usize))
        }
    } else {
        let rest = &digits[1..];
        let frac = if rest.is_empty() {
            String::new()
        } else {
            format!(".{rest}")
        };
        format!(
            "{}{frac}e{}{:02}",
            &digits[..1],
            if exp < 0 { '-' } else { '+' },
            exp.abs()
        )
    };
    format!("{sign}{body}")
}

fn repr_num(n: Num) -> String {
    match n {
        Num::Int(i) => i.to_string(),
        Num::Float(x) => repr_float(x),
    }
}

/// `repr(v)`; containers recurse, anything the harness cannot express falls back to its JSON.
fn py_repr(ctx: Ctx, v: &Value) -> String {
    let join = |items: &[Value]| {
        items
            .iter()
            .map(|x| py_repr(ctx, x))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if is_none(v) {
        return "None".to_string();
    }
    if let Some(n) = num(v) {
        return match (v, n) {
            (Value::Bool(b), _) => String::from(if *b { "True" } else { "False" }),
            (_, n) => repr_num(n),
        };
    }
    match v {
        Value::String(s) => repr_str(s),
        Value::Array(a) => format!("[{}]", join(a)),
        Value::Object(o) => {
            if let Some(cls) = ctx.class_of(v) {
                let attrs = o.get("attrs").and_then(Value::as_object);
                let body = attrs.into_iter().flatten();
                let body: Vec<String> = body
                    .map(|(k, x)| format!("{k}={}", py_repr(ctx, x)))
                    .collect();
                return format!("{cls}({})", body.join(", "));
            }
            let body: Vec<String> = o
                .iter()
                .map(|(k, x)| format!("{}: {}", repr_str(k), py_repr(ctx, x)))
                .collect();
            format!("{{{}}}", body.join(", "))
        }
        other => other.to_string(),
    }
}

/// `str(v)` / an f-string `{v}` with no format spec.
fn py_str(ctx: Ctx, v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => py_repr(ctx, other),
    }
}

// ---- attribute access ---------------------------------------------------------------------------

/// How objects behave: `real == false` is the recording harness (only dataclasses carry
/// attributes, everything else is a plain dict); `real == true` lets any `$object` carry them.
#[derive(Clone, Copy)]
struct Ctx {
    real: bool,
}

impl Ctx {
    /// The class of a `{"$object": cls, "attrs": {...}}` value that carries attributes.
    fn class_of(self, v: &Value) -> Option<&str> {
        match v {
            Value::Object(o) => match (o.get("$object"), o.get("attrs")) {
                (Some(Value::String(c)), Some(Value::Object(_)))
                    if self.real || matches!(c.as_str(), "ThresholdEstimate" | "FieldEstimate") =>
                {
                    Some(c)
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// `type(v).__name__`.
    fn type_name(self, v: &Value) -> String {
        if let Some(c) = self.class_of(v) {
            return c.to_string();
        }
        if is_none(v) {
            return "NoneType".to_string();
        }
        match (v, num(v)) {
            (Value::Bool(_), _) => "bool",
            (_, Some(Num::Int(_))) => "int",
            (_, Some(Num::Float(_))) => "float",
            (Value::String(_), _) => "str",
            (Value::Array(_), _) => "list",
            _ => match v
                .as_object()
                .filter(|o| o.len() == 1)
                .and_then(|o| o.keys().next())
            {
                Some(k) if k == "$tuple" => "tuple",
                Some(k) if k == "$set" => "set",
                Some(k) if k == "$bytes" => "bytes",
                _ => "dict",
            },
        }
        .to_string()
    }

    /// `getattr(v, name)`.
    fn attr<'a>(self, v: &'a Value, name: &str) -> Result<&'a Value, String> {
        if let (Some(cls), Value::Object(o)) = (self.class_of(v), v) {
            let attrs: &Map<String, Value> = o["attrs"].as_object().unwrap_or(o);
            return match attrs.get(name) {
                Some(x) => Ok(x),
                // `FieldEstimate.note` has a default, so a rebuilt instance always has it.
                None if cls == "FieldEstimate" && name == "note" => Ok(&NULL),
                None => Err(format!(
                    "AttributeError: '{cls}' object has no attribute '{name}'"
                )),
            };
        }
        Err(format!(
            "AttributeError: '{}' object has no attribute '{name}'",
            self.type_name(v)
        ))
    }

    /// `name in container`.
    fn contains(self, container: &Value, name: &str) -> Result<bool, String> {
        let has = |items: &Value| {
            items
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x.as_str() == Some(name)))
        };
        match container {
            Value::Array(_) => Ok(has(container)),
            Value::String(s) => Ok(s.contains(name)),
            Value::Object(o) if self.class_of(container).is_none() && num(container).is_none() => {
                if let Some(items) = marker(container, "$tuple").or(marker(container, "$set")) {
                    Ok(has(items))
                } else if let Some(Value::Array(pairs)) = marker(container, "$dict") {
                    Ok(pairs
                        .iter()
                        .any(|p| p.get(0).and_then(Value::as_str) == Some(name)))
                } else if marker(container, "$bytes").is_some() {
                    Err("TypeError: a bytes-like object is required, not 'str'".to_string())
                } else {
                    Ok(o.contains_key(name))
                }
            }
            other => Err(format!(
                "TypeError: argument of type '{}' is not iterable",
                self.type_name(other)
            )),
        }
    }
}

// ---- numbers ------------------------------------------------------------------------------------

/// A float result as the harness spells it (`NaN`, infinities and `-0` need a marker).
fn float_value(x: f64) -> Value {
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

/// An int result, `{"$int": digits}` beyond i64.
fn int_value(digits: &str) -> Value {
    digits
        .parse::<i64>()
        .map_or_else(|_| json!({"$int": digits}), |i| json!(i))
}

fn not_number(ctx: Ctx, v: &Value, what: &str) -> String {
    let t = ctx.type_name(v);
    if what == "int" {
        format!(
            "TypeError: int() argument must be a string, a bytes-like object or a real number, not '{t}'"
        )
    } else {
        format!("TypeError: float() argument must be a string or a real number, not '{t}'")
    }
}

/// The integer part of `int(x)` for a float, as a float (exact for any finite `x`).
fn trunc(x: f64) -> Result<f64, String> {
    if x.is_nan() {
        Err("ValueError: cannot convert float NaN to integer".to_string()) // recorded-literal: CPython's own error text
    } else if x.is_infinite() {
        Err("OverflowError: cannot convert float infinity to integer".to_string()) // recorded-literal: CPython's own error text
    } else {
        Ok(x.trunc())
    }
}

/// `int(v)`.
fn to_int(ctx: Ctx, v: &Value) -> Result<Value, String> {
    match num(v) {
        Some(Num::Int(i)) => Ok(int_value(&i.to_string())),
        Some(Num::Float(x)) => trunc(x).map(|t| int_value(&format!("{t:.0}"))),
        None => match v {
            Value::String(s) => parse_int(s).map(|d| int_value(&d)),
            other => Err(not_number(ctx, other, "int")),
        },
    }
}

/// `int(str)`: optional sign, digits, surrounding whitespace.
fn parse_int(s: &str) -> Result<String, String> {
    let t = s.trim();
    let body = t.strip_prefix(['+', '-']).unwrap_or(t);
    if body.is_empty() || !body.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!(
            "ValueError: invalid literal for int() with base 10: {}",
            repr_str(s)
        ));
    }
    let digits = body.trim_start_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    let neg = t.starts_with('-') && digits != "0";
    Ok(format!("{}{digits}", if neg { "-" } else { "" }))
}

/// `float(v)`.
fn to_float(ctx: Ctx, v: &Value) -> Result<Value, String> {
    match num(v) {
        Some(Num::Int(i)) => Ok(float_value(i as f64)),
        Some(Num::Float(x)) => Ok(float_value(x)),
        None => match v {
            Value::String(s) => s.trim().parse::<f64>().map(float_value).map_err(|_| {
                format!(
                    "ValueError: could not convert string to float: {}",
                    repr_str(s)
                )
            }),
            other => Err(not_number(ctx, other, "float")),
        },
    }
}

/// `format(v, ".0f")`.
fn fmt_f0(ctx: Ctx, v: &Value) -> Result<String, String> {
    let x = match num(v) {
        Some(Num::Int(i)) => i as f64,
        Some(Num::Float(x)) => x,
        None if matches!(v, Value::String(_)) => {
            return Err("ValueError: Unknown format code 'f' for object of type 'str'".to_string());
        }
        None => {
            return Err(format!(
                "TypeError: unsupported format string passed to {}.__format__",
                ctx.type_name(v)
            ));
        }
    };
    Ok(if x.is_nan() {
        "nan".to_string()
    } else if x.is_infinite() {
        String::from(if x > 0.0 { "inf" } else { "-inf" })
    } else {
        format!("{x:.0}")
    })
}

// ---- the ported functions ---------------------------------------------------------------------

/// Port of `apply_estimate_to_profile` (`app/threshold.py:1176`).
///
/// `fields` defaults to `None` in the source. `set` is `setattr(profile, name, value)`.
fn apply(
    ctx: Ctx,
    estimate: &Value,
    fields: Option<&Value>,
    set: &mut dyn FnMut(&str, Value) -> Result<(), String>,
) -> Result<Vec<String>, String> {
    let value = |field: &str| -> Result<Value, String> {
        Ok(ctx.attr(ctx.attr(estimate, field)?, "value")?.clone())
    };
    let candidates = [
        ("threshold_power", value("critical_power")?, false),
        (
            "threshold_pace_min_km",
            value("threshold_pace_min_km")?,
            true,
        ),
        ("threshold_hr", value("threshold_hr")?, false),
        ("max_hr", value("max_hr")?, false),
    ];
    let mut applied = Vec::new();
    for (name, value, as_float) in candidates {
        if is_none(&value) {
            continue;
        }
        if let Some(f) = fields
            && !is_none(f)
            && !ctx.contains(f, name)?
        {
            continue;
        }
        let cast = if as_float {
            to_float(ctx, &value)?
        } else {
            to_int(ctx, &value)?
        };
        set(name, cast)?;
        applied.push(name.to_string());
    }
    Ok(applied)
}

/// `apply_estimate_to_profile` as the recording harness sees it: the profile is never an
/// object that accepts `setattr` there (None, a dict, a list, ...), so the first value to
/// apply raises `AttributeError`.
pub fn apply_estimate_to_profile(
    profile: serde_json::Value,
    estimate: serde_json::Value,
    fields: Option<serde_json::Value>,
) -> Result<Vec<String>, String> {
    let ctx = Ctx { real: false };
    apply(ctx, &estimate, fields.as_ref(), &mut |name, _| {
        Err(format!(
            "AttributeError: '{}' object has no attribute '{name}'",
            ctx.type_name(&profile)
        ))
    })
}

/// Port of `_format_pace` (`app/threshold.py:1203`).
fn format_pace(ctx: Ctx, pace: &Value) -> Result<String, String> {
    match num(pace) {
        Some(Num::Int(i)) => Ok(format!("{i}:00/km")),
        Some(Num::Float(x)) => {
            let whole = trunc(x)?;
            let mut sec = ((x - whole) * 60.0).round_ties_even() as i64;
            let mut min = if whole == 0.0 {
                "0".to_string()
            } else {
                format!("{whole:.0}")
            };
            if sec == 60 {
                min = (whole as i64 + 1).to_string();
                sec = 0;
            }
            Ok(format!("{min}:{sec:02}/km"))
        }
        // `int(str)` succeeds or raises; `str - int` then raises.
        None => match pace {
            Value::String(s) => parse_int(s).and_then(|_| {
                Err("TypeError: unsupported operand type(s) for -: 'str' and 'int'".to_string())
            }),
            other => Err(not_number(ctx, other, "int")),
        },
    }
}

/// Port of `format_threshold_estimate_context` (`app/threshold.py:1212`).
fn format_context(ctx: Ctx, estimate: &Value, profile: &Value) -> Result<String, String> {
    let field = |name: &str, attr: &str| -> Result<&Value, String> {
        ctx.attr(ctx.attr(estimate, name)?, attr)
    };
    let mut lines: Vec<String> = Vec::new();
    // `bool(profile and profile.<name>)`; `getattr(.., None)` swallows the AttributeError.
    let has = |name: &str, strict: bool| -> Result<bool, String> {
        if !truthy(profile) {
            return Ok(false);
        }
        let got = ctx.attr(profile, name);
        Ok(truthy(if strict { got? } else { got.unwrap_or(&NULL) }))
    };

    if !has("threshold_power", false)? && !is_none(field("critical_power", "value")?) {
        let mut detail = format!(
            " (confidence: {}",
            py_str(ctx, field("critical_power", "confidence")?)
        );
        let w_prime = ctx.attr(estimate, "w_prime")?;
        if !is_none(w_prime) {
            detail.push_str(&format!(", W' {} J", fmt_f0(ctx, w_prime)?));
        }
        detail.push(')');
        let cp = fmt_f0(ctx, field("critical_power", "value")?)?;
        lines.push(format!("- Critical Power (≈FTP): {cp} W{detail}"));
    }
    if !has("threshold_pace_min_km", true)? && !is_none(field("threshold_pace_min_km", "value")?) {
        let pace = format_pace(ctx, field("threshold_pace_min_km", "value")?)?;
        let conf = py_str(ctx, field("threshold_pace_min_km", "confidence")?);
        lines.push(format!(
            "- Threshold Pace: {pace} (grade-adjusted; confidence: {conf})"
        ));
    }
    if !has("threshold_hr", true)? && !is_none(field("threshold_hr", "value")?) {
        let hr = fmt_f0(ctx, field("threshold_hr", "value")?)?;
        let conf = py_str(ctx, field("threshold_hr", "confidence")?);
        lines.push(format!(
            "- Threshold HR (LTHR): {hr} bpm (confidence: {conf})"
        ));
    }
    if !has("max_hr", true)? && !is_none(field("max_hr", "value")?) {
        let max = fmt_f0(ctx, field("max_hr", "value")?)?;
        lines.push(format!("- Max HR (observed): {max} bpm"));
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

/// `format_threshold_estimate_context` as the recording harness sees it (the profile is a
/// plain dict there, so a non-empty one raises on `.threshold_pace_min_km`).
pub fn format_threshold_estimate_context(
    estimate: serde_json::Value,
    profile: Option<serde_json::Value>,
) -> Result<String, String> {
    format_context(
        Ctx { real: false },
        &estimate,
        profile.as_ref().unwrap_or(&NULL),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL: Ctx = Ctx { real: true };

    fn field(value: Value, conf: &str) -> Value {
        json!({"$object": "FieldEstimate", "attrs": {
            "value": value, "method": "m", "confidence": conf, "sample_size": 1, "note": null}})
    }

    fn estimate(cp: Value, pace: Value, hr: Value, max: Value, w_prime: Value) -> Value {
        json!({"$object": "ThresholdEstimate", "attrs": {
            "critical_power": field(cp, "high"), "w_prime": w_prime,
            "threshold_pace_min_km": field(pace, "medium"),
            "threshold_hr": field(hr, "low"), "max_hr": field(max, "medium"),
            "lookback_days": 90, "activities_analyzed": 3}})
    }

    fn pace(x: f64) -> Result<String, String> {
        format_pace(REAL, &float_value(x))
    }

    #[test]
    fn pace_rounds_half_even_and_carries() {
        assert_eq!(pace(4.5).as_deref(), Ok("4:30/km"));
        assert_eq!(pace(4.9999).as_deref(), Ok("5:00/km"));
        assert_eq!(pace(4.0083333333).as_deref(), Ok("4:00/km"));
        assert_eq!(pace(0.0).as_deref(), Ok("0:00/km"));
        assert_eq!(pace(-0.0).as_deref(), Ok("0:00/km"));
        assert_eq!(pace(-2.5).as_deref(), Ok("-2:-30/km"));
        assert_eq!(pace(-0.5).as_deref(), Ok("0:-30/km"));
        assert_eq!(pace(5.0 + 0.5 / 60.0).as_deref(), Ok("5:01/km"));
        assert_eq!(pace(4.525).as_deref(), Ok("4:32/km"));
        assert_eq!(pace(2.5083333333333333).as_deref(), Ok("2:30/km"));
        assert_eq!(
            pace(9_007_199_254_740_992.0).as_deref(),
            Ok("9007199254740992:00/km")
        );
        assert_eq!(pace(1e300).map(|s| s.len()), Ok(301 + ":00/km".len()));
        assert!(pace(f64::NAN).is_err_and(|e| e.starts_with("ValueError")));
        assert!(pace(f64::INFINITY).is_err_and(|e| e.starts_with("OverflowError")));
        assert_eq!(format_pace(REAL, &json!(true)).as_deref(), Ok("1:00/km"));
    }

    #[test]
    fn f0_is_half_even() {
        let f = |x: f64| fmt_f0(REAL, &json!(x)).unwrap();
        assert_eq!(
            [f(0.5), f(1.5), f(2.5), f(-2.5), f(-0.4), f(249.5)],
            ["0", "2", "2", "-2", "-0", "250"]
        );
        assert_eq!(fmt_f0(REAL, &float_value(f64::NAN)).as_deref(), Ok("nan"));
        assert_eq!(
            fmt_f0(REAL, &float_value(f64::NEG_INFINITY)).as_deref(),
            Ok("-inf")
        );
        assert_eq!(fmt_f0(REAL, &json!(7)).as_deref(), Ok("7"));
        assert!(fmt_f0(REAL, &json!("x")).is_err_and(|e| e.contains("'str'")));
    }

    #[test]
    fn context_lists_only_what_the_profile_lacks() {
        let est = estimate(
            json!(250.5),
            json!(4.5),
            json!(170.0),
            json!(189.0),
            json!(15000.0),
        );
        let none = format_context(REAL, &est, &NULL).unwrap();
        assert_eq!(
            none,
            "## Estimated Thresholds (auto-derived from recent training)\n\
             Computed from power-/velocity-duration curves; not yet saved to the profile.\n\
             - Critical Power (≈FTP): 250 W (confidence: high, W' 15000 J)\n\
             - Threshold Pace: 4:30/km (grade-adjusted; confidence: medium)\n\
             - Threshold HR (LTHR): 170 bpm (confidence: low)\n\
             - Max HR (observed): 189 bpm"
        );
        let profile = json!({"$object": "AthleteProfile", "attrs": {
            "threshold_power": 260, "threshold_pace_min_km": null, "threshold_hr": 0, "max_hr": 190}});
        let some = format_context(REAL, &est, &profile).unwrap();
        assert!(!some.contains("Critical Power") && !some.contains("Max HR"));
        assert!(some.contains("Threshold Pace") && some.contains("Threshold HR"));
        let full = json!({"$object": "AthleteProfile", "attrs": {
            "threshold_power": 1, "threshold_pace_min_km": 4.0, "threshold_hr": 2, "max_hr": 3}});
        assert_eq!(format_context(REAL, &est, &full).as_deref(), Ok(""));
    }

    #[test]
    fn context_harness_profile_is_a_dict() {
        let est = estimate(
            json!(1.0),
            json!(4.5),
            Value::Null,
            Value::Null,
            Value::Null,
        );
        let call = |p: Option<Value>| format_threshold_estimate_context(est.clone(), p);
        assert!(call(Some(json!([1]))).is_err_and(|e| e.contains("'list' object")));
        assert!(call(Some(json!({"a": 1}))).is_err_and(|e| e.contains("'dict' object")));
        let obj = json!({"$object": "AthleteProfile", "attrs": {"threshold_pace_min_km": 4.0}});
        assert!(
            call(Some(obj)).is_err_and(
                |e| e.contains("'dict' object has no attribute 'threshold_pace_min_km'")
            )
        );
        assert!(call(Some(json!(""))).is_ok() && call(None).is_ok());
        assert!(
            format_threshold_estimate_context(Value::Null, None).is_err_and(
                |e| e == "AttributeError: 'NoneType' object has no attribute 'critical_power'"
            )
        );
    }

    #[test]
    fn context_errors_follow_evaluation_order() {
        let est = estimate(
            json!({"$num": "Infinity"}),
            json!({"$num": "NaN"}),
            Value::Null,
            Value::Null,
            Value::Null,
        );
        assert_eq!(
            format_context(REAL, &est, &NULL),
            Err("ValueError: cannot convert float NaN to integer".to_string())
        );
        let est = estimate(
            Value::Null,
            json!({"$num": "-Infinity"}),
            Value::Null,
            Value::Null,
            Value::Null,
        );
        assert!(format_context(REAL, &est, &NULL).is_err_and(|e| e.starts_with("OverflowError")));
        let est = estimate(
            json!({"$undefined": true}),
            Value::Null,
            Value::Null,
            json!({"$num": "-0"}),
            Value::Null,
        );
        assert_eq!(
            format_context(REAL, &est, &NULL).unwrap().lines().last(),
            Some("- Max HR (observed): -0 bpm")
        );
    }

    type Run = (Result<Vec<String>, String>, Vec<(String, Value)>);

    fn run(est: &Value, fields: Option<&Value>) -> Run {
        let mut set = Vec::new();
        let out = apply(REAL, est, fields, &mut |n, v| {
            set.push((n.to_string(), v));
            Ok(())
        });
        (out, set)
    }

    #[test]
    fn apply_casts_and_filters() {
        let est = estimate(
            json!(250.9),
            json!(4),
            json!(-0.5),
            json!(189.0),
            Value::Null,
        );
        let (out, set) = run(&est, None);
        let names: Vec<&str> = set.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(out.unwrap(), names);
        assert_eq!(
            names,
            [
                "threshold_power",
                "threshold_pace_min_km",
                "threshold_hr",
                "max_hr"
            ]
        );
        assert_eq!(set[0].1, json!(250));
        assert_eq!(set[1].1, json!(4.0));
        assert_eq!(set[2].1, json!(0));
        let only = json!(["max_hr", 5]);
        assert_eq!(run(&est, Some(&only)).0.unwrap(), ["max_hr"]);
        assert!(run(&est, Some(&json!([]))).0.unwrap().is_empty());
        // `name in "..."` is a substring test, `name in dict` a key test.
        assert_eq!(
            run(&est, Some(&json!("max_hr,threshold_hr")))
                .0
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            run(&est, Some(&json!({"max_hr": 1}))).0.unwrap(),
            ["max_hr"]
        );
        assert!(
            run(&est, Some(&json!(3)))
                .0
                .is_err_and(|e| e == "TypeError: argument of type 'int' is not iterable")
        );
        assert!(
            run(&est, Some(&json!({"$undefined": true})))
                .0
                .unwrap()
                .len()
                == 4
        );
    }

    #[test]
    fn apply_cast_errors_and_big_values() {
        let est = estimate(
            json!(1e20),
            Value::Null,
            json!({"$num": "NaN"}),
            Value::Null,
            Value::Null,
        );
        let (out, set) = run(&est, None);
        assert_eq!(set[0].1, json!({"$int": "100000000000000000000"}));
        assert_eq!(
            out,
            Err("ValueError: cannot convert float NaN to integer".to_string())
        );
        let est = estimate(
            Value::Null,
            json!({"$num": "Infinity"}),
            Value::Null,
            Value::Null,
            Value::Null,
        );
        assert!(run(&est, None).0.is_ok(), "float(inf) is fine");
        let est = estimate(
            Value::Null,
            Value::Null,
            Value::Null,
            json!({"$num": "-Infinity"}),
            Value::Null,
        );
        assert!(
            run(&est, None)
                .0
                .is_err_and(|e| e.starts_with("OverflowError"))
        );
        let est = estimate(
            json!("12"),
            json!("4.5"),
            json!(" -7 "),
            json!(true),
            Value::Null,
        );
        let (_, set) = run(&est, None);
        assert_eq!(
            set.iter().map(|(_, v)| v.clone()).collect::<Vec<_>>(),
            [json!(12), json!(4.5), json!(-7), json!(1)]
        );
        let est = estimate(
            json!("x"),
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
        );
        assert!(
            run(&est, None)
                .0
                .is_err_and(|e| e == "ValueError: invalid literal for int() with base 10: 'x'")
        );
    }

    #[test]
    fn apply_harness_profile_never_accepts_setattr() {
        let est = estimate(
            Value::Null,
            json!(4.5),
            Value::Null,
            Value::Null,
            Value::Null,
        );
        for (profile, ty) in [
            (Value::Null, "NoneType"),
            (json!([]), "list"),
            (json!({}), "dict"),
            (json!("x"), "str"),
            (json!(0), "int"),
            (json!(true), "bool"),
            (json!({"$object": "AthleteProfile", "attrs": {}}), "dict"),
        ] {
            assert_eq!(
                apply_estimate_to_profile(profile, est.clone(), None),
                Err(format!(
                    "AttributeError: '{ty}' object has no attribute 'threshold_pace_min_km'"
                ))
            );
        }
        let none = estimate(
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Null,
        );
        assert_eq!(apply_estimate_to_profile(json!({}), none, None), Ok(vec![]));
        assert!(
            apply_estimate_to_profile(Value::Null, json!([1]), None).is_err_and(
                |e| e == "AttributeError: 'list' object has no attribute 'critical_power'"
            )
        );
        assert!(
            apply_estimate_to_profile(
                Value::Null,
                json!({"$object": "ThresholdEstimate", "attrs": {}}),
                None
            )
            .is_err_and(|e| e
                == "AttributeError: 'ThresholdEstimate' object has no attribute 'critical_power'")
        );
    }

    #[test]
    fn matches_original_on_real_objects() {
        // Fixtures: rust/tools/gen_threshold_fixtures.py ran the ORIGINAL on real
        // ThresholdEstimate dataclasses and real AthleteProfile ORM objects.
        let raw = include_str!("../fixtures/threshold.json");
        let cases: Vec<Value> = serde_json::from_str(raw).unwrap();
        assert!(cases.len() > 100, "fixtures missing");
        for c in &cases {
            let est = &c["estimate"];
            let profile = &c["profile"];
            let got = format_context(REAL, est, profile).unwrap();
            assert_eq!(got, c["format"].as_str().unwrap(), "format {c}");
            let bare = format_context(REAL, est, &NULL).unwrap();
            assert_eq!(bare, c["format_none"].as_str().unwrap(), "format_none {c}");
            let fields = c.get("fields").filter(|f| !f.is_null());
            let mut set = Map::new();
            let applied = apply(REAL, est, fields, &mut |n, v| {
                set.insert(n.to_string(), v);
                Ok(())
            });
            let applied = applied.unwrap();
            assert_eq!(json!(applied), c["applied"], "applied {c}");
            assert_eq!(Value::Object(set), c["after"], "after {c}");
        }
    }
}
