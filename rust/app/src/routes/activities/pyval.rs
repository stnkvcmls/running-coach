//! What FastAPI/pydantic/Python's `json` do around a request, reproduced byte for byte:
//! the 422 bodies for query/path/body values, Python's JSON decoder (messages and positions of
//! its errors), pydantic's lax `int` parsing, and the compact/indented JSON text Python prints.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use crate::routes::pyval::{self as shared, IntFail};

/// The key of the marker object standing for an already-formatted JSON number (a Python int
/// beyond i64 echoed in a validation error). See [`dumps`].
const RAW: &str = "\u{0}raw";

pub fn raw_number(digits: &str) -> Value {
    let mut m = Map::new();
    m.insert(RAW.to_string(), Value::String(digits.to_string()));
    Value::Object(m)
}

fn as_raw(o: &Map<String, Value>) -> Option<&str> {
    if o.len() == 1 { o.get(RAW).and_then(Value::as_str) } else { None }
}

// ---- Python float / JSON text ------------------------------------------------------------------

/// `repr(float)` (the shared copy: `crate::pyfloat`).
pub use crate::pyfloat::repr as repr_float;

fn number_text(n: &serde_json::Number) -> String {
    if n.is_f64() { n.as_f64().map_or_else(|| n.to_string(), repr_float) } else { n.to_string() }
}

/// `json.dumps(value, ensure_ascii=False, separators=(",", ":"))`: what FastAPI sends.
pub fn dumps(v: &Value) -> String {
    let mut out = String::new();
    write_compact(v, &mut out);
    out
}

fn write_compact(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&number_text(n)),
        Value::String(s) => out.push_str(&serde_json::to_string(s).unwrap_or_default()),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_compact(x, out);
            }
            out.push(']');
        }
        Value::Object(o) => {
            if let Some(raw) = as_raw(o) {
                out.push_str(raw);
                return;
            }
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                write_compact(x, out);
            }
            out.push('}');
        }
    }
}

/// A JSON string as Python's `json.dumps` writes it with `ensure_ascii=True`.
fn ascii_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (' '..='~').contains(&c) => out.push(c),
            c => {
                let mut units = [0u16; 2];
                for u in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
    }
    out.push('"');
    out
}

/// `json.dumps(value)` with Python's default separators (`", "` and `": "`) and ASCII escapes:
/// how the app stores JSON text columns.
pub fn dumps_py(v: &Value) -> String {
    match v {
        Value::Array(a) => format!("[{}]", a.iter().map(dumps_py).collect::<Vec<_>>().join(", ")),
        Value::Object(o) if as_raw(o).is_none() => format!(
            "{{{}}}",
            o.iter().map(|(k, x)| format!("{}: {}", ascii_string(k), dumps_py(x))).collect::<Vec<_>>().join(", ")
        ),
        Value::String(s) => ascii_string(s),
        other => dumps(other),
    }
}

/// `json.dumps(value, indent=2)` (the exports): ASCII only, `", "`-free layout with newlines.
pub fn dumps_indent2(v: &Value) -> String {
    let mut out = String::new();
    write_indent(v, 0, &mut out);
    out
}

fn write_indent(v: &Value, depth: usize, out: &mut String) {
    let pad = |d: usize| "  ".repeat(d);
    match v {
        Value::Array(a) if a.is_empty() => out.push_str("[]"),
        Value::Object(o) if o.is_empty() => out.push_str("{}"),
        Value::Array(a) => {
            out.push_str("[\n");
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                out.push_str(&pad(depth + 1));
                write_indent(x, depth + 1, out);
            }
            out.push('\n');
            out.push_str(&pad(depth));
            out.push(']');
        }
        Value::Object(o) => {
            out.push_str("{\n");
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push_str(",\n");
                }
                out.push_str(&pad(depth + 1));
                out.push_str(&ascii_string(k));
                out.push_str(": ");
                write_indent(x, depth + 1, out);
            }
            out.push('\n');
            out.push_str(&pad(depth));
            out.push('}');
        }
        Value::String(s) => out.push_str(&ascii_string(s)),
        other => write_compact(other, out),
    }
}

