//! The Python text and number semantics the original's f-strings and builtins rely on.
//!
//! Everything in the prompt is built with `f"{x:.1f}"`, `int()`, `round()`, `str.title()`,
//! `str.strip()` and `str(json_value)`; each has a small, exact Rust counterpart here.

use std::fmt;

use serde_json::Value;

use super::pyval::{float_repr, str_repr};

/// An exception the original would raise, or a database error. Only `Py` is ever swallowed (the
/// original wraps some calls in `except Exception`); `Sql` always propagates.
#[derive(Debug)]
pub enum Fail {
    Py(String),
    Sql(sqlx::Error),
}

impl From<sqlx::Error> for Fail {
    fn from(e: sqlx::Error) -> Self {
        Fail::Sql(e)
    }
}

pub type R<T> = Result<T, Fail>;

/// A Python exception with its message (never printed into the prompt).
pub fn py_err<T>(msg: impl Into<String>) -> R<T> {
    Err(Fail::Py(msg.into()))
}

impl Fail {
    /// The error the public API reports: an uncaught Python exception becomes a protocol error.
    pub fn into_sqlx(self) -> sqlx::Error {
        match self {
            Fail::Sql(e) => e,
            Fail::Py(msg) => sqlx::Error::Protocol(format!("the original raises: {msg}")),
        }
    }
}

/// `except Exception:` around a call: Python exceptions become `None`, database errors stay errors.
pub fn swallow<T>(r: R<T>) -> Result<Option<T>, sqlx::Error> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(Fail::Py(_)) => Ok(None),
        Err(Fail::Sql(e)) => Err(e),
    }
}

// ---- float formatting ---------------------------------------------------------------------------

/// `f"{x:.{prec}f}"`.
pub fn fixed(x: f64, prec: usize) -> String {
    if x.is_nan() {
        "nan".to_string()
    } else if x.is_infinite() {
        if x > 0.0 { "inf" } else { "-inf" }.to_string()
    } else {
        format!("{x:.prec$}")
    }
}

/// `f"{x:+.{prec}f}"`.
pub fn signed(x: f64, prec: usize) -> String {
    if x.is_nan() {
        "+nan".to_string()
    } else if x.is_infinite() {
        if x > 0.0 { "+inf" } else { "-inf" }.to_string()
    } else {
        format!("{x:+.prec$}")
    }
}

/// `f"{n:,}"`.
pub fn thousands(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

/// `int(x)`: truncation toward zero. `ValueError`/`OverflowError` for NaN and infinity.
pub fn int_of(x: f64) -> R<i64> {
    if !x.is_finite() {
        return py_err("int() of a non-finite float");
    }
    Ok(x.trunc() as i64)
}

/// `str(int(x))`: the exact digits of the truncated float, however large (`int(1e22)` is
/// 10000000000000000000000, which no `i64` holds).
pub fn int_text(x: f64) -> R<String> {
    if !x.is_finite() {
        return py_err("int() of a non-finite float");
    }
    let text = format!("{:.0}", x.trunc());
    Ok(if text == "-0" { "0".to_string() } else { text })
}

/// `date + timedelta(days=days)`: Python's `date` only spans years 1..=9999 and raises `OverflowError`
/// outside it (chrono's range is wider, and its `+` panics instead of raising).
pub fn shift_date(d: chrono::NaiveDate, days: i64) -> R<chrono::NaiveDate> {
    use chrono::Datelike;
    d.checked_add_signed(chrono::Duration::days(days))
        .filter(|x| (1..=9999).contains(&x.year()))
        .map_or_else(|| py_err("OverflowError: date value out of range"), Ok)
}

/// `round(x)` with no digits: banker's rounding to an int.
pub fn round_int(x: f64) -> R<i64> {
    if !x.is_finite() {
        return py_err("round() of a non-finite float");
    }
    Ok(x.round_ties_even() as i64)
}

/// CPython's `float_divmod`: `(a // b, a % b)` with the sign of `b` on the remainder.
pub fn divmod(a: f64, b: f64) -> (f64, f64) {
    let mut modulo = a % b;
    let mut div = (a - modulo) / b;
    if modulo != 0.0 {
        if (b < 0.0) != (modulo < 0.0) {
            modulo += b;
            div -= 1.0;
        }
    } else {
        modulo = 0.0_f64.copysign(b);
    }
    let floordiv = if div != 0.0 {
        let f = div.floor();
        if div - f > 0.5 { f + 1.0 } else { f }
    } else {
        0.0_f64.copysign(a / b)
    };
    (floordiv, modulo)
}

// ---- Python numbers (int stays int, float stays float) -------------------------------------------

/// A JSON number or bool as Python holds it: `isinstance(x, (int, float))`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Num {
    Int(i64),
    Float(f64),
}

