//! The pieces of the Python standard library and Starlette 0.41.3 that the static file server depends on, ported
//! one by one (each function names its source). Header values are `str`s decoded as latin-1 (what Starlette's
//! `Headers` hands out), so every character here is at most U+00FF; the code does not rely on that.
//!
//! Proof: `static_fixtures.jsonl` is produced by `rust/tools/gen_static_fixtures.py` from the REAL functions (many
//! inputs each) and replayed by the tests at the bottom.

use chrono::DateTime;
use md5::{Digest, Md5};

/// `bytes.decode("latin-1")`.
pub fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

/// `str.isspace()` for one character (Unicode White_Space plus the ASCII separators `\x1c`-`\x1f`).
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// `str.split()` with no argument.
pub fn split_whitespace(s: &str) -> Vec<&str> {
    s.split(is_space).filter(|part| !part.is_empty()).collect()
}

/// `str.strip()` with no argument.
pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// `str.isdigit()` for one character (latin-1 range: the ASCII digits and the superscripts `¹²³`).
fn is_digit(c: char) -> bool {
    c.is_ascii_digit() || matches!(c, '\u{b2}' | '\u{b3}' | '\u{b9}')
}

/// `int(s)` for the strings this code feeds it: optional whitespace and sign, ASCII digits with single underscores
/// between them. Values beyond `i128` saturate (every caller only compares them with small numbers).
pub fn parse_int(s: &str) -> Option<i128> {
    let s = strip(s);
    let (negative, digits) = match s.as_bytes().first()? {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    let bytes = digits.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_digit() || !bytes[bytes.len() - 1].is_ascii_digit() {
        return None;
    }
    let mut value: i128 = 0;
    let mut previous_underscore = false;
    for &b in bytes {
        if b == b'_' {
            if previous_underscore {
                return None;
            }
            previous_underscore = true;
            continue;
        }
        if !b.is_ascii_digit() {
            return None;
        }
        previous_underscore = false;
        value = value.saturating_mul(10).saturating_add(i128::from(b - b'0'));
    }
    Some(if negative { -value } else { value })
}

const MONTHS: [&str; 24] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec", "january", "february", "march",
    "april", "may", "june", "july", "august", "september", "october", "november", "december",
];
const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/// `email.utils.parsedate(data)`: `(year, month, day, hour, minute, second, 0, 1, -1)` or `None`
/// (`email/_parseaddr.py` `_parsedate_tz`; the time zone is parsed there but `parsedate` drops it).
pub fn parsedate(data: &str) -> Option<[i128; 9]> {
    if data.is_empty() {
        return None;
    }
    let mut parts: Vec<String> = split_whitespace(data).into_iter().map(String::from).collect();
    if parts.is_empty() {
        return None;
    }
    // The FWS after the comma after the day-of-week is optional.
    if parts[0].ends_with(',') || DAYS.contains(&parts[0].to_lowercase().as_str()) {
        parts.remove(0);
    } else if let Some(i) = parts[0].rfind(',') {
        parts[0] = parts[0][i + 1..].to_string();
    }
    if parts.len() == 3 {
        // RFC 850 date, deprecated
        let stuff: Vec<String> = parts[0].split('-').map(String::from).collect();
        if stuff.len() == 3 {
            let rest = parts.split_off(1);
            parts = stuff;
            parts.extend(rest);
        }
    }
    if parts.len() == 4 {
        let s = parts[3].clone();
        let i = s.find('+').or_else(|| s.find('-'));
        match i {
            Some(i) if i > 0 => {
                parts.truncate(3);
                parts.push(s[..i].to_string());
                parts.push(s[i..].to_string());
            }
            _ => parts.push(String::new()), // dummy tz
        }
    }
    if parts.len() < 5 {
        return None;
    }
    parts.truncate(5);
    let tz = parts.pop()?;
    let mut tm = parts.pop()?;
    let mut yy = parts.pop()?;
    let mut mm = parts.pop()?;
    let mut dd = parts.pop()?;
    let mut tz = tz;
    if dd.is_empty() || mm.is_empty() || yy.is_empty() {
        return None;
    }
    mm = mm.to_lowercase();
    if !MONTHS.contains(&mm.as_str()) {
        let old_dd = std::mem::replace(&mut dd, mm);
        mm = old_dd.to_lowercase();
        if !MONTHS.contains(&mm.as_str()) {
            return None;
        }
    }
    let mut month = MONTHS.iter().position(|m| *m == mm)? as i128 + 1;
    if month > 12 {
        month -= 12;
    }
    if dd.ends_with(',') {
        dd.pop();
    }
    if yy.find(':').is_some_and(|i| i > 0) {
        std::mem::swap(&mut yy, &mut tm);
    }
    if yy.ends_with(',') {
        yy.pop();
        if yy.is_empty() {
            return None;
        }
    }
    if !yy.chars().next().is_some_and(is_digit) {
        std::mem::swap(&mut yy, &mut tz);
    }
    if tm.ends_with(',') {
        tm.pop();
    }
    let fields: Vec<&str> = tm.split(':').collect();
    let (thh, tmm, tss) = match fields.len() {
        2 => (fields[0], fields[1], "0"),
        3 => (fields[0], fields[1], fields[2]),
        1 if fields[0].contains('.') => {
            // Some non-compliant MUAs use '.' to separate time elements.
            let dotted: Vec<&str> = fields[0].split('.').collect();
            match dotted.len() {
                2 => (dotted[0], dotted[1], "0"),
                3 => (dotted[0], dotted[1], dotted[2]),
                _ => return None,
            }
        }
        _ => return None,
    };
    let mut year = parse_int(&yy)?;
    let day = parse_int(&dd)?;
    let (hour, minute, second) = (parse_int(thh)?, parse_int(tmm)?, parse_int(tss)?);
    // A two-digit year: 69-99 are 19xx, 0-68 are 20xx (the POSIX rule).
    if year < 100 {
        year += if year > 68 { 1900 } else { 2000 };
    }
    Some([year, month, day, hour, minute, second, 0, 1, -1])
}

