//! The Rust port of `app/training_load.py`.
//!
//! `sport_category` / `is_run` are plain string matching. The two `format_*` functions take
//! Pydantic models (`TrainingLoadPoint`, `TrainingReadiness`), which the recording harness
//! cannot rebuild, so the exported functions reproduce what the original does with a plain
//! value; the real formatting lives in `pub(crate)` functions proven by differential fixtures.
//! `estimate_tss`, `mark_activity_load_dirty`, `compute_load_series`, `current_load` and
//! `compute_readiness` take ORM objects / DB sessions and stay in Python.

#![forbid(unsafe_code)]

use serde_json::{Map, Value};

/// Sport categories for load accounting; first matching category wins.
const SPORT_CATEGORY_RULES: [(&str, &[&str]); 4] = [
    ("run", &["run", "treadmill"]),
    ("ride", &["cycling", "biking", "bike"]),
    ("swim", &["swim"]),
    ("strength", &["strength", "yoga", "pilates"]),
];

/// Port of `sport_category` (`app/training_load.py:77`).
pub fn sport_category(activity_type: Option<String>) -> Result<String, String> {
    let Some(activity_type) = activity_type.filter(|t| !t.is_empty()) else {
        return Ok("other".to_string());
    };
    let t = activity_type.to_lowercase();
    for (category, keywords) in SPORT_CATEGORY_RULES {
        if keywords.iter().any(|k| t.contains(k)) {
            return Ok(category.to_string());
        }
    }
    Ok("other".to_string())
}

/// Port of `is_run` (`app/training_load.py:91`).
pub fn is_run(activity_type: Option<String>) -> Result<bool, String> {
    Ok(sport_category(activity_type)? == "run")
}

// ---- Python value helpers ---------------------------------------------------------------------

/// The Python type name of a JSON value as the bridge delivers it.
fn value_type_name(v: &Value) -> &'static str {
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

/// A number as f64 (bool counts, as in Python); `None` for any other value.
fn as_number(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::Number(n) => n.as_f64(),
        Value::Object(o) if o.len() == 1 => {
            if let Some(Value::String(s)) = o.get("$num") {
                return Some(match s.as_str() {
                    "Infinity" => f64::INFINITY,      // recorded-literal: bridge marker text
                    "-Infinity" => f64::NEG_INFINITY, // recorded-literal: bridge marker text
                    "-0" => -0.0,
                    _ => f64::NAN,
                });
            }
            match (o.get("$float"), o.get("$int")) {
                (Some(Value::String(s)), _) | (_, Some(Value::String(s))) => s.parse().ok(),
                _ => None,
            }
        }
        _ => None,
    }
}

/// `bool(v)`.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_none_or(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => match as_number(v) {
            Some(x) => x != 0.0,
            None => !o.is_empty(),
        },
    }
}

/// `str(v)` for the scalar types the schema allows in a printed field.
fn py_str(v: &Value) -> Result<String, String> {
    match v {
        Value::Null => Ok("None".to_string()),
        Value::Bool(b) => Ok(String::from(if *b { "True" } else { "False" })),
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) if !n.is_f64() => Ok(n.to_string()),
        Value::Object(o) if matches!(o.get("$int"), Some(Value::String(_))) => Ok(o
            .get("$int")
            .and_then(Value::as_str)
            .unwrap_or("0")
            .to_string()),
        other => Err(format!(
            "TypeError: cannot render a '{}' field",
            value_type_name(other)
        )),
    }
}

/// `format(v, f"{'+' if plus}.{prec}f")`.
fn fmt_f(v: &Value, prec: usize, plus: bool) -> Result<String, String> {
    let Some(x) = as_number(v) else {
        return Err(match v {
            Value::String(_) => {
                "ValueError: Unknown format code 'f' for object of type 'str'".to_string()
            }
            other => format!(
                "TypeError: unsupported format string passed to {}.__format__",
                value_type_name(other)
            ),
        });
    };
    let sign = if plus { "+" } else { "" };
    Ok(if x.is_nan() {
        format!("{sign}nan")
    } else if x.is_infinite() {
        if x > 0.0 {
            format!("{sign}inf")
        } else {
            "-inf".to_string()
        }
    } else if plus {
        format!("{x:+.prec$}")
    } else {
        format!("{x:.prec$}")
    })
}

