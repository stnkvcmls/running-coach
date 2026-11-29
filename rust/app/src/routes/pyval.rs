//! What FastAPI + pydantic 2 do with a request, reproduced for the ported routes: Python's own
//! `json.loads` (error texts and positions, NaN/Infinity, exact big ints, duplicate keys), the
//! body/query/path validation errors (`{"detail":[{"type","loc","msg","input"[,"ctx"]}]}`) and the
//! `Python repr` of floats that those errors echo back.
//!
//! Sources: CPython `Modules/_json.c` (scanner), `fastapi/routing.py` (body reading),
//! `pydantic-core` lax-mode rules for `str`, `bool`, `int`. Differentially tested against the
//! real `json.loads` by `tests/pyjson_fixtures.jsonl` (made by `rust/tools/gen_pyjson_fixtures.py`).

use std::fmt::Write as _;

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};

use crate::error::ApiError;
use crate::state::AppState;
use crate::user::CurrentUser;

/// A Python value as `json.loads` makes it. Dict keeps first-insertion order, last value wins.
#[derive(Clone, Debug, PartialEq)]
pub enum PyVal {
    Null,
    Bool(bool),
    /// Canonical decimal text of a Python int (`-0` is `0`).
    Int(String),
    Float(f64),
    Str(String),
    List(Vec<PyVal>),
    Dict(Vec<(String, PyVal)>),
}

impl PyVal {
    pub fn get(&self, key: &str) -> Option<&PyVal> {
        match self {
            PyVal::Dict(items) => items.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// Python truthiness (`bool(x)`).
    pub fn truthy(&self) -> bool {
        match self {
            PyVal::Null => false,
            PyVal::Bool(b) => *b,
            PyVal::Int(digits) => digits != "0",
            PyVal::Float(f) => *f != 0.0,
            PyVal::Str(s) => !s.is_empty(),
            PyVal::List(l) => !l.is_empty(),
            PyVal::Dict(d) => !d.is_empty(),
        }
    }
}

/// `json.JSONDecodeError(msg, doc, pos)`.
#[derive(Debug, PartialEq)]
pub struct JsonError {
    pub msg: &'static str,
    pub pos: usize,
}

/// Why `parse` did not produce a value.
#[derive(Debug, PartialEq)]
pub enum ParseFail {
    Json(JsonError),
    /// An int literal over Python's 4300-digit limit: `ValueError`, not a `JSONDecodeError`.
    IntTooLong,
    /// Nesting deeper than this port follows (Python raises `RecursionError` at its own depth).
    TooDeep,
}

const MAX_DEPTH: usize = 150;
use crate::pyquery::MAX_INT_DIGITS;
pub use crate::pyquery::{BigInt, IntFail, parse_int_str, parse_query, percent_decode, query_last};

struct Scanner<'a> {
    s: &'a [char],
    max_depth: usize,
    /// A `\uD800`-style lone surrogate was seen (a Python str holds it; a Rust String cannot).
    surrogate: bool,
}

fn err<T>(msg: &'static str, pos: usize) -> Result<T, ParseFail> {
    Err(ParseFail::Json(JsonError { msg, pos }))
}

fn is_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

fn hex_digit(c: char) -> Option<u32> {
    c.to_digit(16)
}

impl Scanner<'_> {
    fn len(&self) -> usize {
        self.s.len()
    }

    fn skip_ws(&self, mut idx: usize) -> usize {
        while idx < self.len() && is_ws(self.s[idx]) {
            idx += 1;
        }
        idx
    }

    fn starts_with(&self, idx: usize, word: &str) -> bool {
        word.chars().enumerate().all(|(i, c)| self.s.get(idx + i) == Some(&c))
    }

    fn at(&self, idx: usize) -> Option<char> {
        self.s.get(idx).copied()
    }

    /// `scan_once_unicode`: the value at `idx` and the index just after it.
    fn value(&mut self, idx: usize, depth: usize) -> Result<(PyVal, usize), ParseFail> {
        let Some(c) = self.at(idx) else { return err("Expecting value", idx) };
        match c {
            '"' => self.string(idx + 1).map(|(s, next)| (PyVal::Str(s), next)),
            '{' => self.object(idx + 1, depth + 1),
            '[' => self.array(idx + 1, depth + 1),
            'n' if self.starts_with(idx, "null") => Ok((PyVal::Null, idx + 4)),
            't' if self.starts_with(idx, "true") => Ok((PyVal::Bool(true), idx + 4)),
            'f' if self.starts_with(idx, "false") => Ok((PyVal::Bool(false), idx + 5)),
            'N' if self.starts_with(idx, "NaN") => Ok((PyVal::Float(f64::NAN), idx + 3)),
            'I' if self.starts_with(idx, "Infinity") => Ok((PyVal::Float(f64::INFINITY), idx + 8)),
            '-' if self.starts_with(idx, "-Infinity") => Ok((PyVal::Float(f64::NEG_INFINITY), idx + 9)),
            _ => self.number(idx),
        }
    }

    /// `_match_number_unicode`.
    fn number(&self, start: usize) -> Result<(PyVal, usize), ParseFail> {
        let end_idx = self.len() as isize - 1;
        let digit = |i: usize| self.at(i).is_some_and(|c| c.is_ascii_digit());
        let mut idx = start;
        if self.at(idx) == Some('-') {
            idx += 1;
            if idx as isize > end_idx {
                return err("Expecting value", start);
            }
        }
        match self.at(idx) {
            Some('1'..='9') => {
                idx += 1;
                while digit(idx) {
                    idx += 1;
                }
            }
            Some('0') => idx += 1,
            _ => return err("Expecting value", start),
        }
        let mut is_float = false;
        if (idx as isize) < end_idx && self.at(idx) == Some('.') && digit(idx + 1) {
            is_float = true;
            idx += 2;
            while digit(idx) {
                idx += 1;
            }
        }
        if (idx as isize) < end_idx && matches!(self.at(idx), Some('e' | 'E')) {
            let e_start = idx;
            idx += 1;
            if (idx as isize) < end_idx && matches!(self.at(idx), Some('-' | '+')) {
                idx += 1;
            }
            while digit(idx) {
                idx += 1;
            }
            if digit(idx - 1) {
                is_float = true;
            } else {
                idx = e_start;
            }
        }
        let text: String = self.s[start..idx].iter().collect();
        if is_float {
            Ok((PyVal::Float(text.parse::<f64>().unwrap_or(f64::NAN)), idx))
        } else {
            let (neg, digits) = text.strip_prefix('-').map_or((false, text.as_str()), |d| (true, d));
            if digits.len() > MAX_INT_DIGITS {
                return Err(ParseFail::IntTooLong);
            }
            let canonical = if digits == "0" { "0".to_string() } else if neg { format!("-{digits}") } else { digits.to_string() };
            Ok((PyVal::Int(canonical), idx))
        }
    }