/// A JSON response the way FastAPI sends it.
pub fn json_response(status: StatusCode, body: &Value) -> Response {
    (status, [("content-type", "application/json")], dumps(body)).into_response()
}

// ---- FastAPI validation errors -----------------------------------------------------------------

/// `RequestValidationError`'s 422 answer for a list of error entries.
pub fn unprocessable(errors: Vec<Value>) -> Response {
    json_response(StatusCode::UNPROCESSABLE_ENTITY, &json!({ "detail": errors }))
}

fn error(kind: &str, loc: Value, msg: &str, input: Value, ctx: Option<Value>) -> Value {
    let mut e = json!({ "type": kind, "loc": loc, "msg": msg, "input": input });
    if let (Some(ctx), Value::Object(m)) = (ctx, &mut e) {
        m.insert("ctx".to_string(), ctx);
    }
    e
}

const INT_PARSING: &str = "Input should be a valid integer, unable to parse string as an integer";

/// An integer as pydantic reads it: exact when it fits an i128, otherwise only its sign.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PyInt {
    Small(i128),
    Huge { negative: bool },
}

impl PyInt {
    fn below(self, bound: i128) -> bool {
        match self {
            Self::Small(v) => v < bound,
            Self::Huge { negative } => negative,
        }
    }

    fn above(self, bound: i128) -> bool {
        match self {
            Self::Small(v) => v > bound,
            Self::Huge { negative } => !negative,
        }
    }

    /// The value when it fits an i64 (what SQLite can bind).
    pub fn to_i64(self) -> Option<i64> {
        match self {
            Self::Small(v) => i64::try_from(v).ok(),
            Self::Huge { .. } => None,
        }
    }
}

/// pydantic's lax `int` from a string (the shared parser): surrounding whitespace, a sign, single underscores
/// between digits and an all-zero fraction (`"1_000.0"`) are accepted; exponents and anything else are not.
pub fn parse_int_str(raw: &str) -> Result<PyInt, IntFail> {
    let big = shared::parse_int_str(raw)?;
    Ok(match big.digits.parse::<i128>() {
        Ok(v) if big.digits.len() <= 38 => PyInt::Small(if big.negative { -v } else { v }),
        _ => PyInt::Huge { negative: big.negative },
    })
}

fn int_fail(fail: &IntFail, loc: Value, input: Value) -> Value {
    match fail {
        IntFail::Parsing => error("int_parsing", loc, INT_PARSING, input, None),
        IntFail::TooLong => error(
            "int_parsing_size",
            loc,
            "Unable to parse input string as an integer, exceeded maximum size",
            input,
            None,
        ),
    }
}

/// `Query(ge=.., le=..)` / path `int` validation of a raw string; `Err` is the 422 entry.
pub fn int_param(place: &str, name: &str, raw: &str, ge: Option<i128>, le: Option<i128>) -> Result<PyInt, Value> {
    let loc = json!([place, name]);
    let v = match parse_int_str(raw) {
        Ok(v) => v,
        Err(fail) => return Err(int_fail(&fail, loc, json!(raw))),
    };
    check_bounds(v, &loc, json!(raw), ge, le)?;
    Ok(v)
}

fn check_bounds(v: PyInt, loc: &Value, input: Value, ge: Option<i128>, le: Option<i128>) -> Result<(), Value> {
    if let Some(ge) = ge
        && v.below(ge)
    {
        let msg = format!("Input should be greater than or equal to {ge}");
        return Err(error("greater_than_equal", loc.clone(), &msg, input, Some(json!({ "ge": ge as i64 }))));
    }
    if let Some(le) = le
        && v.above(le)
    {
        let msg = format!("Input should be less than or equal to {le}");
        return Err(error("less_than_equal", loc.clone(), &msg, input, Some(json!({ "le": le as i64 }))));
    }
    Ok(())
}

