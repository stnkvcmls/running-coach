//! The app's clock. `RC_FAKE_NOW` ("YYYY-MM-DD HH:MM:SS", UTC) pins it the way freezegun pins
//! the original under `rust/tools/run_original.py`: time starts at that instant and keeps
//! ticking, so cases recorded against the seed database stay valid.

use std::sync::OnceLock;
use std::time::Instant;

use chrono::{Duration, NaiveDateTime, Utc};

static START: OnceLock<(Instant, Option<NaiveDateTime>)> = OnceLock::new();

fn pin_from_env() -> Option<NaiveDateTime> {
    std::env::var("RC_FAKE_NOW")
        .ok()
        .and_then(|raw| NaiveDateTime::parse_from_str(raw.trim(), "%Y-%m-%d %H:%M:%S").ok())
}

fn start() -> &'static (Instant, Option<NaiveDateTime>) {
    START.get_or_init(|| (Instant::now(), pin_from_env()))
}

/// `datetime.utcnow()`: naive UTC.
///
/// `RC_FAKE_NOW_FROZEN=1` (tests only) freezes the pinned clock like freezegun's `tick=False` and
/// re-reads `RC_FAKE_NOW` on every call, so one test process can replay scenarios pinned at
/// different instants (tests/context.rs).
pub fn utc_now() -> NaiveDateTime {
    if std::env::var("RC_FAKE_NOW_FROZEN").is_ok_and(|v| matches!(v.trim(), "1" | "true"))
        && let Some(at) = pin_from_env()
    {
        return at;
    }
    let (began, pinned) = start();
    match pinned {
        Some(at) => {
            let elapsed = Duration::from_std(began.elapsed()).unwrap_or_else(|_| Duration::zero());
            *at + elapsed
        }
        None => Utc::now().naive_utc(),
    }
}

/// Initialise the pinned clock at startup so "elapsed" counts from process start.
pub fn init() {
    let _ = start();
}

/// A datetime as SQLAlchemy stores it in SQLite: `YYYY-MM-DD HH:MM:SS.ffffff`.
pub fn db_timestamp(at: NaiveDateTime) -> String {
    at.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_carry_microseconds() {
        let at = NaiveDateTime::parse_from_str("2026-06-23 15:53:03", "%Y-%m-%d %H:%M:%S").unwrap_or_default();
        assert_eq!(db_timestamp(at), "2026-06-23 15:53:03.000000");
    }
}
