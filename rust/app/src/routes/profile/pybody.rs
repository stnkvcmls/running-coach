//! What FastAPI + pydantic v2 do with a JSON request body, for the shapes the profile group needs.
//!
//! The JSON reader and Python's `repr(float)` are the shared ones (`routes::pyval`, `crate::pyfloat`); this module adds
//! validators for `str | None`, `int | None`, `float | None`, `date | None` (and the required forms) in pydantic's lax
//! python mode and the 422 error objects. A value the original accepts but cannot store or print (NaN, an infinity, an int
//! beyond SQLite's range, a lone surrogate) is reported as [`Unfit`]: the route answers a bare 500, which is what the
//! original does for most of them (ROUTES.md, "Lift: inputs that no longer match the original").

use std::fmt::Write;

use crate::routes::pyval::{self, Decoded, PyVal};

/// The original has no 200/422 answer to give for this value that Rust can reproduce: the caller answers a bare 500.
#[derive(Debug, PartialEq)]
pub struct Unfit;

pub type V<T> = Result<T, Unfit>;

#[derive(Debug, PartialEq)]
pub enum Loaded {
    Json(PyVal),
    /// `json.JSONDecodeError`: message and character position.
    Invalid { pos: usize, msg: &'static str },
    /// A body Python cannot decode at all (invalid UTF-8, an int over 4300 digits): 400 "There was an error parsing the body".
    BadBody,
}

/// `json.loads(body)` as Starlette's `request.json()` runs it (the shared decoder). A lone surrogate is [`Unfit`].
pub fn loads(bytes: &[u8]) -> V<Loaded> {
    match pyval::decode_json(bytes) {
        Decoded::Json(value) => Ok(Loaded::Json(value)),
        Decoded::Invalid(e) => Ok(Loaded::Invalid { pos: e.pos, msg: e.msg }),
        Decoded::BadBody => Ok(Loaded::BadBody),
        Decoded::LoneSurrogate => Err(Unfit),
    }
}

/// Whether FastAPI parses the body as JSON for this `Content-Type` header (none counts as JSON).
pub fn is_json_content_type(header: Option<&str>) -> bool {
    header.is_none_or(pyval::is_json_type)
}

// ---------------------------------------------------------------- output

/// Python's `repr(float)` for a finite float (what `json.dumps` writes): the shared copy, `crate::pyfloat`.
pub use crate::pyfloat::repr as py_float;

/// A JSON string literal as Python's `json.dumps(ensure_ascii=False)` writes it.
pub fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

// ---------------------------------------------------------------- validation errors

#[derive(Clone, Debug)]
pub enum Loc {
    Key(String),
    Idx(usize),
}

#[derive(Debug)]
pub struct PyError {
    ty: &'static str,
    loc: Vec<Loc>,
    msg: &'static str,
    input: PyVal,
    /// `ctx.error` (speedate's reason of a date error).
    ctx_error: Option<&'static str>,
}

const MSG_MISSING: &str = "Field required";
const MSG_STR: &str = "Input should be a valid string";
const MSG_DATE: &str = "Input should be a valid date";
const MSG_MODEL: &str = "Input should be a valid dictionary or object to extract fields from";
const MSG_LIST: &str = "Input should be a valid list";

impl PyError {
    pub fn new(ty: &'static str, loc: &[Loc], msg: &'static str, input: PyVal) -> Self {
        Self { ty, loc: loc.to_vec(), msg, input, ctx_error: None }
    }

    /// Does the error echo a NaN / infinity (in its input, which can be the whole body)? The original's 422 then fails to be
    /// written (`allow_nan=False`): a bare 500.
    pub fn echoes_non_finite(&self) -> bool {
        pyval::has_non_finite(&self.input)
    }

    fn from_bad((ty, msg, ctx_error): Bad, loc: &[Loc], input: PyVal) -> Self {
        Self { ty, loc: loc.to_vec(), msg, input, ctx_error }
    }

    /// The error FastAPI reports for an empty body (or a JSON `null`).
    pub fn body_missing() -> Self {
        Self::new("missing", &[Loc::Key("body".into())], MSG_MISSING, PyVal::Null)
    }

