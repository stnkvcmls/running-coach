//! Python semantics over `serde_json::Value`, for the places where `garmin_sync.py` touches Garmin payloads
//! with `.get`, truthiness, arithmetic, `str()` and SQLite binds, and where a weird payload must fail (or not)
//! exactly as the original does.

use chrono::{NaiveDate, NaiveDateTime};
use serde_json::{Map, Value};
use sqlx::query::Query;
use sqlx::sqlite::{Sqlite, SqliteArguments};

use super::{Fault, Res};
use crate::routes::activities::pyval::repr_float;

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

/// Python truthiness.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

static NULL: Value = Value::Null;

/// `x.get(key)`: `AttributeError` unless `x` is a dict; a missing key is `None`.
pub fn dget<'a>(v: &'a Value, key: &str) -> Res<&'a Value> {
    match v {
        Value::Object(o) => Ok(o.get(key).unwrap_or(&NULL)),
        other => Err(Fault::py("AttributeError", format!("'{}' object has no attribute 'get'", type_name(other)))),
    }
}

/// Whether the key is present (`key in x`, `x.get(key, default)` distinguishing absent from null).
pub fn has_key(v: &Value, key: &str) -> bool {
    v.as_object().is_some_and(|o| o.contains_key(key))
}

/// `x.get(key, {})`: an absent key is an empty dict, a present null stays `None`.
pub fn dget_or_empty<'a>(v: &'a Value, key: &str, empty: &'a Value) -> Res<&'a Value> {
    match v {
        Value::Object(o) => Ok(o.get(key).unwrap_or(empty)),
        other => Err(Fault::py("AttributeError", format!("'{}' object has no attribute 'get'", type_name(other)))),
    }
}

/// `a or b or c ...`: the first truthy operand, else the last operand.
pub fn or_chain<'a>(candidates: &[&'a Value]) -> &'a Value {
    candidates.iter().find(|v| truthy(v)).or(candidates.last()).copied().unwrap_or(&NULL)
}

/// `a or b or default`.
pub fn or_default(candidates: &[&Value], default: Value) -> Value {
    candidates.iter().find(|v| truthy(v)).map_or(default, |v| (*v).clone())
}

pub fn null() -> &'static Value {
    &NULL
}

/// The value as an `int`/`float`/`bool` operand of arithmetic or comparison; `TypeError` otherwise.
pub fn num(v: &Value, what: &str) -> Res<f64> {
    match v {
        Value::Number(n) => Ok(n.as_f64().unwrap_or(0.0)),
        Value::Bool(b) => Ok(f64::from(u8::from(*b))),
        other => Err(Fault::py("TypeError", format!("{what}: unsupported operand type(s) for 'NoneType' and '{}'", type_name(other)))),
    }
}

/// `isinstance(v, (int, float))` (bools count).
pub fn is_number(v: &Value) -> bool {
    matches!(v, Value::Number(_) | Value::Bool(_))
}

/// `a + b` for two JSON values: numbers add, strings concatenate, anything else is a `TypeError`.
pub fn add(a: &Value, b: &Value) -> Res<Value> {
    match (a, b) {
        (Value::String(x), Value::String(y)) => Ok(Value::String(format!("{x}{y}"))),
        _ if is_number(a) && is_number(b) => {
            let both_int = |v: &Value| matches!(v, Value::Bool(_)) || v.as_i64().is_some();
            if both_int(a) && both_int(b) {
                let int = |v: &Value| v.as_i64().unwrap_or_else(|| i64::from(v.as_bool().unwrap_or(false)));
                Ok(Value::from(int(a) + int(b)))
            } else {
                Ok(serde_json::Number::from_f64(num(a, "add")? + num(b, "add")?).map_or(Value::Null, Value::Number))
            }
        }
        _ => Err(Fault::py("TypeError", format!("unsupported operand type(s) for +: '{}' and '{}'", type_name(a), type_name(b)))),
    }
}

/// `str(v)` for scalars (what an f-string prints); containers use a close approximation of `repr`.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) if n.is_f64() => n.as_f64().map_or_else(|| n.to_string(), repr_float),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(a) => format!("[{}]", a.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => {
            format!("{{{}}}", o.iter().map(|(k, x)| format!("{}: {}", py_repr(&Value::String(k.clone())), py_repr(x))).collect::<Vec<_>>().join(", "))
        }
    }
}

/// `repr(v)` of a decoded JSON value.
pub fn py_repr(v: &Value) -> String {
    match v {
        Value::String(s) => {
            let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
            let body: String = s
                .chars()
                .map(|c| match c {
                    '\\' => "\\\\".to_string(),
                    '\n' => "\\n".to_string(),
                    '\r' => "\\r".to_string(),
                    '\t' => "\\t".to_string(),
                    c if c == quote => format!("\\{c}"),
                    c => c.to_string(),
                })
                .collect();
            format!("{quote}{body}{quote}")
        }
        other => py_str(other),
    }
}

/// `int(x)` of a float: truncation toward zero.
pub fn int_trunc(x: f64) -> i64 {
    x.trunc() as i64
}

/// `round(x, n)` (correctly rounded decimal repr, ties to even on the exact binary value).
pub fn round_n(x: f64, n: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{x:.n$}").parse().unwrap_or(x)
}

