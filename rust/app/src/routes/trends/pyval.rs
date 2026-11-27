//! Python/pydantic behaviours the trends routes depend on: `round`, CPython 3.12's compensated
//! `sum`, float `repr`/`json.dumps`, FastAPI's query-string and integer validation, `strptime`.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike};
use serde_json::{Map, Value, json};

// ---- numbers -----------------------------------------------------------------------------------

/// `round(x, digits)`: correctly rounded on the exact binary value, ties to even (Rust's exact
/// float formatting does the same). NaN and infinities pass through.
pub fn round_to(x: f64, digits: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{x:.digits$}").parse::<f64>().unwrap_or(x)
}

/// `sum(list_of_floats)` as CPython 3.12 computes it (Neumaier compensated summation; the
/// first item is added to the int 0, so a lone `-0.0` becomes `0.0`). `None` for an empty list
/// (Python returns the int 0 there).
pub fn py_sum(items: &[f64]) -> Option<f64> {
    let (first, rest) = items.split_first()?;
    let mut sum = 0.0 + *first;
    let mut c = 0.0_f64;
    for &x in rest {
        let t = sum + x;
        if sum.abs() >= x.abs() {
            c += (sum - t) + x;
        } else {
            c += (x - t) + sum;
        }
        sum = t;
    }
    if c != 0.0 && c.is_finite() {
        sum += c;
    }
    Some(sum)
}

/// `repr(float)`: the shortest round-trip digits, fixed notation for 1e-4 <= |x| < 1e16 and
/// exponent notation (`1e-05`, `1.5e+16`) outside it.
pub fn float_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf" } else { "-inf" }.to_string();
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0.0" } else { "0.0" }.to_string();
    }
    let sci = format!("{:e}", x.abs());
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let decpt = exp + 1; // value = 0.DIGITS * 10^decpt
    let sign = if x < 0.0 { "-" } else { "" };
    if decpt <= -4 || decpt > 16 {
        let mut m = digits[..1].to_string();
        if digits.len() > 1 {
            m.push('.');
            m.push_str(&digits[1..]);
        }
        let e = decpt - 1;
        return format!("{sign}{m}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs());
    }
    let n = digits.len() as i32;
    let body = if decpt <= 0 {
        format!("0.{}{}", "0".repeat((-decpt) as usize), digits)
    } else if decpt >= n {
        format!("{}{}.0", digits, "0".repeat((decpt - n) as usize))
    } else {
        format!("{}.{}", &digits[..decpt as usize], &digits[decpt as usize..])
    };
    format!("{sign}{body}")
}

/// `json.dumps(value)` with Python's defaults (`", "` / `": "` separators, ASCII-only output,
/// float `repr`). Integers and floats are told apart by serde_json's number kind.
pub fn json_dumps(v: &Value) -> String {
    let mut out = String::new();
    dump(v, &mut out);
    out
}

fn dump(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => match n.as_i64() {
            Some(i) => out.push_str(&i.to_string()),
            None => match n.as_u64() {
                Some(u) => out.push_str(&u.to_string()),
                None => out.push_str(&float_repr(n.as_f64().unwrap_or(0.0))),
            },
        },
        Value::String(s) => dump_str(s, out),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                dump(x, out);
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                dump_str(k, out);
                out.push_str(": ");
                dump(x, out);
            }
            out.push('}');
        }
    }
}

fn dump_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `float(x)` for a decoded JSON value, `None` where Python raises (`TypeError`/`ValueError`).
pub fn py_float(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::String(s) => {
            let t = s.trim();
            let cleaned = if t.contains('_') { t.replace('_', "") } else { t.to_string() };
            match cleaned.to_lowercase().as_str() {
                "inf" | "+inf" | "infinity" | "+infinity" => Some(f64::INFINITY),
                "-inf" | "-infinity" => Some(f64::NEG_INFINITY),
                "nan" | "+nan" | "-nan" => Some(f64::NAN),
                other => other.parse::<f64>().ok(),
            }
        }
        _ => None,
    }
}