    /// `json.JSONDecodeError`: the position is a character offset into the body.
    pub fn json_invalid(pos: usize, msg: &str) -> String {
        pyval::json_invalid_detail(pos, msg)
    }

    fn render(&self, out: &mut String) {
        let _ = write!(out, r#"{{"type":"{}","loc":["#, self.ty);
        for (i, part) in self.loc.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            match part {
                Loc::Key(k) => out.push_str(&json_str(k)),
                Loc::Idx(n) => {
                    let _ = write!(out, "{n}");
                }
            }
        }
        let _ = write!(out, r#"],"msg":{},"input":"#, json_str(self.msg));
        // A non-finite float never gets here: `loads` turns such bodies into `Unfit`.
        if pyval::dumps(&self.input, out).is_err() {
            out.push_str("null");
        }
        if let Some(error) = self.ctx_error {
            let _ = write!(out, r#","ctx":{{"error":{}}}"#, json_str(error));
        }
        out.push('}');
    }
}

/// The 422 body: `{"detail":[...]}`.
pub fn detail(errors: &[PyError]) -> String {
    let mut out = String::from(r#"{"detail":["#);
    for (i, error) in errors.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        error.render(&mut out);
    }
    out.push_str("]}");
    out
}

// ---------------------------------------------------------------- validators

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Str,
    Int,
    Float,
    Date,
}

pub struct Spec {
    pub name: &'static str,
    pub kind: Kind,
    pub nullable: bool,
    pub required: bool,
}

/// A validated value. A date is its `YYYY-MM-DD` text.
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Null,
    Str(String),
    Int(i64),
    Float(f64),
}

impl Val {
    /// An infinity: the original stores it and then cannot print the response (a 500, and every later read too); this port
    /// answers the 500 before it writes (`unfit`).
    pub fn is_infinite(&self) -> bool {
        matches!(self, Val::Float(f) if f.is_infinite())
    }
}

/// A validation error of one field: pydantic's `type`, `msg` and the `ctx.error` text some of them carry.
type Bad = (&'static str, &'static str, Option<&'static str>);

const BAD_INEXACT: Bad = ("date_from_datetime_inexact", "Datetimes provided to dates should have zero time - e.g. be exact dates", None);

fn plain_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let num = |r: std::ops::Range<usize>| s.get(r).filter(|t| t.bytes().all(|c| c.is_ascii_digit())).and_then(|t| t.parse::<u32>().ok());
    match (num(0..4), num(5..7), num(8..10)) {
        (Some(y), Some(m), Some(d)) if y >= 1 => {
            i32::try_from(y).ok().and_then(|y| chrono::NaiveDate::from_ymd_opt(y, m, d)).is_some()
        }
        _ => false,
    }
}

macro_rules! speedate {
    ($($reason:literal),+ $(,)?) => {
        &[$(($reason, concat!("Input should be a valid date or datetime, ", $reason))),+]
    };
}

/// speedate's reasons (pydantic 2.14), each with the full `msg` pydantic builds from it.
const SPEEDATE: &[(&str, &str)] = speedate![
    "input is too short",
    "invalid character in year",
    "invalid character in month",
    "invalid character in day",
    "invalid date separator, expected `-`",
    "month value is outside expected range of 1-12",
    "day value is outside expected range",
    "invalid datetime separator, expected `T`, `t`, `_` or space",
    "invalid character in hour",
    "hour value is outside expected range of 0-23",
    "invalid time separator, expected `:`",
    "invalid character in minute",
    "minute value is outside expected range of 0-59",
    "invalid character in second",
    "second value is outside expected range of 0-59",
    "second fraction digits missing after `.`",
    "second fraction value is more than 9 digits long",
    "invalid timezone sign",
    "timezone offset must be less than 24 hours",
];

/// The error pydantic (speedate) reports for a string that is not a date or datetime: `detail` is speedate's reason.
fn date_parsing(detail: &'static str) -> Bad {
    let msg = SPEEDATE.iter().find(|(reason, _)| *reason == detail).map_or(SPEEDATE[1].1, |(_, msg)| msg);
    ("date_from_datetime_parsing", msg, Some(detail))
}

/// `HH:MM[:SS[.f]]` followed by nothing, `Z` or an offset (the part of a datetime after the separator): is it midnight
/// (`Ok(true)`), another time (`Ok(false)`), or no time (speedate's reason)?
fn midnight(t: &str) -> Result<bool, Bad> {
    let b = t.as_bytes();
    if b.len() < 5 {
        return Err(date_parsing("input is too short"));
    }
    let two = |at: usize, chars: &'static str, range: &'static str, max: u8| -> Result<u8, Bad> {
        match (b.get(at), b.get(at + 1)) {
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let n = (x - b'0') * 10 + (y - b'0');
                if n > max { Err(date_parsing(range)) } else { Ok(n) }
            }
            _ => Err(date_parsing(chars)),
        }
    };
    let hour = two(0, "invalid character in hour", "hour value is outside expected range of 0-23", 23)?;
    if b[2] != b':' {
        return Err(date_parsing("invalid time separator, expected `:`"));
    }
    let minute = two(3, "invalid character in minute", "minute value is outside expected range of 0-59", 59)?;
    let mut zero = hour == 0 && minute == 0;
    let mut i = 5;
    if b.get(i) == Some(&b':') {
        zero &= two(i + 1, "invalid character in second", "second value is outside expected range of 0-59", 59)? == 0;
        i += 3;
        if b.get(i) == Some(&b'.') {
            let frac = b[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
            if frac == 0 {
                return Err(date_parsing("second fraction digits missing after `.`"));
            }
            if frac > 9 {
                return Err(date_parsing("second fraction value is more than 9 digits long"));
            }
            zero &= b[i + 1..i + 1 + frac].iter().all(|c| *c == b'0');
            i += 1 + frac;
        }
    }
    match &t[i..] {
        "" | "Z" | "z" => Ok(zero),
        zone if zone.starts_with(['+', '-']) => {
            let digits: Vec<u8> = zone.bytes().skip(1).filter(|c| *c != b':').collect();
            if digits.len() < 2 || !digits.iter().all(u8::is_ascii_digit) {
                return Err(date_parsing("invalid timezone sign"));
            }
            if (digits[0] - b'0') * 10 + (digits[1] - b'0') > 23 {
                return Err(date_parsing("timezone offset must be less than 24 hours"));
            }
            Ok(zero)
        }
        _ => Err(date_parsing("invalid timezone sign")),
    }
}

fn days_in_month(year: i32, month: u32) -> u32 {
    (28..=31).rev().find(|d| chrono::NaiveDate::from_ymd_opt(year, month, *d).is_some()).unwrap_or(28)
}

/// A number of seconds since the epoch as a date: exact days only (`date_from_datetime_inexact` otherwise).
fn date_from_seconds(seconds: i128) -> Result<Val, Bad> {
    if seconds % 86_400 != 0 {
        return Err(BAD_INEXACT);
    }
    i64::try_from(seconds / 86_400)
        .ok()
        .and_then(|days| chrono::NaiveDate::from_ymd_opt(1970, 1, 1)?.checked_add_signed(chrono::Duration::try_days(days)?))
        .map(|d| Val::Str(d.format("%Y-%m-%d").to_string()))
        .ok_or(BAD_INEXACT)
}

/// pydantic `date` from a str: `YYYY-MM-DD`, a datetime at midnight (`2026-01-01T00:00:00Z`), or an exact unix timestamp
/// as digits; everything else is pydantic's `date_from_datetime_parsing` with speedate's reason (checked against pydantic 2.14).
fn date_from_str(s: &str) -> Result<Val, Bad> {
    if plain_date(s) {
        return Ok(Val::Str(s.to_string()));
    }
    let b = s.as_bytes();
    let signless = s.strip_prefix('-').unwrap_or(s);
    if !signless.is_empty() && signless.bytes().all(|c| c.is_ascii_digit()) {
        return match s.parse::<i128>() {
            Ok(n) => date_from_seconds(n),
            Err(_) => Err(BAD_INEXACT),
        };
    }
    if b.len() < 10 {
        return Err(date_parsing("input is too short"));
    }
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    if !digits(0..4) {
        return Err(date_parsing("invalid character in year"));
    }
    if b[4] != b'-' {
        return Err(date_parsing("invalid date separator, expected `-`"));
    }
    if !digits(5..7) {
        return Err(date_parsing("invalid character in month"));
    }
    if b[7] != b'-' {
        return Err(date_parsing("invalid date separator, expected `-`"));
    }
    if !digits(8..10) {
        return Err(date_parsing("invalid character in day"));
    }
    let (year, month, day) = (s[0..4].parse::<i32>().unwrap_or(0), s[5..7].parse::<u32>().unwrap_or(0), s[8..10].parse::<u32>().unwrap_or(0));
    if b.len() == 10 && year == 0 {
        return Err(("date_parsing", "Input should be a valid date in the format YYYY-MM-DD, year 0 is out of range", Some("year 0 is out of range")));
    }
    if !(1..=12).contains(&month) {
        return Err(date_parsing("month value is outside expected range of 1-12"));
    }
    if day == 0 || day > days_in_month(year.max(1), month) {
        return Err(date_parsing("day value is outside expected range"));
    }
    let Some(rest) = s.get(11..).filter(|_| matches!(b[10], b'T' | b't' | b'_' | b' ')) else {
        return Err(date_parsing("invalid datetime separator, expected `T`, `t`, `_` or space"));
    };
    if midnight(rest)? { Ok(Val::Str(s[..10].to_string())) } else { Err(BAD_INEXACT) }
}

/// One value against one field, in pydantic's lax python mode. `Err(Unfit)` is a value the original accepts but cannot
/// store or print (a NaN, an infinity, an int beyond SQLite's range, a lone surrogate): it answers a bare 500.
fn check(spec: &Spec, v: &PyVal) -> V<Result<Val, Bad>> {
    if *v == PyVal::Null && spec.nullable {
        return Ok(Ok(Val::Null));
    }
    Ok(match (spec.kind, v) {
        (Kind::Str, PyVal::Str(s)) => Ok(Val::Str(s.clone())),
        (Kind::Str, _) => Err(("string_type", MSG_STR, None)),
        (Kind::Int, v) => match pyval::v_int(v, &[]) {
            // A valid Python int beyond i64: `OverflowError` where it reaches SQLite.
            Ok(None) => return Err(Unfit),
            Ok(Some(n)) => Ok(Val::Int(n)),
            Err(e) if e.typ == "finite_number" => return Err(Unfit),
            Err(e) => Err((e.typ, e.msg, None)),
        },
        // NaN and the infinities are valid floats: a NaN binds to SQLite as NULL (what the original stores), an infinity
        // makes the original's response unprintable, see `Val::is_infinite` (the routes answer that 500 before they write).
        (Kind::Float, v) => match pyval::v_float(v, &[]) {
            Ok(f) => Ok(Val::Float(f)),
            Err(e) => Err((e.typ, e.msg, None)),
        },
        (Kind::Date, PyVal::Str(s)) => date_from_str(s),
        (Kind::Date, PyVal::Int(digits)) => digits.parse::<i128>().map_err(|_| BAD_INEXACT).and_then(date_from_seconds),
        (Kind::Date, PyVal::Float(f)) if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e30 => date_from_seconds(*f as i128),
        (Kind::Date, PyVal::Float(f)) if f.is_finite() => Err(BAD_INEXACT),
        (Kind::Date, PyVal::Float(_)) => return Err(Unfit),
        (Kind::Date, PyVal::Null | PyVal::Bool(_) | PyVal::List(_) | PyVal::Dict(_)) => Err(("date_type", MSG_DATE, None)),
    })
}

/// A request body against a model: fields in declaration order. `Some(value)` for a field the
/// body names (an explicit `null` is `Some(Val::Null)`: pydantic's `model_fields_set`), `None`
/// for one it leaves out. Errors go to `errors` in pydantic's order.
pub fn validate_model(input: &PyVal, loc: &[Loc], specs: &[Spec], errors: &mut Vec<PyError>) -> V<Vec<Option<Val>>> {
    let PyVal::Dict(pairs) = input else {
        errors.push(PyError::new("model_attributes_type", loc, MSG_MODEL, input.clone()));
        return Ok(vec![None; specs.len()]);
    };
    let mut out = Vec::with_capacity(specs.len());
    for spec in specs {
        let field_loc = || [loc, &[Loc::Key(spec.name.to_string())]].concat();
        match pairs.iter().find(|(key, _)| key == spec.name) {
            None => {
                if spec.required {
                    errors.push(PyError::new("missing", &field_loc(), MSG_MISSING, input.clone()));
                }
                out.push(None);
            }
            Some((_, value)) => match check(spec, value)? {
                Ok(val) => out.push(Some(val)),
                Err(bad) => {
                    errors.push(PyError::from_bad(bad, &field_loc(), value.clone()));
                    out.push(None);
                }
            },
        }
    }
    Ok(out)
}

/// A required `list[Model]` field of a body model: `Ok(items)` or the errors.
pub fn list_field<'a>(input: &'a PyVal, loc: &[Loc], name: &str, errors: &mut Vec<PyError>) -> Option<&'a [PyVal]> {
    let field_loc = [loc, &[Loc::Key(name.to_string())]].concat();
    let PyVal::Dict(pairs) = input else {
        errors.push(PyError::new("model_attributes_type", loc, MSG_MODEL, input.clone()));
        return None;
    };
    match pairs.iter().find(|(key, _)| key == name) {
        None => errors.push(PyError::new("missing", &field_loc, MSG_MISSING, input.clone())),
        Some((_, PyVal::List(items))) => return Some(items),
        Some((_, other)) => errors.push(PyError::new("list_type", &field_loc, MSG_LIST, other.clone())),
    }
    None
}