    /// `scanstring_unicode` for the string whose opening quote is just before `end`.
    fn string(&mut self, mut end: usize) -> Result<(String, usize), ParseFail> {
        let begin = end - 1;
        let mut out = String::new();
        loop {
            let mut next = end;
            let mut stop = None;
            while next < self.len() {
                let d = self.s[next];
                if d == '"' || d == '\\' {
                    stop = Some(d);
                    break;
                }
                if (d as u32) <= 0x1f {
                    return err("Invalid control character at", next);
                }
                next += 1;
            }
            let Some(c) = stop else { return err("Unterminated string starting at", begin) };
            out.extend(&self.s[end..next]);
            next += 1;
            if c == '"' {
                return Ok((out, next));
            }
            if next == self.len() {
                return err("Unterminated string starting at", begin);
            }
            let esc = self.s[next];
            if esc != 'u' {
                end = next + 1;
                out.push(match esc {
                    '"' => '"',
                    '\\' => '\\',
                    '/' => '/',
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    _ => return err("Invalid \\escape", end - 2),
                });
                continue;
            }
            next += 1;
            end = next + 4;
            if end >= self.len() {
                return err("Invalid \\uXXXX escape", next - 1);
            }
            let mut c = self.hex4(next, end)?;
            if (0xD800..0xDC00).contains(&c) && end + 6 < self.len() && self.s[end] == '\\' && self.s[end + 1] == 'u' {
                let c2 = self.hex4(end + 2, end + 6)?;
                if (0xDC00..0xE000).contains(&c2) {
                    c = 0x10000 + ((c - 0xD800) << 10) + (c2 - 0xDC00);
                    end += 6;
                }
            }
            match char::from_u32(c) {
                Some(ch) => out.push(ch),
                None => {
                    self.surrogate = true;
                    out.push(char::REPLACEMENT_CHARACTER);
                }
            }
        }
    }

    /// Four hex digits at `from..to`; the error points at the `u` of the escape (`to - 5`).
    fn hex4(&self, from: usize, to: usize) -> Result<u32, ParseFail> {
        let mut c = 0;
        for i in from..to {
            let Some(d) = self.at(i).and_then(hex_digit) else { return err("Invalid \\uXXXX escape", to - 5) };
            c = (c << 4) | d;
        }
        Ok(c)
    }

    /// `_parse_object_unicode`, `idx` just after the `{`.
    fn object(&mut self, idx: usize, depth: usize) -> Result<(PyVal, usize), ParseFail> {
        if depth > self.max_depth {
            return Err(ParseFail::TooDeep);
        }
        let mut idx = self.skip_ws(idx);
        let mut items: Vec<(String, PyVal)> = Vec::new();
        if self.at(idx) != Some('}') {
            loop {
                if self.at(idx) != Some('"') {
                    return err("Expecting property name enclosed in double quotes", idx);
                }
                let (key, next) = self.string(idx + 1)?;
                idx = self.skip_ws(next);
                if self.at(idx) != Some(':') {
                    return err("Expecting ':' delimiter", idx);
                }
                idx = self.skip_ws(idx + 1);
                let (val, next) = self.value(idx, depth)?;
                match items.iter_mut().find(|(k, _)| *k == key) {
                    Some(slot) => slot.1 = val,
                    None => items.push((key, val)),
                }
                idx = self.skip_ws(next);
                if self.at(idx) == Some('}') {
                    break;
                }
                if self.at(idx) != Some(',') {
                    return err("Expecting ',' delimiter", idx);
                }
                idx = self.skip_ws(idx + 1);
            }
        }
        Ok((PyVal::Dict(items), idx + 1))
    }

    /// `_parse_array_unicode`, `idx` just after the `[`.
    fn array(&mut self, idx: usize, depth: usize) -> Result<(PyVal, usize), ParseFail> {
        if depth > self.max_depth {
            return Err(ParseFail::TooDeep);
        }
        let mut idx = self.skip_ws(idx);
        let mut items = Vec::new();
        if self.at(idx) != Some(']') {
            loop {
                let (val, next) = self.value(idx, depth)?;
                items.push(val);
                idx = self.skip_ws(next);
                if self.at(idx) == Some(']') {
                    break;
                }
                if self.at(idx) != Some(',') {
                    return err("Expecting ',' delimiter", idx);
                }
                idx = self.skip_ws(idx + 1);
            }
        }
        Ok((PyVal::List(items), idx + 1))
    }
}

/// `json.loads(text)`; the flag says a lone surrogate was decoded (see `Scanner::surrogate`).
pub fn parse(text: &str) -> Result<(PyVal, bool), ParseFail> {
    parse_with_depth(text, MAX_DEPTH)
}

/// `json.loads(text)` with the nesting limit the caller wants (CPython fails near its recursion limit).
///
/// The scanner recurses once per nesting level (a couple of KB of stack each), so a thread's own stack only takes
/// `MAX_DEPTH` levels. A document nested deeper than that (and no deeper than `max_depth`) is scanned again on a
/// thread with a stack of its own; the common case never pays for it.
pub fn parse_with_depth(text: &str, max_depth: usize) -> Result<(PyVal, bool), ParseFail> {
    let first = scan(text, max_depth.min(MAX_DEPTH));
    if max_depth <= MAX_DEPTH || !matches!(first, Err(ParseFail::TooDeep)) {
        return first;
    }
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(256 << 20)
            .spawn_scoped(s, || scan(text, max_depth))
            .map_or(Err(ParseFail::TooDeep), |h| h.join().unwrap_or(Err(ParseFail::TooDeep)))
    })
}