/// The attributes of a `{"$object": cls, "attrs": {...}}` value; anything else is a plain
/// Python object without the attribute `first`.
fn instance<'a>(v: &'a Value, first: &str) -> Result<(&'a str, &'a Map<String, Value>), String> {
    if let Value::Object(o) = v
        && let (Some(Value::String(cls)), Some(Value::Object(attrs))) =
            (o.get("$object"), o.get("attrs"))
    {
        return Ok((cls, attrs));
    }
    Err(format!(
        "AttributeError: '{}' object has no attribute '{first}'",
        value_type_name(v)
    ))
}

fn attr<'a>(cls: &str, attrs: &'a Map<String, Value>, name: &str) -> Result<&'a Value, String> {
    attrs
        .get(name)
        .ok_or_else(|| format!("AttributeError: '{cls}' object has no attribute '{name}'"))
}

/// What the original does with an argument that is not a rebuilt model: `None` gives `""`,
/// anything else is a plain value that lacks `first`.
fn plain_argument(arg: Option<&Value>, first: &str) -> Result<String, String> {
    match arg {
        None | Some(Value::Null) => Ok(String::new()),
        Some(other) => {
            // `$object` shapes stand for Pydantic models, which the original sees as dicts.
            let shown = match other {
                Value::Object(o) if o.contains_key("$object") => "dict",
                v => value_type_name(v),
            };
            // recorded-literal: CPython's own AttributeError text
            Err(format!(
                "AttributeError: '{shown}' object has no attribute '{first}'"
            ))
        }
    }
}

// ---- format_training_load_context -------------------------------------------------------------

/// `classify_tsb(tsb)[0]` mapped through `_interpret_tsb`.
fn interpret_tsb(tsb: f64) -> &'static str {
    // NaN fails every comparison and lands on the last branch, as in Python.
    if tsb > 15.0 {
        "very fresh / detraining risk"
    } else if tsb > 5.0 {
        "fresh, tapered"
    } else if tsb >= -10.0 {
        "neutral / race-ready range"
    } else if tsb >= -30.0 {
        "productive training fatigue"
    } else {
        "high fatigue \u{2014} overreaching risk"
    }
}

/// `_interpret_acwr`: `classify_acwr` zone mapped to text.
fn interpret_acwr(acwr: f64) -> &'static str {
    if acwr > 1.5 {
        "large load spike \u{2014} significant overreaching"
    } else if acwr > 1.3 {
        "elevated load \u{2014} monitor fatigue"
    } else if acwr >= 0.8 {
        "steady progression \u{2014} balanced training zone"
    } else {
        "low / detraining risk"
    }
}

/// Port of `format_training_load_context` (`app/training_load.py:714`).
///
/// A `TrainingLoadPoint` is a Pydantic model, which the recording harness hands to the original
/// as a plain dict, so the original raises on `point.ctl` for anything but `None`. The real
/// formatting is `format_load_point`, proven by `tests::load_formatter_matches_original`.
pub fn format_training_load_context(point: Option<serde_json::Value>) -> Result<String, String> {
    plain_argument(point.as_ref(), "ctl")
}

