//! FastAPI/pydantic request handling as the original does it: query/path strings, `strptime`,
//! the check-in JSON body (Python's `json` error texts and positions) and the 422 body shape.
//! Every rule here was read off the running original (see the tests for the pinned examples).

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{Datelike, Duration, NaiveDate, TimeZone, Utc};

use super::pyval::repr_float;
use crate::error::ApiError;

/// What a handler can fail with: an `ApiError`, or a ready-made response (422 with pydantic's body).
pub enum Reject {
    Api(ApiError),
    Resp(Box<Response>),
}

impl From<ApiError> for Reject {
    fn from(e: ApiError) -> Self {
        Self::Api(e)
    }
}

impl From<sqlx::Error> for Reject {
    fn from(e: sqlx::Error) -> Self {
        Self::Api(e.into())
    }
}

impl IntoResponse for Reject {
    fn into_response(self) -> Response {
        match self {
            Self::Api(e) => e.into_response(),
            Self::Resp(r) => *r,
        }
    }
}

pub fn internal(why: impl Into<String>) -> Reject {
    Reject::Api(ApiError::Internal(why.into()))
}

// ---- 422 bodies ---------------------------------------------------------------------------------

pub enum Loc {
    S(&'static str),
    I(usize),
}

pub fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

/// One pydantic error object (`type`, `loc`, `msg`, `input`, optional `ctx`), `input` as JSON text.
pub fn field_error(kind: &str, loc: &[Loc], msg: &str, input_json: &str, ctx: Option<&str>) -> String {
    let loc: Vec<String> = loc
        .iter()
        .map(|l| match l {
            Loc::S(s) => json_str(s),
            Loc::I(i) => i.to_string(),
        })
        .collect();
    let mut out = format!(
        "{{\"type\":{},\"loc\":[{}],\"msg\":{},\"input\":{}",
        json_str(kind),
        loc.join(","),
        json_str(msg),
        input_json
    );
    if let Some(ctx) = ctx {
        out.push_str(",\"ctx\":");
        out.push_str(ctx);
    }
    out.push('}');
    out
}

pub fn unprocessable(errors: &[String]) -> Reject {
    let body = format!("{{\"detail\":[{}]}}", errors.join(","));
    Reject::Resp(Box::new(
        (StatusCode::UNPROCESSABLE_ENTITY, [("content-type", "application/json")], body).into_response(),
    ))
}

// ---- query strings and path segments ----------------------------------------------------------

/// `urllib.parse.unquote_plus` as Starlette applies it (invalid UTF-8 becomes U+FFFD).
pub fn percent_decode(s: &str, plus: bool) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' if plus => out.push(b' '),
            b'%' if i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() => {
                let h = std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("00");
                out.push(u8::from_str_radix(h, 16).unwrap_or(0));
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `parse_qsl(query, keep_blank_values=True)`: `&`-separated, a bare name has an empty value.
pub fn parse_query(query: Option<&str>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for part in query.unwrap_or("").split('&') {
        if part.is_empty() {
            continue;
        }
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        out.push((percent_decode(k, true), percent_decode(v, true)));
    }
    out
}

/// The value FastAPI hands a scalar parameter: the last occurrence.
pub fn query_last<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    pairs.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

// ---- pydantic int ------------------------------------------------------------------------------

/// An int parsed from text: exact when it fits an `i128`, otherwise only its sign is known.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Int {
    Small(i128),
    Huge { neg: bool },
}

impl Int {
    pub fn lt(self, bound: i128) -> bool {
        match self {
            Self::Small(v) => v < bound,
            Self::Huge { neg } => neg,
        }
    }

    pub fn gt(self, bound: i128) -> bool {
        match self {
            Self::Small(v) => v > bound,
            Self::Huge { neg } => !neg,
        }
    }

    /// The value when it fits an `i64` (what SQLite can hold).
    pub fn as_i64(self) -> Option<i64> {
        match self {
            Self::Small(v) => i64::try_from(v).ok(),
            Self::Huge { .. } => None,
        }
    }
}

pub enum IntErr {
    Parsing,
    TooLong,
}

/// pydantic's lax `str -> int`: trimmed, optional sign, digits with single underscores between
/// them, and an optional all-zero fraction (`"1.0"`). No exponents, no non-ASCII digits.
pub fn str_to_int(s: &str) -> Result<Int, IntErr> {
    let t = s.trim();
    if t.len() > 4300 {
        return Err(IntErr::TooLong);
    }
    let (neg, body) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let (int_part, frac) = match body.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (body, None),
    };
    if let Some(f) = frac
        && (f.is_empty() || !f.bytes().all(|c| c == b'0'))
    {
        return Err(IntErr::Parsing);
    }
    let ok = !int_part.is_empty()
        && int_part.bytes().all(|c| c.is_ascii_digit() || c == b'_')
        && !int_part.starts_with('_')
        && !int_part.ends_with('_')
        && !int_part.contains("__");
    if !ok {
        return Err(IntErr::Parsing);
    }
    let digits: String = int_part.chars().filter(|c| *c != '_').collect();
    Ok(match digits.parse::<i128>() {
        Ok(v) => Int::Small(if neg { -v } else { v }),
        Err(_) => Int::Huge { neg },
    })
}

