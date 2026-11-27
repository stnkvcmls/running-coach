//! Python/pydantic/Starlette behaviours the plan and races routes depend on: request value
//! parsing (what FastAPI accepts for `int`/`float` path and query parameters), the 422 error
//! bodies, `sum()` of floats, `float()`, and printing JSON the way Python prints floats.

use axum::Json;
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

/// Starlette's path decoding: `%XX` to bytes, then UTF-8 with replacement characters.
pub fn percent_decode(raw: &str, plus_is_space: bool) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() && bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("00");
                out.push(u8::from_str_radix(hex, 16).unwrap_or(0));
                i += 3;
            }
            b'+' if plus_is_space => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `parse_qsl(query, keep_blank_values=True)` collapsed to `{name: last value}` like
/// Starlette's `QueryParams` (the last repeated key wins).
pub fn query_params(raw: Option<&str>) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for part in raw.unwrap_or("").split('&') {
        if part.is_empty() {
            continue;
        }
        let (name, value) = part.split_once('=').unwrap_or((part, ""));
        map.insert(percent_decode(name, true), percent_decode(value, true));
    }
    map
}

/// A parsed pydantic `int` (lax mode, from a string).
#[derive(Debug, PartialEq)]
pub enum IntParse {
    Ok(i64),
    /// A valid Python int beyond i64 (negative when `.0 < 0`), carried as the nearest float.
    Big(f64),
    /// More than 4300 digits (`int_parsing_size`).
    TooLong,
    Invalid,
}

/// Digits with single underscores between digits, as Python `int()` allows.
fn clean_digits(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut prev_digit = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() {
            out.push(c);
            prev_digit = true;
        } else if c == '_' && prev_digit && chars.peek().is_some_and(char::is_ascii_digit) {
            prev_digit = false;
        } else {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// What pydantic-core accepts for an `int` from text: trimmed, optional sign, digits with
/// underscores, and an all-zero fraction (`76.0`). No exponent, no bare `.`.
pub fn parse_int(raw: &str) -> IntParse {
    let text = raw.trim();
    let (negative, body) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let (whole, fraction) = body.split_once('.').map_or((body, None), |(w, f)| (w, Some(f)));
    if fraction.is_some_and(|f| f.is_empty() || !f.chars().all(|c| c == '0')) {
        return IntParse::Invalid;
    }
    let Some(digits) = clean_digits(whole) else { return IntParse::Invalid };
    if digits.len() > 4300 {
        return IntParse::TooLong;
    }
    let signed = if negative { format!("-{digits}") } else { digits };
    match signed.parse::<i64>() {
        Ok(v) => IntParse::Ok(v),
        Err(_) => IntParse::Big(signed.parse::<f64>().unwrap_or(f64::NAN)),
    }
}

/// What pydantic-core accepts for a `float` from text: trimmed; Rust's float grammar (which
/// also reads `inf`/`nan`) after dropping underscores that sit between two other characters.
pub fn parse_float(raw: &str) -> Option<f64> {
    let text = raw.trim();
    let chars: Vec<char> = text.chars().collect();
    let mut cleaned = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if c == '_' {
            let ok = i > 0 && i + 1 < chars.len() && chars[i - 1] != '_' && chars[i + 1] != '_';
            if !ok {
                return None;
            }
        } else {
            cleaned.push(c);
        }
    }
    cleaned.parse::<f64>().ok()
}

/// Python's `float(str)`: strip, underscores only between digits, then the usual grammar.
pub fn py_float_str(raw: &str) -> Option<f64> {
    let text = raw.trim();
    let chars: Vec<char> = text.chars().collect();
    let mut cleaned = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if c == '_' {
            let ok = i > 0 && i + 1 < chars.len() && chars[i - 1].is_ascii_digit() && chars[i + 1].is_ascii_digit();
            if !ok {
                return None;
            }
        } else {
            cleaned.push(c);
        }
    }
    cleaned.parse::<f64>().ok()
}

/// Python's `float(value)` for a decoded JSON value: numbers, bools and numeric strings work;
/// anything else is a `TypeError`/`ValueError` (`None` here).
pub fn py_float(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::String(s) => py_float_str(s),
        _ => None,
    }
}