/// An optional `list[str] | None = None` field of a body model: `None` when the key is missing or null,
/// otherwise the strings (an item that is not a string is an error at `[.., name, index]`).
pub fn optional_str_list(input: &PyVal, loc: &[Loc], name: &str, errors: &mut Vec<PyError>) -> Option<Vec<String>> {
    let PyVal::Dict(pairs) = input else {
        errors.push(PyError::new("model_attributes_type", loc, MSG_MODEL, input.clone()));
        return None;
    };
    let field_loc = [loc, &[Loc::Key(name.to_string())]].concat();
    match pairs.iter().find(|(key, _)| key == name) {
        None | Some((_, PyVal::Null)) => None,
        Some((_, PyVal::List(items))) => {
            let mut out = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                match item {
                    PyVal::Str(s) => out.push(s.clone()),
                    other => errors.push(PyError::new("string_type", &[field_loc.clone(), vec![Loc::Idx(i)]].concat(), MSG_STR, other.clone())),
                }
            }
            Some(out)
        }
        Some((_, other)) => {
            errors.push(PyError::new("list_type", &field_loc, MSG_LIST, other.clone()));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MSG_INT_FRACTION: &str = "Input should be a valid integer, got a number with a fractional part";
    const BAD_INT_PARSE: Bad = ("int_parsing", "Input should be a valid integer, unable to parse string as an integer", None);
    const BAD_INT_SIZE: Bad = ("int_parsing_size", "Unable to parse input string as an integer, exceeded maximum size", None);
    const BAD_FLOAT_PARSE: Bad = ("float_parsing", "Input should be a valid number, unable to parse string as a number", None);
    const BAD_FLOAT_TYPE: Bad = ("float_type", "Input should be a valid number", None);

    fn err(body: &str) -> (usize, &'static str) {
        match loads(body.as_bytes()) {
            Ok(Loaded::Invalid { pos, msg }) => (pos, msg),
            other => panic!("expected a decode error for {body:?}, got {other:?}"),
        }
    }

    fn ok(body: &str) -> PyVal {
        match loads(body.as_bytes()) {
            Ok(Loaded::Json(j)) => j,
            other => panic!("expected {body:?} to parse, got {other:?}"),
        }
    }

    #[test]
    fn decode_errors_match_cpython() {
        // Positions and messages recorded from the original (json.JSONDecodeError.pos / .msg).
        assert_eq!(err("{bad"), (1, "Expecting property name enclosed in double quotes"));
        assert_eq!(err(r#"{"provider": "claude", "model": "x",}"#), (36, "Expecting property name enclosed in double quotes"));
        assert_eq!(err(r#"{"injury_history": "caf"#), (19, "Unterminated string starting at"));
        assert_eq!(err(r#"{"a" 1}"#), (5, "Expecting ':' delimiter"));
        assert_eq!(err(r#"{"a": 1 "b": 2}"#), (8, "Expecting ',' delimiter"));
        assert_eq!(err("[1,]"), (3, "Expecting value"));
        assert_eq!(err("[01]"), (2, "Expecting ',' delimiter"));
        assert_eq!(err("{} x"), (3, "Extra data"));
        assert_eq!(err("nul"), (0, "Expecting value"));
        assert_eq!(err("\"a\nb\""), (2, "Invalid control character at"));
        assert_eq!(err(r#""\x""#), (1, "Invalid \\escape"));
        assert_eq!(err(r#""\u12G4""#), (2, "Invalid \\uXXXX escape"));
        assert_eq!(err("-"), (0, "Expecting value"));
    }

    #[test]
    fn positions_count_characters() {
        assert_eq!(err("{\"é\": 1,}"), (8, "Expecting property name enclosed in double quotes"));
    }

    #[test]
    fn values_keep_python_types() {
        assert_eq!(ok("-0"), PyVal::Int("0".into()));
        assert_eq!(ok("1e3"), PyVal::Float(1000.0));
        assert_eq!(ok("12345678901234567890"), PyVal::Int("12345678901234567890".into()));
        assert_eq!(ok(r#""😀""#), PyVal::Str("\u{1f600}".into()));
        assert_eq!(ok(r#"{"a":1,"b":2,"a":3}"#), PyVal::Dict(vec![("a".into(), PyVal::Int("3".into())), ("b".into(), PyVal::Int("2".into()))]));
        assert!(matches!(loads(b"NaN"), Ok(Loaded::Json(PyVal::Float(f))) if f.is_nan()));
        assert!(matches!(loads(b"1e999"), Ok(Loaded::Json(PyVal::Float(f))) if f.is_infinite()));
        assert_eq!(loads(br#""\ud800""#), Err(Unfit));
        assert_eq!(loads(&[0xff, 0xfe, 0x7b]), Ok(Loaded::BadBody)); // a truncated UTF-16 body: UnicodeDecodeError, a 400
    }

    #[test]
    fn content_types() {
        assert!(is_json_content_type(None));
        assert!(is_json_content_type(Some("application/json")));
        assert!(is_json_content_type(Some("Application/JSON; charset=utf-8")));
        assert!(is_json_content_type(Some("application/vnd.api+json")));
        assert!(!is_json_content_type(Some("text/plain")));
        assert!(!is_json_content_type(Some("")));
    }

    #[test]
    fn floats_print_like_python_repr() {
        let cases = [
            (68.0, "68.0"),
            (4.3, "4.3"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (1e22, "1e+22"),
            (1.5e-7, "1.5e-07"),
            (123456789012345680000.0, "1.2345678901234568e+20"),
            (-0.0, "-0.0"),
            (-2.5, "-2.5"),
            (137.7, "137.7"),
            (100.0, "100.0"),
        ];
        for (x, want) in cases {
            assert_eq!(py_float(x), want);
        }
    }

    fn spec(kind: Kind) -> Spec {
        Spec { name: "f", kind, nullable: true, required: false }
    }

    fn one(kind: Kind, body: &str) -> V<Result<Val, Bad>> {
        check(&spec(kind), &ok(body))
    }

    #[test]
    fn lax_coercions() {
        assert_eq!(one(Kind::Int, "170.0"), Ok(Ok(Val::Int(170))));
        assert_eq!(one(Kind::Int, "true"), Ok(Ok(Val::Int(1))));
        assert_eq!(one(Kind::Int, r#"" +12 ""#), Ok(Ok(Val::Int(12))));
        assert_eq!(one(Kind::Int, "1.5"), Ok(Err(("int_from_float", MSG_INT_FRACTION, None))));
        assert_eq!(one(Kind::Int, r#""1e3""#), Ok(Err(BAD_INT_PARSE)));
        assert_eq!(one(Kind::Int, r#""5.0""#), Ok(Ok(Val::Int(5))));
        assert_eq!(one(Kind::Int, r#""1_0""#), Ok(Ok(Val::Int(10))));
        assert_eq!(one(Kind::Int, r#""5.5""#), Ok(Err(BAD_INT_PARSE)));
        assert_eq!(one(Kind::Int, r#""1,5""#), Ok(Err(BAD_INT_PARSE)));
        assert_eq!(one(Kind::Int, r#""abc""#), Ok(Err(BAD_INT_PARSE)));
        assert_eq!(one(Kind::Int, "1e30"), Ok(Err(BAD_INT_SIZE)));
        // beyond SQLite's range: the original's OverflowError, a bare 500
        assert_eq!(one(Kind::Int, "99999999999999999999"), Err(Unfit));
        assert_eq!(one(Kind::Float, "68"), Ok(Ok(Val::Float(68.0))));
        assert_eq!(one(Kind::Float, "99999999999999999999"), Ok(Ok(Val::Float(1e20))));
        assert_eq!(one(Kind::Float, r#"".5""#), Ok(Ok(Val::Float(0.5))));
        assert_eq!(one(Kind::Float, r#""1_000.5_5""#), Ok(Ok(Val::Float(1000.55))));
        assert_eq!(one(Kind::Float, r#""5.""#), Ok(Ok(Val::Float(5.0))));
        assert_eq!(one(Kind::Float, r#""1e3""#), Ok(Ok(Val::Float(1000.0))));
        assert_eq!(one(Kind::Float, r#""1__0""#), Ok(Err(BAD_FLOAT_PARSE)));
        // NaN and the infinities are valid floats; the routes decide (NaN binds as NULL, an infinity is a 500)
        assert!(matches!(one(Kind::Float, r#""nan""#), Ok(Ok(Val::Float(f))) if f.is_nan()));
        assert_eq!(one(Kind::Float, r#""-Infinity""#), Ok(Ok(Val::Float(f64::NEG_INFINITY))));
        assert!(Val::Float(f64::INFINITY).is_infinite() && !Val::Float(f64::NAN).is_infinite());
        assert_eq!(one(Kind::Float, r#""x y""#), Ok(Err(BAD_FLOAT_PARSE)));
        assert_eq!(one(Kind::Float, "[]"), Ok(Err(BAD_FLOAT_TYPE)));
        assert_eq!(one(Kind::Str, "5"), Ok(Err(("string_type", MSG_STR, None))));
        assert_eq!(one(Kind::Date, r#""1990-04-12""#), Ok(Ok(Val::Str("1990-04-12".into()))));
        assert_eq!(one(Kind::Date, "true"), Ok(Err(("date_type", MSG_DATE, None))));
    }

    /// Every message below was produced by the real pydantic 2.14 (`TypeAdapter(date).validate_python`).
    #[test]
    fn dates_follow_speedate() {
        let date = |s: &str| one(Kind::Date, &serde_json::to_string(s).unwrap_or_default());
        let msg = |s: &str| match date(s) {
            Ok(Err((ty, msg, ctx))) => format!("{ty}|{msg}|{}", ctx.unwrap_or("")),
            Ok(Ok(Val::Str(d))) => format!("ok {d}"),
            other => format!("{other:?}"),
        };
        assert_eq!(
            msg("1990-02-30"),
            "date_from_datetime_parsing|Input should be a valid date or datetime, day value is outside expected range|day value is outside expected range"
        );
        assert_eq!(msg("2026-13-01"), "date_from_datetime_parsing|Input should be a valid date or datetime, month value is outside expected range of 1-12|month value is outside expected range of 1-12");
        assert_eq!(msg("2026-1-1"), "date_from_datetime_parsing|Input should be a valid date or datetime, input is too short|input is too short");
        assert_eq!(msg(""), "date_from_datetime_parsing|Input should be a valid date or datetime, input is too short|input is too short");
        assert_eq!(msg("2026/01/01"), "date_from_datetime_parsing|Input should be a valid date or datetime, invalid date separator, expected `-`|invalid date separator, expected `-`");
        assert_eq!(msg("10000-01-01"), "date_from_datetime_parsing|Input should be a valid date or datetime, invalid date separator, expected `-`|invalid date separator, expected `-`");
        assert_eq!(msg("  2026-01-01  "), "date_from_datetime_parsing|Input should be a valid date or datetime, invalid character in year|invalid character in year");
        assert_eq!(msg("2026-01-011"), "date_from_datetime_parsing|Input should be a valid date or datetime, invalid datetime separator, expected `T`, `t`, `_` or space|invalid datetime separator, expected `T`, `t`, `_` or space");
        assert_eq!(msg("0000-01-01"), "date_parsing|Input should be a valid date in the format YYYY-MM-DD, year 0 is out of range|year 0 is out of range");
        assert_eq!(msg("2026-01-01T00:00:00"), "ok 2026-01-01");
        assert_eq!(msg("2026-01-01 00:00:00"), "ok 2026-01-01");
        assert_eq!(msg("2026-01-01T00:00:00Z"), "ok 2026-01-01");
        assert_eq!(msg("2026-01-01T00:00:00+02:00"), "ok 2026-01-01");
        assert_eq!(msg("2026-01-01T00:00"), "ok 2026-01-01");
        assert_eq!(msg("2026-01-01T00:00:01"), "date_from_datetime_inexact|Datetimes provided to dates should have zero time - e.g. be exact dates|");
        assert_eq!(msg("5"), "date_from_datetime_inexact|Datetimes provided to dates should have zero time - e.g. be exact dates|");
        assert_eq!(msg("20260101"), "date_from_datetime_inexact|Datetimes provided to dates should have zero time - e.g. be exact dates|");
        let reason = |s: &str, detail: &str| {
            assert_eq!(msg(s), format!("date_from_datetime_parsing|Input should be a valid date or datetime, {detail}|{detail}"), "{s}");
        };
        reason("2026-01-01T25:00:00", "hour value is outside expected range of 0-23");
        reason("2026-01-01T00:xx", "invalid character in minute");
        reason("2026-01-01T00:61", "minute value is outside expected range of 0-59");
        reason("2026-01-01T00:00:61", "second value is outside expected range of 0-59");
        reason("2026-01-01T0", "input is too short");
        reason("2026-01-01T", "input is too short");
        reason("2026-01-01 00", "input is too short");
        reason("2026-01-01T00:00:00+25:00", "timezone offset must be less than 24 hours");
        reason("2026-01-01T00:00:00junk", "invalid timezone sign");
        reason("2026-01-01T00:00:00.", "second fraction digits missing after `.`");
        assert_eq!(msg("2026-01-01T00:00Z"), "ok 2026-01-01");
        assert_eq!(msg("86400"), "ok 1970-01-02");
        assert_eq!(one(Kind::Date, "86400"), Ok(Ok(Val::Str("1970-01-02".into()))));
        assert_eq!(one(Kind::Date, "5"), Ok(Err(BAD_INEXACT)));
        assert_eq!(one(Kind::Date, "1.5"), Ok(Err(BAD_INEXACT)));
    }

    #[test]
    fn model_errors_come_in_field_order() {
        let specs = [
            Spec { name: "provider", kind: Kind::Str, nullable: false, required: true },
            Spec { name: "model", kind: Kind::Str, nullable: false, required: true },
        ];
        let mut errors = Vec::new();
        let body = ok(r#"{"provider": null}"#);
        validate_model(&body, &[Loc::Key("body".into())], &specs, &mut errors).unwrap();
        assert_eq!(
            detail(&errors),
            r#"{"detail":[{"type":"string_type","loc":["body","provider"],"msg":"Input should be a valid string","input":null},{"type":"missing","loc":["body","model"],"msg":"Field required","input":{"provider":null}}]}"#
        );
    }
}