/// Validate a `str` query/path value as `int` with optional `ge`/`le` bounds; the error is the
/// pydantic error object (`loc` is `["query"|"path", name]`).
pub fn int_param(
    place: &'static str,
    name: &'static str,
    raw: &str,
    ge: Option<i128>,
    le: Option<i128>,
) -> Result<Int, String> {
    let loc = [Loc::S(place), Loc::S(name)];
    let input = json_str(raw);
    let v = match str_to_int(raw) {
        Ok(v) => v,
        Err(IntErr::Parsing) => {
            return Err(field_error(
                "int_parsing",
                &loc,
                "Input should be a valid integer, unable to parse string as an integer",
                &input,
                None,
            ));
        }
        Err(IntErr::TooLong) => {
            return Err(field_error(
                "int_parsing_size",
                &loc,
                "Unable to parse input string as an integer, exceeded maximum size",
                &input,
                None,
            ));
        }
    };
    if let Some(ge) = ge
        && v.lt(ge)
    {
        return Err(field_error(
            "greater_than_equal",
            &loc,
            &format!("Input should be greater than or equal to {ge}"),
            &input,
            Some(&format!("{{\"ge\":{ge}}}")),
        ));
    }
    if let Some(le) = le
        && v.gt(le)
    {
        return Err(field_error(
            "less_than_equal",
            &loc,
            &format!("Input should be less than or equal to {le}"),
            &input,
            Some(&format!("{{\"le\":{le}}}")),
        ));
    }
    Ok(v)
}

// ---- dates ------------------------------------------------------------------------------------

/// Unicode `Nd` blocks (each ten consecutive code points starting at these), Unicode 15.0 as
/// shipped with the original's Python 3.12: `re`'s `\d` matches them and `int()` reads them.
const ND_STARTS: [u32; 68] = [
    0x30, 0x660, 0x6F0, 0x7C0, 0x966, 0x9E6, 0xA66, 0xAE6, 0xB66, 0xBE6, 0xC66, 0xCE6, 0xD66, 0xDE6, 0xE50,
    0xED0, 0xF20, 0x1040, 0x1090, 0x17E0, 0x1810, 0x1946, 0x19D0, 0x1A80, 0x1A90, 0x1B50, 0x1BB0, 0x1C40,
    0x1C50, 0xA620, 0xA8D0, 0xA900, 0xA9D0, 0xA9F0, 0xAA50, 0xABF0, 0xFF10, 0x104A0, 0x10D30, 0x11066,
    0x110F0, 0x11136, 0x111D0, 0x112F0, 0x11450, 0x114D0, 0x11650, 0x116C0, 0x11730, 0x118E0, 0x11950,
    0x11C50, 0x11D50, 0x11DA0, 0x11F50, 0x16A60, 0x16AC0, 0x16B50, 0x1D7CE, 0x1D7D8, 0x1D7E2, 0x1D7EC,
    0x1D7F6, 0x1E140, 0x1E2F0, 0x1E4F0, 0x1E950, 0x1FBF0,
];

fn nd_value(c: char) -> Option<u32> {
    let cp = c as u32;
    ND_STARTS.iter().find(|&&s| cp >= s && cp < s + 10).map(|&s| cp - s)
}

fn ascii_in(c: Option<char>, lo: char, hi: char) -> bool {
    c.is_some_and(|c| c >= lo && c <= hi)
}

/// Month token alternatives of `_strptime`'s `m` group, in regex order, at `pos`: the lengths that match.
fn month_alts(cs: &[char], pos: usize) -> Vec<(usize, u32)> {
    let c0 = cs.get(pos).copied();
    let c1 = cs.get(pos + 1).copied();
    let mut out = Vec::new();
    if c0 == Some('1') && ascii_in(c1, '0', '2') {
        out.push((2, 10 + c1.and_then(|c| c.to_digit(10)).unwrap_or(0)));
    }
    if c0 == Some('0') && ascii_in(c1, '1', '9') {
        out.push((2, c1.and_then(|c| c.to_digit(10)).unwrap_or(0)));
    }
    if ascii_in(c0, '1', '9') {
        out.push((1, c0.and_then(|c| c.to_digit(10)).unwrap_or(0)));
    }
    out
}

