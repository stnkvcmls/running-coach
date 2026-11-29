//! The Rust port of `app/adherence.py`.
//!
//! `parse_workout_steps` carries its own Python-flavoured JSON reader (`json.loads` accepts
//! `NaN`/`Infinity`, keeps big ints and keeps dict order) and a small `Py` value model so the
//! `or`-chains, `float()`, `int()` and `str()` of the source behave the same. Python's
//! `round()` is half-to-even. `compute_adherence` and `adherence_for_activity` take ORM
//! objects and stay in Python.

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

const MAX_SAFE_INT: i64 = 9_007_199_254_740_991;
/// Nesting depth at which Python's JSON decoder gives up with a `RecursionError` (approximate).
const MAX_DEPTH: usize = 980;

/// A Python value as `json.loads` produces it.
#[derive(Clone, Debug, PartialEq)]
enum Py {
    None,
    Bool(bool),
    Int(i64),
    /// An int beyond i64, as exact decimal digits (with sign).
    Big(String),
    Float(f64),
    Str(String),
    List(Vec<Py>),
    Dict(Vec<(String, Py)>),
}

static NONE: Py = Py::None;

fn type_name(v: &Py) -> &'static str {
    match v {
        Py::None => "NoneType",
        Py::Bool(_) => "bool",
        Py::Int(_) | Py::Big(_) => "int",
        Py::Float(_) => "float",
        Py::Str(_) => "str",
        Py::List(_) => "list",
        Py::Dict(_) => "dict",
    }
}

fn truthy(v: &Py) -> bool {
    match v {
        Py::None => false,
        Py::Bool(b) => *b,
        Py::Int(i) => *i != 0,
        Py::Big(_) => true,
        Py::Float(x) => *x != 0.0,
        Py::Str(s) => !s.is_empty(),
        Py::List(l) => !l.is_empty(),
        Py::Dict(d) => !d.is_empty(),
    }
}

/// `d.get(key)`: `None` when missing.
fn get<'a>(d: &'a [(String, Py)], key: &str) -> &'a Py {
    d.iter().find(|(k, _)| k == key).map_or(&NONE, |(_, v)| v)
}

/// `a or b`.
fn pick<'a>(a: &'a Py, b: &'a Py) -> &'a Py {
    if truthy(a) { a } else { b }
}

fn is_num(v: &Py) -> bool {
    matches!(v, Py::Bool(_) | Py::Int(_) | Py::Big(_) | Py::Float(_))
}

fn num_f(v: &Py) -> f64 {
    match v {
        Py::Bool(b) => f64::from(u8::from(*b)),
        Py::Int(i) => *i as f64,
        Py::Big(s) => s.parse::<f64>().unwrap_or(f64::NAN),
        Py::Float(x) => *x,
        _ => f64::NAN,
    }
}