fn scan(text: &str, max_depth: usize) -> Result<(PyVal, bool), ParseFail> {
    let chars: Vec<char> = text.chars().collect();
    let mut scanner = Scanner { s: &chars, max_depth, surrogate: false };
    let start = scanner.skip_ws(0);
    let (val, end) = scanner.value(start, 0)?;
    let end = scanner.skip_ws(end);
    if end != chars.len() {
        return err("Extra data", end);
    }
    Ok((val, scanner.surrogate))
}

// ---------------------------------------------------------------------------------------------
// Output: Python's `json.dumps(..., ensure_ascii=False, separators=(",", ":"), allow_nan=False)`.

/// `repr(float)` (the shared copy: `crate::pyfloat`).
pub use crate::pyfloat::repr as float_repr;

/// A response value as JSON text; `Err` for NaN/Infinity (`allow_nan=False` -> a 500).
pub fn dumps(v: &PyVal, out: &mut String) -> Result<(), ()> {
    match v {
        PyVal::Null => out.push_str("null"),
        PyVal::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        PyVal::Int(digits) => out.push_str(digits),
        PyVal::Float(f) if f.is_finite() => out.push_str(&float_repr(*f)),
        PyVal::Float(_) => return Err(()),
        PyVal::Str(s) => out.push_str(&serde_json::to_string(s).map_err(|_| ())?),
        PyVal::List(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                dumps(item, out)?;
            }
            out.push(']');
        }
        PyVal::Dict(items) => {
            out.push('{');
            for (i, (k, item)) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).map_err(|_| ())?);
                out.push(':');
                dumps(item, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Validation errors.

#[derive(Clone, Debug)]
pub enum Loc {
    Key(String),
    Pos(usize),
}

/// One entry of FastAPI's 422 `detail`.
#[derive(Clone, Debug)]
pub struct VErr {
    pub typ: &'static str,
    pub loc: Vec<Loc>,
    pub msg: &'static str,
    pub input: PyVal,
    /// Raw JSON text of `ctx`.
    pub ctx: Option<String>,
}

impl VErr {
    pub fn new(typ: &'static str, loc: &[Loc], msg: &'static str, input: PyVal) -> Self {
        Self { typ, loc: loc.to_vec(), msg, input, ctx: None }
    }
}

pub fn key(name: &str) -> Loc {
    Loc::Key(name.to_string())
}

/// The 422 response for `errors`; a NaN/Infinity echoed back makes Python answer 500.
pub fn unprocessable(errors: &[VErr]) -> Result<Response, ApiError> {
    let mut out = String::from("{\"detail\":[");
    for (i, e) in errors.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let loc: Vec<String> = e
            .loc
            .iter()
            .map(|l| match l {
                Loc::Key(k) => serde_json::to_string(k).unwrap_or_default(),
                Loc::Pos(p) => p.to_string(),
            })
            .collect();
        let _ = write!(out, "{{\"type\":\"{}\",\"loc\":[{}],\"msg\":\"{}\",\"input\":", e.typ, loc.join(","), e.msg);
        dumps(&e.input, &mut out).map_err(|()| ApiError::Internal("non-finite float in a validation error".into()))?;
        if let Some(ctx) = &e.ctx {
            let _ = write!(out, ",\"ctx\":{ctx}");
        }
        out.push('}');
    }
    out.push_str("]}");
    Ok(json_response(StatusCode::UNPROCESSABLE_ENTITY, out))
}

pub fn json_response(status: StatusCode, body: String) -> Response {
    (status, [(header::CONTENT_TYPE, "application/json")], Body::from(body)).into_response()
}

// ---------------------------------------------------------------------------------------------
// The request body, as `fastapi/routing.py` reads it.

#[derive(Debug)]
pub enum ReqBody {
    /// No body bytes: a required body parameter is "missing" (`input: null`).
    Missing,
    Json(PyVal),
    /// A body whose content type is not JSON arrives as the raw bytes.
    Raw(String),
}


/// `email.message` view of a content type: is it `application/json` or `application/*+json`?
pub fn is_json_type(value: &str) -> bool {
    let essence = value.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    match essence.split_once('/') {
        Some(("application", sub)) => sub == "json" || sub.ends_with("+json"),
        _ => false,
    }
}

fn bad_body() -> Fail {
    Fail::Reply(Box::new(ApiError::bad_request("There was an error parsing the body").into_response()))
}

/// A request body's bytes read the way `json.loads` reads them; each caller decides what an outcome becomes.
#[derive(Debug, PartialEq)]
pub enum Decoded {
    /// The value (a JSON `null` included).
    Json(PyVal),
    /// `json.JSONDecodeError`.
    Invalid(JsonError),
    /// Not decodable at all (invalid UTF-8/16/32, an int over 4300 digits, nesting beyond Python's recursion limit):
    /// FastAPI's 400 "There was an error parsing the body".
    BadBody,
    /// A well-formed document that holds a lone surrogate (`"\ud800"`, or one in a UTF-8 / UTF-16 / UTF-32 body decoded
    /// with `surrogatepass`). A Python `str` keeps it; a Rust `String` cannot, so the value is not representable here.
    /// Python mostly answers a bare 500 for it (`UnicodeEncodeError` where it is stored or echoed): see ROUTES.md,
    /// "Lift: inputs that no longer match the original". Callers answer that 500.
    LoneSurrogate,
}

/// How deep `json.loads` can nest before CPython raises `RecursionError` (3.12: `[`*2997 parses, 2998 does not).
pub const PY_JSON_DEPTH: usize = 2997;