/// `isinstance(x, (int, float))` (bools count) as a number.
pub fn py_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

/// Python truthiness of a decoded JSON value.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `a or b or c`: the first truthy value, else the last one.
pub fn first_truthy<'a>(values: &[&'a Value]) -> &'a Value {
    values.iter().find(|v| truthy(v)).or(values.last()).copied().unwrap_or(&Value::Null)
}

/// Python 3.12's `sum()` of floats (Neumaier compensated summation).
pub fn py_sum(values: impl IntoIterator<Item = f64>) -> f64 {
    let (mut total, mut comp) = (0.0_f64, 0.0_f64);
    for x in values {
        let t = total + x;
        if total.abs() >= x.abs() {
            comp += (total - t) + x;
        } else {
            comp += (x - t) + total;
        }
        total = t;
    }
    if comp != 0.0 && comp.is_finite() { total + comp } else { total }
}

/// Python `round(x, n)` for a float: exact decimal rounding, ties to even.
pub fn round_n(x: f64, n: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{x:.n$}").parse::<f64>().unwrap_or(x)
}

/// A FastAPI 422 response.
pub fn validation_error(errors: Vec<Value>) -> Response {
    (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({ "detail": errors }))).into_response()
}

pub fn int_error(loc: [&str; 2], input: &str, too_long: bool) -> Value {
    let (kind, msg) = if too_long {
        ("int_parsing_size", "Unable to parse input string as an integer, exceeded maximum size")
    } else {
        ("int_parsing", "Input should be a valid integer, unable to parse string as an integer")
    };
    json!({"type": kind, "loc": loc, "msg": msg, "input": input})
}

pub fn float_error(loc: [&str; 2], input: &str) -> Value {
    json!({"type": "float_parsing", "loc": loc,
           "msg": "Input should be a valid number, unable to parse string as a number", "input": input})
}

pub fn pattern_error(loc: [&str; 2], pattern: &str, input: &str) -> Value {
    json!({"type": "string_pattern_mismatch", "loc": loc,
           "msg": format!("String should match pattern '{pattern}'"), "input": input,
           "ctx": {"pattern": pattern}})
}

/// `repr(float)` as Python's `json.dumps` prints it.
pub fn float_repr(x: f64) -> String {
    let sci = format!("{x:e}");
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let (sign, mantissa) = mantissa.strip_prefix('-').map_or(("", mantissa), |m| ("-", m));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    if (-4..16).contains(&exp) {
        let body = if exp >= 0 {
            let int_len = exp as usize + 1;
            if digits.len() <= int_len {
                format!("{digits}{}.0", "0".repeat(int_len - digits.len()))
            } else {
                format!("{}.{}", &digits[..int_len], &digits[int_len..])
            }
        } else {
            format!("0.{}{digits}", "0".repeat((-exp - 1) as usize))
        };
        format!("{sign}{body}")
    } else {
        let frac = if digits.len() > 1 { format!(".{}", &digits[1..]) } else { String::new() };
        format!("{sign}{}{frac}e{}{:02}", &digits[..1], if exp < 0 { '-' } else { '+' }, exp.abs())
    }
}

/// Compact JSON text of `value` with floats printed like Python; `None` when a float is not
/// finite (Starlette's `allow_nan=False` makes that a 500).
pub fn to_json(value: &Value) -> Option<String> {
    let mut out = String::new();
    write_json(value, &mut out)?;
    Some(out)
}

fn write_json(value: &Value, out: &mut String) -> Option<()> {
    match value {
        Value::Number(n) if n.is_f64() => {
            let f = n.as_f64()?;
            if !f.is_finite() {
                return None;
            }
            out.push_str(&float_repr(f));
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => write_object(map, out)?,
        other => out.push_str(&serde_json::to_string(other).ok()?),
    }
    Some(())
}

fn write_object(map: &Map<String, Value>, out: &mut String) -> Option<()> {
    out.push('{');
    for (i, (key, item)) in map.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&serde_json::to_string(key).ok()?);
        out.push(':');
        write_json(item, out)?;
    }
    out.push('}');
    Some(())
}

