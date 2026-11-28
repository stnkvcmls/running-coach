//! The Python semantics `_store_training_plan` leans on while it walks a model-produced plan: `dict.get`, `len`,
//! iteration, subscripting and `date.fromisoformat` on values of ANY type (the model can answer anything), with
//! the exception texts the original raises (they end up in `ai_jobs.error_message`).

use chrono::{Datelike, NaiveDate};
// (`Datelike` is for `iso_week` below)
use sqlx::sqlite::SqliteArguments;
use sqlx::query::Query;
use sqlx::Sqlite;

use crate::routes::pyval::PyVal;

pub type PyErr = String;

pub fn type_name(v: &PyVal) -> &'static str {
    match v {
        PyVal::Null => "NoneType",
        PyVal::Bool(_) => "bool",
        PyVal::Int(_) => "int",
        PyVal::Float(_) => "float",
        PyVal::Str(_) => "str",
        PyVal::List(_) => "list",
        PyVal::Dict(_) => "dict",
    }
}

/// `v.get(key, default)`: `None` when the key is absent (the caller applies its default); an `AttributeError` for
/// anything that is not a dict.
pub fn get<'a>(v: &'a PyVal, key: &str) -> Result<Option<&'a PyVal>, PyErr> {
    match v {
        PyVal::Dict(_) => Ok(v.get(key)),
        other => Err(format!("'{}' object has no attribute 'get'", type_name(other))),
    }
}

/// `len(v)`.
pub fn len(v: &PyVal) -> Result<usize, PyErr> {
    match v {
        PyVal::Str(s) => Ok(s.chars().count()),
        PyVal::List(l) => Ok(l.len()),
        PyVal::Dict(d) => Ok(d.len()),
        other => Err(format!("object of type '{}' has no len()", type_name(other))),
    }
}

/// `for x in v`: list items, dict keys, string characters; a `TypeError` otherwise.
pub fn iterate(v: &PyVal) -> Result<Vec<PyVal>, PyErr> {
    match v {
        PyVal::List(l) => Ok(l.clone()),
        PyVal::Dict(d) => Ok(d.iter().map(|(k, _)| PyVal::Str(k.clone())).collect()),
        PyVal::Str(s) => Ok(s.chars().map(|c| PyVal::Str(c.to_string())).collect()),
        other => Err(format!("'{}' object is not iterable", type_name(other))),
    }
}

/// `v["key"]`: `Ok(None)` is the `KeyError` of a dict; other types raise a `TypeError`.
pub fn subscript<'a>(v: &'a PyVal, key: &str) -> Result<Option<&'a PyVal>, PyErr> {
    match v {
        PyVal::Dict(_) => Ok(v.get(key)),
        PyVal::Str(_) => Err("string indices must be integers, not 'str'".to_string()),
        PyVal::List(_) => Err("list indices must be integers or slices, not str".to_string()),
        other => Err(format!("'{}' object is not subscriptable", type_name(other))),
    }
}

/// What a value binds as in the `sqlite3` driver.
#[derive(Debug, Clone, PartialEq)]
pub enum Bind {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
}

/// The value as the sqlite3 module binds it (`bool` is an int; NaN becomes NULL inside SQLite itself). A list or a
/// dict cannot be bound at all (`ProgrammingError`; SQLAlchemy appends the statement and the parameters to the
/// message, which this port does not reproduce); an int beyond 64 bits raises `OverflowError`.
pub fn bind_value(v: &PyVal, parameter: usize) -> Result<Bind, PyErr> {
    match v {
        PyVal::Null => Ok(Bind::Null),
        PyVal::Bool(b) => Ok(Bind::Int(i64::from(*b))),
        PyVal::Int(digits) => digits
            .parse::<i64>()
            .map(Bind::Int)
            .map_err(|_| "Python int too large to convert to SQLite INTEGER".to_string()),
        PyVal::Float(f) => Ok(Bind::Float(*f)),
        PyVal::Str(s) => Ok(Bind::Text(s.clone())),
        other => Err(format!(
            "(sqlite3.ProgrammingError) Error binding parameter {parameter}: type '{}' is not supported",
            type_name(other)
        )),
    }
}

pub fn bind<'q>(q: Query<'q, Sqlite, SqliteArguments<'q>>, b: &Bind) -> Query<'q, Sqlite, SqliteArguments<'q>> {
    match b {
        Bind::Null => q.bind(None::<i64>),
        Bind::Int(i) => q.bind(*i),
        Bind::Float(f) => q.bind(*f),
        Bind::Text(s) => q.bind(s.clone()),
    }
}