/// One UTF-8 byte string as `bytes.decode("utf-8", "surrogatepass")`: `None` when it is not decodable. The flag says a lone
/// surrogate (`ED A0..BF 80..BF`) was met; it comes out as U+FFFD, which keeps every JSON error position.
fn decode_utf8_surrogatepass(mut bytes: &[u8]) -> Option<(String, bool)> {
    let mut out = String::with_capacity(bytes.len());
    let mut surrogate = false;
    loop {
        match std::str::from_utf8(bytes) {
            Ok(text) => {
                out.push_str(text);
                return Some((out, surrogate));
            }
            Err(e) => {
                let (good, rest) = bytes.split_at(e.valid_up_to());
                out.push_str(std::str::from_utf8(good).ok()?);
                match rest {
                    [0xED, 0xA0..=0xBF, 0x80..=0xBF, tail @ ..] => {
                        surrogate = true;
                        out.push(char::REPLACEMENT_CHARACTER);
                        bytes = tail;
                    }
                    _ => return None,
                }
            }
        }
    }
}

/// UTF-16 code units to text (`surrogatepass`: a lone surrogate is kept, here as U+FFFD with the flag).
fn decode_utf16_units(units: impl Iterator<Item = u16>) -> (String, bool) {
    let mut out = String::new();
    let mut surrogate = false;
    for unit in char::decode_utf16(units) {
        match unit {
            Ok(c) => out.push(c),
            Err(_) => {
                surrogate = true;
                out.push(char::REPLACEMENT_CHARACTER);
            }
        }
    }
    (out, surrogate)
}

fn decode_utf16(bytes: &[u8], big_endian: bool) -> Option<(String, bool)> {
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units = bytes.as_chunks::<2>().0.iter().map(|p| if big_endian { u16::from_be_bytes([p[0], p[1]]) } else { u16::from_le_bytes([p[0], p[1]]) });
    Some(decode_utf16_units(units))
}

fn decode_utf32(bytes: &[u8], big_endian: bool) -> Option<(String, bool)> {
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = String::new();
    let mut surrogate = false;
    for q in bytes.as_chunks::<4>().0 {
        let n = if big_endian { u32::from_be_bytes([q[0], q[1], q[2], q[3]]) } else { u32::from_le_bytes([q[0], q[1], q[2], q[3]]) };
        match char::from_u32(n) {
            Some(c) => out.push(c),
            None if (0xD800..0xE000).contains(&n) => {
                surrogate = true;
                out.push(char::REPLACEMENT_CHARACTER);
            }
            None => return None, // above U+10FFFF
        }
    }
    Some((out, surrogate))
}

/// `s.decode(json.detect_encoding(s), "surrogatepass")` (CPython `json/__init__.py`, `loads`): the BOMs of UTF-32 / UTF-16 /
/// UTF-8 (all stripped), else the NUL pattern of the first four bytes names UTF-16/32 of either byte order, else UTF-8.
/// The flag says a lone surrogate was decoded.
pub fn decode_json_text(b: &[u8]) -> Option<(String, bool)> {
    if b.starts_with(&[0xFF, 0xFE, 0, 0]) {
        return decode_utf32(&b[4..], false);
    }
    if b.starts_with(&[0, 0, 0xFE, 0xFF]) {
        return decode_utf32(&b[4..], true);
    }
    if b.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16(&b[2..], false);
    }
    if b.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(&b[2..], true);
    }
    if let Some(rest) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return decode_utf8_surrogatepass(rest);
    }
    match b {
        [0, x, _, _, ..] => decode_utf16_or_32(b, *x != 0, true),
        [_, 0, y, z, ..] => decode_utf16_or_32(b, *y != 0 || *z != 0, false),
        [0, _] => decode_utf16(b, true),
        [_, 0] => decode_utf16(b, false),
        _ => decode_utf8_surrogatepass(b),
    }
}

fn decode_utf16_or_32(b: &[u8], is_16: bool, big_endian: bool) -> Option<(String, bool)> {
    if is_16 { decode_utf16(b, big_endian) } else { decode_utf32(b, big_endian) }
}

/// `json.loads(bytes)` as Starlette's `request.json()` runs it, with `detect_encoding` (UTF-8 BOM, UTF-16/32).
pub fn decode_json(bytes: &[u8]) -> Decoded {
    let Some((text, surrogate)) = decode_json_text(bytes) else { return Decoded::BadBody };
    // (No "Unexpected UTF-8 BOM" check: `json.loads` makes it for `str` input only; a second BOM is just "Expecting value".)
    match parse_with_depth(&text, PY_JSON_DEPTH) {
        Ok((_, flagged)) if flagged || surrogate => Decoded::LoneSurrogate,
        Ok((val, _)) => Decoded::Json(val),
        Err(ParseFail::IntTooLong | ParseFail::TooDeep) => Decoded::BadBody,
        Err(ParseFail::Json(e)) => Decoded::Invalid(e),
    }
}

/// The 422 body FastAPI answers for a body that is not JSON (`json.JSONDecodeError` at character `pos`).
pub fn json_invalid_detail(pos: usize, msg: &str) -> String {
    format!(
        r#"{{"detail":[{{"type":"json_invalid","loc":["body",{pos}],"msg":"JSON decode error","input":{{}},"ctx":{{"error":{}}}}}]}}"#,
        serde_json::to_string(msg).unwrap_or_default()
    )
}

/// Does the value hold a NaN or an infinity (which Python keeps and a response cannot print)?
pub fn has_non_finite(v: &PyVal) -> bool {
    match v {
        PyVal::Float(f) => !f.is_finite(),
        PyVal::List(items) => items.iter().any(has_non_finite),
        PyVal::Dict(items) => items.iter().any(|(_, v)| has_non_finite(v)),
        _ => false,
    }
}