/// The first matching alternative of the `d` group at `pos`: (length, day).
fn day_alt(cs: &[char], pos: usize) -> Option<(usize, u32)> {
    let c0 = cs.get(pos).copied();
    let c1 = cs.get(pos + 1).copied();
    let dig = |c: Option<char>| c.and_then(|c| c.to_digit(10)).unwrap_or(0);
    if c0 == Some('3') && ascii_in(c1, '0', '1') {
        return Some((2, 30 + dig(c1)));
    }
    if ascii_in(c0, '1', '2')
        && let Some(v) = c1.and_then(nd_value)
    {
        return Some((2, dig(c0) * 10 + v));
    }
    if c0 == Some('0') && ascii_in(c1, '1', '9') {
        return Some((2, dig(c1)));
    }
    if ascii_in(c0, '1', '9') {
        return Some((1, dig(c0)));
    }
    if c0 == Some(' ') && ascii_in(c1, '1', '9') {
        return Some((2, dig(c1)));
    }
    None
}

fn year4(cs: &[char]) -> Option<i32> {
    if cs.len() < 4 {
        return None;
    }
    let mut y = 0i32;
    for c in &cs[..4] {
        y = y * 10 + i32::try_from(nd_value(*c)?).ok()?;
    }
    Some(y)
}

/// `datetime.strptime(s, "%Y-%m-%d").date()`; `None` where Python raises `ValueError`.
pub fn strptime_ymd(s: &str) -> Option<NaiveDate> {
    let cs: Vec<char> = s.chars().collect();
    let y = year4(&cs)?;
    if cs.get(4) != Some(&'-') {
        return None;
    }
    for (mlen, m) in month_alts(&cs, 5) {
        let p = 5 + mlen;
        if cs.get(p) != Some(&'-') {
            continue;
        }
        let (dlen, d) = day_alt(&cs, p + 1)?;
        if p + 1 + dlen != cs.len() || !(1..=9999).contains(&y) {
            return None;
        }
        return NaiveDate::from_ymd_opt(y, m, d);
    }
    None
}

/// `datetime.strptime(s, "%Y-%m").date()` (day 1).
pub fn strptime_ym(s: &str) -> Option<NaiveDate> {
    let cs: Vec<char> = s.chars().collect();
    let y = year4(&cs)?;
    if cs.get(4) != Some(&'-') {
        return None;
    }
    let (mlen, m) = *month_alts(&cs, 5).first()?;
    if 5 + mlen != cs.len() || !(1..=9999).contains(&y) {
        return None;
    }
    NaiveDate::from_ymd_opt(y, m, 1)
}

/// `app/utils.py::local_today`: today in the TIMEZONE setting, from the app's clock.
pub fn local_today(timezone: &str) -> NaiveDate {
    let now = crate::clock::utc_now();
    match timezone.parse::<chrono_tz::Tz>() {
        Ok(tz) => Utc.from_utc_datetime(&now).with_timezone(&tz).date_naive(),
        // Invalid zone names fall back to the system date (frozen = UTC in the pinned run).
        Err(_) => now.date(),
    }
}

fn in_python_range(d: NaiveDate) -> bool {
    (1..=9999).contains(&d.year())
}

/// `d + timedelta(days=n)`; Python raises `OverflowError` (a bare 500) outside years 1..=9999.
pub fn add_days(d: NaiveDate, n: i64) -> Result<NaiveDate, Reject> {
    d.checked_add_signed(Duration::days(n))
        .filter(|r| in_python_range(*r))
        .ok_or_else(|| internal("OverflowError: date value out of range"))
}

/// `date.replace(...)`-style construction that must stay in Python's range.
pub fn check_range(d: NaiveDate) -> Result<NaiveDate, Reject> {
    if in_python_range(d) { Ok(d) } else { Err(internal("ValueError: year out of range")) }
}

/// `str.strip()` strips Unicode whitespace including U+001C..U+001F (Rust's `trim` does not).
pub fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// `round(x, n)`: correctly rounded on the exact binary value, ties to even.
pub fn py_round(x: f64, n: usize) -> f64 {
    format!("{x:.n$}").parse().unwrap_or(x)
}

// ---- JSON bodies -------------------------------------------------------------------------------

/// A value as Python's `json.loads` returns it (kept apart from `serde_json::Value`, which cannot
/// hold NaN, big ints or lone surrogates).
#[derive(Clone, Debug, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    Int(String),
    Float(f64),
    /// The text and whether it held a lone surrogate (which Rust strings cannot).
    Str(String, bool),
    List(Vec<J>),
    Dict(Vec<(String, J)>),
}

/// The JSON text `json.dumps(..., ensure_ascii=False)` gives; `None` when the original's encoder
/// would fail (NaN/infinity, lone surrogate), which makes the response a bare 500.
pub fn dump(j: &J) -> Option<String> {
    Some(match j {
        J::Null => "null".to_string(),
        J::Bool(b) => b.to_string(),
        J::Int(d) => d.clone(),
        J::Float(x) if x.is_finite() => repr_float(*x),
        J::Float(_) => return None,
        J::Str(_, true) => return None,
        J::Str(s, false) => json_str(s),
        J::List(l) => {
            let parts: Option<Vec<String>> = l.iter().map(dump).collect();
            format!("[{}]", parts?.join(","))
        }
        J::Dict(d) => {
            let mut parts = Vec::new();
            for (k, v) in d {
                parts.push(format!("{}:{}", json_str(k), dump(v)?));
            }
            format!("{{{}}}", parts.join(","))
        }
    })
}

