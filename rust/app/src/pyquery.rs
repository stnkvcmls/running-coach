//! Text-to-value parsing every request path shares: pydantic's lax `int` from a string, `urllib.parse`'s percent
//! decoding and `parse_qsl`. Dependency-free (the library target includes it by path, like `pyfloat`).

pub const MAX_INT_DIGITS: usize = 4300;

/// A parsed pydantic lax `int` from text: sign and canonical digits (any size).
#[derive(Debug, PartialEq)]
pub struct BigInt {
    pub negative: bool,
    pub digits: String,
}

impl BigInt {
    pub fn to_i64(&self) -> Option<i64> {
        let text = if self.negative { format!("-{}", self.digits) } else { self.digits.clone() };
        text.parse().ok()
    }

    /// Compare with a small integer.
    pub fn cmp_i64(&self, other: i64) -> std::cmp::Ordering {
        match self.to_i64() {
            Some(v) => v.cmp(&other),
            None if self.negative => std::cmp::Ordering::Less,
            None => std::cmp::Ordering::Greater,
        }
    }
}

pub enum IntFail {
    Parsing,
    TooLong,
}

/// pydantic-core lax `int` from a str: trimmed, optional sign, digits with single underscores
/// between them, optionally `.` and only zeros (`"1.0"`); no exponent, no other digits.
pub fn parse_int_str(raw: &str) -> Result<BigInt, IntFail> {
    let s = raw.trim();
    if s.len() > MAX_INT_DIGITS {
        return Err(IntFail::TooLong);
    }
    let (negative, rest) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let (int_part, frac) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };
    if frac.is_some_and(|f| f.is_empty() || !f.bytes().all(|b| b == b'0')) {
        return Err(IntFail::Parsing);
    }
    let groups: Vec<&str> = int_part.split('_').collect();
    if groups.iter().any(|g| g.is_empty() || !g.bytes().all(|b| b.is_ascii_digit())) {
        return Err(IntFail::Parsing);
    }
    let joined: String = groups.concat();
    let trimmed = joined.trim_start_matches('0');
    let digits = if trimmed.is_empty() { "0".to_string() } else { trimmed.to_string() };
    Ok(BigInt { negative: negative && digits != "0", digits })
}

/// `urllib.parse.unquote` (`plus_is_space`: `unquote_plus`) as Starlette applies it; invalid UTF-8 becomes U+FFFD.
pub fn percent_decode(raw: &str, plus_is_space: bool) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() && bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("00");
                out.push(u8::from_str_radix(hex, 16).unwrap_or(0));
                i += 3;
            }
            b'+' if plus_is_space => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `parse_qsl(query, keep_blank_values=True)`: `&`-separated, a bare name has an empty value; every pair, in order.
pub fn parse_query(query: Option<&str>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for part in query.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        out.push((percent_decode(k, true), percent_decode(v, true)));
    }
    out
}

/// The value FastAPI hands a scalar parameter: the last occurrence of the name.
pub fn query_last<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    pairs.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}