/// `int(s)` for a stream-curve key such as `"300"`; `None` where Python raises `ValueError`.
pub fn py_int_str(s: &str) -> Option<i64> {
    let t = s.trim();
    let (neg, digits) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let ok = !digits.is_empty()
        && !digits.starts_with('_')
        && !digits.ends_with('_')
        && !digits.contains("__")
        && digits.chars().all(|c| c.is_ascii_digit() || c == '_');
    if !ok {
        return None;
    }
    let n: i64 = digits.replace('_', "").parse().ok()?;
    Some(if neg { -n } else { n })
}

// ---- text --------------------------------------------------------------------------------------

/// `repr(str)`.
pub fn str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::new();
    out.push(quote);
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
            c if is_printable(c) => out.push(c),
            c => {
                let n = c as u32;
                if n < 0x100 {
                    out.push_str(&format!("\\x{n:02x}"));
                } else if n < 0x10000 {
                    out.push_str(&format!("\\u{n:04x}"));
                } else {
                    out.push_str(&format!("\\U{n:08x}"));
                }
            }
        }
    }
    out.push(quote);
    out
}

/// `str.isprintable()` for one character (the categories Python rejects, as far as the standard
/// library can tell: controls, separators other than the space, format characters).
fn is_printable(c: char) -> bool {
    let n = c as u32;
    if c == ' ' {
        return true;
    }
    if c.is_control() || c.is_whitespace() {
        return false;
    }
    !matches!(n,
        0xad | 0x600..=0x605 | 0x61c | 0x6dd | 0x70f | 0x180e | 0x200b..=0x200f | 0x202a..=0x202e
        | 0x2060..=0x2064 | 0x2066..=0x206f | 0xfeff | 0xfff9..=0xfffb | 0xe000..=0xf8ff
        | 0xd800..=0xdfff | 0xf0000..)
}

// ---- date and time -----------------------------------------------------------------------------

/// `datetime.strptime(s, "%Y-%m-%d")`: four-digit year, one or two digit month and day (the day
/// may also be a space and a digit), nothing left over. `None` where Python raises `ValueError`.
/// ASCII digits only (Python's `\d` would also accept other scripts' digits).
pub fn strptime_date(s: &str) -> Option<NaiveDate> {
    let b = s.as_bytes();
    let digit = |i: usize| b.get(i).copied().filter(u8::is_ascii_digit).map(|d| u32::from(d - b'0'));
    let year = (0..4).try_fold(0u32, |acc, i| digit(i).map(|d| acc * 10 + d))?;
    if b.get(4) != Some(&b'-') {
        return None;
    }
    // %m: 1[0-2] | 0[1-9] | [1-9]; the first alternative that matches wins (no retry).
    let (month, mut at) = match (digit(5), digit(6)) {
        (Some(1), Some(d @ 0..=2)) => (10 + d, 7),
        (Some(0), Some(d @ 1..=9)) => (d, 7),
        (Some(d @ 1..=9), _) => (d, 6),
        _ => return None,
    };
    if b.get(at) != Some(&b'-') {
        return None;
    }
    at += 1;
    // %d: 3[0-1] | [1-2]\d | 0[1-9] | [1-9] | ' '[1-9]
    let (day, used) = match (b.get(at).copied(), digit(at), digit(at + 1)) {
        (_, Some(3), Some(d @ 0..=1)) => (30 + d, 2),
        (_, Some(d1 @ 1..=2), Some(d2)) => (d1 * 10 + d2, 2),
        (_, Some(0), Some(d @ 1..=9)) => (d, 2),
        (_, Some(d @ 1..=9), _) => (d, 1),
        (Some(b' '), _, Some(d @ 1..=9)) => (d, 2),
        _ => return None,
    };
    if at + used != b.len() {
        return None;
    }
    if year == 0 {
        return None;
    }
    NaiveDate::from_ymd_opt(i32::try_from(year).ok()?, month, day)
}