pub enum JsonErr {
    /// `JSONDecodeError(msg, pos)`: a 422 `json_invalid`.
    At(&'static str, usize),
    /// Any other exception while reading the body: a 400.
    Fatal,
}

type R<T> = Result<T, JsonErr>;

const MAX_DEPTH: usize = 950;

struct P {
    s: Vec<char>,
    depth: usize,
}

impl P {
    fn at(&self, i: usize) -> Option<char> {
        self.s.get(i).copied()
    }

    fn ws(&self, mut i: usize) -> usize {
        while matches!(self.at(i), Some(' ' | '\t' | '\n' | '\r')) {
            i += 1;
        }
        i
    }

    fn lit(&self, i: usize, word: &str) -> bool {
        word.chars().enumerate().all(|(k, c)| self.at(i + k) == Some(c))
    }

    fn value(&mut self, i: usize) -> R<(J, usize)> {
        let stop = JsonErr::At("Expecting value", i);
        match self.at(i) {
            None => Err(stop),
            Some('"') => self.string(i + 1).map(|(s, lone, e)| (J::Str(s, lone), e)),
            Some('{') => self.object(i + 1),
            Some('[') => self.array(i + 1),
            Some('n') if self.lit(i, "null") => Ok((J::Null, i + 4)),
            Some('t') if self.lit(i, "true") => Ok((J::Bool(true), i + 4)),
            Some('f') if self.lit(i, "false") => Ok((J::Bool(false), i + 5)),
            Some('N') if self.lit(i, "NaN") => Ok((J::Float(f64::NAN), i + 3)),
            Some('I') if self.lit(i, "Infinity") => Ok((J::Float(f64::INFINITY), i + 8)),
            Some('-') if self.lit(i, "-Infinity") => Ok((J::Float(f64::NEG_INFINITY), i + 9)),
            Some('-' | '0'..='9') => self.number(i),
            _ => Err(stop),
        }
    }

    fn digits(&self, mut i: usize) -> usize {
        while matches!(self.at(i), Some('0'..='9')) {
            i += 1;
        }
        i
    }

    fn number(&self, start: usize) -> R<(J, usize)> {
        let stop = JsonErr::At("Expecting value", start);
        let mut i = start;
        if self.at(i) == Some('-') {
            i += 1;
        }
        match self.at(i) {
            Some('1'..='9') => i = self.digits(i),
            Some('0') => i += 1,
            _ => return Err(stop),
        }
        let mut float = false;
        if self.at(i) == Some('.') && matches!(self.at(i + 1), Some('0'..='9')) {
            i = self.digits(i + 1);
            float = true;
        }
        if matches!(self.at(i), Some('e' | 'E')) {
            let mut j = i + 1;
            if matches!(self.at(j), Some('+' | '-')) {
                j += 1;
            }
            if matches!(self.at(j), Some('0'..='9')) {
                i = self.digits(j);
                float = true;
            }
        }
        let text: String = self.s[start..i].iter().collect();
        if float {
            return text.parse::<f64>().map(|x| (J::Float(x), i)).map_err(|_| JsonErr::Fatal);
        }
        let digits = text.trim_start_matches('-');
        if digits.len() > 4300 {
            return Err(JsonErr::Fatal);
        }
        Ok((J::Int(if text == "-0" { "0".to_string() } else { text }), i))
    }

    fn hex4(&self, from: usize) -> Option<u32> {
        let mut v = 0;
        for k in 0..4 {
            v = v * 16 + self.at(from + k)?.to_digit(16)?;
        }
        Some(v)
    }

