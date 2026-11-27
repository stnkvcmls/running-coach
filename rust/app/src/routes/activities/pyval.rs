//! What FastAPI/pydantic/Python's `json` do around a request, reproduced byte for byte:
//! the 422 bodies for query/path/body values, Python's JSON decoder (messages and positions of
//! its errors), pydantic's lax `int` parsing, and the compact/indented JSON text Python prints.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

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

/// `repr(float)`: shortest round-trip digits, exponent form outside 1e-4 <= |x| < 1e16
/// (copied from `rust/adherence-rs/src/port.rs::repr_float`).
pub fn repr_float(x: f64) -> String {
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
        let frac = if rest.is_empty() { String::new() } else { format!(".{rest}") };
        format!("{}{frac}e{}{:02}", &digits[..1], if exp < 0 { '-' } else { '+' }, exp.abs())
    };
    format!("{sign}{body}")
}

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

fn digit_run(s: &str, allow_underscore: bool) -> Option<String> {
    let b = s.as_bytes();
    if b.is_empty() || !b[0].is_ascii_digit() || !b[b.len() - 1].is_ascii_digit() {
        return None;
    }
    let mut out = String::new();
    let mut prev_underscore = false;
    for &c in b {
        if c == b'_' && allow_underscore && !prev_underscore {
            prev_underscore = true;
        } else if c.is_ascii_digit() {
            prev_underscore = false;
            out.push(c as char);
        } else {
            return None;
        }
    }
    Some(out)
}

/// pydantic's lax `int` from a string: surrounding whitespace, a sign, single underscores between
/// digits and an all-zero fraction (`"1_000.0"`) are accepted; exponents and anything else are not.
pub fn parse_int_str(raw: &str) -> Option<PyInt> {
    let t = raw.trim();
    let (negative, body) = match t.as_bytes().first()? {
        b'-' => (true, &t[1..]),
        b'+' => (false, &t[1..]),
        _ => (false, t),
    };
    let (whole, frac) = match body.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (body, None),
    };
    let digits = digit_run(whole, true)?;
    if let Some(f) = frac
        && !(digit_run(f, false).is_some() && f.bytes().all(|c| c == b'0'))
    {
        return None;
    }
    let trimmed = digits.trim_start_matches('0');
    if trimmed.len() > 38 {
        return Some(PyInt::Huge { negative });
    }
    let magnitude: i128 = if trimmed.is_empty() { 0 } else { trimmed.parse().ok()? };
    Some(PyInt::Small(if negative { -magnitude } else { magnitude }))
}

