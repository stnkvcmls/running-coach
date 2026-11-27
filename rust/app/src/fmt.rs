//! Output formatting that has to match what FastAPI/pydantic print.

use chrono::{NaiveDate, NaiveDateTime, Timelike};

/// A stored SQLAlchemy datetime (`YYYY-MM-DD HH:MM:SS[.ffffff]`) as pydantic serialises it:
/// ISO 8601 with a `T`, microseconds only when non-zero. `None` if the text is not a datetime.
pub fn iso_datetime(stored: &str) -> Option<String> {
    let at = NaiveDateTime::parse_from_str(stored.trim(), "%Y-%m-%d %H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(stored.trim(), "%Y-%m-%dT%H:%M:%S%.f"))
        .ok()?;
    Some(if at.nanosecond() == 0 {
        at.format("%Y-%m-%dT%H:%M:%S").to_string()
    } else {
        at.format("%Y-%m-%dT%H:%M:%S%.6f").to_string()
    })
}

/// A stored date (`YYYY-MM-DD`) as pydantic serialises it (unchanged when valid).
pub fn iso_date(stored: &str) -> Option<String> {
    NaiveDate::parse_from_str(stored.trim(), "%Y-%m-%d").ok().map(|d| d.format("%Y-%m-%d").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datetimes_match_pydantic() {
        assert_eq!(iso_datetime("2026-06-23 09:00:00").as_deref(), Some("2026-06-23T09:00:00"));
        assert_eq!(iso_datetime("2026-06-23 09:00:00.000000").as_deref(), Some("2026-06-23T09:00:00"));
        assert_eq!(iso_datetime("2026-06-23 15:53:03.556168").as_deref(), Some("2026-06-23T15:53:03.556168"));
        assert_eq!(iso_datetime("2026-06-23 15:53:03.5").as_deref(), Some("2026-06-23T15:53:03.500000"));
        assert_eq!(iso_datetime("garbage"), None);
    }

    #[test]
    fn dates_pass_through() {
        assert_eq!(iso_date("2026-06-23").as_deref(), Some("2026-06-23"));
        assert_eq!(iso_date("2026-13-40"), None);
    }
}