    /// `scanstring`, entered just past the opening quote.
    fn string(&self, mut next: usize) -> R<(String, bool, usize)> {
        let begin = next - 1;
        let len = self.s.len();
        let mut out = String::new();
        let mut lone = false;
        loop {
            let Some(c) = self.at(next) else {
                return Err(JsonErr::At("Unterminated string starting at", begin));
            };
            match c {
                '"' => return Ok((out, lone, next + 1)),
                '\\' => {
                    next += 1;
                    let Some(e) = self.at(next) else {
                        return Err(JsonErr::At("Unterminated string starting at", begin));
                    };
                    if e != 'u' {
                        out.push(match e {
                            '"' => '"',
                            '\\' => '\\',
                            '/' => '/',
                            'b' => '\u{8}',
                            'f' => '\u{c}',
                            'n' => '\n',
                            'r' => '\r',
                            't' => '\t',
                            _ => return Err(JsonErr::At("Invalid \\escape", next - 1)),
                        });
                        next += 1;
                        continue;
                    }
                    next += 1;
                    let mut end = next + 4;
                    if end >= len {
                        return Err(JsonErr::At("Invalid \\uXXXX escape", next - 1));
                    }
                    let Some(mut cp) = self.hex4(next) else {
                        return Err(JsonErr::At("Invalid \\uXXXX escape", end - 5));
                    };
                    if (0xD800..0xDC00).contains(&cp)
                        && end + 6 < len
                        && self.at(end) == Some('\\')
                        && self.at(end + 1) == Some('u')
                    {
                        let n2 = end + 2;
                        let Some(lo) = self.hex4(n2) else {
                            return Err(JsonErr::At("Invalid \\uXXXX escape", n2 + 4 - 5));
                        };
                        if (0xDC00..0xE000).contains(&lo) {
                            cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                            end = n2 + 4;
                        }
                    }
                    match char::from_u32(cp) {
                        Some(ch) => out.push(ch),
                        None => lone = true,
                    }
                    next = end;
                }
                c if (c as u32) <= 0x1f => return Err(JsonErr::At("Invalid control character at", next)),
                c => {
                    out.push(c);
                    next += 1;
                }
            }
        }
    }

    fn enter(&mut self) -> R<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH { Err(JsonErr::Fatal) } else { Ok(()) }
    }

    fn object(&mut self, mut end: usize) -> R<(J, usize)> {
        self.enter()?;
        let mut pairs: Vec<(String, J)> = Vec::new();
        let mut nextchar = self.at(end);
        if nextchar != Some('"') {
            end = self.ws(end);
            nextchar = self.at(end);
            if nextchar == Some('}') {
                self.depth -= 1;
                return Ok((J::Dict(pairs), end + 1));
            }
            if nextchar != Some('"') {
                return Err(JsonErr::At("Expecting property name enclosed in double quotes", end));
            }
        }
        end += 1;
        loop {
            let (key, _, e) = self.string(end)?;
            end = e;
            if self.at(end) != Some(':') {
                end = self.ws(end);
                if self.at(end) != Some(':') {
                    return Err(JsonErr::At("Expecting ':' delimiter", end));
                }
            }
            end = self.ws(end + 1);
            let (v, e) = self.value(end)?;
            end = e;
            // A repeated key keeps its first position and takes the last value, like a dict.
            match pairs.iter_mut().find(|(k, _)| *k == key) {
                Some(slot) => slot.1 = v,
                None => pairs.push((key, v)),
            }
            end = self.ws(end);
            let nextchar = self.at(end);
            end += 1;
            if nextchar == Some('}') {
                break;
            }
            if nextchar != Some(',') {
                return Err(JsonErr::At("Expecting ',' delimiter", end - 1));
            }
            end = self.ws(end);
            let nextchar = self.at(end);
            end += 1;
            if nextchar != Some('"') {
                return Err(JsonErr::At("Expecting property name enclosed in double quotes", end - 1));
            }
        }
        self.depth -= 1;
        Ok((J::Dict(pairs), end))
    }

    fn array(&mut self, mut end: usize) -> R<(J, usize)> {
        self.enter()?;
        let mut values = Vec::new();
        end = self.ws(end);
        if self.at(end) == Some(']') {
            self.depth -= 1;
            return Ok((J::List(values), end + 1));
        }
        loop {
            let (v, e) = self.value(end)?;
            end = e;
            values.push(v);
            end = self.ws(end);
            let nextchar = self.at(end);
            end += 1;
            if nextchar == Some(']') {
                break;
            }
            if nextchar != Some(',') {
                return Err(JsonErr::At("Expecting ',' delimiter", end - 1));
            }
            end = self.ws(end);
        }
        self.depth -= 1;
        Ok((J::List(values), end))
    }
}

/// `json.loads(text)`.
pub fn parse_json(text: &str) -> R<J> {
    if text.starts_with('\u{feff}') {
        return Err(JsonErr::At("Unexpected UTF-8 BOM (decode using utf-8-sig)", 0));
    }
    let mut p = P { s: text.chars().collect(), depth: 0 };
    let start = p.ws(0);
    let (v, end) = p.value(start)?;
    let end = p.ws(end);
    if end != p.s.len() {
        return Err(JsonErr::At("Extra data", end));
    }
    Ok(v)
}

pub enum Decoded {
    Text(String),
    /// UTF-16/32 or surrogate-bearing bytes: Python decodes them, Rust does not; hand over to it.
    Proxy,
    /// `UnicodeDecodeError`: the original answers 400.
    Bad,
}