/// `fastapi/routing.py`: read the request body for a body parameter.
pub fn read_body(headers: &HeaderMap, bytes: &[u8]) -> Result<ReqBody, Fail> {
    if bytes.is_empty() {
        return Ok(ReqBody::Missing);
    }
    let content_type = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    if !content_type.is_empty() && !is_json_type(content_type) {
        return Ok(ReqBody::Raw(String::from_utf8(bytes.to_vec()).map_err(|_| {
            Fail::Api(ApiError::Internal("non-UTF-8 body echoed in a validation error".into()))
        })?));
    }
    match decode_json(bytes) {
        Decoded::LoneSurrogate => Err(Fail::LoneSurrogate),
        Decoded::BadBody => Err(bad_body()),
        // `null` is not Undefined to FastAPI, but a None body counts as absent for a required parameter.
        Decoded::Json(PyVal::Null) => Ok(ReqBody::Missing),
        Decoded::Json(val) => Ok(ReqBody::Json(val)),
        Decoded::Invalid(JsonError { msg, pos }) => {
            let mut e = VErr::new("json_invalid", &[key("body"), Loc::Pos(pos)], "JSON decode error", PyVal::Dict(vec![]));
            e.ctx = Some(format!("{{\"error\":{}}}", serde_json::to_string(msg).unwrap_or_default()));
            Err(invalid(&[e]))
        }
    }
}

/// A required model body: its fields as a dict, or the pydantic errors for "missing"/"not a dict".
pub fn model_body(body: &ReqBody) -> Result<&[(String, PyVal)], Vec<VErr>> {
    let at = [key("body")];
    match body {
        ReqBody::Missing => Err(vec![VErr::new("missing", &at, "Field required", PyVal::Null)]),
        ReqBody::Json(PyVal::Dict(items)) => Ok(items),
        ReqBody::Json(other) => Err(vec![model_attributes_type(&at, other.clone())]),
        ReqBody::Raw(text) => Err(vec![model_attributes_type(&at, PyVal::Str(text.clone()))]),
    }
}

fn model_attributes_type(loc: &[Loc], input: PyVal) -> VErr {
    VErr::new("model_attributes_type", loc, "Input should be a valid dictionary or object to extract fields from", input)
}

pub fn field<'a>(items: &'a [(String, PyVal)], name: &str) -> Option<&'a PyVal> {
    items.iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

/// Field `name` of the dict `items` (at `loc`) is required.
pub fn missing(loc: &[Loc], name: &str, whole: &[(String, PyVal)]) -> VErr {
    let mut at = loc.to_vec();
    at.push(key(name));
    VErr::new("missing", &at, "Field required", PyVal::Dict(whole.to_vec()))
}

pub fn v_str(v: &PyVal, loc: &[Loc], name: &str) -> Result<String, VErr> {
    match v {
        PyVal::Str(s) => Ok(s.clone()),
        other => {
            let mut at = loc.to_vec();
            at.push(key(name));
            Err(VErr::new("string_type", &at, "Input should be a valid string", other.clone()))
        }
    }
}

/// pydantic lax `int` (required) for one JSON value: `Ok(None)` is a valid Python int beyond `i64`, which raises
/// `OverflowError` where it reaches SQLite (a bare 500). Same rules as `coach.rs::v_activity_id`, minus `None`.
pub fn v_int(v: &PyVal, at: &[Loc]) -> Result<Option<i64>, VErr> {
    let err = |typ: &'static str, msg: &'static str| VErr::new(typ, at, msg, v.clone());
    match v {
        PyVal::Bool(b) => Ok(Some(i64::from(*b))),
        PyVal::Int(digits) => Ok(digits.parse::<i64>().ok()),
        PyVal::Float(f) if !f.is_finite() => Err(err("finite_number", "Input should be a finite number")),
        PyVal::Float(f) if f.fract() != 0.0 => {
            Err(err("int_from_float", "Input should be a valid integer, got a number with a fractional part"))
        }
        PyVal::Float(f) if (i64::MIN as f64..-(i64::MIN as f64)).contains(f) => Ok(Some(*f as i64)),
        PyVal::Float(_) => Err(err("int_parsing_size", "Unable to parse input string as an integer, exceeded maximum size")),
        PyVal::Str(raw) => parse_int_str(raw).map(|b| b.to_i64()).map_err(|f| int_error(&f, at, raw)),
        PyVal::Null | PyVal::List(_) | PyVal::Dict(_) => Err(err("int_type", "Input should be a valid integer")),
    }
}

/// A decimal float literal as pydantic reads it from a str: single underscores between digits, `.5`, `5.`, an exponent, a sign.
fn float_literal(t: &str) -> Option<f64> {
    let bytes = t.as_bytes();
    let underscores_ok = bytes.iter().enumerate().all(|(i, &b)| {
        b != b'_' || (i > 0 && i + 1 < bytes.len() && bytes[i - 1].is_ascii_digit() && bytes[i + 1].is_ascii_digit())
    });
    if !underscores_ok || !t.bytes().all(|b| b.is_ascii_digit() || b"+-._eE".contains(&b)) {
        return None;
    }
    t.replace('_', "").parse::<f64>().ok()
}


/// pydantic lax `float` (required) for one JSON value. NaN and the infinities are valid floats to Python (`"nan"`, `1e999`,
/// `NaN`): they come back as they are and the caller decides (a NaN binds to SQLite as NULL, an infinity cannot be
/// printed in a response: a bare 500).
pub fn v_float(v: &PyVal, at: &[Loc]) -> Result<f64, VErr> {
    let err = |typ: &'static str, msg: &'static str| VErr::new(typ, at, msg, v.clone());
    match v {
        PyVal::Bool(b) => Ok(f64::from(u8::from(*b))),
        PyVal::Float(f) => Ok(*f),
        // a 400-digit int is no float to pydantic (`float_type`)
        PyVal::Int(digits) => match digits.parse::<f64>() {
            Ok(f) if f.is_finite() => Ok(f),
            _ => Err(err("float_type", "Input should be a valid number")),
        },
        PyVal::Str(s) => {
            let t = s.trim();
            let (negative, body) = match t.strip_prefix('-') {
                Some(rest) => (true, rest),
                None => (false, t.strip_prefix('+').unwrap_or(t)),
            };
            match body.to_ascii_lowercase().as_str() {
                "nan" => Ok(f64::NAN),
                "inf" | "infinity" => Ok(if negative { f64::NEG_INFINITY } else { f64::INFINITY }),
                _ => float_literal(t).ok_or_else(|| {
                    err("float_parsing", "Input should be a valid number, unable to parse string as a number")
                }),
            }
        }
        PyVal::Null | PyVal::List(_) | PyVal::Dict(_) => Err(err("float_type", "Input should be a valid number")),
    }
}