/// The decoded query string as Starlette reads it: last value wins for a repeated name (first position kept).
pub fn query_params(raw: Option<&str>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (k, v) in shared::parse_query(raw) {
        if let Some(slot) = out.iter_mut().find(|(name, _)| *name == k) {
            slot.1 = v;
        } else {
            out.push((k, v));
        }
    }
    out
}

// ---- Python's json.loads -----------------------------------------------------------------------

/// A decoded JSON value as Python holds it: ints are exact digits, floats may be inf/nan (the shared type).
pub use crate::routes::pyval::{JsonError, PyVal as Py};

/// The value as the JSON FastAPI echoes in a validation error.
pub trait Echo {
    /// `None` when Python could not encode it: NaN and infinity.
    fn echo(&self) -> Option<Value>;
}

impl Echo for Py {
    fn echo(&self) -> Option<Value> {
        Some(match self {
            Self::Null => Value::Null,
            Self::Bool(b) => json!(b),
            Self::Int(d) => d.parse::<i64>().map_or_else(|_| raw_number(d), |i| json!(i)),
            Self::Float(x) if x.is_finite() => json!(x),
            Self::Float(_) => return None,
            Self::Str(s) => json!(s),
            Self::List(l) => Value::Array(l.iter().map(Self::echo).collect::<Option<_>>()?),
            Self::Dict(d) => {
                let mut m = Map::new();
                for (k, v) in d {
                    m.insert(k.clone(), v.echo()?);
                }
                Value::Object(m)
            }
        })
    }
}

/// Parsed document plus whether a lone `\ud800`-style escape was seen (Python keeps such a string; a Rust `String`
/// cannot, so one is replaced and flagged).
pub struct Decoded {
    pub value: Py,
    pub lone_surrogate: bool,
}

/// Why `loads` gave no value: a `json.JSONDecodeError` (422), or something Python's `request.json()` raises
/// otherwise (an int over 4300 digits, nesting past the recursion limit): FastAPI's 400.
pub enum LoadsError {
    Json(JsonError),
    BadBody,
}

/// `json.loads(text)` (the shared decoder, nesting capped where CPython's recursion limit is).
pub fn loads(text: &str) -> Result<Decoded, LoadsError> {
    match shared::parse_with_depth(text, shared::PY_JSON_DEPTH) {
        Ok((value, lone_surrogate)) => Ok(Decoded { value, lone_surrogate }),
        Err(shared::ParseFail::Json(e)) => Err(LoadsError::Json(e)),
        Err(shared::ParseFail::IntTooLong | shared::ParseFail::TooDeep) => Err(LoadsError::BadBody),
    }
}

/// `json.loads(bytes)`: the encoding is detected like Python does (UTF-8 with or without BOM, UTF-16, UTF-32).
pub fn loads_bytes(bytes: &[u8]) -> Result<Decoded, LoadsError> {
    let Some((text, surrogate)) = shared::decode_json_text(bytes) else { return Err(LoadsError::BadBody) };
    loads(&text).map(|d| Decoded { lone_surrogate: d.lone_surrogate || surrogate, ..d })
}

// ---- A pydantic `int` field fed from JSON ------------------------------------------------------

/// Outcome of validating one JSON value against `int = Field(ge=.., le=..)`.
pub enum IntField {
    Ok(i128),
    /// The 422 entry.
    Invalid(Value),
    /// Python would fail to encode the echoed input (NaN/infinity): a bare 500.
    Unencodable,
}