/// `json.loads(bytes)`'s encoding detection and decoding (`json.detect_encoding`).
pub fn decode_body(b: &[u8]) -> Decoded {
    let utf16_32_bom = b.starts_with(&[0xFF, 0xFE]) || b.starts_with(&[0xFE, 0xFF]) || b.starts_with(&[0, 0, 0xFE, 0xFF]);
    if utf16_32_bom {
        return Decoded::Proxy;
    }
    let body = b.strip_prefix(&[0xEF, 0xBB, 0xBF][..]);
    if body.is_none() {
        if b.len() >= 4 && (b[0] == 0 || b[1] == 0) {
            return Decoded::Proxy;
        }
        if b.len() == 2 && (b[0] == 0 || b[1] == 0) {
            return Decoded::Proxy;
        }
    }
    let body = body.unwrap_or(b);
    match std::str::from_utf8(body) {
        Ok(s) => Decoded::Text(s.to_string()),
        Err(_) if body.windows(2).any(|w| w[0] == 0xED && (0xA0..=0xBF).contains(&w[1])) => Decoded::Proxy,
        Err(_) => Decoded::Bad,
    }
}

/// `email.message.Message.get_content_type()`-style: is this an `application/json` or `+json` type?
pub fn is_json_content_type(value: &str) -> bool {
    let ctype = value.split(';').next().unwrap_or("").trim().to_lowercase();
    if ctype.matches('/').count() != 1 {
        return false;
    }
    let (main, sub) = ctype.split_once('/').unwrap_or(("", ""));
    main == "application" && (sub == "json" || sub.ends_with("+json"))
}

// ---- the check-in body ------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
pub struct CheckinBody {
    pub soreness: Option<i64>,
    pub energy: Option<i64>,
    pub mood: Option<i64>,
    pub soreness_note: Option<String>,
}

pub enum BodyOutcome {
    Ok(CheckinBody),
    Reject(Reject),
    Proxy,
}

fn body_json_invalid(msg: &str, pos: usize) -> BodyOutcome {
    let ctx = format!("{{\"error\":{}}}", json_str(msg));
    BodyOutcome::Reject(unprocessable(&[field_error(
        "json_invalid",
        &[Loc::S("body"), Loc::I(pos)],
        "JSON decode error",
        "{}",
        Some(&ctx),
    )]))
}

fn missing_body() -> BodyOutcome {
    BodyOutcome::Reject(unprocessable(&[field_error(
        "missing",
        &[Loc::S("body")],
        "Field required",
        "null",
        None,
    )]))
}

/// `DailyCheckinRequest` fields 1..=5 as `int | None`, lax like pydantic. `Err(Some(error))` is a
/// field error, `Err(None)` an error whose echoed input the original cannot encode (a 500).
fn checkin_int(name: &'static str, v: Option<&J>) -> Result<Option<i64>, Option<String>> {
    let Some(v) = v else { return Ok(None) };
    let loc = [Loc::S("body"), Loc::S(name)];
    let input = || dump(v).ok_or(None);
    let int: Int = match v {
        J::Null => return Ok(None),
        J::Bool(b) => Int::Small(i128::from(*b)),
        J::Int(d) => d.parse::<i128>().map_or(Int::Huge { neg: d.starts_with('-') }, Int::Small),
        J::Float(x) if !x.is_finite() => return Err(None),
        J::Float(x) if x.fract() != 0.0 => {
            return Err(Some(field_error(
                "int_from_float",
                &loc,
                "Input should be a valid integer, got a number with a fractional part",
                &input()?,
                None,
            )));
        }
        // A whole float beyond the i64 range is refused by pydantic's float-to-int path.
        J::Float(x) if *x >= 9_223_372_036_854_775_808.0 || *x < -9_223_372_036_854_775_808.0 => {
            return Err(Some(field_error(
                "int_parsing_size",
                &loc,
                "Unable to parse input string as an integer, exceeded maximum size",
                &input()?,
                None,
            )));
        }
        J::Float(x) => Int::Small(*x as i128),
        J::Str(s, lone) => match str_to_int(s) {
            Ok(i) => i,
            Err(_) if *lone => return Err(None),
            Err(IntErr::Parsing) => {
                return Err(Some(field_error(
                    "int_parsing",
                    &loc,
                    "Input should be a valid integer, unable to parse string as an integer",
                    &input()?,
                    None,
                )));
            }
            Err(IntErr::TooLong) => {
                return Err(Some(field_error(
                    "int_parsing_size",
                    &loc,
                    "Unable to parse input string as an integer, exceeded maximum size",
                    &input()?,
                    None,
                )));
            }
        },
        J::List(_) | J::Dict(_) => {
            return Err(Some(field_error("int_type", &loc, "Input should be a valid integer", &input()?, None)));
        }
    };
    if int.lt(1) {
        return Err(Some(field_error(
            "greater_than_equal",
            &loc,
            "Input should be greater than or equal to 1",
            &input()?,
            Some("{\"ge\":1}"),
        )));
    }
    if int.gt(5) {
        return Err(Some(field_error(
            "less_than_equal",
            &loc,
            "Input should be less than or equal to 5",
            &input()?,
            Some("{\"le\":5}"),
        )));
    }
    Ok(int.as_i64())
}