/// The value bound for an `Integer`/`Float`/`Text`/`Boolean` column as sqlite3 binds the Python object;
/// a list or dict is `sqlite3.InterfaceError` ("Error binding parameter").
pub fn bind<'q>(q: Query<'q, Sqlite, SqliteArguments<'q>>, v: &Value) -> Res<Query<'q, Sqlite, SqliteArguments<'q>>> {
    Ok(match v {
        Value::Null => q.bind(None::<i64>),
        Value::Bool(b) => q.bind(i64::from(*b)),
        Value::Number(n) => match (n.as_i64(), n.as_f64()) {
            (Some(i), _) => q.bind(i),
            (None, Some(f)) => q.bind(f),
            _ => q.bind(None::<i64>),
        },
        Value::String(s) => q.bind(s.clone()),
        other => {
            return Err(Fault::py("InterfaceError", format!("Error binding parameter: type '{}' is not supported", type_name(other))));
        }
    })
}

/// SQLAlchemy's `DateTime` bind on SQLite: `YYYY-MM-DD HH:MM:SS.ffffff`.
pub fn db_dt(at: NaiveDateTime) -> String {
    crate::clock::db_timestamp(at)
}

pub fn iso_date(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// A `{"k": v, ...}` builder that keeps insertion order.
pub fn object(pairs: Vec<(&str, Value)>) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    Value::Object(m)
}

// ---- datetime.strptime for the formats of garmin_sync.py --------------------------------------------------------

/// `datetime.strptime(text, fmt)` for the directives `%Y %m %d %H %M %S %f` and literal characters; `None` where
/// Python raises `ValueError` (no match, unconverted data, invalid date/time).
pub fn strptime(text: &str, fmt: &str) -> Option<NaiveDateTime> {
    let t: Vec<char> = text.chars().collect();
    let f: Vec<char> = fmt.chars().collect();
    let (mut ti, mut fi) = (0usize, 0usize);
    let (mut year, mut month, mut day, mut hour, mut minute, mut second, mut micro) = (1900i32, 1u32, 1u32, 0u32, 0u32, 0u32, 0u32);
    let digits = |ti: &mut usize, min: usize, max: usize| -> Option<u32> {
        let start = *ti;
        while *ti < t.len() && *ti - start < max && t[*ti].is_ascii_digit() {
            *ti += 1;
        }
        (*ti - start >= min).then(|| t[start..*ti].iter().collect::<String>().parse().ok()).flatten()
    };
    while fi < f.len() {
        if f[fi] == '%' {
            fi += 1;
            match f.get(fi)? {
                'Y' => year = i32::try_from(digits(&mut ti, 4, 4)?).ok()?,
                'm' => month = digits(&mut ti, 1, 2)?,
                'd' => day = digits(&mut ti, 1, 2)?,
                'H' => hour = digits(&mut ti, 1, 2)?,
                'M' => minute = digits(&mut ti, 1, 2)?,
                'S' => second = digits(&mut ti, 1, 2)?,
                'f' => {
                    let start = ti;
                    let v = digits(&mut ti, 1, 6)?;
                    micro = v * 10u32.pow(u32::try_from(6 - (ti - start)).ok()?);
                }
                _ => return None,
            }
        } else {
            if t.get(ti) != Some(&f[fi]) {
                return None;
            }
            ti += 1;
        }
        fi += 1;
    }
    if ti != t.len() || second > 61 {
        return None;
    }
    if year < 1 {
        return None; // datetime.MINYEAR
    }
    NaiveDate::from_ymd_opt(year, month, day)?.and_hms_micro_opt(hour, minute, second.min(59), micro)
}

pub fn strptime_date(text: &str, fmt: &str) -> Option<NaiveDate> {
    strptime(text, fmt).map(|d| d.date())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn strptime_matches_python() {
        assert_eq!(strptime_date("2026-06-28", "%Y-%m-%d"), NaiveDate::from_ymd_opt(2026, 6, 28));
        assert_eq!(strptime_date("2026-6-3", "%Y-%m-%d"), NaiveDate::from_ymd_opt(2026, 6, 3));
        assert_eq!(strptime_date("2026-06-28x", "%Y-%m-%d"), None);
        assert_eq!(strptime_date("2026-02-30", "%Y-%m-%d"), None);
        assert_eq!(strptime_date("0000-01-01", "%Y-%m-%d"), None);
        let at = strptime("2026-06-28T09:00:00.5", "%Y-%m-%dT%H:%M:%S.%f");
        assert_eq!(at.map(|a| a.format("%H:%M:%S%.6f").to_string()).as_deref(), Some("09:00:00.500000"));
        assert_eq!(strptime("2026-06-28 07:10:00", "%Y-%m-%dT%H:%M:%S"), None);
    }

    #[test]
    fn python_values() {
        assert!(!truthy(&json!(0.0)) && !truthy(&json!("")) && truthy(&json!([0])));
        assert_eq!(add(&json!(2), &json!(3)).ok(), Some(json!(5)));
        assert_eq!(add(&json!(2), &json!(0.5)).ok(), Some(json!(2.5)));
        assert_eq!(add(&json!("a"), &json!("b")).ok(), Some(json!("ab")));
        assert!(add(&json!("a"), &json!(1)).is_err());
        assert_eq!(py_str(&json!(1001.0)), "1001.0");
        assert_eq!(round_n(72.45, 1), 72.5);
        assert_eq!(round_n(0.25, 1), 0.2);
    }
}