/// `date.fromisoformat(text)` (CPython 3.11+, `_pydatetime`/`_datetimemodule.c::parse_isoformat_date`): `YYYY-MM-DD`,
/// `YYYYMMDD`, and the ISO week forms `YYYY-Www`, `YYYYWww`, `YYYY-Www-D`, `YYYYWwwD`.
pub fn date_from_iso(text: &str) -> Option<NaiveDate> {
    let b = text.as_bytes();
    if !text.is_ascii() {
        return None;
    }
    let digits = |s: &[u8]| -> Option<u32> {
        if s.is_empty() || !s.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(s).ok()?.parse().ok()
    };
    let calendar = |y: u32, m: u32, d: u32| -> Option<NaiveDate> {
        if y == 0 {
            return None;
        }
        NaiveDate::from_ymd_opt(i32::try_from(y).ok()?, m, d)
    };
    // (year, week, weekday 1-7) for the week forms
    let week_form = |year: &[u8], week: &[u8], day: Option<&[u8]>| -> Option<NaiveDate> {
        let y = digits(year)?;
        let w = digits(week)?;
        let d = match day {
            Some(d) => digits(d)?,
            None => 1,
        };
        if y == 0 || !(1..=53).contains(&w) || !(1..=7).contains(&d) {
            return None;
        }
        // ISO week dates: Python's own check; week 53 only exists in long years.
        NaiveDate::from_isoywd_opt(i32::try_from(y).ok()?, w, weekday(d)?).filter(|date| {
            date.iso_week().week() == w && date.iso_week().year() == y as i32
        })
    };
    match b.len() {
        10 if b[4] == b'-' && b[7] == b'-' => calendar(digits(&b[0..4])?, digits(&b[5..7])?, digits(&b[8..10])?),
        10 if b[4] == b'-' && b[5] == b'W' && b[8] == b'-' => week_form(&b[0..4], &b[6..8], Some(&b[9..10])),
        8 if b[4] != b'-' && b[4] != b'W' => calendar(digits(&b[0..4])?, digits(&b[4..6])?, digits(&b[6..8])?),
        8 if b[4] == b'-' && b[5] == b'W' => week_form(&b[0..4], &b[6..8], None),
        8 if b[4] == b'W' => week_form(&b[0..4], &b[5..7], Some(&b[7..8])),
        7 if b[4] == b'W' => week_form(&b[0..4], &b[5..7], None),
        _ => None,
    }
}

fn weekday(n: u32) -> Option<chrono::Weekday> {
    use chrono::Weekday::{Fri, Mon, Sat, Sun, Thu, Tue, Wed};
    [Mon, Tue, Wed, Thu, Fri, Sat, Sun].get(usize::try_from(n).ok()?.checked_sub(1)?).copied()
}

/// `str.splitlines()` (without keeping the line ends): splits at `\n \r \r\n \v \f \x1c \x1d \x1e \x85    `.
pub fn splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let is_break = matches!(c, '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}');
        if !is_break {
            continue;
        }
        lines.push(&text[start..i]);
        let mut next = i + c.len_utf8();
        if c == '\r' && chars.peek().is_some_and(|(_, n)| *n == '\n') {
            chars.next();
            next += 1;
        }
        start = next;
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// The value of a Unicode decimal digit (category Nd), which `int()` accepts in any script. Covers the zero code
/// points of the scripts in the BMP; a digit of a supplementary-plane script is read as "not a number".
fn decimal_digit(c: char) -> Option<u32> {
    const ZEROS: [u32; 37] = [
        0x30, 0x660, 0x6F0, 0x7C0, 0x966, 0x9E6, 0xA66, 0xAE6, 0xB66, 0xBE6, 0xC66, 0xCE6, 0xD66, 0xDE6, 0xE50, 0xED0, 0xF20,
        0x1040, 0x1090, 0x17E0, 0x1810, 0x1946, 0x19D0, 0x1A80, 0x1A90, 0x1B50, 0x1BB0, 0x1C40, 0x1C50, 0xA620, 0xA8D0,
        0xA900, 0xA9D0, 0xA9F0, 0xAA50, 0xABF0, 0xFF10,
    ];
    let code = c as u32;
    ZEROS.iter().find(|zero| (**zero..**zero + 10).contains(&code)).map(|zero| code - zero)
}

