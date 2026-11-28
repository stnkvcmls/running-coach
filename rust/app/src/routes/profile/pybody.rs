//! What FastAPI + pydantic v2 do with a JSON request body, for the shapes the profile group needs.
//!
//! Three pieces: a JSON reader that fails exactly like CPython's `json.loads` (same message and
//! character position, which FastAPI echoes in its 422), validators for `str | None`,
//! `int | None`, `float | None`, `date | None` (and the required forms) in pydantic's lax python
//! mode, and Python's `repr(float)` for numbers in bodies and echoes. Anything this module
//! cannot reproduce byte for byte (odd string-to-number forms, NaN, huge numbers, odd content
//! types) is reported as [`Delegate`]; the route then hands the request to the Python original,
//! so the answer is still the original's.

use std::fmt::Write;

/// A parsed JSON value, keeping what Python keeps: ints are exact, floats are floats.
#[derive(Clone, Debug, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    Int(i64),
    /// An integer beyond i64: Python keeps it exactly, so its digits are kept.
    BigInt(String),
    Float(f64),
    Str(String),
    Arr(Vec<J>),
    /// Insertion order; a repeated key keeps its first position and its last value (Python dict).
    Obj(Vec<(String, J)>),
}

/// The caller must answer this request with the original instead.
#[derive(Debug, PartialEq)]
pub struct Delegate;

pub type V<T> = Result<T, Delegate>;

#[derive(Debug, PartialEq)]
pub enum Loaded {
    Json(J),
    /// `json.JSONDecodeError`: message and character position.
    Invalid { pos: usize, msg: &'static str },
}

// ---------------------------------------------------------------- json.loads

enum Fail {
    At(usize, &'static str),
    Unsupported,
}

type R<T> = Result<T, Fail>;

struct Reader {
    s: Vec<char>,
}

const MAX_DEPTH: usize = 100;

impl Reader {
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

    fn digit(&self, i: usize) -> bool {
        self.at(i).is_some_and(|c| c.is_ascii_digit())
    }

    fn value(&self, i: usize, depth: usize) -> R<(J, usize)> {
        let Some(c) = self.at(i) else { return Err(Fail::At(i, "Expecting value")) };
        match c {
            '"' => self.string(i + 1).map(|(s, end)| (J::Str(s), end)),
            '{' => self.object(i, depth + 1),
            '[' => self.array(i, depth + 1),
            'n' if self.lit(i, "null") => Ok((J::Null, i + 4)),
            't' if self.lit(i, "true") => Ok((J::Bool(true), i + 4)),
            'f' if self.lit(i, "false") => Ok((J::Bool(false), i + 5)),
            'N' if self.lit(i, "NaN") => Err(Fail::Unsupported),
            'I' if self.lit(i, "Infinity") => Err(Fail::Unsupported),
            '-' if self.lit(i, "-Infinity") => Err(Fail::Unsupported),
            _ => self.number(i),
        }
    }

    fn number(&self, start: usize) -> R<(J, usize)> {
        let mut i = start;
        if self.at(i) == Some('-') {
            i += 1;
        }
        match self.at(i) {
            Some('1'..='9') => {
                while self.digit(i) {
                    i += 1;
                }
            }
            Some('0') => i += 1,
            _ => return Err(Fail::At(start, "Expecting value")),
        }
        let mut float = false;
        if self.at(i) == Some('.') && self.digit(i + 1) {
            i += 1;
            while self.digit(i) {
                i += 1;
            }
            float = true;
        }
        if matches!(self.at(i), Some('e' | 'E')) {
            let mut j = i + 1;
            if matches!(self.at(j), Some('+' | '-')) {
                j += 1;
            }
            if self.digit(j) {
                while self.digit(j) {
                    j += 1;
                }
                i = j;
                float = true;
            }
        }
        let text: String = self.s[start..i].iter().collect();
        if float {
            return match text.parse::<f64>() {
                Ok(f) if f.is_finite() => Ok((J::Float(f), i)),
                _ => Err(Fail::Unsupported),
            };
        }
        Ok((
            match text.parse::<i64>() {
                Ok(n) => J::Int(n),
                Err(_) => J::BigInt(text),
            },
            i,
        ))
    }