/// `DailyCheckinRequest` as FastAPI binds it from the request body.
pub fn parse_checkin_body(body: &[u8], content_type: Option<&str>) -> BodyOutcome {
    if body.is_empty() {
        return missing_body();
    }
    let as_json = content_type.is_none_or(|c| c.is_empty() || is_json_content_type(c));
    let value = if as_json {
        let text = match decode_body(body) {
            Decoded::Text(t) => t,
            Decoded::Proxy => return BodyOutcome::Proxy,
            Decoded::Bad => return bad_body(),
        };
        match parse_json(&text) {
            Ok(J::Null) => return missing_body(),
            Ok(v) => v,
            Err(JsonErr::At(msg, pos)) => return body_json_invalid(msg, pos),
            Err(JsonErr::Fatal) => return bad_body(),
        }
    } else {
        match std::str::from_utf8(body) {
            Ok(s) => J::Str(s.to_string(), false),
            Err(_) => return BodyOutcome::Proxy,
        }
    };
    let J::Dict(fields) = &value else {
        let Some(input) = dump(&value) else {
            return BodyOutcome::Reject(internal("ValueError: not JSON compliant"));
        };
        return BodyOutcome::Reject(unprocessable(&[field_error(
            "model_attributes_type",
            &[Loc::S("body")],
            "Input should be a valid dictionary or object to extract fields from",
            &input,
            None,
        )]));
    };
    let get = |k: &str| fields.iter().find(|(n, _)| n == k).map(|(_, v)| v);
    let mut errors = Vec::new();
    let mut unencodable = false;
    let mut ints = [None; 3];
    for (slot, name) in ints.iter_mut().zip(["soreness", "energy", "mood"]) {
        match checkin_int(name, get(name)) {
            Ok(v) => *slot = v,
            Err(Some(e)) => errors.push(e),
            Err(None) => unencodable = true,
        }
    }
    let mut note = None;
    match get("soreness_note") {
        None | Some(J::Null) => {}
        Some(J::Str(s, lone)) => {
            if *lone {
                // Valid for pydantic, but SQLite cannot encode it: the original fails at the insert.
                unencodable = true;
            }
            note = Some(s.clone());
        }
        Some(other) => match dump(other) {
            Some(input) => errors.push(field_error(
                "string_type",
                &[Loc::S("body"), Loc::S("soreness_note")],
                "Input should be a valid string",
                &input,
                None,
            )),
            None => unencodable = true,
        },
    }
    if unencodable {
        return BodyOutcome::Reject(internal("unencodable input"));
    }
    if !errors.is_empty() {
        return BodyOutcome::Reject(unprocessable(&errors));
    }
    BodyOutcome::Ok(CheckinBody { soreness: ints[0], energy: ints[1], mood: ints[2], soreness_note: note })
}