/// `int(text)` of a string as Python reads it: surrounding whitespace, a sign, digits with single underscores
/// between them. Returns the value as a float (what the callers use it for); `None` where `int()` raises.
pub fn int_of_text(text: &str) -> Option<f64> {
    let t = crate::coach::pytext::strip(text);
    let (sign, rest) = match t.as_bytes().first() {
        Some(b'-') => (-1.0, &t[1..]),
        Some(b'+') => (1.0, &t[1..]),
        _ => (1.0, t),
    };
    if rest.is_empty() || rest.starts_with('_') || rest.ends_with('_') || rest.contains("__") {
        return None;
    }
    let mut plain = String::new();
    for c in rest.chars().filter(|c| *c != '_') {
        plain.push(char::from_digit(decimal_digit(c)?, 10)?);
    }
    let value: f64 = plain.parse().ok()?;
    // int + float in Python raises OverflowError for an int too large for a float
    value.is_finite().then_some(sign * value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> Option<NaiveDate> {
        NaiveDate::from_ymd_opt(y, m, day)
    }

    #[test]
    fn iso_dates() {
        assert_eq!(date_from_iso("2026-06-29"), d(2026, 6, 29));
        assert_eq!(date_from_iso("20260629"), d(2026, 6, 29));
        assert_eq!(date_from_iso("2026-W27-1"), d(2026, 6, 29));
        assert_eq!(date_from_iso("2026W271"), d(2026, 6, 29));
        assert_eq!(date_from_iso("2026-W27"), d(2026, 6, 29));
        assert_eq!(date_from_iso("2026W27"), d(2026, 6, 29));
        for bad in ["", "2026-6-29", "2026-02-30", "2026-06-29T00:00", " 2026-06-29", "0000-01-01", "2026-W54-1", "2026-W27-8", "2026-W27-0", "29/06/2026", "٢٠٢٦-٠٦-٢٩", "2025-W53-1"] {
            assert_eq!(date_from_iso(bad), None, "{bad:?}");
        }
        assert_eq!(date_from_iso("2026-W53-1"), d(2026, 12, 28));
        assert_eq!(date_from_iso("2020-W53-7"), d(2021, 1, 3));
    }

    #[test]
    fn python_line_splitting() {
        assert_eq!(splitlines("a\nb\r\nc\rd\u{b}e\u{2028}f"), ["a", "b", "c", "d", "e", "f"]);
        assert_eq!(splitlines("a\n"), ["a"]);
        assert_eq!(splitlines("\n\na"), ["", "", "a"]);
        assert!(splitlines("").is_empty());
    }

    #[test]
    fn python_ints() {
        assert_eq!(int_of_text(" 5 "), Some(5.0));
        assert_eq!(int_of_text("-1_0"), Some(-10.0));
        assert_eq!(int_of_text("+007"), Some(7.0));
        for bad in ["", "5.5", "1__0", "_1", "1_", "x", "1e3", "+", " "] {
            assert_eq!(int_of_text(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn container_semantics() {
        let dict = PyVal::Dict(vec![("a".into(), PyVal::Int("1".into()))]);
        assert_eq!(get(&dict, "a"), Ok(Some(&PyVal::Int("1".into()))));
        assert_eq!(get(&PyVal::Null, "a").unwrap_err(), "'NoneType' object has no attribute 'get'");
        assert_eq!(len(&PyVal::Null).unwrap_err(), "object of type 'NoneType' has no len()");
        assert_eq!(iterate(&dict).map(|v| v.len()), Ok(1));
        assert_eq!(iterate(&PyVal::Int("1".into())).unwrap_err(), "'int' object is not iterable");
        assert_eq!(subscript(&PyVal::Str("x".into()), "date").unwrap_err(), "string indices must be integers, not 'str'");
        assert_eq!(subscript(&PyVal::Float(1.0), "date").unwrap_err(), "'float' object is not subscriptable");
    }

    #[test]
    fn binding() {
        assert_eq!(bind_value(&PyVal::Bool(true), 0), Ok(Bind::Int(1)));
        assert_eq!(bind_value(&PyVal::Int("99999999999999999999".into()), 0).unwrap_err(), "Python int too large to convert to SQLite INTEGER");
        assert!(bind_value(&PyVal::List(vec![]), 3).unwrap_err().contains("parameter 3: type 'list'"));
    }
}