/// A stored SQLAlchemy datetime (`YYYY-MM-DD HH:MM:SS[.ffffff]`).
pub fn parse_dt(stored: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(stored.trim(), "%Y-%m-%d %H:%M:%S%.f").ok()
}

/// A datetime as SQLAlchemy binds it into a SQLite query: `YYYY-MM-DD HH:MM:SS.ffffff`.
pub fn dt_param(at: NaiveDateTime) -> String {
    let micros = at.nanosecond() / 1000;
    format!("{} {:02}:{:02}:{:02}.{micros:06}", at.date().format("%Y-%m-%d"), at.hour(), at.minute(), at.second())
}

/// `datetime.isoformat()`.
pub fn dt_isoformat(at: NaiveDateTime) -> String {
    let micros = at.nanosecond() / 1000;
    let base = format!("{}T{:02}:{:02}:{:02}", at.date().format("%Y-%m-%d"), at.hour(), at.minute(), at.second());
    if micros == 0 { base } else { format!("{base}.{micros:06}") }
}

/// `date.isoformat()` (years below 1000 are zero padded to four digits).
pub fn date_iso(d: NaiveDate) -> String {
    format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day())
}

/// `(a - b).total_seconds()` as Python computes it: whole microseconds, then a true division.
pub fn total_seconds(a: NaiveDateTime, b: NaiveDateTime) -> f64 {
    let micros = (a - b).num_microseconds().unwrap_or(i64::MAX);
    micros as f64 / 1e6
}

// ---- the request: query string and integer parameters -------------------------------------------

/// Starlette's `request.query_params`, flattened the way a scalar FastAPI parameter reads it:
/// the last value of a repeated key wins; blank values are kept.
pub struct Query(Vec<(String, String)>);