impl Num {
    pub fn of(v: &Value) -> Option<Num> {
        match v {
            Value::Bool(b) => Some(Num::Int(i64::from(*b))),
            Value::Number(n) => match n.as_i64() {
                Some(i) => Some(Num::Int(i)),
                None => n.as_f64().map(Num::Float),
            },
            _ => None,
        }
    }

    pub fn as_f64(self) -> f64 {
        match self {
            Num::Int(i) => i as f64,
            Num::Float(f) => f,
        }
    }

    /// `x > 0`.
    pub fn positive(self) -> bool {
        self.as_f64() > 0.0
    }

    /// `x // 60`-style floor division by an int: int stays int, float stays float.
    pub fn floordiv(self, by: i64) -> Num {
        match self {
            Num::Int(i) => Num::Int(i.div_euclid(by)),
            Num::Float(f) => Num::Float(divmod(f, by as f64).0),
        }
    }

    /// `str(int(x))`.
    pub fn int_text(self) -> R<String> {
        match self {
            Num::Int(i) => Ok(i.to_string()),
            Num::Float(f) => int_text(f),
        }
    }
}

impl fmt::Display for Num {
    /// `str(x)`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Num::Int(i) => write!(f, "{i}"),
            Num::Float(x) => write!(f, "{}", float_repr(*x)),
        }
    }
}

// ---- Python values -------------------------------------------------------------------------------

/// `bool(value)` for a decoded JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0) || n.as_i64().is_some_and(|i| i != 0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `repr(value)` of a decoded JSON value.
pub fn py_repr(v: &Value) -> String {
    match v {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(_) => Num::of(v).map_or_else(String::new, |n| n.to_string()),
        Value::String(s) => str_repr(s),
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, x)| format!("{}: {}", str_repr(k), py_repr(x)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// `str(value)` of a decoded JSON value (what `f"{value}"` prints).
pub fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => py_repr(other),
    }
}

/// `float(v)` where `v` came from an `int | float` column or JSON (bool included).
pub fn type_name(v: &Value) -> &'static str {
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

// ---- strings -------------------------------------------------------------------------------------

/// `str.isspace()` for one character: Unicode White_Space plus the ASCII separators U+001C-U+001F.
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// `str.strip()`.
pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// `str.rstrip()`.
pub fn rstrip(s: &str) -> &str {
    s.trim_end_matches(is_space)
}