/// pydantic `Literal[...]` of strings: the matching text, or the `literal_error` listing what was expected
/// (`expected` is that listing as pydantic prints it, e.g. `'accept' or 'dismiss'`).
pub fn v_literal(v: &PyVal, at: &[Loc], allowed: &[&str], msg: &'static str, expected: &str) -> Result<String, VErr> {
    if let PyVal::Str(s) = v
        && allowed.contains(&s.as_str())
    {
        return Ok(s.clone());
    }
    let mut e = VErr::new("literal_error", at, msg, v.clone());
    e.ctx = Some(format!("{{\"expected\":{}}}", serde_json::to_string(expected).unwrap_or_default()));
    Err(e)
}

/// pydantic lax `bool`.
pub fn v_bool(v: &PyVal, at: &[Loc]) -> Result<bool, VErr> {
    const PARSING: &str = "Input should be a valid boolean, unable to interpret input";
    let parsing = || VErr::new("bool_parsing", at, PARSING, v.clone());
    match v {
        PyVal::Bool(b) => Ok(*b),
        PyVal::Int(digits) => match digits.parse::<i64>() {
            Ok(0) => Ok(false),
            Ok(1) => Ok(true),
            Ok(_) => Err(parsing()),
            Err(_) => Err(VErr::new("bool_type", at, "Input should be a valid boolean", v.clone())),
        },
        PyVal::Float(f) if *f == 0.0 => Ok(false),
        PyVal::Float(f) if *f == 1.0 => Ok(true),
        PyVal::Float(f) if f.is_finite() && f.fract() == 0.0 => Err(parsing()),
        PyVal::Str(s) => match s.to_lowercase().as_str() {
            "0" | "off" | "f" | "false" | "n" | "no" => Ok(false),
            "1" | "on" | "t" | "true" | "y" | "yes" => Ok(true),
            _ => Err(parsing()),
        },
        other => Err(VErr::new("bool_type", at, "Input should be a valid boolean", other.clone())),
    }
}

// ---------------------------------------------------------------------------------------------
// Path and query values.

/// The `int_parsing` / `int_parsing_size` error for a path or query value.
pub fn int_error(fail: &IntFail, loc: &[Loc], raw: &str) -> VErr {
    match fail {
        IntFail::Parsing => VErr::new(
            "int_parsing",
            loc,
            "Input should be a valid integer, unable to parse string as an integer",
            PyVal::Str(raw.to_string()),
        ),
        IntFail::TooLong => VErr::new(
            "int_parsing_size",
            loc,
            "Unable to parse input string as an integer, exceeded maximum size",
            PyVal::Str(raw.to_string()),
        ),
    }
}

/// `ge`/`le` bound errors for an int query parameter.
pub fn int_bound_errors(value: &BigInt, ge: i64, le: i64, loc: &[Loc], raw: &str) -> Option<VErr> {
    let input = PyVal::Str(raw.to_string());
    if value.cmp_i64(ge).is_lt() {
        let mut e = VErr::new("greater_than_equal", loc, "Input should be greater than or equal to 1", input);
        e.ctx = Some(format!("{{\"ge\":{ge}}}"));
        return Some(e);
    }
    if value.cmp_i64(le).is_gt() {
        let mut e = VErr::new("less_than_equal", loc, "Input should be less than or equal to 200", input);
        e.ctx = Some(format!("{{\"le\":{le}}}"));
        return Some(e);
    }
    None
}

/// A path segment as Starlette hands it to the endpoint (percent-decoded, bad UTF-8 replaced).
pub fn decode_path_segment(raw: &str) -> String {
    percent_decode(raw, false)
}

/// `request.query_params.get(name)`: `parse_qsl(keep_blank_values=True)`, the last value wins.
pub fn query_param(query: Option<&str>, name: &str) -> Option<String> {
    let mut found = None;
    for pair in query.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if percent_decode(k, true) == name {
            found = Some(percent_decode(v, true));
        }
    }
    found
}

// ---------------------------------------------------------------------------------------------
// Running a handler with the whole request in hand.