fn bad_body() -> BodyOutcome {
    BodyOutcome::Reject(Reject::Api(ApiError::bad_request("There was an error parsing the body")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> Option<NaiveDate> {
        NaiveDate::from_ymd_opt(y, m, day)
    }

    #[test]
    fn strptime_matches_python() {
        assert_eq!(strptime_ymd("2026-06-23"), d(2026, 6, 23));
        assert_eq!(strptime_ymd("2026-6-3"), d(2026, 6, 3));
        assert_eq!(strptime_ymd("2026-06- 3"), d(2026, 6, 3));
        assert_eq!(strptime_ymd("2026-06-31"), None);
        assert_eq!(strptime_ymd("2026-02-30"), None);
        assert_eq!(strptime_ymd("2026-06-32"), None);
        assert_eq!(strptime_ymd("2026-06-230"), None);
        assert_eq!(strptime_ymd("0000-01-01"), None);
        assert_eq!(strptime_ymd("0001-01-01"), d(1, 1, 1));
        assert_eq!(strptime_ymd("2026-06-23 "), None);
        assert_eq!(strptime_ymd("\u{ff12}\u{ff10}26-06-23"), d(2026, 6, 23));
        assert_eq!(strptime_ym("2026-06"), d(2026, 6, 1));
        assert_eq!(strptime_ym("2026-6"), d(2026, 6, 1));
        assert_eq!(strptime_ym("2026-13"), None);
        assert_eq!(strptime_ym("2026-06-01"), None);
    }

    #[test]
    fn ints_parse_like_pydantic() {
        let ok = |s: &str| str_to_int(s).ok();
        assert_eq!(ok(" +1_0 "), Some(Int::Small(10)));
        assert_eq!(ok("1.00"), Some(Int::Small(1)));
        assert_eq!(ok("1_0.0"), Some(Int::Small(10)));
        assert_eq!(ok("-0"), Some(Int::Small(0)));
        assert_eq!(ok("99999999999999999999999999999999999999999"), Some(Int::Huge { neg: false }));
        for bad in ["", "_1", "1_", "1__0", "1.", ".5", "1.5", "1e1", "0x10", "\u{ff15}", "1.0_0", "--1"] {
            assert!(ok(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn query_values_are_last_wins_and_decoded() {
        let q = parse_query(Some("page=1&page=a%20b&x&y=%zz&z=%F0%9F%8F%83&w=a+b"));
        assert_eq!(query_last(&q, "page"), Some("a b"));
        assert_eq!(query_last(&q, "x"), Some(""));
        assert_eq!(query_last(&q, "y"), Some("%zz"));
        assert_eq!(query_last(&q, "w"), Some("a b"));
        assert_eq!(query_last(&q, "z"), Some("\u{1f3c3}"));
    }

    #[test]
    fn json_errors_match_python() {
        let err = |s: &str| match parse_json(s) {
            Err(JsonErr::At(m, p)) => (m, p),
            _ => ("ok", 0),
        };
        assert_eq!(err("{"), ("Expecting property name enclosed in double quotes", 1));
        assert_eq!(err("{\"a\":1,}"), ("Expecting property name enclosed in double quotes", 7));
        assert_eq!(err("{\"a\" 1}"), ("Expecting ':' delimiter", 5));
        assert_eq!(err("{\"a\":1 \"b\":2}"), ("Expecting ',' delimiter", 7));
        assert_eq!(err("{\"a\":\"x"), ("Unterminated string starting at", 5));
        assert_eq!(err("{\"a\":\"x\ny\"}"), ("Invalid control character at", 7));
        assert_eq!(err("{\"a\":\"\\q\"}"), ("Invalid \\escape", 6));
        assert_eq!(err("{\"a\":\"\\u12\"}"), ("Invalid \\uXXXX escape", 7));
        assert_eq!(err("[1,]"), ("Expecting value", 3));
        assert_eq!(err("[1 2]"), ("Expecting ',' delimiter", 3));
        assert_eq!(err("[1"), ("Expecting ',' delimiter", 2));
        assert_eq!(err("01"), ("Extra data", 1));
        assert_eq!(err("1."), ("Extra data", 1));
        assert_eq!(err("-"), ("Expecting value", 0));
        assert_eq!(err("{\"a\":01}"), ("Expecting ',' delimiter", 6));
        assert_eq!(err("{\"a\":1}{"), ("Extra data", 7));
    }

    fn outcome(body: &str) -> String {
        match parse_checkin_body(body.as_bytes(), Some("application/json")) {
            BodyOutcome::Ok(b) => format!("{b:?}"),
            BodyOutcome::Reject(Reject::Resp(r)) => format!("resp {}", r.status()),
            BodyOutcome::Reject(Reject::Api(e)) => format!("api {:?}", e),
            BodyOutcome::Proxy => "proxy".into(),
        }
    }

    #[test]
    fn checkin_bodies_validate_like_pydantic() {
        assert!(outcome("{\"soreness\": \"3\", \"energy\": 4.0, \"mood\": true}").contains("mood: Some(1)"));
        assert!(outcome("{\"soreness\": 3.5}").starts_with("resp 422"));
        assert!(outcome("{\"soreness\": 6}").starts_with("resp 422"));
        assert!(outcome("{\"soreness\": NaN}").starts_with("api Internal"));
        assert!(outcome("{\"soreness_note\": \"\\ud800\"}").starts_with("api Internal"));
        assert!(outcome("{\"soreness_note\": 5}").starts_with("resp 422"));
        assert!(outcome("null").starts_with("resp 422"));
        assert!(outcome("{\"a\": 1}").contains("soreness: None"));
        let bad = parse_checkin_body(b"{\"a\":\"\xff\"}", None);
        assert!(matches!(bad, BodyOutcome::Reject(Reject::Api(ApiError::Http(StatusCode::BAD_REQUEST, _)))));
        assert!(matches!(parse_checkin_body(b"\xff\xfe{\x00}\x00", None), BodyOutcome::Proxy));
    }

    #[test]
    fn local_today_follows_the_timezone_setting() {
        let utc = local_today("UTC");
        let ahead = local_today("Pacific/Kiritimati"); // UTC+14
        let behind = local_today("Pacific/Pago_Pago"); // UTC-11
        assert!((ahead - utc).num_days() == 0 || (ahead - utc).num_days() == 1);
        assert!((utc - behind).num_days() == 0 || (utc - behind).num_days() == 1);
        assert_eq!(local_today("Not/AZone"), utc);
    }

    #[test]
    fn dumps_floats_like_python() {
        assert_eq!(dump(&J::Float(10.0)).as_deref(), Some("10.0"));
        assert_eq!(dump(&J::Float(1e30)).as_deref(), Some("1e+30"));
        assert_eq!(dump(&J::Float(f64::NAN)), None);
        assert_eq!(py_round(2.675, 2), 2.67);
        assert_eq!(py_round(0.25, 1), 0.2);
        assert_eq!(py_strip("\u{1c} a \u{a0}"), "a");
    }
}
