//! FastAPI/pydantic request handling as the original does it: query/path strings, `strptime`,
//! the check-in JSON body (Python's `json` error texts and positions) and the 422 body shape.
//! Every rule here was read off the running original (see the tests for the pinned examples).

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::{Datelike, Duration, NaiveDate, TimeZone, Utc};

use crate::routes::pyval::{self, PyVal};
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

pub use crate::routes::pyval::{parse_query, percent_decode, query_last};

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

/// pydantic's lax `str -> int` (the shared parser): trimmed, optional sign, digits with single underscores between
/// them, and an optional all-zero fraction (`"1.0"`). No exponents, no non-ASCII digits.
pub fn str_to_int(s: &str) -> Result<Int, IntErr> {
    match pyval::parse_int_str(s) {
        Err(pyval::IntFail::Parsing) => Err(IntErr::Parsing),
        Err(pyval::IntFail::TooLong) => Err(IntErr::TooLong),
        Ok(big) => Ok(match big.digits.parse::<i128>() {
            Ok(v) => Int::Small(if big.negative { -v } else { v }),
            Err(_) => Int::Huge { neg: big.negative },
        }),
    }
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

/// The JSON text `json.dumps(..., ensure_ascii=False)` gives; `None` when the original's encoder would fail
/// (NaN/infinity), which makes the response a bare 500.
fn dump(v: &PyVal) -> Option<String> {
    let mut out = String::new();
    pyval::dumps(v, &mut out).ok()?;
    Some(out)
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
fn checkin_int(name: &'static str, v: Option<&PyVal>) -> Result<Option<i64>, Option<String>> {
    let Some(v) = v else { return Ok(None) };
    let loc = [Loc::S("body"), Loc::S(name)];
    let input = || dump(v).ok_or(None);
    let int: Int = match v {
        PyVal::Null => return Ok(None),
        PyVal::Bool(b) => Int::Small(i128::from(*b)),
        PyVal::Int(d) => d.parse::<i128>().map_or(Int::Huge { neg: d.starts_with('-') }, Int::Small),
        PyVal::Float(x) if !x.is_finite() => return Err(None),
        PyVal::Float(x) if x.fract() != 0.0 => {
            return Err(Some(field_error(
                "int_from_float",
                &loc,
                "Input should be a valid integer, got a number with a fractional part",
                &input()?,
                None,
            )));
        }
        // A whole float beyond the i64 range is refused by pydantic's float-to-int path.
        PyVal::Float(x) if *x >= 9_223_372_036_854_775_808.0 || *x < -9_223_372_036_854_775_808.0 => {
            return Err(Some(field_error(
                "int_parsing_size",
                &loc,
                "Unable to parse input string as an integer, exceeded maximum size",
                &input()?,
                None,
            )));
        }
        PyVal::Float(x) => Int::Small(*x as i128),
        PyVal::Str(s) => match str_to_int(s) {
            Ok(i) => i,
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
        PyVal::List(_) | PyVal::Dict(_) => {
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
    let as_json = content_type.is_none_or(|c| c.is_empty() || pyval::is_json_type(c));
    let value = if as_json {
        // The shared decoder (UTF-8/16/32, surrogatepass, Python's recursion limit).
        match pyval::decode_json(body) {
            pyval::Decoded::LoneSurrogate => return BodyOutcome::Reject(internal("UnicodeEncodeError: lone surrogate in the body")),
            pyval::Decoded::BadBody => return bad_body(),
            pyval::Decoded::Json(PyVal::Null) => return missing_body(),
            pyval::Decoded::Json(v) => v,
            pyval::Decoded::Invalid(e) => return body_json_invalid(e.msg, e.pos),
        }
    } else {
        match std::str::from_utf8(body) {
            Ok(s) => PyVal::Str(s.to_string()),
            Err(_) => return BodyOutcome::Reject(internal("UnicodeDecodeError: non-UTF-8 body echoed in a validation error")),
        }
    };
    let PyVal::Dict(fields) = &value else {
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
        None | Some(PyVal::Null) => {}
        Some(PyVal::Str(s)) => note = Some(s.clone()),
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
        let err = |s: &str| match pyval::parse(s) {
            Err(pyval::ParseFail::Json(pyval::JsonError { msg: m, pos: p })) => (m, p),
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
        }
    }

    #[test]
    fn checkin_bodies_validate_like_pydantic() {
        assert!(outcome("{\"soreness\": \"3\", \"energy\": 4.0, \"mood\": true}").contains("mood: Some(1)"));
        assert!(outcome("{\"soreness\": 3.5}").starts_with("resp 422"));
        assert!(outcome("{\"soreness\": 6}").starts_with("resp 422"));
        assert!(outcome("{\"soreness\": NaN}").starts_with("api Internal"));
        assert_eq!(outcome("{\"soreness_note\": \"\\ud800\"}"), "api Internal(\"UnicodeEncodeError: lone surrogate in the body\")");
        assert!(outcome("{\"soreness_note\": 5}").starts_with("resp 422"));
        assert!(outcome("null").starts_with("resp 422"));
        assert!(outcome("{\"a\": 1}").contains("soreness: None"));
        let bad = parse_checkin_body(b"{\"a\":\"\xff\"}", None);
        assert!(matches!(bad, BodyOutcome::Reject(Reject::Api(ApiError::Http(StatusCode::BAD_REQUEST, _)))));
        // UTF-16 with a BOM is decoded like Python does: `{}`
        assert!(matches!(parse_checkin_body(b"\xff\xfe{\x00}\x00", None), BodyOutcome::Ok(_)));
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
        assert_eq!(dump(&PyVal::Float(10.0)).as_deref(), Some("10.0"));
        assert_eq!(dump(&PyVal::Float(1e30)).as_deref(), Some("1e+30"));
        assert_eq!(dump(&PyVal::Float(f64::NAN)), None);
        assert_eq!(py_round(2.675, 2), 2.67);
        assert_eq!(py_round(0.25, 1), 0.2);
        assert_eq!(py_strip("\u{1c} a \u{a0}"), "a");
    }
}