/// Everything a handler reads from the request.
pub struct Ctx {
    pub state: AppState,
    pub user: CurrentUser,
    pub uri: Uri,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Ctx {
    pub fn query(&self, name: &str) -> Option<String> {
        query_param(self.uri.query(), name)
    }

    /// The last path segment, decoded the way Starlette hands it over.
    pub fn last_segment(&self) -> String {
        decode_path_segment(self.uri.path().rsplit('/').next().unwrap_or(""))
    }

    pub fn body(&self) -> Result<ReqBody, Fail> {
        read_body(&self.headers, &self.body)
    }
}

/// Why a handler did not produce its normal answer.
pub enum Fail {
    Api(ApiError),
    /// A ready response (a 422, a 400).
    Reply(Box<Response>),
    /// The body holds a lone surrogate (`Decoded::LoneSurrogate`): Python parses it without complaint (so nothing before the
    /// dependencies fails) and later answers a bare 500 where it is stored or echoed; `serve` answers that 500.
    LoneSurrogate,
}

impl From<ApiError> for Fail {
    fn from(e: ApiError) -> Self {
        Fail::Api(e)
    }
}

impl From<sqlx::Error> for Fail {
    fn from(e: sqlx::Error) -> Self {
        Fail::Api(e.into())
    }
}

/// 422 with these errors (or the 500 Python answers when an error echoes NaN/Infinity).
pub fn invalid(errors: &[VErr]) -> Fail {
    unprocessable(errors).map_or_else(Fail::Api, |r| Fail::Reply(Box::new(r)))
}

pub fn json_ok(body: &serde_json::Value) -> Response {
    json_response(StatusCode::OK, body.to_string())
}

/// Reads the request, runs `handler`, and turns its `Fail` into the right response.
pub async fn serve<F, Fut>(state: AppState, user: CurrentUser, req: Request, handler: F) -> Response
where
    F: FnOnce(Ctx) -> Fut,
    Fut: std::future::Future<Output = Result<Response, Fail>>,
{
    let (parts, body) = req.into_parts();
    let Ok(body) = axum::body::to_bytes(body, usize::MAX).await else {
        return (StatusCode::BAD_REQUEST, "unreadable request body").into_response();
    };
    let ctx = Ctx { state, user, uri: parts.uri, headers: parts.headers, body };
    match handler(ctx).await {
        Ok(response) => response,
        Err(Fail::Reply(response)) => *response,
        Err(Fail::Api(e)) => e.into_response(),
        Err(Fail::LoneSurrogate) => ApiError::Internal("UnicodeEncodeError: lone surrogate in the body".into()).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jerr(text: &str) -> (String, usize) {
        match parse(text) {
            Err(ParseFail::Json(JsonError { msg, pos })) => (msg.to_string(), pos),
            other => panic!("expected a JSON error for {text:?}, got {other:?}"),
        }
    }

    #[test]
    fn json_errors_match_cpython() {
        assert_eq!(jerr("not json"), ("Expecting value".into(), 0));
        assert_eq!(jerr("{\"a\":1"), ("Expecting ',' delimiter".into(), 6));
        assert_eq!(jerr("{\"a\" 1}"), ("Expecting ':' delimiter".into(), 5));
        assert_eq!(jerr("{'a':1}"), ("Expecting property name enclosed in double quotes".into(), 1));
        assert_eq!(jerr("{\"a\":1,}"), ("Expecting property name enclosed in double quotes".into(), 7));
        assert_eq!(jerr("[1,]"), ("Expecting value".into(), 3));
        assert_eq!(jerr("\"abc"), ("Unterminated string starting at".into(), 0));
        assert_eq!(jerr("\"a\nb\""), ("Invalid control character at".into(), 2));
        assert_eq!(jerr("\"\\x\""), ("Invalid \\escape".into(), 1));
        assert_eq!(jerr("\"\\u12\""), ("Invalid \\uXXXX escape".into(), 2));
        assert_eq!(jerr("1 2"), ("Extra data".into(), 2));
        assert_eq!(jerr(""), ("Expecting value".into(), 0));
    }

    fn utf16(text: &str, bom: &[u8], big_endian: bool) -> Vec<u8> {
        let mut out = bom.to_vec();
        for unit in text.encode_utf16() {
            out.extend(if big_endian { unit.to_be_bytes() } else { unit.to_le_bytes() });
        }
        out
    }

    fn utf32(text: &str, bom: &[u8], big_endian: bool) -> Vec<u8> {
        let mut out = bom.to_vec();
        for c in text.chars() {
            out.extend(if big_endian { (c as u32).to_be_bytes() } else { (c as u32).to_le_bytes() });
        }
        out
    }

    fn decoded(bytes: &[u8]) -> String {
        match decode_json(bytes) {
            Decoded::Json(v) => {
                let mut out = String::new();
                dumps(&v, &mut out).expect("finite");
                out
            }
            Decoded::Invalid(e) => format!("{} at {}", e.msg, e.pos),
            Decoded::BadBody => "bad body".into(),
            Decoded::LoneSurrogate => "lone surrogate".into(),
        }
    }

    /// Every expectation below was produced by `json.loads(bytes)` of CPython 3.12 (`json.detect_encoding` + `surrogatepass`).
    #[test]
    fn bodies_are_decoded_like_json_loads() {
        let doc = r#"{"a":1}"#;
        assert_eq!(decoded(&utf16(doc, &[0xFF, 0xFE], false)), doc);
        assert_eq!(decoded(&utf16(doc, &[0xFE, 0xFF], true)), doc);
        assert_eq!(decoded(&utf16(doc, &[], false)), doc);
        assert_eq!(decoded(&utf16(doc, &[], true)), doc);
        assert_eq!(decoded(&utf32(doc, &[0xFF, 0xFE, 0, 0], false)), doc);
        assert_eq!(decoded(&utf32(doc, &[], true)), doc);
        assert_eq!(decoded(&utf32(doc, &[], false)), doc);
        assert_eq!(decoded(&[&[0xEF, 0xBB, 0xBF][..], doc.as_bytes()].concat()), doc);
        assert_eq!(decoded(&[0xEF, 0xBB, 0xBF, 0xEF, 0xBB, 0xBF, b'1']), "Expecting value at 0");
        assert_eq!(decoded(&utf16("{\"a\":\"\u{1F600}\"}", &[0xFF, 0xFE], false)), "{\"a\":\"\u{1F600}\"}");
        assert_eq!(decoded(&[0xFF, 0xFE, b'{']), "bad body"); // truncated UTF-16
        assert_eq!(decoded(b"{\"a\": \"\xff\"}"), "bad body");
        assert_eq!(decoded(&[0, 0x7b]), "Expecting property name enclosed in double quotes at 1");
        assert_eq!(decoded(&[0x7b, 0]), "Expecting property name enclosed in double quotes at 1");
        assert_eq!(decoded(b"1"), "1");
        // lone surrogates: `"\ud800"` escaped, as UTF-8 `ED A0 80`, and as a UTF-16 unit
        assert_eq!(decoded(br#"{"a":"\ud800"}"#), "lone surrogate");
        assert_eq!(decoded(b"{\"a\": \"\xed\xa0\x80\"}"), "lone surrogate");
        assert_eq!(decoded(&[0xFF, 0xFE, b'"', 0, 0, 0xD8, b'"', 0]), "lone surrogate");
        // a lone surrogate outside a string is still a syntax error at the right place
        assert_eq!(decoded(&[0xFF, 0xFE, b'{', 0, b'"', 0, b'a', 0, b'"', 0, 0, 0xD8]), "Expecting ':' delimiter at 4");
    }

    #[test]
    fn nesting_ends_where_cpython_ends() {
        let nested = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        assert!(matches!(decode_json(nested(2997).as_bytes()), Decoded::Json(_)));
        assert_eq!(decoded(nested(2998).as_bytes()), "bad body");
    }

    #[test]
    fn json_values_match_cpython() {
        let (v, s) = parse("{\"a\":1,\"b\":[1.5,-0,1e2,NaN],\"a\":\"x\"}").unwrap();
        assert!(!s);
        let PyVal::Dict(items) = v else { panic!() };
        assert_eq!(items[0], ("a".into(), PyVal::Str("x".into())));
        let PyVal::List(l) = &items[1].1 else { panic!() };
        assert_eq!(l[1], PyVal::Int("0".into()));
        assert_eq!(l[2], PyVal::Float(100.0));
        assert!(matches!(l[3], PyVal::Float(f) if f.is_nan()));
        assert_eq!(parse("\"\\ud83d\\ude00\"").unwrap().0, PyVal::Str("\u{1F600}".into()));
        assert!(parse("\"\\ud800\"").unwrap().1);
        assert_eq!(parse("12345678901234567890123").unwrap().0, PyVal::Int("12345678901234567890123".into()));
    }

    /// `json.dumps(v, ensure_ascii=False, separators=(",", ":"))`, NaN and Infinity as Python spells them.
    fn dump_like_python(v: &PyVal) -> String {
        match v {
            PyVal::Float(f) if f.is_nan() => "NaN".into(),
            PyVal::Float(f) if f.is_infinite() => (if *f > 0.0 { "Infinity" } else { "-Infinity" }).into(),
            PyVal::List(items) => format!("[{}]", items.iter().map(dump_like_python).collect::<Vec<_>>().join(",")),
            PyVal::Dict(items) => format!(
                "{{{}}}",
                items
                    .iter()
                    .map(|(k, v)| format!("{}:{}", serde_json::to_string(k).unwrap_or_default(), dump_like_python(v)))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            other => {
                let mut out = String::new();
                dumps(other, &mut out).expect("finite");
                out
            }
        }
    }

    /// 4000 inputs (seeds and mutations) run through the real `json.loads`.
    #[test]
    fn parser_agrees_with_cpython_on_fixtures() {
        let fixtures = include_str!("pyjson_fixtures.jsonl");
        let mut checked = 0;
        for line in fixtures.lines() {
            let case: serde_json::Value = serde_json::from_str(line).expect("fixture line");
            let input = case["in"].as_str().expect("input");
            let got = parse(input);
            if let Some(err) = case.get("err") {
                let want = (err[0].as_str().unwrap_or(""), err[1].as_u64().unwrap_or(0) as usize);
                match got {
                    Err(ParseFail::Json(JsonError { msg, pos })) => assert_eq!((msg, pos), want, "{input:?}"),
                    other => panic!("{input:?}: want error {want:?}, got {other:?}"),
                }
            } else if case.get("toolong").is_some() {
                assert_eq!(got, Err(ParseFail::IntTooLong), "{input:?}");
            } else if case.get("surrogate").is_some() {
                assert!(matches!(got, Ok((_, true))), "{input:?}: {got:?}");
            } else {
                let (value, surrogate) = got.unwrap_or_else(|e| panic!("{input:?}: {e:?}"));
                assert!(!surrogate, "{input:?}");
                assert_eq!(dump_like_python(&value), case["ok"].as_str().unwrap_or(""), "{input:?}");
            }
            checked += 1;
        }
        assert!(checked >= 4000);
    }

    #[test]
    fn float_repr_is_python() {
        for (x, want) in [
            (1.0, "1.0"),
            (-0.0, "-0.0"),
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (1.5e-7, "1.5e-07"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (123456789012345678.0, "1.2345678901234568e+17"),
            (1.25, "1.25"),
            (100.0, "100.0"),
            (1e100, "1e+100"),
        ] {
            assert_eq!(float_repr(x), want);
        }
    }

    #[test]
    fn ints_follow_pydantic() {
        let ok = |s: &str| parse_int_str(s).ok().and_then(|b| b.to_i64());
        assert_eq!(ok("5"), Some(5));
        assert_eq!(ok(" +1_0 "), Some(10));
        assert_eq!(ok("1.00"), Some(1));
        assert_eq!(ok("-0"), Some(0));
        for bad in ["", "+", "1__0", "_1", "1_", "1.", ".0", "1.5", "1e1", "0x10", "١", "1.0_0"] {
            assert!(parse_int_str(bad).is_err(), "{bad:?}");
        }
        assert_eq!(parse_int_str("99999999999999999999").ok().and_then(|b| b.to_i64()), None);
    }

    #[test]
    fn bools_follow_pydantic() {
        let at = [key("x")];
        assert_eq!(v_bool(&PyVal::Str("TRUE".into()), &at).ok(), Some(true));
        assert_eq!(v_bool(&PyVal::Float(-0.0), &at).ok(), Some(false));
        assert_eq!(v_bool(&PyVal::Int("2".into()), &at).unwrap_err().typ, "bool_parsing");
        assert_eq!(v_bool(&PyVal::Int("12345678901234567890".into()), &at).unwrap_err().typ, "bool_type");
        assert_eq!(v_bool(&PyVal::Float(1.5), &at).unwrap_err().typ, "bool_type");
        assert_eq!(v_bool(&PyVal::Float(1e16), &at).unwrap_err().typ, "bool_parsing");
        assert_eq!(v_bool(&PyVal::Str(" yes".into()), &at).unwrap_err().typ, "bool_parsing");
    }

    #[test]
    fn queries_decode_like_starlette() {
        assert_eq!(query_param(Some("a=1&limit=2&limit=3"), "limit").as_deref(), Some("3"));
        assert_eq!(query_param(Some("limit"), "limit").as_deref(), Some(""));
        assert_eq!(query_param(Some("limit=%2B5+"), "limit").as_deref(), Some("+5 "));
        assert_eq!(query_param(Some("limit=%FF"), "limit").as_deref(), Some("\u{FFFD}"));
        assert_eq!(query_param(None, "limit"), None);
    }

    #[test]
    fn json_content_types() {
        assert!(is_json_type("application/json"));
        assert!(is_json_type("Application/JSON; charset=utf-8"));
        assert!(is_json_type("application/vnd.api+json"));
        assert!(!is_json_type("text/json"));
        assert!(!is_json_type("application/x-www-form-urlencoded"));
    }
}