    /// `start` is the index just after the opening quote (CPython's `scanstring`).
    fn string(&self, start: usize) -> R<(String, usize)> {
        const UNTERMINATED: &str = "Unterminated string starting at";
        const BAD_U: &str = "Invalid \\uXXXX escape";
        let begin = start - 1;
        let len = self.s.len();
        let mut out = String::new();
        let mut end = start;
        loop {
            let mut next = end;
            loop {
                let Some(c) = self.at(next) else { return Err(Fail::At(begin, UNTERMINATED)) };
                if c == '"' || c == '\\' {
                    break;
                }
                if u32::from(c) <= 0x1f {
                    return Err(Fail::At(next, "Invalid control character at"));
                }
                out.push(c);
                next += 1;
            }
            if self.s[next] == '"' {
                return Ok((out, next + 1));
            }
            next += 1;
            let Some(c) = self.at(next) else { return Err(Fail::At(begin, UNTERMINATED)) };
            if c != 'u' {
                end = next + 1;
                out.push(match c {
                    '"' => '"',
                    '\\' => '\\',
                    '/' => '/',
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    _ => return Err(Fail::At(end - 2, "Invalid \\escape")),
                });
                continue;
            }
            next += 1;
            end = next + 4;
            if end >= len {
                return Err(Fail::At(next - 1, BAD_U));
            }
            let mut code = self.hex4(next).ok_or(Fail::At(end - 5, BAD_U))?;
            if (0xd800..0xdc00).contains(&code) && end + 6 < len && self.at(end) == Some('\\') && self.at(end + 1) == Some('u')
            {
                let second = self.hex4(end + 2).ok_or(Fail::At(end + 1, BAD_U))?;
                if (0xdc00..0xe000).contains(&second) {
                    code = 0x10000 + ((code - 0xd800) << 10) + (second - 0xdc00);
                    end += 6;
                }
            }
            // A lone surrogate cannot live in a Rust String.
            out.push(char::from_u32(code).ok_or(Fail::Unsupported)?);
        }
    }

    fn hex4(&self, at: usize) -> Option<u32> {
        let mut code = 0;
        for k in 0..4 {
            code = code * 16 + self.at(at + k)?.to_digit(16)?;
        }
        Some(code)
    }

    fn object(&self, open: usize, depth: usize) -> R<(J, usize)> {
        const NEED_KEY: &str = "Expecting property name enclosed in double quotes";
        if depth > MAX_DEPTH {
            return Err(Fail::Unsupported);
        }
        let mut end = open + 1;
        let mut pairs: Vec<(String, J)> = Vec::new();
        if self.at(end) != Some('"') {
            end = self.ws(end);
            if self.at(end) == Some('}') {
                return Ok((J::Obj(pairs), end + 1));
            }
            if self.at(end) != Some('"') {
                return Err(Fail::At(end, NEED_KEY));
            }
        }
        end += 1;
        loop {
            let (key, after) = self.string(end)?;
            end = self.ws(after);
            if self.at(end) != Some(':') {
                return Err(Fail::At(end, "Expecting ':' delimiter"));
            }
            let (value, after) = self.value(self.ws(end + 1), depth)?;
            match pairs.iter_mut().find(|(k, _)| *k == key) {
                Some(slot) => slot.1 = value,
                None => pairs.push((key, value)),
            }
            end = self.ws(after);
            let next = self.at(end);
            end += 1;
            if next == Some('}') {
                return Ok((J::Obj(pairs), end));
            }
            if next != Some(',') {
                return Err(Fail::At(end - 1, "Expecting ',' delimiter"));
            }
            end = self.ws(end);
            let next = self.at(end);
            end += 1;
            if next != Some('"') {
                return Err(Fail::At(end - 1, NEED_KEY));
            }
        }
    }