/// `Query(ge=.., le=..)` / path `int` validation of a raw string; `Err` is the 422 entry.
pub fn int_param(place: &str, name: &str, raw: &str, ge: Option<i128>, le: Option<i128>) -> Result<PyInt, Value> {
    let loc = json!([place, name]);
    let Some(v) = parse_int_str(raw) else {
        return Err(error("int_parsing", loc, INT_PARSING, json!(raw), None));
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

/// The decoded query string as Starlette reads it: last value wins for a repeated name.
pub fn query_params(raw: Option<&str>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for pair in raw.unwrap_or("").split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let (k, v) = (percent_decode(k), percent_decode(v));
        if let Some(slot) = out.iter_mut().find(|(name, _)| *name == k) {
            slot.1 = v;
        } else {
            out.push((k, v));
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() => {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("00");
                out.push(u8::from_str_radix(hex, 16).unwrap_or(0));
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---- Python's json.loads -----------------------------------------------------------------------

/// A decoded JSON value as Python holds it: ints are exact digits, floats may be inf/nan.
#[derive(Clone, Debug, PartialEq)]
pub enum Py {
    Null,
    Bool(bool),
    Int(String),
    Float(f64),
    Str(String),
    List(Vec<Py>),
    Dict(Vec<(String, Py)>),
}

impl Py {
    /// The value as the JSON FastAPI echoes in a validation error (`None` when Python could not
    /// encode it: NaN and infinity).
    pub fn echo(&self) -> Option<Value> {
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

/// A `json.JSONDecodeError`: its message and the character offset.
#[derive(Debug, PartialEq)]
pub struct JsonError {
    pub msg: &'static str,
    pub pos: usize,
}

/// Parsed document plus whether a lone `\ud800`-style escape was seen (Python keeps such a
/// string; a Rust `String` cannot, so one is replaced and flagged).
pub struct Decoded {
    pub value: Py,
    pub lone_surrogate: bool,
}

struct Scan<'a> {
    s: &'a [char],
    lone_surrogate: bool,
}

type R<T> = Result<T, JsonError>;

fn err<T>(msg: &'static str, pos: usize) -> R<T> {
    Err(JsonError { msg, pos })
}

impl Scan<'_> {
    fn ws(&self, mut i: usize) -> usize {
        while matches!(self.s.get(i), Some(' ' | '\t' | '\n' | '\r')) {
            i += 1;
        }
        i
    }

    fn starts(&self, i: usize, lit: &str) -> bool {
        lit.chars().enumerate().all(|(k, c)| self.s.get(i + k) == Some(&c))
    }

    fn value(&mut self, i: usize) -> R<(Py, usize)> {
        let Some(&c) = self.s.get(i) else { return err("Expecting value", i) };
        match c {
            '"' => self.string(i + 1).map(|(s, e)| (Py::Str(s), e)),
            '{' => self.object(i + 1),
            '[' => self.array(i + 1),
            'n' if self.starts(i, "null") => Ok((Py::Null, i + 4)),
            't' if self.starts(i, "true") => Ok((Py::Bool(true), i + 4)),
            'f' if self.starts(i, "false") => Ok((Py::Bool(false), i + 5)),
            'N' if self.starts(i, "NaN") => Ok((Py::Float(f64::NAN), i + 3)),
            'I' if self.starts(i, "Infinity") => Ok((Py::Float(f64::INFINITY), i + 8)),
            '-' if self.starts(i, "-Infinity") => Ok((Py::Float(f64::NEG_INFINITY), i + 9)),
            _ => self.number(i),
        }
    }

    /// `(-?(?:0|[1-9]\d*))(\.\d+)?([eE][-+]?\d+)?`
    fn number(&self, i: usize) -> R<(Py, usize)> {
        let digit = |k: usize| self.s.get(k).is_some_and(char::is_ascii_digit);
        let mut e = i;
        if self.s.get(e) == Some(&'-') {
            e += 1;
        }
        match self.s.get(e) {
            Some('0') => e += 1,
            Some('1'..='9') => {
                while digit(e) {
                    e += 1;
                }
            }
            _ => return err("Expecting value", i),
        }
        let int_end = e;
        let mut is_float = false;
        if self.s.get(e) == Some(&'.') && digit(e + 1) {
            e += 1;
            while digit(e) {
                e += 1;
            }
            is_float = true;
        }
        if matches!(self.s.get(e), Some('e' | 'E')) {
            let mut k = e + 1;
            if matches!(self.s.get(k), Some('+' | '-')) {
                k += 1;
            }
            if digit(k) {
                while digit(k) {
                    k += 1;
                }
                e = k;
                is_float = true;
            }
        }
        let text: String = self.s[i..e].iter().collect();
        if is_float {
            return Ok((Py::Float(text.parse().unwrap_or(f64::NAN)), e));
        }
        let digits: String = self.s[i..int_end].iter().collect();
        let negative = digits.starts_with('-');
        let body = digits.trim_start_matches('-');
        let norm = if body == "0" { "0".to_string() } else if negative { format!("-{body}") } else { body.to_string() };
        Ok((Py::Int(norm), e))
    }

    /// `s[begin..]` is just after the opening quote.
    fn string(&mut self, begin: usize) -> R<(String, usize)> {
        let mut out = String::new();
        let mut i = begin;
        loop {
            let Some(&c) = self.s.get(i) else { return err("Unterminated string starting at", begin - 1) };
            match c {
                '"' => return Ok((out, i + 1)),
                '\\' => {
                    let Some(&esc) = self.s.get(i + 1) else { return err("Unterminated string starting at", begin - 1) };
                    if esc != 'u' {
                        let ch = match esc {
                            '"' => '"',
                            '\\' => '\\',
                            '/' => '/',
                            'b' => '\u{8}',
                            'f' => '\u{c}',
                            'n' => '\n',
                            'r' => '\r',
                            't' => '\t',
                            _ => return err("Invalid \\escape", i),
                        };
                        out.push(ch);
                        i += 2;
                        continue;
                    }
                    let (unit, next) = self.hex4(i + 2)?;
                    i = next;
                    if (0xd800..0xdc00).contains(&unit) && self.starts(i, "\\u") {
                        let (low, after) = self.hex4(i + 2)?;
                        if (0xdc00..0xe000).contains(&low) {
                            let cp = 0x10000 + ((unit - 0xd800) << 10) + (low - 0xdc00);
                            out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
                            i = after;
                            continue;
                        }
                    }
                    match char::from_u32(unit) {
                        Some(ch) => out.push(ch),
                        None => {
                            self.lone_surrogate = true;
                            out.push('\u{fffd}');
                        }
                    }
                }
                c if (c as u32) < 0x20 => return err("Invalid control character at", i),
                c => {
                    out.push(c);
                    i += 1;
                }
            }
        }
    }

    /// Four hex digits at `at` (just after `\u`); the error points at the `u`.
    fn hex4(&self, at: usize) -> R<(u32, usize)> {
        let mut v = 0;
        // CPython rejects an escape that ends exactly at the end of the document, too.
        if at + 4 >= self.s.len() {
            return err("Invalid \\uXXXX escape", at - 1);
        }
        for k in 0..4 {
            match self.s[at + k].to_digit(16) {
                Some(d) => v = v * 16 + d,
                None => return err("Invalid \\uXXXX escape", at - 1),
            }
        }
        Ok((v, at + 4))
    }

    fn object(&mut self, start: usize) -> R<(Py, usize)> {
        let mut pairs: Vec<(String, Py)> = Vec::new();
        let mut i = self.ws(start);
        if self.s.get(i) == Some(&'}') {
            return Ok((Py::Dict(pairs), i + 1));
        }
        loop {
            if self.s.get(i) != Some(&'"') {
                return err("Expecting property name enclosed in double quotes", i);
            }
            let (key, after) = self.string(i + 1)?;
            i = self.ws(after);
            if self.s.get(i) != Some(&':') {
                return err("Expecting ':' delimiter", i);
            }
            i = self.ws(i + 1);
            let (val, after) = self.value(i)?;
            match pairs.iter_mut().find(|(k, _)| *k == key) {
                Some(slot) => slot.1 = val,
                None => pairs.push((key, val)),
            }
            i = self.ws(after);
            match self.s.get(i) {
                Some('}') => return Ok((Py::Dict(pairs), i + 1)),
                Some(',') => i = self.ws(i + 1),
                _ => return err("Expecting ',' delimiter", i),
            }
        }
    }

    fn array(&mut self, start: usize) -> R<(Py, usize)> {
        let mut items = Vec::new();
        let mut i = self.ws(start);
        if self.s.get(i) == Some(&']') {
            return Ok((Py::List(items), i + 1));
        }
        loop {
            let (val, after) = self.value(i)?;
            items.push(val);
            i = self.ws(after);
            match self.s.get(i) {
                Some(']') => return Ok((Py::List(items), i + 1)),
                Some(',') => i = self.ws(i + 1),
                _ => return err("Expecting ',' delimiter", i),
            }
        }
    }
}

/// `json.loads(text)`.
pub fn loads(text: &str) -> R<Decoded> {
    let chars: Vec<char> = text.chars().collect();
    let mut scan = Scan { s: &chars, lone_surrogate: false };
    let start = scan.ws(0);
    let (value, end) = scan.value(start)?;
    let end = scan.ws(end);
    if end != chars.len() {
        return err("Extra data", end);
    }
    Ok(Decoded { value, lone_surrogate: scan.lone_surrogate })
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
            Some(p) => bounded(p),
            None => IntField::Invalid(error("int_parsing", loc, INT_PARSING, input(), None)),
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
        let ok = |s: &str| parse_int_str(s);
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
        let at = |s: &str| loads(s).err().map(|e| (e.msg, e.pos));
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