/// The real `format_training_load_context`, over a `{"$object": ..., "attrs": ...}` value.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "called by the Rust app once its routes are ported; proven by tests::load_formatter_matches_original"
    )
)]
pub(crate) fn format_load_point(point: &Value) -> Result<String, String> {
    if matches!(point, Value::Null) {
        return Ok(String::new());
    }
    let (cls, a) = instance(point, "ctl")?;
    let at = |name: &str| attr(cls, a, name);
    let number = |name: &str| -> Result<f64, String> {
        // The format call has already accepted the value, so it is a number.
        Ok(as_number(at(name)?).unwrap_or(f64::NAN))
    };

    let mut lines = vec![
        "## Training Load".to_string(),
        format!("- Fitness (CTL, 42d): {}", fmt_f(at("ctl")?, 0, false)?),
        format!("- Fatigue (ATL, 7d): {}", fmt_f(at("atl")?, 0, false)?),
    ];
    let tsb_text = fmt_f(at("tsb")?, 0, true)?;
    lines.push(format!(
        "- Form (TSB = CTL \u{2212} ATL): {tsb_text} ({})",
        interpret_tsb(number("tsb")?)
    ));
    let acwr = at("acwr")?;
    if !acwr.is_null() {
        lines.push(format!(
            "- ACWR (ATL/CTL): {} \u{2014} {}",
            fmt_f(acwr, 2, false)?,
            interpret_acwr(number("acwr")?)
        ));
    }
    let r7 = at("ramp_rate_7d")?;
    if !r7.is_null() {
        lines.push(format!(
            "- Ramp rate (7d CTL change): {}",
            fmt_f(r7, 1, true)?
        ));
    }
    let r28 = at("ramp_rate_28d")?;
    if !r28.is_null() {
        lines.push(format!(
            "- Ramp rate (28d CTL change): {}",
            fmt_f(r28, 1, true)?
        ));
    }
    let risk = at("injury_risk")?;
    if truthy(risk) {
        lines.push(format!("- Load spike level: {}", py_str(risk)?));
    }
    if risk.as_str() == Some("high") {
        lines.push(
            "- **Load caution (mandatory)**: load spike is HIGH \u{2014} do not prescribe \
             or encourage hard/interval/tempo/long efforts until ACWR falls back \
             under 1.3; prioritize easy running and recovery."
                .to_string(),
        );
    }
    let label = at("rsb_zone_label")?;
    let recommendation = at("rsb_recommendation")?;
    if truthy(label) && truthy(recommendation) {
        lines.push(format!(
            "- Running Stress Balance: {}. {}",
            py_str(label)?,
            py_str(recommendation)?
        ));
    }
    Ok(lines.join("\n"))
}

// ---- format_readiness_context -----------------------------------------------------------------

/// `' '.join(reasons)`.
fn join_reasons(reasons: &Value) -> Result<String, String> {
    let items: Vec<Value> = match reasons {
        Value::Array(a) => a.clone(),
        Value::String(s) => s.chars().map(|c| Value::String(c.to_string())).collect(),
        Value::Object(o) if value_type_name(reasons) == "dict" => {
            o.keys().map(|k| Value::String(k.clone())).collect()
        }
        other => {
            return Err(format!(
                "TypeError: '{}' object is not iterable",
                value_type_name(other)
            ));
        }
    };
    let mut parts = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        match item {
            Value::String(s) => parts.push(s.clone()),
            other => {
                return Err(format!(
                    "TypeError: sequence item {i}: expected str instance, {} found",
                    value_type_name(other)
                ));
            }
        }
    }
    Ok(parts.join(" "))
}

/// Port of `format_readiness_context` (`app/training_load.py:745`).
///
/// A `TrainingReadiness` is a Pydantic model, which the recording harness hands to the original
/// as a plain dict, so the original raises on `readiness.score` for anything but `None`. The
/// real formatting is `format_readiness`, proven by `tests::readiness_formatter_matches_original`.
pub fn format_readiness_context(readiness: Option<serde_json::Value>) -> Result<String, String> {
    plain_argument(readiness.as_ref(), "score")
}