    fn array(&self, open: usize, depth: usize) -> R<(J, usize)> {
        if depth > MAX_DEPTH {
            return Err(Fail::Unsupported);
        }
        let mut end = self.ws(open + 1);
        let mut items = Vec::new();
        if self.at(end) == Some(']') {
            return Ok((J::Arr(items), end + 1));
        }
        loop {
            let (value, after) = self.value(end, depth)?;
            items.push(value);
            end = self.ws(after);
            let next = self.at(end);
            end += 1;
            if next == Some(']') {
                return Ok((J::Arr(items), end));
            }
            if next != Some(',') {
                return Err(Fail::At(end - 1, "Expecting ',' delimiter"));
            }
            end = self.ws(end);
        }
    }
}

/// `json.loads(body)` as Starlette's `request.json()` runs it. Bodies Python would decode
/// differently (BOM, UTF-16/32, invalid UTF-8) and values it accepts but Rust cannot hold
/// (NaN, infinities, lone surrogates) are [`Delegate`].
pub fn loads(bytes: &[u8]) -> V<Loaded> {
    if bytes.starts_with(&[0xef, 0xbb, 0xbf]) || bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        return Err(Delegate);
    }
    if bytes.iter().take(4).any(|&b| b == 0) {
        return Err(Delegate);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Delegate)?;
    let reader = Reader { s: text.chars().collect() };
    let parsed = reader.value(reader.ws(0), 0).and_then(|(value, end)| {
        let end = reader.ws(end);
        if end == reader.s.len() { Ok(value) } else { Err(Fail::At(end, "Extra data")) }
    });
    match parsed {
        Ok(value) => Ok(Loaded::Json(value)),
        Err(Fail::At(pos, msg)) => Ok(Loaded::Invalid { pos, msg }),
        Err(Fail::Unsupported) => Err(Delegate),
    }
}

/// Whether FastAPI parses the body as JSON for this `Content-Type` header (none counts as JSON).
pub fn is_json_content_type(header: Option<&str>) -> bool {
    let Some(raw) = header else { return true };
    let essence = raw.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    match essence.split_once('/') {
        Some(("application", sub)) => sub == "json" || sub.ends_with("+json"),
        _ => false,
    }
}

// ---------------------------------------------------------------- output

/// Python's `repr(float)` for a finite float (what `json.dumps` writes): the shared copy, `crate::pyfloat`.
pub use crate::pyfloat::repr as py_float;

/// A JSON string literal as Python's `json.dumps(ensure_ascii=False)` writes it.
pub fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

impl J {
    pub fn render(&self, out: &mut String) {
        match self {
            J::Null => out.push_str("null"),
            J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            J::Int(n) => {
                let _ = write!(out, "{n}");
            }
            J::BigInt(digits) => out.push_str(digits),
            J::Float(f) => out.push_str(&py_float(*f)),
            J::Str(s) => out.push_str(&json_str(s)),
            J::Arr(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.render(out);
                }
                out.push(']');
            }
            J::Obj(pairs) => {
                out.push('{');
                for (i, (key, value)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&json_str(key));
                    out.push(':');
                    value.render(out);
                }
                out.push('}');
            }
        }
    }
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
    input: J,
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
    pub fn new(ty: &'static str, loc: &[Loc], msg: &'static str, input: J) -> Self {
        Self { ty, loc: loc.to_vec(), msg, input }
    }

    /// The error FastAPI reports for an empty body (or a JSON `null`).
    pub fn body_missing() -> Self {
        Self::new("missing", &[Loc::Key("body".into())], MSG_MISSING, J::Null)
    }

    /// `json.JSONDecodeError`: the position is a character offset into the body.
    pub fn json_invalid(pos: usize, msg: &str) -> String {
        format!(
            r#"{{"detail":[{{"type":"json_invalid","loc":["body",{pos}],"msg":"JSON decode error","input":{{}},"ctx":{{"error":{}}}}}]}}"#,
            json_str(msg)
        )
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
        self.input.render(out);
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
fn check(spec: &Spec, v: &J) -> V<Result<Val, Bad>> {
    if *v == J::Null && spec.nullable {
        return Ok(Ok(Val::Null));
    }
    Ok(match (spec.kind, v) {
        (Kind::Str, J::Str(s)) => Ok(Val::Str(s.clone())),
        (Kind::Str, _) => Err(("string_type", MSG_STR)),
        (Kind::Int, J::Int(n)) => Ok(Val::Int(*n)),
        (Kind::Int, J::Bool(b)) => Ok(Val::Int(i64::from(*b))),
        (Kind::Int, J::Float(f)) if f.fract() != 0.0 => Err(("int_from_float", MSG_INT_FRACTION)),
        (Kind::Int, J::Float(f)) if f.abs() < 9.0e18 => Ok(Val::Int(*f as i64)),
        (Kind::Int, J::Str(s)) => return int_from_str(s),
        (Kind::Int, J::Null | J::Arr(_) | J::Obj(_)) => Err(("int_type", MSG_INT)),
        (Kind::Float, J::Int(n)) => Ok(Val::Float(*n as f64)),
        (Kind::Float, J::Float(f)) => Ok(Val::Float(*f)),
        (Kind::Float, J::Bool(b)) => Ok(Val::Float(f64::from(u8::from(*b)))),
        (Kind::Float, J::Str(s)) => return float_from_str(s),
        (Kind::Float, J::Null | J::Arr(_) | J::Obj(_)) => Err(("float_type", MSG_FLOAT)),
        (Kind::Date, J::Str(s)) if plain_date(s) => Ok(Val::Str(s.clone())),
        (Kind::Date, J::Null | J::Bool(_) | J::Arr(_) | J::Obj(_)) => Err(("date_type", MSG_DATE)),
        _ => return Err(Delegate),
    })
}

/// A request body against a model: fields in declaration order. `Some(value)` for a field the
/// body names (an explicit `null` is `Some(Val::Null)`: pydantic's `model_fields_set`), `None`
/// for one it leaves out. Errors go to `errors` in pydantic's order.
pub fn validate_model(input: &J, loc: &[Loc], specs: &[Spec], errors: &mut Vec<PyError>) -> V<Vec<Option<Val>>> {
    let J::Obj(pairs) = input else {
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
pub fn list_field<'a>(input: &'a J, loc: &[Loc], name: &str, errors: &mut Vec<PyError>) -> Option<&'a [J]> {
    let field_loc = [loc, &[Loc::Key(name.to_string())]].concat();
    let J::Obj(pairs) = input else {
        errors.push(PyError::new("model_attributes_type", loc, MSG_MODEL, input.clone()));
        return None;
    };
    match pairs.iter().find(|(key, _)| key == name) {
        None => errors.push(PyError::new("missing", &field_loc, MSG_MISSING, input.clone())),
        Some((_, J::Arr(items))) => return Some(items),
        Some((_, other)) => errors.push(PyError::new("list_type", &field_loc, MSG_LIST, other.clone())),
    }
    None
}

/// An optional `list[str] | None = None` field of a body model: `None` when the key is missing or null,
/// otherwise the strings (an item that is not a string is an error at `[.., name, index]`).
pub fn optional_str_list(input: &J, loc: &[Loc], name: &str, errors: &mut Vec<PyError>) -> Option<Vec<String>> {
    let J::Obj(pairs) = input else {
        errors.push(PyError::new("model_attributes_type", loc, MSG_MODEL, input.clone()));
        return None;
    };
    let field_loc = [loc, &[Loc::Key(name.to_string())]].concat();
    match pairs.iter().find(|(key, _)| key == name) {
        None | Some((_, J::Null)) => None,
        Some((_, J::Arr(items))) => {
            let mut out = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                match item {
                    J::Str(s) => out.push(s.clone()),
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

    fn ok(body: &str) -> J {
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
        assert_eq!(ok("-0"), J::Int(0));
        assert_eq!(ok("1e3"), J::Float(1000.0));
        assert_eq!(ok("12345678901234567890"), J::BigInt("12345678901234567890".into()));
        assert_eq!(ok(r#""😀""#), J::Str("\u{1f600}".into()));
        assert_eq!(ok(r#"{"a":1,"b":2,"a":3}"#), J::Obj(vec![("a".into(), J::Int(3)), ("b".into(), J::Int(2))]));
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