/// pydantic's lax `int` validation of a decoded JSON value, with `ge`/`le` bounds.
pub fn int_from_json(v: &Py, loc: Value, ge: i128, le: i128) -> IntField {
    let input = || v.echo().unwrap_or(Value::Null);
    let bounded = |p: PyInt| match check_bounds(p, &loc, input(), Some(ge), Some(le)) {
        Ok(()) => match p {
            PyInt::Small(n) => IntField::Ok(n),
            PyInt::Huge { .. } => IntField::Unencodable,
        },
        Err(e) => IntField::Invalid(e),
    };
    match v {
        Py::Int(d) => bounded(parse_int_str(d).unwrap_or(PyInt::Huge { negative: d.starts_with('-') })),
        Py::Bool(b) => bounded(PyInt::Small(i128::from(*b))),
        Py::Str(s) => match parse_int_str(s) {
            Ok(p) => bounded(p),
            Err(fail) => IntField::Invalid(int_fail(&fail, loc, input())),
        },
        Py::Float(x) if !x.is_finite() => IntField::Unencodable,
        Py::Float(x) if x.fract() != 0.0 => IntField::Invalid(error(
            "int_from_float",
            loc,
            "Input should be a valid integer, got a number with a fractional part",
            input(),
            None,
        )),
        Py::Float(x) if x.abs() >= 9_223_372_036_854_775_808.0 => IntField::Invalid(error(
            "int_parsing_size",
            loc,
            "Unable to parse input string as an integer, exceeded maximum size",
            input(),
            None,
        )),
        Py::Float(x) => bounded(PyInt::Small(*x as i128)),
        _ => IntField::Invalid(error("int_type", loc, "Input should be a valid integer", input(), None)),
    }
}

pub fn missing(loc: Value, input: Value) -> Value {
    error("missing", loc, "Field required", input, None)
}

pub fn not_an_object(input: Value) -> Value {
    error(
        "model_attributes_type",
        json!(["body"]),
        "Input should be a valid dictionary or object to extract fields from",
        input,
        None,
    )
}