/// `str.title()`: the first cased letter of each run of letters is upper-cased, the rest lower-cased.
pub fn title(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut previous_is_cased = false;
    for c in s.chars() {
        let cased = c.is_uppercase() || c.is_lowercase();
        if cased {
            if previous_is_cased {
                out.extend(c.to_lowercase());
            } else {
                out.extend(c.to_uppercase());
            }
        } else {
            out.push(c);
        }
        previous_is_cased = cased;
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn fixed_rounds_half_to_even_on_the_exact_value() {
        assert_eq!(fixed(0.125, 2), "0.12");
        assert_eq!(fixed(2.5, 0), "2");
        assert_eq!(fixed(3.5, 0), "4");
        assert_eq!(fixed(-0.04, 1), "-0.0");
        assert_eq!(fixed(1.005, 2), "1.00");
        assert_eq!(fixed(f64::NAN, 1), "nan");
        assert_eq!(fixed(f64::NEG_INFINITY, 1), "-inf");
        assert_eq!(signed(0.4, 0), "+0");
        assert_eq!(signed(-12.6, 0), "-13");
        assert_eq!(signed(1.25, 1), "+1.2");
    }

    #[test]
    fn thousands_groups_like_python() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(1234567), "1,234,567");
        assert_eq!(thousands(-12345), "-12,345");
    }

    #[test]
    fn divmod_follows_cpython() {
        assert_eq!(divmod(125.0, 60.0), (2.0, 5.0));
        assert_eq!(divmod(-5.0, 60.0), (-1.0, 55.0));
        assert_eq!(divmod(59.999, 60.0).0, 0.0);
        assert_eq!(divmod(0.3, 0.1).0, 2.0);
    }

    #[test]
    fn int_and_float_keep_their_type_through_floor_division() {
        assert_eq!(Num::Int(270).floordiv(60).to_string(), "4");
        assert_eq!(Num::Float(270.5).floordiv(60).to_string(), "4.0");
        assert_eq!(Num::Int(-1).floordiv(60).to_string(), "-1");
        assert_eq!(Num::of(&json!(true)), Some(Num::Int(1)));
        assert_eq!(Num::of(&json!("x")), None);
    }

    #[test]
    fn str_of_json_values_matches_python() {
        assert_eq!(py_str(&json!(null)), "None");
        assert_eq!(py_str(&json!(true)), "True");
        assert_eq!(py_str(&json!(3)), "3");
        assert_eq!(py_str(&json!(3.0)), "3.0");
        assert_eq!(py_str(&json!(1e22)), "1e+22");
        assert_eq!(py_str(&json!("é")), "é");
        assert_eq!(py_str(&json!([1, "a", null, [2.5]])), "[1, 'a', None, [2.5]]");
        assert_eq!(py_str(&json!({"a": "it's", "b": false})), "{'a': \"it's\", 'b': False}");
    }

    #[test]
    fn truthiness_matches_python() {
        for (v, t) in [
            (json!(null), false),
            (json!(0), false),
            (json!(0.0), false),
            (json!(""), false),
            (json!([]), false),
            (json!({}), false),
            (json!(false), false),
            (json!(0.1), true),
            (json!("0"), true),
            (json!([0]), true),
        ] {
            assert_eq!(truthy(&v), t, "{v}");
        }
    }

    #[test]
    fn title_and_strip_follow_python() {
        assert_eq!(title("above avg"), "Above Avg");
        assert_eq!(title("BALANCED"), "Balanced");
        assert_eq!(title("don't stop-me 2nd"), "Don'T Stop-Me 2Nd");
        assert_eq!(title("élan vital"), "Élan Vital");
        assert_eq!(strip("\u{1f} x \u{a0}\n"), "x");
        assert_eq!(rstrip("a b \t"), "a b");
    }

    #[test]
    fn int_text_keeps_every_digit() {
        assert_eq!(int_text(1e22 / 60.0).ok().as_deref(), Some("166666666666666655744"));
        assert_eq!(int_text(-0.5).ok().as_deref(), Some("0"));
        assert_eq!(int_text(-2.9).ok().as_deref(), Some("-2"));
        assert!(int_text(f64::NAN).is_err());
        assert_eq!(Num::Float(1.5e300).int_text().map(|t| t.len()).ok(), Some(301));
    }

    #[test]
    fn rounding_helpers_are_bankers() {
        assert_eq!(round_int(2.5).ok(), Some(2));
        assert_eq!(round_int(3.5).ok(), Some(4));
        assert_eq!(round_int(-0.5).ok(), Some(0));
        assert!(round_int(f64::INFINITY).is_err());
        assert_eq!(int_of(-2.9).ok(), Some(-2));
    }
}