impl Query {
    pub fn parse(raw: Option<&str>) -> Self {
        let mut pairs = Vec::new();
        for part in raw.unwrap_or("").split('&') {
            if part.is_empty() {
                continue;
            }
            let (k, v) = part.split_once('=').unwrap_or((part, ""));
            pairs.push((unquote_plus(k), unquote_plus(v)));
        }
        Self(pairs)
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

/// `urllib.parse.unquote(s.replace('+', ' '), errors='replace')`.
fn unquote_plus(s: &str) -> String {
    let src = s.as_bytes();
    let mut out = Vec::with_capacity(src.len());
    let mut i = 0;
    while i < src.len() {
        match src[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < src.len() && hex(src[i + 1]).is_some() && hex(src[i + 2]).is_some() => {
                out.push(hex(src[i + 1]).unwrap_or(0) * 16 + hex(src[i + 2]).unwrap_or(0));
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: u8) -> Option<u8> {
    char::from(c).to_digit(16).and_then(|d| u8::try_from(d).ok())
}

/// Why pydantic rejected an integer query value (FastAPI's 422 detail entries).
pub enum IntError {
    Parsing,
    TooLong,
    Below(i64),
    Above(i64),
}

/// pydantic's lax `int` from a string: surrounding whitespace is stripped, an optional sign and
/// digits that may be separated by single underscores, optionally followed by `.` and only
/// zeros. Saturates beyond i64 (the bounds checks are all that matter then).
fn str_as_int(raw: &str) -> Result<i128, IntError> {
    let s = raw.trim();
    if s.len() > 4300 {
        return Err(IntError::TooLong);
    }
    let (int_part, frac) = match s.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (s, None),
    };
    if frac.is_some_and(|f| !f.bytes().all(|c| c == b'0')) {
        return Err(IntError::Parsing);
    }
    let (neg, digits) = match int_part.as_bytes().first() {
        Some(b'-') => (true, &int_part[1..]),
        Some(b'+') => (false, &int_part[1..]),
        _ => (false, int_part),
    };
    let ok = !digits.is_empty()
        && !digits.starts_with('_')
        && !digits.ends_with('_')
        && !digits.contains("__")
        && digits.bytes().all(|c| c.is_ascii_digit() || c == b'_');
    if !ok {
        return Err(IntError::Parsing);
    }
    let magnitude = digits
        .bytes()
        .filter(|c| *c != b'_')
        .fold(0i128, |acc, c| acc.saturating_mul(10).saturating_add(i128::from(c - b'0')));
    Ok(if neg { -magnitude } else { magnitude })
}

/// `Query(default, ge=lo, le=hi)` for an `int` parameter; `Err` carries the 422 detail entry.
pub fn int_param(query: &Query, name: &str, default: i64, lo: i64, hi: i64) -> Result<i64, Value> {
    let Some(raw) = query.get(name) else { return Ok(default) };
    let fail = |kind: &str, msg: String, ctx: Option<Value>| {
        let mut e = Map::new();
        e.insert("type".into(), json!(kind));
        e.insert("loc".into(), json!(["query", name]));
        e.insert("msg".into(), json!(msg));
        e.insert("input".into(), json!(raw));
        if let Some(ctx) = ctx {
            e.insert("ctx".into(), ctx);
        }
        Value::Object(e)
    };
    match str_as_int(raw) {
        Err(IntError::Parsing) => Err(fail(
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer".into(),
            None,
        )),
        Err(IntError::TooLong) => Err(fail(
            "int_parsing_size",
            "Unable to parse input string as an integer, exceeded maximum size".into(),
            None,
        )),
        Err(_) => Err(fail("int_parsing", String::new(), None)),
        Ok(n) if n < i128::from(lo) => Err(fail(
            "greater_than_equal",
            format!("Input should be greater than or equal to {lo}"),
            Some(json!({"ge": lo})),
        )),
        Ok(n) if n > i128::from(hi) => Err(fail(
            "less_than_equal",
            format!("Input should be less than or equal to {hi}"),
            Some(json!({"le": hi})),
        )),
        Ok(n) => Ok(i64::try_from(n).unwrap_or(default)),
    }
}

/// FastAPI's 422 response for a list of validation errors.
pub fn unprocessable(errors: Vec<Value>) -> Response {
    (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({ "detail": errors }))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_is_half_to_even() {
        assert_eq!(round_to(0.125, 2), 0.12);
        assert_eq!(round_to(0.375, 2), 0.38);
        assert_eq!(round_to(2.675, 2), 2.67);
        assert_eq!(round_to(2.5, 0), 2.0);
        assert!(round_to(-0.4, 0).is_sign_negative());
    }

    #[test]
    fn sum_is_compensated_like_python_3_12() {
        // Naive left-to-right gives 1.0; the compensated sum recovers 2.0.
        assert_eq!(py_sum(&[1.0, 1e100, 1.0, -1e100]), Some(2.0));
        assert_eq!(py_sum(&[0.1, 0.2, 0.3]), Some(0.6));
        assert_eq!(py_sum(&[-0.0]).map(f64::is_sign_negative), Some(false));
        assert_eq!(py_sum(&[]), None);
    }

    #[test]
    fn float_repr_follows_python() {
        assert_eq!(float_repr(62.0), "62.0");
        assert_eq!(float_repr(0.0001), "0.0001");
        assert_eq!(float_repr(0.00001), "1e-05");
        assert_eq!(float_repr(1.5e16), "1.5e+16");
        assert_eq!(float_repr(1e16), "1e+16");
        assert_eq!(float_repr(123456789012345680.0), "1.2345678901234568e+17");
        assert_eq!(float_repr(-436.25), "-436.25");
        assert_eq!(float_repr(1234.5), "1234.5");
    }

    #[test]
    fn json_dumps_uses_python_separators() {
        let v = json!({"a": {"5": 436.0, "b": 2}, "t": false, "n": null, "s": "é\n"});
        assert_eq!(json_dumps(&v), r#"{"a": {"5": 436.0, "b": 2}, "t": false, "n": null, "s": "é\n"}"#);
    }

    #[test]
    fn query_values_decode_like_starlette() {
        let q = Query::parse(Some("days=10&days=20&x&y=a%20b+c&z=%zz&e="));
        assert_eq!(q.get("days"), Some("20"));
        assert_eq!(q.get("x"), Some(""));
        assert_eq!(q.get("y"), Some("a b c"));
        assert_eq!(q.get("z"), Some("%zz"));
        assert_eq!(q.get("e"), Some(""));
        assert_eq!(q.get("nope"), None);
    }

    fn msg(r: Result<i64, Value>) -> String {
        match r {
            Ok(n) => n.to_string(),
            Err(e) => format!("{}:{}", e["type"].as_str().unwrap_or(""), e["input"].as_str().unwrap_or("")),
        }
    }

    #[test]
    fn integers_parse_like_pydantic_lax_mode() {
        let get = |v: &str| msg(int_param(&Query::parse(Some(&format!("days={v}"))), "days", 90, 7, 365));
        for ok in ["10", "+10", " 10", "10 ", "1_0", "1_0.0", "10.0", "10.000", "0_7", "00010", "365.0"] {
            assert!(get(ok).parse::<i64>().is_ok(), "{ok}");
        }
        for bad in ["abc", "7.5", "", "1e1", "1__0", "_10", "10_", "10.", ".5", "10.0e0", "10.0_0", "--10", "+"] {
            assert!(get(bad).starts_with("int_parsing:"), "{bad}: {}", get(bad));
        }
        assert_eq!(get("6"), "greater_than_equal:6");
        assert_eq!(get("366"), "less_than_equal:366");
        assert_eq!(get("-0"), "greater_than_equal:-0");
        assert_eq!(get("9999999999999999999999999999999"), "less_than_equal:9999999999999999999999999999999");
        assert_eq!(int_param(&Query::parse(None), "days", 90, 7, 365).ok(), Some(90));
    }

    #[test]
    fn strptime_matches_python() {
        let d = |s: &str| strptime_date(s).map(date_iso);
        assert_eq!(d("2026-06-01").as_deref(), Some("2026-06-01"));
        assert_eq!(d("2026-6-1").as_deref(), Some("2026-06-01"));
        assert_eq!(d("2026-06- 1").as_deref(), Some("2026-06-01"));
        assert_eq!(d("2026-1-10").as_deref(), Some("2026-01-10"));
        assert_eq!(d("2026-10-1").as_deref(), Some("2026-10-01"));
        assert_eq!(d("2026-02-30"), None);
        assert_eq!(d("2026-06-011"), None);
        assert_eq!(d("2026-06-01 "), None);
        assert_eq!(d(" 2026-06-01"), None);
        assert_eq!(d("26-06-01"), None);
        assert_eq!(d("2026-13-01"), None);
        assert_eq!(d("2026-00-01"), None);
        assert_eq!(d("0000-01-01"), None);
        assert_eq!(d("2026-06-31"), None);
        assert_eq!(d("2026-06-3").as_deref(), Some("2026-06-03"));
    }

    #[test]
    fn repr_quotes_like_python() {
        assert_eq!(str_repr("prev"), "'prev'");
        assert_eq!(str_repr("it's"), "\"it's\"");
        assert_eq!(str_repr("a\nb"), "'a\\nb'");
        assert_eq!(str_repr("a\u{a0}"), "'a\\xa0'");
        assert_eq!(str_repr("é"), "'é'");
    }

    #[test]
    fn datetimes_format_like_python() {
        let at = parse_dt("2026-06-23 18:30:00.250000").unwrap_or_default();
        assert_eq!(dt_isoformat(at), "2026-06-23T18:30:00.250000");
        assert_eq!(dt_param(at), "2026-06-23 18:30:00.250000");
        assert_eq!(total_seconds(at, at), 0.0);
    }
}