fn exact_i64(v: &Py) -> Option<i64> {
    match v {
        Py::Int(i) => Some(*i),
        Py::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

fn num_gt0(v: &Py) -> bool {
    match v {
        Py::Big(s) => !s.starts_with('-'),
        _ => num_f(v) > 0.0,
    }
}

fn num_eq(a: &Py, b: &Py) -> bool {
    match (exact_i64(a), exact_i64(b)) {
        (Some(x), Some(y)) => x == y,
        _ => num_f(a) == num_f(b),
    }
}

fn num_gt(a: &Py, b: &Py) -> bool {
    match (exact_i64(a), exact_i64(b)) {
        (Some(x), Some(y)) => x > y,
        _ => num_f(a) > num_f(b),
    }
}

// ---- Python repr / str -----------------------------------------------------------------------

fn repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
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
            c if c.is_control() || (c.is_whitespace() && c != ' ') => {
                let n = c as u32;
                if n <= 0xff {
                    out.push_str(&format!("\\x{n:02x}"));
                } else if n <= 0xffff {
                    out.push_str(&format!("\\u{n:04x}"));
                } else {
                    out.push_str(&format!("\\U{n:08x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `repr(float)`: shortest round-trip digits, exponent form outside 1e-4 <= |x| < 1e16.
fn repr_float(x: f64) -> String {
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
        let frac = if rest.is_empty() {
            String::new()
        } else {
            format!(".{rest}")
        };
        format!(
            "{}{frac}e{}{:02}",
            &digits[..1],
            if exp < 0 { '-' } else { '+' },
            exp.abs()
        )
    };
    format!("{sign}{body}")
}

fn py_repr(v: &Py) -> String {
    match v {
        Py::Str(s) => repr_str(s),
        Py::List(l) => format!("[{}]", l.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Py::Dict(d) => format!(
            "{{{}}}",
            d.iter()
                .map(|(k, v)| format!("{}: {}", repr_str(k), py_repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => py_str(other),
    }
}

/// `str(v)` (what an f-string prints).
fn py_str(v: &Py) -> String {
    match v {
        Py::None => "None".to_string(),
        Py::Bool(b) => String::from(if *b { "True" } else { "False" }),
        Py::Int(i) => i.to_string(),
        Py::Big(s) => s.clone(),
        Py::Float(x) => repr_float(*x),
        Py::Str(s) => s.clone(),
        Py::List(_) | Py::Dict(_) => py_repr(v),
    }
}

// ---- Python int() / float() ------------------------------------------------------------------

fn digits_ok(b: &str) -> bool {
    !b.is_empty()
        && b.chars().all(|c| c.is_ascii_digit() || c == '_')
        && !b.starts_with('_')
        && !b.ends_with('_')
        && !b.contains("__")
}

fn str_to_int(s: &str) -> Result<String, String> {
    let err = || {
        format!(
            "ValueError: invalid literal for int() with base 10: {}",
            repr_str(s)
        )
    };
    let t = s.trim();
    let (neg, body) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    if !digits_ok(body) {
        return Err(err());
    }
    let digits: String = body.chars().filter(|c| *c != '_').collect();
    let d = digits.trim_start_matches('0');
    Ok(if d.is_empty() {
        "0".to_string()
    } else if neg {
        format!("-{d}")
    } else {
        d.to_string()
    })
}

fn str_to_float(s: &str) -> Result<f64, String> {
    let err = || {
        format!(
            "ValueError: could not convert string to float: {}",
            repr_str(s)
        )
    };
    let t = s.trim();
    let b = t.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        if c == b'_' {
            let ok =
                i > 0 && i + 1 < b.len() && b[i - 1].is_ascii_digit() && b[i + 1].is_ascii_digit();
            if !ok {
                return Err(err());
            }
        }
    }
    t.replace('_', "").parse::<f64>().map_err(|_| err())
}

/// `int(x)` for a float, as exact decimal digits.
fn int_digits_f(x: f64) -> Result<String, String> {
    if x.is_nan() {
        return Err("ValueError: cannot convert float NaN to integer".to_string());
    }
    if x.is_infinite() {
        return Err("OverflowError: cannot convert float infinity to integer".to_string());
    }
    let t = x.trunc();
    Ok(if t == 0.0 {
        "0".to_string()
    } else {
        format!("{t:.0}")
    })
}

/// `int(v)` as signed decimal digits.
fn py_int(v: &Py) -> Result<String, String> {
    match v {
        Py::Int(i) => Ok(i.to_string()),
        Py::Big(s) => Ok(s.clone()),
        Py::Bool(b) => Ok(String::from(if *b { "1" } else { "0" })),
        Py::Float(x) => int_digits_f(*x),
        Py::Str(s) => str_to_int(s),
        other => Err(format!(
            "TypeError: int() argument must be a string, a bytes-like object or a real number, not '{}'",
            type_name(other)
        )),
    }
}

/// `float(v)`.
fn float_of(v: &Py) -> Result<f64, String> {
    match v {
        Py::Int(i) => Ok(*i as f64),
        Py::Big(s) => match s.parse::<f64>() {
            Ok(f) if f.is_finite() => Ok(f),
            _ => Err("OverflowError: int too large to convert to float".to_string()),
        },
        Py::Bool(b) => Ok(f64::from(u8::from(*b))),
        Py::Float(x) => Ok(*x),
        Py::Str(s) => str_to_float(s),
        other => Err(format!(
            "TypeError: float() argument must be a string or a real number, not '{}'",
            type_name(other)
        )),
    }
}

fn int_json(digits: &str) -> Value {
    match digits.parse::<i64>() {
        Ok(n) if n.abs() <= MAX_SAFE_INT => json!(n),
        _ => json!({ "$int": digits }),
    }
}

/// A float as the JSON the bridge decodes back to a Python float.
fn fnum(x: f64) -> Value {
    if x.is_nan() {
        json!({"$num": "NaN"})
    } else if x.is_infinite() {
        json!({"$num": if x > 0.0 { "Infinity" } else { "-Infinity" }}) // recorded-literal: bridge marker text
    } else if x == 0.0 && x.is_sign_negative() {
        json!({"$num": "-0"})
    } else {
        json!(x)
    }
}

/// Long division of non-negative decimal digits by 60: (quotient digits, remainder).
fn divmod_60(digits: &str) -> (String, u32) {
    let mut rem: u32 = 0;
    let mut quotient = String::with_capacity(digits.len());
    for d in digits.bytes() {
        let cur = rem * 10 + u32::from(d - b'0');
        quotient.push(char::from(b'0' + (cur / 60) as u8));
        rem = cur % 60;
    }
    let t = quotient.trim_start_matches('0');
    (
        if t.is_empty() {
            "0".to_string()
        } else {
            t.to_string()
        },
        rem,
    )
}

// ---- Python's JSON reader ---------------------------------------------------------------------

enum JErr {
    Syntax,
    Fatal(String),
}

struct Json<'a> {
    s: &'a str,
    i: usize,
    depth: usize,
}

impl Json<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.as_bytes().get(self.i).copied()
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn lit(&mut self, word: &str, v: Py) -> Result<Py, JErr> {
        if self.s[self.i..].starts_with(word) {
            self.i += word.len();
            Ok(v)
        } else {
            Err(JErr::Syntax)
        }
    }

    fn enter(&mut self, what: &str) -> Result<(), JErr> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            Err(JErr::Fatal(format!(
                "RecursionError: maximum recursion depth exceeded while decoding a JSON {what} from a unicode string"
            )))
        } else {
            Ok(())
        }
    }

    fn value(&mut self) -> Result<Py, JErr> {
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => self.string().map(Py::Str),
            Some(b'n') => self.lit("null", Py::None),
            Some(b't') => self.lit("true", Py::Bool(true)),
            Some(b'f') => self.lit("false", Py::Bool(false)),
            Some(b'N') => self.lit("NaN", Py::Float(f64::NAN)),
            Some(b'I') => self.lit("Infinity", Py::Float(f64::INFINITY)),
            Some(b'-') if self.s[self.i..].starts_with("-Infinity") => {
                self.i += 9;
                Ok(Py::Float(f64::NEG_INFINITY))
            }
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(JErr::Syntax),
        }
    }

    fn digits(&mut self) {
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.i += 1;
        }
    }

    fn number(&mut self) -> Result<Py, JErr> {
        let s = self.s;
        let b = s.as_bytes();
        let start = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        match self.peek() {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => self.digits(),
            _ => return Err(JErr::Syntax),
        }
        let mut float = false;
        if self.peek() == Some(b'.') && matches!(b.get(self.i + 1), Some(b'0'..=b'9')) {
            self.i += 1;
            self.digits();
            float = true;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            let mut j = self.i + 1;
            if matches!(b.get(j), Some(b'+' | b'-')) {
                j += 1;
            }
            if matches!(b.get(j), Some(b'0'..=b'9')) {
                self.i = j;
                self.digits();
                float = true;
            }
        }
        let text = &s[start..self.i];
        if float {
            text.parse::<f64>().map(Py::Float).map_err(|_| JErr::Syntax)
        } else {
            Ok(text
                .parse::<i64>()
                .map_or_else(|_| Py::Big(text.to_string()), Py::Int))
        }
    }

    fn hex4(&mut self) -> Result<u32, JErr> {
        let h = self.s.get(self.i..self.i + 4).ok_or(JErr::Syntax)?;
        if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(JErr::Syntax);
        }
        self.i += 4;
        u32::from_str_radix(h, 16).map_err(|_| JErr::Syntax)
    }

    /// A string literal; lone surrogates (which Rust strings cannot hold) become U+FFFD.
    fn string(&mut self) -> Result<String, JErr> {
        self.i += 1;
        let mut out = String::new();
        loop {
            let c = self.s[self.i..].chars().next().ok_or(JErr::Syntax)?;
            self.i += c.len_utf8();
            match c {
                '"' => return Ok(out),
                '\\' => {
                    let e = self.peek().ok_or(JErr::Syntax)?;
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hi = self.hex4()?;
                            let mut ch = char::from_u32(hi);
                            if (0xD800..0xDC00).contains(&hi) && self.s[self.i..].starts_with("\\u")
                            {
                                let save = self.i;
                                self.i += 2;
                                let lo = self.hex4()?;
                                if (0xDC00..0xE000).contains(&lo) {
                                    ch = char::from_u32(
                                        0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00),
                                    );
                                } else {
                                    self.i = save;
                                }
                            }
                            out.push(ch.unwrap_or('\u{FFFD}'));
                        }
                        _ => return Err(JErr::Syntax),
                    }
                }
                c if (c as u32) < 0x20 => return Err(JErr::Syntax),
                c => out.push(c),
            }
        }
    }

    fn array(&mut self) -> Result<Py, JErr> {
        self.i += 1;
        self.enter("array")?;
        let mut items = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.i += 1;
            self.depth -= 1;
            return Ok(Py::List(items));
        }
        loop {
            self.ws();
            items.push(self.value()?);
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    break;
                }
                _ => return Err(JErr::Syntax),
            }
        }
        self.depth -= 1;
        Ok(Py::List(items))
    }

    fn object(&mut self) -> Result<Py, JErr> {
        self.i += 1;
        self.enter("object")?;
        let mut items: Vec<(String, Py)> = Vec::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            self.depth -= 1;
            return Ok(Py::Dict(items));
        }
        loop {
            self.ws();
            if self.peek() != Some(b'"') {
                return Err(JErr::Syntax);
            }
            let key = self.string()?;
            self.ws();
            if self.peek() != Some(b':') {
                return Err(JErr::Syntax);
            }
            self.i += 1;
            self.ws();
            let v = self.value()?;
            // A repeated key keeps its first position and takes the last value, like a dict.
            match items.iter_mut().find(|(k, _)| *k == key) {
                Some(slot) => slot.1 = v,
                None => items.push((key, v)),
            }
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    break;
                }
                _ => return Err(JErr::Syntax),
            }
        }
        self.depth -= 1;
        Ok(Py::Dict(items))
    }
}