/// The real `format_readiness_context`, over a `{"$object": ..., "attrs": ...}` value.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "called by the Rust app once its routes are ported; proven by tests::readiness_formatter_matches_original"
    )
)]
pub(crate) fn format_readiness(readiness: &Value) -> Result<String, String> {
    if matches!(readiness, Value::Null) {
        return Ok(String::new());
    }
    let (cls, a) = instance(readiness, "score")?;
    let at = |name: &str| attr(cls, a, name);

    let mut lines = vec![
        format!(
            "- Score: {}/100 ({})",
            py_str(at("score")?)?,
            py_str(at("label")?)?
        ),
        format!("- Verdict: {}", py_str(at("verdict_label")?)?),
    ];
    let reasons = at("reasons")?;
    if truthy(reasons) {
        lines.push(format!("- Why: {}", join_reasons(reasons)?));
    }
    for (name, text) in [
        ("sleep_component", "Sleep"),
        ("recovery_component", "Recovery (stress/body battery)"),
        ("fatigue_component", "Freshness (fatigue)"),
        ("rhr_component", "Resting HR trend"),
        ("hrv_component", "HRV (vs baseline)"),
        (
            "subjective_component",
            "How the athlete says they feel (check-in)",
        ),
    ] {
        let v = at(name)?;
        if !v.is_null() {
            lines.push(format!("- {text}: {}/100", py_str(v)?));
        }
    }
    Ok(format!("## Training Readiness\n{}", lines.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixtures() -> Vec<Value> {
        // Fixtures: rust/tools/gen_training_load_fixtures.py ran the ORIGINAL on real objects.
        let raw = include_str!("../fixtures/formatters.json");
        serde_json::from_str(raw).unwrap_or_default()
    }

    #[test]
    fn load_formatter_matches_original() {
        let all = fixtures();
        let mut n = 0;
        for (i, c) in all.iter().enumerate().filter(|(_, c)| c["fn"] == "load") {
            assert_eq!(
                format_load_point(&c["input"]).as_deref(),
                Ok(c["expected"].as_str().unwrap_or("")),
                "fixture {i}"
            );
            n += 1;
        }
        assert!(n > 300, "fixtures missing");
    }

    #[test]
    fn readiness_formatter_matches_original() {
        let all = fixtures();
        let mut n = 0;
        for (i, c) in all
            .iter()
            .enumerate()
            .filter(|(_, c)| c["fn"] == "readiness")
        {
            assert_eq!(
                format_readiness(&c["input"]).as_deref(),
                Ok(c["expected"].as_str().unwrap_or("")),
                "fixture {i}"
            );
            n += 1;
        }
        assert!(n > 50, "fixtures missing");
    }

    #[test]
    fn categories_follow_rule_order() {
        let cat = |s: &str| sport_category(Some(s.to_string())).unwrap_or_default();
        assert_eq!(cat("running"), "run");
        assert_eq!(cat("Treadmill_Running"), "run");
        assert_eq!(cat("road_biking"), "ride");
        assert_eq!(cat("indoor_cycling"), "ride");
        assert_eq!(cat("lap_swimming"), "swim");
        assert_eq!(cat("yoga"), "strength");
        assert_eq!(cat("hiking"), "other");
        // "run" wins over later categories ("strength_running" matches run first).
        assert_eq!(cat("strength_running"), "run");
        assert_eq!(sport_category(None).as_deref(), Ok("other"));
        assert_eq!(sport_category(Some(String::new())).as_deref(), Ok("other"));
        assert_eq!(is_run(Some("running".into())), Ok(true));
        assert_eq!(is_run(None), Ok(false));
    }

    #[test]
    fn number_formatting_matches_python() {
        assert_eq!(fmt_f(&json!(2.5), 0, false).as_deref(), Ok("2"));
        assert_eq!(fmt_f(&json!(0.5), 0, true).as_deref(), Ok("+0"));
        assert_eq!(fmt_f(&json!({"$num": "-0"}), 0, true).as_deref(), Ok("-0"));
        assert_eq!(
            fmt_f(&json!({"$num": "NaN"}), 0, true).as_deref(),
            Ok("+nan")
        );
        assert_eq!(
            fmt_f(&json!({"$num": "Infinity"}), 1, true).as_deref(),
            Ok("+inf")
        );
        assert_eq!(fmt_f(&json!(7), 1, true).as_deref(), Ok("+7.0"));
        assert_eq!(
            fmt_f(&json!("x"), 0, false),
            Err("ValueError: Unknown format code 'f' for object of type 'str'".to_string())
        );
        assert_eq!(
            fmt_f(&Value::Null, 0, false),
            Err("TypeError: unsupported format string passed to NoneType.__format__".to_string())
        );
    }

    #[test]
    fn plain_values_have_no_attribute() {
        assert_eq!(format_training_load_context(None).as_deref(), Ok(""));
        assert_eq!(
            format_training_load_context(Some(json!({"a": 1}))),
            Err("AttributeError: 'dict' object has no attribute 'ctl'".to_string())
        );
        assert_eq!(
            format_readiness_context(Some(json!([1]))),
            Err("AttributeError: 'list' object has no attribute 'score'".to_string())
        );
        assert_eq!(
            format_readiness_context(Some(json!({"$object": "TrainingReadiness", "attrs": {}}))),
            Err("AttributeError: 'dict' object has no attribute 'score'".to_string())
        );
    }

    #[test]
    fn missing_model_attribute_is_reported() {
        assert_eq!(
            format_load_point(&json!({"$object": "TrainingLoadPoint", "attrs": {}})),
            Err("AttributeError: 'TrainingLoadPoint' object has no attribute 'ctl'".to_string())
        );
        assert_eq!(format_readiness(&Value::Null).as_deref(), Ok(""));
    }
}