pub fn json_invalid(e: &JsonError) -> Value {
    json!({
        "type": "json_invalid",
        "loc": ["body", e.pos],
        "msg": "JSON decode error",
        "input": {},
        "ctx": { "error": e.msg },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_print_like_python() {
        assert_eq!(repr_float(9219.0), "9219.0");
        assert_eq!(repr_float(1e22), "1e+22");
        assert_eq!(repr_float(1e-5), "1e-05");
        assert_eq!(repr_float(0.0001), "0.0001");
        assert_eq!(repr_float(1.5e300), "1.5e+300");
        assert_eq!(dumps(&json!({"a": [1.0, 2, null, "é"]})), r#"{"a":[1.0,2,null,"é"]}"#);
    }

    #[test]
    fn indent_matches_json_dumps() {
        let v = json!([{"a": 1.5, "b": "é\u{1f600}", "c": [], "d": {}}]);
        let want = "[\n  {\n    \"a\": 1.5,\n    \"b\": \"\\u00e9\\ud83d\\ude00\",\n    \"c\": [],\n    \"d\": {}\n  }\n]";
        assert_eq!(dumps_indent2(&v), want);
        assert_eq!(dumps_indent2(&json!([])), "[]");
    }

    #[test]
    fn ints_parse_like_pydantic() {
        let ok = |s: &str| parse_int_str(s).ok();
        assert_eq!(ok(" +1_0 "), Some(PyInt::Small(10)));
        assert_eq!(ok("1_000.0"), Some(PyInt::Small(1000)));
        assert_eq!(ok("-0"), Some(PyInt::Small(0)));
        assert_eq!(ok("5.0000000000000000000000000"), Some(PyInt::Small(5)));
        for bad in ["", "1.", ".0", "1.5", "1e1", "1__0", "_1", "1_", "1._0", "1.0_0", "+-1", "0x5", "١"] {
            assert_eq!(ok(bad), None, "{bad}");
        }
        assert_eq!(ok(&"9".repeat(40)), Some(PyInt::Huge { negative: false }));
    }

    #[test]
    fn query_errors_match_fastapi() {
        let e = int_param("query", "limit", "0", Some(1), Some(100)).unwrap_err();
        assert_eq!(
            dumps(&e),
            r#"{"type":"greater_than_equal","loc":["query","limit"],"msg":"Input should be greater than or equal to 1","input":"0","ctx":{"ge":1}}"#
        );
        assert!(int_param("query", "limit", "100.0", Some(1), Some(100)).is_ok());
        let params = query_params(Some("page=1&page=2&type=%C3%A9+x&flag"));
        assert_eq!(params[0], ("page".to_string(), "2".to_string()));
        assert_eq!(params[1].1, "é x");
        assert_eq!(params[2], ("flag".to_string(), String::new()));
    }

    #[test]
    fn json_errors_carry_python_messages_and_positions() {
        let at = |s: &str| match loads(s) {
            Err(LoadsError::Json(e)) => Some((e.msg, e.pos)),
            _ => None,
        };
        assert_eq!(at("{"), Some(("Expecting property name enclosed in double quotes", 1)));
        assert_eq!(at(r#"{"rpe":"#), Some(("Expecting value", 7)));
        assert_eq!(at(r#"{"rpe":5,}"#), Some(("Expecting property name enclosed in double quotes", 9)));
        assert_eq!(at(r#"{"rpe":5} x"#), Some(("Extra data", 10)));
        assert_eq!(at(r#"{"rpe":05}"#), Some(("Expecting ',' delimiter", 8)));
        assert_eq!(at(r#"{"rpe":"a\qb"}"#), Some(("Invalid \\escape", 9)));
        assert_eq!(at(r#"{"rpe":"\u12"}"#), Some(("Invalid \\uXXXX escape", 9)));
        assert_eq!(at("{\"rpe\":\"abc"), Some(("Unterminated string starting at", 7)));
        assert_eq!(at("{\"rpe\":\"a\tb\"}"), Some(("Invalid control character at", 9)));
        assert_eq!(at("[\"é\","), Some(("Expecting value", 5)));
        assert_eq!(at(r#"{"é":5, x}"#), Some(("Expecting property name enclosed in double quotes", 8)));
        assert_eq!(at("-"), Some(("Expecting value", 0)));
        let doc = loads(r#"{"rpe":5,"rpe":6,"b":1e2,"c":"😀"}"#).map(|d| d.value);
        assert_eq!(
            doc.ok(),
            Some(Py::Dict(vec![
                ("rpe".into(), Py::Int("6".into())),
                ("b".into(), Py::Float(100.0)),
                ("c".into(), Py::Str("\u{1f600}".into())),
            ]))
        );
    }

    #[test]
    fn rpe_values_validate_like_pydantic() {
        let loc = || json!(["body", "rpe"]);
        let check = |text: &str| match loads(text).map(|d| d.value) {
            Ok(v) => match int_from_json(&v, loc(), 1, 10) {
                IntField::Ok(n) => format!("ok {n}"),
                IntField::Invalid(e) => e["type"].as_str().unwrap_or("").to_string(),
                IntField::Unencodable => "500".to_string(),
            },
            Err(_) => "bad json".to_string(),
        };
        assert_eq!(check("7"), "ok 7");
        assert_eq!(check("\"7.0\""), "ok 7");
        assert_eq!(check("1e1"), "ok 10");
        assert_eq!(check("true"), "ok 1");
        assert_eq!(check("false"), "greater_than_equal");
        assert_eq!(check("7.5"), "int_from_float");
        assert_eq!(check("1e22"), "int_parsing_size");
        assert_eq!(check("null"), "int_type");
        assert_eq!(check("[7]"), "int_type");
        assert_eq!(check("\"x\""), "int_parsing");
        assert_eq!(check("11"), "less_than_equal");
        assert_eq!(check("NaN"), "500");
        assert_eq!(check("1e400"), "500");
        let big = loads("12345678901234567890123").map(|d| d.value).unwrap_or(Py::Null);
        let IntField::Invalid(e) = int_from_json(&big, loc(), 1, 10) else { return };
        assert!(dumps(&e).contains(r#""input":12345678901234567890123,"ctx":{"le":10}"#));
    }
}
