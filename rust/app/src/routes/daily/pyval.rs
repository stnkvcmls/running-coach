//! Python-flavoured values for the parts of the original that read JSON stored in the database
//! (`json.loads` accepts `NaN`/`Infinity`, keeps big ints and dict order; `or`-chains, `float()`,
//! `int()` and `str()` follow Python). Copied from `rust/adherence-rs/src/port.rs`
//! (`parse_workout_steps`, `app/adherence.py:148`) and adapted to hand back plain JSON for
//! `WorkoutStepResponse` instead of the bridge's `$object` wrapper. Exceptions the original would
//! raise come back as `Err(text)` (the route answers a bare 500).

#![allow(dead_code)]

use serde_json::{Value, json};

const MAX_SAFE_INT: i64 = 9_007_199_254_740_991;
/// Nesting depth at which Python's JSON decoder gives up with a `RecursionError` (approximate).
const MAX_DEPTH: usize = 980;

/// A Python value as `json.loads` produces it.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Py {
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

pub(super) fn type_name(v: &Py) -> &'static str {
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

pub(super) fn truthy(v: &Py) -> bool {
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
pub(super) fn get<'a>(d: &'a [(String, Py)], key: &str) -> &'a Py {
    d.iter().find(|(k, _)| k == key).map_or(&NONE, |(_, v)| v)
}

/// `a or b`.
pub(super) fn pick<'a>(a: &'a Py, b: &'a Py) -> &'a Py {
    if truthy(a) { a } else { b }
}

pub(super) fn is_num(v: &Py) -> bool {
    matches!(v, Py::Bool(_) | Py::Int(_) | Py::Big(_) | Py::Float(_))
}

pub(super) fn num_f(v: &Py) -> f64 {
    match v {
        Py::Bool(b) => f64::from(u8::from(*b)),
        Py::Int(i) => *i as f64,
        Py::Big(s) => s.parse::<f64>().unwrap_or(f64::NAN),
        Py::Float(x) => *x,
        _ => f64::NAN,
    }
}

pub(super) fn exact_i64(v: &Py) -> Option<i64> {
    match v {
        Py::Int(i) => Some(*i),
        Py::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

pub(super) fn num_gt0(v: &Py) -> bool {
    match v {
        Py::Big(s) => !s.starts_with('-'),
        _ => num_f(v) > 0.0,
    }
}

pub(super) fn num_eq(a: &Py, b: &Py) -> bool {
    match (exact_i64(a), exact_i64(b)) {
        (Some(x), Some(y)) => x == y,
        _ => num_f(a) == num_f(b),
    }
}

pub(super) fn num_gt(a: &Py, b: &Py) -> bool {
    match (exact_i64(a), exact_i64(b)) {
        (Some(x), Some(y)) => x > y,
        _ => num_f(a) > num_f(b),
    }
}

// ---- Python repr / str -----------------------------------------------------------------------

pub(super) fn repr_str(s: &str) -> String {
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
pub(super) fn repr_float(x: f64) -> String {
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

pub(super) fn py_repr(v: &Py) -> String {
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
pub(super) fn py_str(v: &Py) -> String {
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

pub(super) fn digits_ok(b: &str) -> bool {
    !b.is_empty()
        && b.chars().all(|c| c.is_ascii_digit() || c == '_')
        && !b.starts_with('_')
        && !b.ends_with('_')
        && !b.contains("__")
}

pub(super) fn str_to_int(s: &str) -> Result<String, String> {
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

pub(super) fn str_to_float(s: &str) -> Result<f64, String> {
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
pub(super) fn int_digits_f(x: f64) -> Result<String, String> {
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
pub(super) fn py_int(v: &Py) -> Result<String, String> {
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
pub(super) fn float_of(v: &Py) -> Result<f64, String> {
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

pub(super) fn int_json(digits: &str) -> Result<Value, String> {
    digits
        .parse::<i64>()
        .map(|n| json!(n))
        .map_err(|_| "OverflowError: int too large for the response".to_string())
}

/// A float for the response; the original's JSON encoder refuses NaN and infinity (a bare 500).
pub(super) fn fnum(x: f64) -> Result<Value, String> {
    if x.is_finite() {
        Ok(json!(x))
    } else {
        Err("ValueError: Out of range float values are not JSON compliant".to_string())
    }
}

/// Long division of non-negative decimal digits by 60: (quotient digits, remainder).
pub(super) fn divmod_60(digits: &str) -> (String, u32) {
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

pub(super) enum JErr {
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
pub(super) fn parse_json(text: &str) -> Result<Option<Py>, String> {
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
pub(super) fn fmt_g(x: f64) -> String {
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

pub(super) fn format_step_distance(meters: f64) -> Result<String, String> {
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

pub(super) fn format_step_duration(seconds: f64) -> Result<String, String> {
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

pub(super) fn format_pace(mps: f64) -> Result<String, String> {
    if mps <= 0.0 {
        return Ok(String::new());
    }
    let pace = 1000.0 / mps;
    let (mins, secs) = divmod_60(&int_digits_f(pace.round_ties_even())?);
    Ok(format!("{mins}:{secs:02}/km"))
}

pub(super) fn garmin_str(v: &Py) -> String {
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

pub(super) fn parse_step_target(step: &[(String, Py)]) -> Result<(&'static str, Option<String>), String> {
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
pub(super) struct FieldError {
    field: &'static str,
    msg: &'static str,
    kind: &'static str,
    input: String,
    input_type: &'static str,
}

pub(super) fn validation_error(errors: &[FieldError]) -> String {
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

pub(super) fn parse_single_step(step: &[(String, Py)], order: i64) -> Result<Value, String> {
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
            repeat_count = int_json(&py_int(rc)?)?;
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
        fnum(float_of(end_value)?)?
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
    }))
}

/// Port of `parse_workout_steps` (`app/adherence.py:148`).
pub(super) fn parse_workout_steps(raw_json_str: String) -> Result<Vec<serde_json::Value>, String> {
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