/// `email.utils.formatdate(timeval, usegmt=True)`: `datetime.fromtimestamp` rounds to the microsecond (half to even)
/// and the formatting then drops the microseconds, so a time just below a full second can round up.
pub fn formatdate_gmt(timeval: f64) -> String {
    let micros = (timeval.fract() * 1e6).round_ties_even();
    let carry = if micros >= 1e6 {
        1.0
    } else if micros < 0.0 {
        -1.0
    } else {
        0.0
    };
    match DateTime::from_timestamp((timeval.trunc() + carry) as i64, 0) {
        Some(dt) => dt.format("%a, %d %b %Y %H:%M:%S GMT").to_string(),
        None => String::new(),
    }
}

/// Starlette's `FileResponse` ETag: the quoted md5 of `f"{st_mtime}-{st_size}"` (`st_mtime` printed as a float repr).
pub fn etag(mtime: f64, size: u64) -> String {
    let base = format!("{}-{size}", crate::pyfloat::repr(mtime));
    let digest = Md5::digest(base.as_bytes());
    let mut hex = String::with_capacity(34);
    hex.push('"');
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex.push('"');
    hex
}

/// `StaticFiles.is_not_modified`, the `If-None-Match` half: `etag in [tag.strip(" W/") for tag in value.split(",")]`.
pub fn if_none_match_hit(if_none_match: &str, etag: &str) -> bool {
    if_none_match.split(',').any(|tag| tag.trim_matches([' ', 'W', '/']) == etag)
}

/// `StaticFiles.is_not_modified`, the `If-Modified-Since` half.
pub fn not_modified_since(if_modified_since: &str, last_modified: &str) -> bool {
    match (parsedate(if_modified_since), parsedate(last_modified)) {
        (Some(since), Some(modified)) => since >= modified,
        _ => false,
    }
}

/// Why `FileResponse._parse_range_header` refused a header.
#[derive(Debug, PartialEq, Eq)]
pub enum RangeError {
    /// 400 with this body (`MalformedRangeHeader.content`).
    Malformed(&'static str),
    /// 416 with `Content-Range: */<size>`.
    NotSatisfiable,
}

/// `re.findall(r"(\d*)-(\d*)", s)`: the two digit runs around every `-`, scanning left to right.
fn range_pairs(s: &str) -> Vec<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut pairs = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let mut j = i;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if bytes.get(j) == Some(&b'-') {
            let mut k = j + 1;
            while k < bytes.len() && bytes[k].is_ascii_digit() {
                k += 1;
            }
            pairs.push((&s[i..j], &s[j + 1..k]));
            i = k;
        } else {
            i += 1;
        }
    }
    pairs
}