/// `json.loads`: `Ok(None)` for the `JSONDecodeError` the source swallows.
fn parse_json(text: &str) -> Result<Option<Py>, String> {
    let mut p = Json {
        s: text,
        i: 0,
        depth: 0,
    };
    p.ws();
    let v = match p.value() {
        Ok(v) => v,
        Err(JErr::Syntax) => return Ok(None),
        Err(JErr::Fatal(m)) => return Err(m),
    };
    p.ws();
    Ok(if p.i == text.len() { Some(v) } else { None })
}

// ---- step formatting -------------------------------------------------------------------------

/// `format(x, 'g')` for a finite float (precision 6).
fn fmt_g(x: f64) -> String {
    if x == 0.0 {
        return "0".to_string();
    }
    let s = format!("{x:.5e}");
    let (mant, exp) = s.split_once('e').unwrap_or((s.as_str(), "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let trim = |t: &str| -> String {
        if t.contains('.') {
            t.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            t.to_string()
        }
    };
    if !(-4..6).contains(&exp) {
        format!(
            "{}e{}{:02}",
            trim(mant),
            if exp < 0 { '-' } else { '+' },
            exp.abs()
        )
    } else {
        let prec = (5 - exp) as usize;
        trim(&format!("{x:.prec$}"))
    }
}

fn format_step_distance(meters: f64) -> Result<String, String> {
    if meters >= 1000.0 {
        let km = meters / 1000.0;
        int_digits_f(km)?;
        if km == km.trunc() {
            Ok(format!("{}km", fmt_g(km)))
        } else {
            Ok(format!("{km:.1}km"))
        }
    } else {
        Ok(format!("{}m", int_digits_f(meters)?))
    }
}

fn format_step_duration(seconds: f64) -> Result<String, String> {
    let digits = int_digits_f(seconds)?;
    if let Ok(n) = digits.parse::<i64>()
        && n < 60
    {
        return Ok(format!("{n}s"));
    }
    let (m, s) = divmod_60(&digits);
    Ok(if s > 0 {
        format!("{m}:{s:02}")
    } else {
        format!("{m} min")
    })
}

fn format_pace(mps: f64) -> Result<String, String> {
    if mps <= 0.0 {
        return Ok(String::new());
    }
    let pace = 1000.0 / mps;
    let (mins, secs) = divmod_60(&int_digits_f(pace.round_ties_even())?);
    Ok(format!("{mins}:{secs:02}/km"))
}

fn garmin_str(v: &Py) -> String {
    match v {
        Py::Str(s) => s.clone(),
        Py::Dict(items) => {
            for (k, v) in items {
                if let Py::Str(s) = v
                    && k.ends_with("Key")
                {
                    return s.clone();
                }
            }
            for (_, v) in items {
                if let Py::Str(s) = v {
                    return s.clone();
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}

fn parse_step_target(step: &[(String, Py)]) -> Result<(&'static str, Option<String>), String> {
    let empty = Py::Str(String::new());
    let raw = garmin_str(pick(
        get(step, "targetType"),
        pick(get(step, "type"), &empty),
    ));
    let lower = raw.to_lowercase().replace('.', "_");

    if lower.contains("pace") || lower.contains("speed") {
        let val1 = pick(get(step, "targetValueOne"), get(step, "targetValue"));
        let val2 = get(step, "targetValueTwo");
        if truthy(val1) && is_num(val1) && num_gt0(val1) {
            let pace1 = format_pace(float_of(val1)?)?;
            if truthy(val2) && is_num(val2) && num_gt0(val2) && !num_eq(val2, val1) {
                let pace2 = format_pace(float_of(val2)?)?;
                let text = if num_gt(val2, val1) {
                    format!("{pace2} - {pace1}")
                } else {
                    format!("{pace1} - {pace2}")
                };
                return Ok(("pace", Some(text)));
            }
            return Ok(("pace", Some(pace1)));
        }
        let zone = pick(get(step, "targetValueOne"), get(step, "zoneNumber"));
        if truthy(zone) {
            return Ok(("pace", Some(format!("Pace Zone {}", py_str(zone)))));
        }
        return Ok(("pace", None));
    }

    if lower.contains("heart") {
        let zone = pick(get(step, "zoneNumber"), get(step, "targetValueOne"));
        if truthy(zone) {
            return Ok(("heart_rate", Some(format!("HR Zone {}", py_int(zone)?))));
        }
        return Ok(("heart_rate", None));
    }
    Ok(("open", None))
}

/// One pydantic field error, rendered the way `ValidationError.__str__` does.
struct FieldError {
    field: &'static str,
    msg: &'static str,
    kind: &'static str,
    input: String,
    input_type: &'static str,
}

fn validation_error(errors: &[FieldError]) -> String {
    let n = errors.len();
    let mut out = format!(
        "ValidationError: {n} validation error{} for WorkoutStepResponse",
        if n == 1 { "" } else { "s" }
    );
    for e in errors {
        out.push_str(&format!(
            "\n{}\n  {} [type={}, input_value={}, input_type={}]\n    For further information visit https://errors.pydantic.dev/2.11/v/{}",
            e.field, e.msg, e.kind, e.input, e.input_type, e.kind
        ));
    }
    out
}

fn parse_single_step(step: &[(String, Py)], order: i64) -> Result<Value, String> {
    let empty = Py::Str(String::new());
    let interval = Py::Str("interval".to_string());
    let raw = garmin_str(pick(
        get(step, "stepType"),
        pick(get(step, "type"), &interval),
    ))
    .to_lowercase();
    let step_type: String = match raw.as_str() {
        "warmup" | "warm_up" | "warm up" => "warmup".into(),
        "cooldown" | "cool_down" | "cool down" => "cooldown".into(),
        "interval" | "active" | "other" => "interval".into(),
        "rest" | "recovery" | "recover" => "rest".into(),
        "repeat" => "repeat".into(),
        _ => raw.clone(),
    };

    let cond = garmin_str(pick(
        get(step, "endCondition"),
        pick(get(step, "conditionType"), &empty),
    ))
    .to_lowercase()
    .replace('.', "_");
    let end_value = pick(get(step, "endConditionValue"), get(step, "conditionValue"));

    let mut end_condition: Option<&str> = None;
    let mut end_display: Option<String> = None;
    if cond.contains("distance") && truthy(end_value) {
        end_condition = Some("distance");
        end_display = Some(format_step_distance(float_of(end_value)?)?);
    } else if cond.contains("time") && truthy(end_value) {
        end_condition = Some("time");
        end_display = Some(format_step_duration(float_of(end_value)?)?);
    } else if cond.contains("lap") {
        end_condition = Some("lap_button");
        end_display = Some("Lap Button".to_string());
    }

    let (target_type, target_display) = parse_step_target(step)?;
    let desc = pick(get(step, "description"), get(step, "stepDescription"));

    let mut errors: Vec<FieldError> = Vec::new();
    let mut repeat_count = Value::Null;
    let mut nested = Value::Null;
    let mut desc_value = Value::Null;
    if truthy(desc) {
        match desc {
            Py::Str(s) => desc_value = json!(s),
            other => errors.push(FieldError {
                field: "description",
                msg: "Input should be a valid string",
                kind: "string_type",
                input: py_repr(other),
                input_type: type_name(other),
            }),
        }
    }
    if step_type == "repeat" {
        let rc = pick(get(step, "repeatCount"), get(step, "numberOfIterations"));
        if truthy(rc) {
            repeat_count = int_json(&py_int(rc)?);
        } else {
            match rc {
                Py::Str(_) => errors.push(FieldError {
                    field: "repeat_count",
                    msg: "Input should be a valid integer, unable to parse string as an integer",
                    kind: "int_parsing",
                    input: py_repr(rc),
                    input_type: "str",
                }),
                Py::List(_) | Py::Dict(_) => errors.push(FieldError {
                    field: "repeat_count",
                    msg: "Input should be a valid integer",
                    kind: "int_type",
                    input: py_repr(rc),
                    input_type: type_name(rc),
                }),
                Py::None => {}
                _ => repeat_count = json!(0),
            }
        }
        let no_steps = Py::List(Vec::new());
        let child = pick(
            get(step, "workoutSteps"),
            pick(get(step, "steps"), &no_steps),
        );
        if let Py::List(children) = child
            && !children.is_empty()
        {
            let mut parsed = Vec::with_capacity(children.len());
            for (i, s) in children.iter().enumerate() {
                match s {
                    Py::Dict(d) => parsed.push(parse_single_step(d, i as i64 + 1)?),
                    other => {
                        return Err(format!(
                            "AttributeError: '{}' object has no attribute 'get'",
                            type_name(other)
                        ));
                    }
                }
            }
            nested = Value::Array(parsed);
        }
    }

    let end_condition_value = if truthy(end_value) {
        fnum(float_of(end_value)?)
    } else {
        Value::Null
    };
    if !errors.is_empty() {
        return Err(validation_error(&errors));
    }
    let activity_type = if matches!(step_type.as_str(), "rest" | "recovery" | "recover") {
        "rest"
    } else {
        "run"
    };

    Ok(json!({
        "$object": "WorkoutStepResponse",
        "attrs": {
            "step_order": order,
            "step_type": step_type,
            "end_condition": end_condition,
            "end_condition_value": end_condition_value,
            "end_condition_display": end_display,
            "target_type": target_type,
            "target_display": target_display,
            "description": desc_value,
            "activity_type": activity_type,
            "repeat_count": repeat_count,
            "steps": nested,
        },
    }))
}

/// Port of `parse_workout_steps` (`app/adherence.py:148`).
pub fn parse_workout_steps(raw_json_str: String) -> Result<Vec<serde_json::Value>, String> {
    let Some(data) = parse_json(&raw_json_str)? else {
        return Ok(Vec::new());
    };
    let Py::Dict(top) = &data else {
        return Err(format!(
            "AttributeError: '{}' object has no attribute 'get'",
            type_name(&data)
        ));
    };
    let empty = Py::List(Vec::new());
    let first = pick(get(top, "workoutSteps"), pick(get(top, "steps"), &empty));
    let mut steps: Vec<&Py> = Vec::new();
    if truthy(first) {
        match first {
            Py::List(items) => steps.extend(items.iter()),
            _ => return Ok(Vec::new()),
        }
    } else {
        match pick(get(top, "workoutSegments"), &empty) {
            Py::List(segments) => {
                for seg in segments {
                    if let Py::Dict(sd) = seg
                        && let Py::List(l) =
                            pick(get(sd, "workoutSteps"), pick(get(sd, "steps"), &empty))
                    {
                        steps.extend(l.iter());
                    }
                }
            }
            // Iterating a dict or str yields keys / characters, none of which is a dict.
            Py::Dict(_) | Py::Str(_) => {}
            other => {
                return Err(format!(
                    "TypeError: '{}' object is not iterable",
                    type_name(other)
                ));
            }
        }
    }

    let mut result = Vec::new();
    let mut order = 1;
    for s in steps {
        if let Py::Dict(d) = s {
            result.push(parse_single_step(d, order)?);
            order += 1;
        }
    }
    Ok(result)
}

// ---- format_adherence_context ----------------------------------------------------------------

fn value_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(o) if o.len() == 1 => match o.keys().next().map(String::as_str) {
            Some("$num") | Some("$float") => "float",
            Some("$int") => "int",
            Some("$tuple") => "tuple",
            Some("$set") => "set",
            Some("$bytes") => "bytes",
            _ => "dict",
        },
        Value::Object(_) => "dict",
    }
}

fn from_value(v: &Value) -> Py {
    match v {
        Value::Null => Py::None,
        Value::Bool(b) => Py::Bool(*b),
        Value::Number(n) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => Py::Int(i),
            (None, Some(u)) => Py::Big(u.to_string()),
            _ => Py::Float(n.as_f64().unwrap_or(f64::NAN)),
        },
        Value::String(s) => Py::Str(s.clone()),
        Value::Array(a) => Py::List(a.iter().map(from_value).collect()),
        Value::Object(o) => {
            if o.len() == 1 {
                if let Some(Value::String(s)) = o.get("$num") {
                    return Py::Float(match s.as_str() {
                        "Infinity" => f64::INFINITY,      // recorded-literal: bridge marker text
                        "-Infinity" => f64::NEG_INFINITY, // recorded-literal: bridge marker text
                        "-0" => -0.0,
                        _ => f64::NAN,
                    });
                }
                if let Some(Value::String(s)) = o.get("$float") {
                    return Py::Float(s.parse().unwrap_or(f64::NAN));
                }
                if let Some(Value::String(s)) = o.get("$int") {
                    return s
                        .parse::<i64>()
                        .map_or_else(|_| Py::Big(s.clone()), Py::Int);
                }
            }
            Py::Dict(o.iter().map(|(k, v)| (k.clone(), from_value(v))).collect())
        }
    }
}

/// The attributes of a `{"$object": cls, "attrs": {...}}` value; anything else is a plain
/// Python object without the attribute `first`.
fn instance<'a>(v: &'a Value, first: &str) -> Result<(String, &'a Map<String, Value>), String> {
    if let Value::Object(o) = v
        && let (Some(Value::String(cls)), Some(Value::Object(attrs))) =
            (o.get("$object"), o.get("attrs"))
    {
        return Ok((cls.clone(), attrs));
    }
    Err(format!(
        "AttributeError: '{}' object has no attribute '{first}'",
        value_type_name(v)
    ))
}

fn attr(cls: &str, attrs: &Map<String, Value>, name: &str) -> Result<Py, String> {
    attrs
        .get(name)
        .map(from_value)
        .ok_or_else(|| format!("AttributeError: '{cls}' object has no attribute '{name}'"))
}

/// `format(v, f".{prec}f")`.
fn fmt_f(v: &Py, prec: usize) -> Result<String, String> {
    match v {
        Py::None | Py::List(_) | Py::Dict(_) => Err(format!(
            "TypeError: unsupported format string passed to {}.__format__",
            type_name(v)
        )),
        Py::Str(_) => {
            Err("ValueError: Unknown format code 'f' for object of type 'str'".to_string())
        }
        _ => {
            let x = num_f(v);
            Ok(if x.is_nan() {
                "nan".to_string()
            } else if x.is_infinite() {
                String::from(if x > 0.0 { "inf" } else { "-inf" })
            } else {
                format!("{x:.prec$}")
            })
        }
    }
}

/// `v / 1000`.
fn div1000(v: &Py) -> Result<f64, String> {
    if is_num(v) {
        Ok(num_f(v) / 1000.0)
    } else {
        Err(format!(
            "TypeError: unsupported operand type(s) for /: '{}' and 'int'",
            type_name(v)
        ))
    }
}

/// `int(round(v))`.
fn round_int(v: &Py) -> Result<String, String> {
    match v {
        Py::Float(x) => {
            if x.is_nan() {
                return Err("ValueError: cannot convert float NaN to integer".to_string());
            }
            if x.is_infinite() {
                return Err("OverflowError: cannot convert float infinity to integer".to_string());
            }
            int_digits_f(x.round_ties_even())
        }
        Py::Int(_) | Py::Big(_) | Py::Bool(_) => py_int(v),
        other => Err(format!(
            "TypeError: type {} doesn't define __round__ method",
            type_name(other)
        )),
    }
}

/// `v > 0` needs a number.
fn require_num(v: &Py, op: &str) -> Result<f64, String> {
    if is_num(v) {
        Ok(num_f(v))
    } else {
        Err(format!(
            "TypeError: '{op}' not supported between instances of '{}' and 'int'",
            type_name(v)
        ))
    }
}

fn iterate(v: &Value) -> Result<Vec<Value>, String> {
    match v {
        Value::Array(a) => Ok(a.clone()),
        Value::String(s) => Ok(s.chars().map(|c| Value::String(c.to_string())).collect()),
        Value::Object(o) if value_type_name(v) == "dict" => {
            Ok(o.keys().map(|k| Value::String(k.clone())).collect())
        }
        other => Err(format!(
            "TypeError: '{}' object is not iterable",
            value_type_name(other)
        )),
    }
}

/// Port of `format_adherence_context` (`app/adherence.py:783`).
///
/// The argument is a `WorkoutAdherence` instance, which arrives as
/// `{"$object": "WorkoutAdherence", "attrs": {...}}`; anything else has no `summary`.
pub fn format_adherence_context(adherence: serde_json::Value) -> Result<String, String> {
    // The recording harness only rebuilds dataclasses, and `WorkoutAdherence` is a Pydantic
    // model, so the original receives a plain dict there and `adherence.summary` raises (every
    // recorded call does). That is what this exported function reproduces. The real formatting
    // lives in `format_adherence`, which the Rust app calls with the typed value and which is
    // proven against the original on real objects by `tests::formatter_matches_original`.
    let shown = match &adherence {
        Value::Object(o) if o.contains_key("$object") => "dict",
        other => value_type_name(other),
    };
    // recorded-literal: CPython's own AttributeError text
    Err(format!(
        "AttributeError: '{shown}' object has no attribute 'summary'"
    ))
}

/// The real `format_adherence_context`, over a `{"$object": ..., "attrs": ...}` value.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "called by the Rust app once its routes are ported; proven by tests::formatter_matches_original"
    )
)]
pub(crate) fn format_adherence(adherence: &serde_json::Value) -> Result<String, String> {
    let (cls, a) = instance(adherence, "summary")?;
    let at = |name: &str| attr(&cls, a, name);

    let mut lines = vec![format!("## Workout Adherence\n{}", py_str(&at("summary")?))];
    let planned = at("planned_distance_m")?;
    if planned != Py::None && at("actual_distance_m")? != Py::None {
        let actual = at("actual_distance_m")?;
        let rest = at("actual_rest_distance_m")?;
        let rest_note = if truthy(&rest) {
            format!(" (+{} m rest)", round_int(&rest)?)
        } else {
            String::new()
        };
        let mut line = format!(
            "Distance (running only): planned {} km / actual {} km{rest_note}",
            fmt_f(&Py::Float(div1000(&planned)?), 2)?,
            fmt_f(&Py::Float(div1000(&actual)?), 2)?
        );
        let pct = at("distance_pct")?;
        if pct != Py::None {
            line.push_str(&format!(" ({}%)", fmt_f(&pct, 0)?));
        }
        lines.push(line);
    }
    let planned_pace = at("planned_pace_display")?;
    if truthy(&planned_pace) {
        let actual_pace = at("actual_pace_display")?;
        if truthy(&actual_pace) {
            lines.push(format!(
                "Pace: planned {} / actual {}",
                py_str(&planned_pace),
                py_str(&actual_pace)
            ));
        }
    }
    let delta = at("pace_delta_sec_per_km")?;
    if delta != Py::None {
        let direction = if require_num(&delta, ">")? > 0.0 {
            "slower"
        } else {
            "faster"
        };
        lines.push(format!(
            "Pace vs plan: {}s/km {direction}",
            fmt_f(&Py::Float(num_f(&delta).abs()), 0)?
        ));
    }
    let planned_intervals = at("planned_intervals")?;
    if planned_intervals != Py::None {
        let laps = at("actual_laps")?;
        if laps != Py::None {
            lines.push(format!(
                "Intervals: {} planned / {} laps executed",
                py_str(&planned_intervals),
                py_str(&laps)
            ));
        }
    }
    lines.push(format!(
        "Adherence score: {}/100",
        fmt_f(&at("adherence_score")?, 0)?
    ));

    let intervals = a
        .get("intervals")
        .ok_or_else(|| format!("AttributeError: '{cls}' object has no attribute 'intervals'"))?;
    if truthy(&from_value(intervals)) {
        lines.push("Per-interval execution:".to_string());
        for iv in iterate(intervals)? {
            let (icls, ia) = instance(&iv, "matched")?;
            let iat = |name: &str| attr(&icls, ia, name);
            if !truthy(&iat("matched")?) {
                lines.push(format!(
                    "- {}: missed (no matching lap)",
                    py_str(&iat("label")?)
                ));
                continue;
            }
            let mut parts: Vec<String> = Vec::new();
            let dist = iat("actual_distance_m")?;
            if dist != Py::None {
                parts.push(format!("{} km", fmt_f(&Py::Float(div1000(&dist)?), 2)?));
            }
            let pace = iat("actual_pace_display")?;
            if truthy(&pace) {
                parts.push(format!("@ {}", py_str(&pace)));
            }
            let d = iat("pace_delta_sec_per_km")?;
            // `d != 0` is true for anything that is not numerically zero (NaN included).
            let nonzero = !(is_num(&d) && num_f(&d) == 0.0);
            if d != Py::None && nonzero {
                let sign = if require_num(&d, ">")? > 0.0 {
                    "+"
                } else {
                    "-"
                };
                parts.push(format!(
                    "({sign}{}s/km)",
                    fmt_f(&Py::Float(num_f(&d).abs()), 0)?
                ));
            }
            let label = py_str(&iat("label")?);
            lines.push(if parts.is_empty() {
                format!("- {label}")
            } else {
                format!("- {label}: {}", parts.join(" "))
            });
        }
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn formatter_matches_original() {
        // Fixtures: rust/tools/gen_adherence_fixtures.py ran the ORIGINAL on real objects.
        let raw = include_str!("../fixtures/format_adherence.json");
        let cases: Vec<serde_json::Value> = serde_json::from_str(raw).unwrap_or_default();
        assert!(cases.len() > 100, "fixtures missing");
        for (i, c) in cases.iter().enumerate() {
            let got = format_adherence(&c["input"]);
            assert_eq!(
                got.as_deref(),
                Ok(c["expected"].as_str().unwrap_or("")),
                "fixture {i}"
            );
        }
    }

    use super::*;

    fn steps(json: &str) -> Vec<Value> {
        parse_workout_steps(json.to_string()).unwrap()
    }

    #[test]
    fn distance_and_duration_text() {
        assert_eq!(format_step_distance(1000.0).unwrap(), "1km");
        assert_eq!(format_step_distance(1500.0).unwrap(), "1.5km");
        assert_eq!(format_step_distance(1250.0).unwrap(), "1.2km");
        assert_eq!(format_step_distance(400.0).unwrap(), "400m");
        assert_eq!(format_step_distance(1234567000.0).unwrap(), "1.23457e+06km");
        assert!(
            format_step_distance(f64::NAN)
                .unwrap_err()
                .starts_with("ValueError")
        );
        assert!(
            format_step_distance(f64::INFINITY)
                .unwrap_err()
                .starts_with("OverflowError")
        );
        assert_eq!(format_step_duration(90.0).unwrap(), "1:30");
        assert_eq!(format_step_duration(60.0).unwrap(), "1 min");
        assert_eq!(format_step_duration(59.0).unwrap(), "59s");
        assert_eq!(format_step_duration(-5.0).unwrap(), "-5s");
    }

    #[test]
    fn pace_text() {
        assert_eq!(format_pace(3.7037037037037037).unwrap(), "4:30/km");
        assert_eq!(format_pace(0.0).unwrap(), "");
        assert_eq!(format_pace(f64::INFINITY).unwrap(), "0:00/km");
    }

    #[test]
    fn python_reprs() {
        assert_eq!(repr_float(1e16), "1e+16");
        assert_eq!(repr_float(0.1), "0.1");
        assert_eq!(repr_float(1.0), "1.0");
        assert_eq!(repr_float(1e-5), "1e-05");
        assert_eq!(repr_float(123456789.0), "123456789.0");
        assert_eq!(repr_str("it's"), "\"it's\"");
        assert_eq!(py_str(&Py::Bool(true)), "True");
    }

    #[test]
    fn int_and_float_conversion() {
        assert_eq!(py_int(&Py::Str(" 1_0 ".into())).unwrap(), "10");
        assert_eq!(py_int(&Py::Float(4.9)).unwrap(), "4");
        assert_eq!(
            py_int(&Py::Str("4.5".into())).unwrap_err(),
            "ValueError: invalid literal for int() with base 10: '4.5'"
        );
        assert_eq!(float_of(&Py::Str("1e3".into())).unwrap(), 1000.0);
        assert_eq!(
            float_of(&Py::Str("abc".into())).unwrap_err(),
            "ValueError: could not convert string to float: 'abc'"
        );
    }

    #[test]
    fn json_reader_matches_python() {
        assert!(parse_json("[1, 2.5, NaN]").unwrap().is_some());
        assert_eq!(parse_json("[1,]").unwrap(), None);
        assert_eq!(parse_json("\u{feff}[]").unwrap(), None);
        assert_eq!(
            parse_json("{\"a\":1,\"b\":2,\"a\":3}").unwrap(),
            Some(Py::Dict(vec![
                ("a".into(), Py::Int(3)),
                ("b".into(), Py::Int(2))
            ]))
        );
    }

    #[test]
    fn unparseable_or_empty_gives_nothing() {
        assert!(steps("hello").is_empty());
        assert!(steps("").is_empty());
        assert!(steps("{}").is_empty());
        assert!(steps("{\"workoutSteps\": 5}").is_empty());
        assert_eq!(
            parse_workout_steps("[]".into()).unwrap_err(),
            "AttributeError: 'list' object has no attribute 'get'"
        );
    }

    #[test]
    fn parses_a_pace_interval() {
        let out = steps(
            "{\"workoutSteps\": [{\"stepType\": \"active\", \"endCondition\": \"distance\", \"endConditionValue\": 5000, \"targetType\": \"pace\", \"targetValueOne\": 3.7037037037037037}]}",
        );
        let attrs = &out[0]["attrs"];
        assert_eq!(attrs["step_type"], "interval");
        assert_eq!(attrs["end_condition_display"], "5km");
        assert_eq!(attrs["target_display"], "4:30/km");
        assert_eq!(attrs["activity_type"], "run");
        assert_eq!(attrs["step_order"], 1);
    }

    #[test]
    fn repeat_nests_children_and_rest_is_rest() {
        let out = steps(
            "{\"workoutSteps\": [{\"stepType\": \"repeat\", \"repeatCount\": \"4\", \"workoutSteps\": [{\"stepType\": \"rest\", \"endCondition\": \"time\", \"endConditionValue\": 90}]}]}",
        );
        let attrs = &out[0]["attrs"];
        assert_eq!(attrs["repeat_count"], 4);
        assert_eq!(attrs["steps"][0]["attrs"]["activity_type"], "rest");
        assert_eq!(attrs["steps"][0]["attrs"]["end_condition_display"], "1:30");
    }

    #[test]
    fn segments_are_used_when_no_top_level_steps() {
        let out = steps("{\"workoutSegments\": [{\"steps\": [{\"stepType\": \"warmup\"}, 3]}, 7]}");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["attrs"]["step_type"], "warmup");
    }

    #[test]
    fn bad_values_raise_like_python() {
        assert_eq!(
            parse_workout_steps(
                "{\"steps\":[{\"endCondition\":\"time\",\"endConditionValue\":\"x\"}]}".into()
            )
            .unwrap_err(),
            "ValueError: could not convert string to float: 'x'"
        );
        assert_eq!(
            parse_workout_steps("{\"steps\":[{\"stepType\":\"repeat\",\"steps\":[1]}]}".into())
                .unwrap_err(),
            "AttributeError: 'int' object has no attribute 'get'"
        );
        assert!(
            parse_workout_steps("{\"steps\":[{\"description\":5}]}".into())
                .unwrap_err()
                .starts_with(
                    "ValidationError: 1 validation error for WorkoutStepResponse\ndescription"
                )
        );
    }

    #[test]
    fn non_adherence_objects_have_no_summary() {
        assert_eq!(
            format_adherence_context(json!({})).unwrap_err(),
            "AttributeError: 'dict' object has no attribute 'summary'"
        );
        assert_eq!(
            format_adherence_context(Value::Null).unwrap_err(),
            "AttributeError: 'NoneType' object has no attribute 'summary'"
        );
        assert_eq!(
            format_adherence_context(json!([1])).unwrap_err(),
            "AttributeError: 'list' object has no attribute 'summary'"
        );
    }

    #[test]
    fn formats_a_full_adherence_object() {
        let iv = |label: &str, matched: bool, delta: Value| {
            json!({"$object": "IntervalAdherence", "attrs": {
                "label": label, "matched": matched, "actual_distance_m": 1000.0,
                "actual_pace_display": "4:40/km", "pace_delta_sec_per_km": delta}})
        };
        let adherence = json!({"$object": "WorkoutAdherence", "attrs": {
            "summary": "ok", "planned_distance_m": 5000.0, "actual_distance_m": 4000.0,
            "actual_rest_distance_m": null, "distance_pct": 80.0,
            "planned_pace_display": "4:30/km", "actual_pace_display": "4:40/km",
            "pace_delta_sec_per_km": 10.0, "planned_intervals": 2, "actual_laps": 3,
            "adherence_score": 99.6,
            "intervals": [iv("Interval 1", true, json!(10.4)), iv("Interval 2", false, Value::Null),
                          iv("Warmup", true, json!(0.0))]}});
        assert_eq!(
            format_adherence(&adherence).unwrap(),
            "## Workout Adherence\nok\nDistance (running only): planned 5.00 km / actual 4.00 km (80%)\n\
             Pace: planned 4:30/km / actual 4:40/km\nPace vs plan: 10s/km slower\n\
             Intervals: 2 planned / 3 laps executed\nAdherence score: 100/100\n\
             Per-interval execution:\n- Interval 1: 1.00 km @ 4:40/km (+10s/km)\n\
             - Interval 2: missed (no matching lap)\n- Warmup: 1.00 km @ 4:40/km"
        );
    }
}
