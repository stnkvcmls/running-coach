//! What FastAPI + pydantic v2 do with a JSON request body, for the shapes the profile group needs.
//!
//! The JSON reader and Python's `repr(float)` are the shared ones (`routes::pyval`, `crate::pyfloat`); this module adds
//! validators for `str | None`, `int | None`, `float | None`, `date | None` (and the required forms) in pydantic's lax
//! python mode and the 422 error objects. Anything this module cannot reproduce byte for byte (odd string-to-number
//! forms, NaN, huge numbers, odd content types) is reported as [`Delegate`]; the route then hands the request to the
//! Python original, so the answer is still the original's.

use std::fmt::Write;

use crate::routes::pyval::{self, Decoded, PyVal};

/// The caller must answer this request with the original instead.
#[derive(Debug, PartialEq)]
pub struct Delegate;

pub type V<T> = Result<T, Delegate>;

#[derive(Debug, PartialEq)]
pub enum Loaded {
    Json(PyVal),
    /// `json.JSONDecodeError`: message and character position.
    Invalid { pos: usize, msg: &'static str },
    /// A body Python cannot decode at all (invalid UTF-8, an int over 4300 digits): 400 "There was an error parsing the body".
    BadBody,
}

/// `json.loads(body)` as Starlette's `request.json()` runs it (the shared decoder). Bodies Python would decode
/// differently (UTF-16/32, lone surrogates) and values it accepts but a column cannot hold (NaN, infinities) are
/// [`Delegate`].
pub fn loads(bytes: &[u8]) -> V<Loaded> {
    match pyval::decode_json(bytes) {
        Decoded::Json(value) if pyval::has_non_finite(&value) => Err(Delegate),
        Decoded::Json(value) => Ok(Loaded::Json(value)),
        Decoded::Invalid(e) => Ok(Loaded::Invalid { pos: e.pos, msg: e.msg }),
        Decoded::BadBody => Ok(Loaded::BadBody),
        Decoded::Delegate => Err(Delegate),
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
}

const MSG_MISSING: &str = "Field required";
const MSG_STR: &str = "Input should be a valid string";
const MSG_INT: &str = "Input should be a valid integer";
const MSG_FLOAT: &str = "Input should be a valid number";
const MSG_DATE: &str = "Input should be a valid date";
const MSG_INT_FRACTION: &str = "Input should be a valid integer, got a number with a fractional part";
const MSG_INT_PARSE: &str = "Input should be a valid integer, unable to parse string as an integer";
const MSG_FLOAT_PARSE: &str = "Input should be a valid number, unable to parse string as a number";
const MSG_MODEL: &str = "Input should be a valid dictionary or object to extract fields from";
const MSG_LIST: &str = "Input should be a valid list";

impl PyError {
    pub fn new(ty: &'static str, loc: &[Loc], msg: &'static str, input: PyVal) -> Self {
        Self { ty, loc: loc.to_vec(), msg, input }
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
        // A non-finite float never gets here: `loads` hands such bodies to the original.
        if pyval::dumps(&self.input, out).is_err() {
            out.push_str("null");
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

type Bad = (&'static str, &'static str);

fn number_chars_only(s: &str, extra: &str) -> bool {
    s.chars().all(|c| c.is_ascii_digit() || "+-._eE".contains(c) || c.is_whitespace() || extra.contains(c))
}

fn plain_int(s: &str) -> bool {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

fn plain_float(s: &str) -> bool {
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (int, frac) = body.split_once('.').map_or((body, ""), |(a, b)| (a, b));
    let digits = |t: &str| t.chars().all(|c| c.is_ascii_digit());
    digits(int) && digits(frac) && !(int.is_empty() && frac.is_empty())
}

fn int_from_str(s: &str) -> V<Result<Val, Bad>> {
    let t = s.trim();
    if t.is_empty() || !number_chars_only(t, "") {
        return Ok(Err(("int_parsing", MSG_INT_PARSE)));
    }
    if plain_int(t) {
        return t.parse::<i64>().map(|n| Ok(Val::Int(n))).map_err(|_| Delegate);
    }
    Err(Delegate)
}

fn float_from_str(s: &str) -> V<Result<Val, Bad>> {
    let t = s.trim();
    // Letters of nan / inf / infinity are legal; anything else makes the string unparseable.
    if t.is_empty() || !number_chars_only(t, "naiftyNAIFTY") {
        return Ok(Err(("float_parsing", MSG_FLOAT_PARSE)));
    }
    if plain_float(t) {
        return t.parse::<f64>().map(|f| Ok(Val::Float(f))).map_err(|_| Delegate);
    }
    Err(Delegate)
}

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

/// One value against one field, in pydantic's lax python mode.
fn check(spec: &Spec, v: &PyVal) -> V<Result<Val, Bad>> {
    if *v == PyVal::Null && spec.nullable {
        return Ok(Ok(Val::Null));
    }
    Ok(match (spec.kind, v) {
        (Kind::Str, PyVal::Str(s)) => Ok(Val::Str(s.clone())),
        (Kind::Str, _) => Err(("string_type", MSG_STR)),
        // An int beyond i64 (Python keeps it exactly) is the original's to judge: no `Ok` arm, no match below.
        (Kind::Int, PyVal::Int(digits)) => return digits.parse::<i64>().map(|n| Ok(Val::Int(n))).map_err(|_| Delegate),
        (Kind::Int, PyVal::Bool(b)) => Ok(Val::Int(i64::from(*b))),
        (Kind::Int, PyVal::Float(f)) if f.fract() != 0.0 => Err(("int_from_float", MSG_INT_FRACTION)),
        (Kind::Int, PyVal::Float(f)) if f.abs() < 9.0e18 => Ok(Val::Int(*f as i64)),
        (Kind::Int, PyVal::Str(s)) => return int_from_str(s),
        (Kind::Int, PyVal::Null | PyVal::List(_) | PyVal::Dict(_)) => Err(("int_type", MSG_INT)),
        (Kind::Float, PyVal::Int(digits)) => return digits.parse::<i64>().map(|n| Ok(Val::Float(n as f64))).map_err(|_| Delegate),
        (Kind::Float, PyVal::Float(f)) => Ok(Val::Float(*f)),
        (Kind::Float, PyVal::Bool(b)) => Ok(Val::Float(f64::from(u8::from(*b)))),
        (Kind::Float, PyVal::Str(s)) => return float_from_str(s),
        (Kind::Float, PyVal::Null | PyVal::List(_) | PyVal::Dict(_)) => Err(("float_type", MSG_FLOAT)),
        (Kind::Date, PyVal::Str(s)) if plain_date(s) => Ok(Val::Str(s.clone())),
        (Kind::Date, PyVal::Null | PyVal::Bool(_) | PyVal::List(_) | PyVal::Dict(_)) => Err(("date_type", MSG_DATE)),
        _ => return Err(Delegate),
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
                Err((ty, msg)) => {
                    errors.push(PyError::new(ty, &field_loc(), msg, value.clone()));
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
        assert_eq!(loads(b"NaN"), Err(Delegate));
        assert_eq!(loads(b"1e999"), Err(Delegate));
        assert_eq!(loads(br#""\ud800""#), Err(Delegate));
        assert_eq!(loads(&[0xff, 0xfe, 0x7b]), Err(Delegate));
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
        assert_eq!(one(Kind::Int, "1.5"), Ok(Err(("int_from_float", MSG_INT_FRACTION))));
        assert_eq!(one(Kind::Int, r#""1e3""#), Err(Delegate));
        assert_eq!(one(Kind::Int, r#""5.0""#), Err(Delegate));
        assert_eq!(one(Kind::Int, r#""1,5""#), Ok(Err(("int_parsing", MSG_INT_PARSE))));
        assert_eq!(one(Kind::Int, r#""abc""#), Ok(Err(("int_parsing", MSG_INT_PARSE))));
        assert_eq!(one(Kind::Float, "68"), Ok(Ok(Val::Float(68.0))));
        assert_eq!(one(Kind::Float, r#"".5""#), Ok(Ok(Val::Float(0.5))));
        assert_eq!(one(Kind::Float, r#""nan""#), Err(Delegate));
        assert_eq!(one(Kind::Float, r#""x y""#), Ok(Err(("float_parsing", MSG_FLOAT_PARSE))));
        assert_eq!(one(Kind::Float, "[]"), Ok(Err(("float_type", MSG_FLOAT))));
        assert_eq!(one(Kind::Str, "5"), Ok(Err(("string_type", MSG_STR))));
        assert_eq!(one(Kind::Date, r#""1990-04-12""#), Ok(Ok(Val::Str("1990-04-12".into()))));
        assert_eq!(one(Kind::Date, r#""1990-02-30""#), Err(Delegate));
        assert_eq!(one(Kind::Date, "true"), Ok(Err(("date_type", MSG_DATE))));
        assert_eq!(one(Kind::Date, "5"), Err(Delegate));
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