/// `FileResponse._parse_range_header(http_range, file_size)`: half-open `(start, end)` byte ranges.
pub fn parse_range(http_range: &str, file_size: u64) -> Result<Vec<(u64, u64)>, RangeError> {
    let Some((units, range)) = http_range.split_once('=') else {
        return Err(RangeError::Malformed("Malformed range header."));
    };
    if !strip(units).eq_ignore_ascii_case("bytes") {
        return Err(RangeError::Malformed("Only support bytes range"));
    }
    let size = i128::from(file_size);
    let mut ranges: Vec<(i128, i128)> = Vec::new();
    for (first, last) in range_pairs(range) {
        if first.is_empty() && last.is_empty() {
            continue;
        }
        let last_value = if last.is_empty() { 0 } else { parse_int(last).unwrap_or(0) };
        let start = if first.is_empty() { size - last_value } else { parse_int(first).unwrap_or(0) };
        let end = if !first.is_empty() && !last.is_empty() && last_value < size { last_value + 1 } else { size };
        ranges.push((start, end));
    }
    if ranges.is_empty() {
        return Err(RangeError::Malformed("Range header: range must be requested"));
    }
    if ranges.iter().any(|&(start, _)| !(0 <= start && start < size)) {
        return Err(RangeError::NotSatisfiable);
    }
    if ranges.iter().any(|&(start, end)| start > end) {
        return Err(RangeError::Malformed("Range header: start must be less than end"));
    }
    let to_u64 = |v: i128| u64::try_from(v).unwrap_or(0);
    if ranges.len() == 1 {
        return Ok(vec![(to_u64(ranges[0].0), to_u64(ranges[0].1))]);
    }
    // "Merge ranges": the loop of Starlette, bug for bug (its `end < p_start` branch is never reached because the
    // `start > p_end` test above it already continues for every later range that starts after the earlier one ends).
    let mut result: Vec<(i128, i128)> = Vec::new();
    for (start, end) in ranges {
        let mut merged = false;
        for p in 0..result.len() {
            let (p_start, p_end) = result[p];
            if start > p_end {
                continue;
            } else if end < p_start {
                result.insert(p, (start, end));
            } else {
                result[p] = (start.min(p_start), end.max(p_end));
            }
            merged = true;
            break;
        }
        if !merged {
            result.push((start, end));
        }
    }
    Ok(result.into_iter().map(|(s, e)| (to_u64(s), to_u64(e))).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// The fixtures of one kind (see rust/tools/gen_static_fixtures.py).
    fn fixtures(kind: &str) -> Vec<Value> {
        include_str!("static_fixtures.jsonl")
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("a fixture line"))
            .filter(|f| f["kind"] == kind)
            .collect()
    }

    #[test]
    fn parsedate_matches_python() {
        let mut n = 0;
        {
            for f in fixtures("parsedate") {
                let input = f["in"].as_str().unwrap_or_default();
                let want: Option<Vec<i128>> = f["out"]
                    .as_array()
                    .map(|a| a.iter().map(|v| v.as_i64().map(i128::from).unwrap_or(i128::MAX)).collect());
                let got = parsedate(input).map(|t| t.to_vec());
                // Python ints are unbounded: a fixture holds huge values as the string `big`.
                if want.as_ref().is_some_and(|w| w.contains(&i128::MAX)) {
                    assert!(got.is_some(), "parsedate({input:?})");
                } else {
                    assert_eq!(got, want, "parsedate({input:?})");
                }
                n += 1;
            }
        }
        assert!(n > 100, "{n} parsedate fixtures");
    }

    #[test]
    fn range_headers_parse_like_starlette() {
        let mut n = 0;
        {
            for f in fixtures("range") {
                let header = f["in"].as_str().unwrap_or_default();
                let size = f["size"].as_u64().unwrap_or(0);
                let got = match parse_range(header, size) {
                    Ok(r) => serde_json::json!({ "ranges": r }),
                    Err(RangeError::Malformed(text)) => serde_json::json!({ "malformed": text }),
                    Err(RangeError::NotSatisfiable) => serde_json::json!({ "unsatisfiable": size }),
                };
                assert_eq!(got, f["out"], "range {header:?} of {size}");
                n += 1;
            }
        }
        assert!(n > 100, "{n} range fixtures");
    }

    #[test]
    fn dates_and_etags_match_python() {
        let mut n = 0;
        {
            for f in fixtures("stat") {
                let (secs, nsec) = (f["sec"].as_i64().unwrap_or(0), f["nsec"].as_u64().unwrap_or(0));
                let size = f["size"].as_u64().unwrap_or(0);
                let mtime = secs as f64 + 1e-9 * nsec as f64;
                assert_eq!(crate::pyfloat::repr(mtime), f["mtime_repr"].as_str().unwrap_or_default());
                assert_eq!(formatdate_gmt(mtime), f["last_modified"].as_str().unwrap_or_default(), "{f}");
                assert_eq!(etag(mtime, size), f["etag"].as_str().unwrap_or_default(), "{f}");
                n += 1;
            }
        }
        assert!(n > 50, "{n} stat fixtures");
    }

    #[test]
    fn if_none_match_strips_like_python() {
        let etag = "\"abc\"";
        assert!(if_none_match_hit("\"abc\"", etag));
        assert!(if_none_match_hit("W/\"abc\"", etag));
        assert!(if_none_match_hit("\"x\", W/\"abc\" ", etag));
        assert!(if_none_match_hit("  W/ /\"abc\" /W ", etag));
        assert!(!if_none_match_hit("abc", etag));
        assert!(!if_none_match_hit("*", etag));
    }

    #[test]
    fn python_whitespace_and_ints() {
        assert_eq!(split_whitespace("a\u{1c}b\u{a0}c  d"), ["a", "b", "c", "d"]);
        assert_eq!(parse_int(" +1_0 "), Some(10));
        assert_eq!(parse_int("1__0"), None);
        assert_eq!(parse_int("_1"), None);
        assert_eq!(parse_int("-"), None);
        assert_eq!(parse_int("99999999999999999999999999999999999999999999"), Some(i128::MAX));
    }
}