/// A 200 JSON response printed like FastAPI, or the bare 500 when a float is not finite.
pub fn json_response(value: &Value) -> Response {
    match to_json(value) {
        Some(body) => ([(CONTENT_TYPE, "application/json")], body).into_response(),
        None => crate::error::ApiError::Internal("non-finite float in response".into()).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ints_follow_pydantic() {
        assert_eq!(parse_int(" +76 "), IntParse::Ok(76));
        assert_eq!(parse_int("7_6"), IntParse::Ok(76));
        assert_eq!(parse_int("76.00"), IntParse::Ok(76));
        assert_eq!(parse_int("-0"), IntParse::Ok(0));
        assert_eq!(parse_int("\u{a0}76\u{3000}"), IntParse::Ok(76));
        for bad in ["76.", ".0", "76.5", "1e2", "0x10", "7__6", "_7", "7_", "", "+", "٧٦", "7 6", "76.0e0"] {
            assert_eq!(parse_int(bad), IntParse::Invalid, "{bad}");
        }
        assert_eq!(parse_int("9223372036854775807"), IntParse::Ok(i64::MAX));
        assert_eq!(parse_int("9223372036854775808"), IntParse::Big(9.223372036854775808e18));
        assert_eq!(parse_int(&"9".repeat(4300)), IntParse::Big(f64::INFINITY));
        assert_eq!(parse_int(&"9".repeat(4301)), IntParse::TooLong);
    }

    #[test]
    fn floats_follow_pydantic() {
        for (text, want) in [("1_0", 10.0), ("1_0.5", 10.5), (" 5 ", 5.0), (".5", 0.5), ("5.", 5.0), ("1e2", 100.0), ("1_e2", 1e2)] {
            assert_eq!(parse_float(text), Some(want), "{text}");
        }
        assert!(parse_float("Infinity").is_some_and(f64::is_infinite));
        assert!(parse_float("-nan").is_some_and(f64::is_nan));
        assert_eq!(parse_float("1e400"), Some(f64::INFINITY));
        for bad in ["1__0", "_1", "1_", ".", "1e", "e2", "0x10", "+", "", "1,5", "٥", "1 0"] {
            assert_eq!(parse_float(bad), None, "{bad}");
        }
        assert_eq!(py_float_str("1_e2"), None);
        assert_eq!(py_float_str("1_0"), Some(10.0));
    }

    #[test]
    fn queries_decode_like_starlette() {
        let q = query_params(Some("a=1&b=x%20y+z&a=2&c&=&%FF=%FF"));
        assert_eq!(q["a"], "2");
        assert_eq!(q["b"], "x y z");
        assert_eq!(q["c"], "");
        assert_eq!(q["\u{fffd}"], "\u{fffd}");
        assert_eq!(percent_decode("76%00", false), "76\u{0}");
        assert_eq!(percent_decode("%4", false), "%4");
    }

    #[test]
    fn floats_print_like_python() {
        for (x, want) in [
            (1.0, "1.0"), (0.5, "0.5"), (9500.0, "9500.0"), (1e15, "1000000000000000.0"), (1e16, "1e+16"),
            (1.5e20, "1.5e+20"), (0.0001, "0.0001"), (0.00001, "1e-05"), (1.23e-7, "1.23e-07"), (-2.5, "-2.5"),
            (0.0, "0.0"), (-0.0, "-0.0"), (123456.789, "123456.789"), (1e-4, "0.0001"),
        ] {
            assert_eq!(float_repr(x), want);
        }
        assert_eq!(to_json(&json!({"a": [1, 2.0, null], "b": "é\n"})).as_deref(), Some("{\"a\":[1,2.0,null],\"b\":\"é\\n\"}"));
    }

    #[test]
    fn sum_is_compensated() {
        assert_eq!(py_sum([0.1, 0.2, 0.3]), 0.6);
        assert_eq!(py_sum([1e100, 1.0, -1e100]), 1.0);
    }

    #[test]
    fn round_ties_even() {
        assert_eq!(round_n(0.25, 1), 0.2);
        assert_eq!(round_n(2.5, 0), 2.0);
    }
}
