//! Per-user Garmin 429 cooldown (`app/main.py:123-160`). Process state; gates the scheduled loops only.
//! 30 minutes, doubling per consecutive 429 up to 4 hours, cleared by the next successful sync. Python measures
//! with `time.monotonic()`; so does this.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const BASE_SECONDS: u64 = 30 * 60;
const MAX_SECONDS: u64 = 4 * 60 * 60;

#[derive(Default)]
struct State {
    until: HashMap<i64, Instant>,
    step: HashMap<i64, u32>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    let mut guard = STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(guard.get_or_insert_with(State::default))
}

/// `_start_garmin_cooldown`: returns the delay in seconds.
pub fn start(user_id: i64) -> u64 {
    with(|s| {
        let step = s.step.get(&user_id).copied().unwrap_or(0);
        let delay = BASE_SECONDS.saturating_mul(2u64.saturating_pow(step)).min(MAX_SECONDS);
        s.step.insert(user_id, step + 1);
        s.until.insert(user_id, Instant::now() + Duration::from_secs(delay));
        eprintln!("Garmin rate-limited (429) for user {user_id}; pausing scheduled syncs for {} minutes", delay / 60);
        delay
    })
}

/// `_garmin_in_cooldown`.
pub fn in_cooldown(user_id: i64) -> bool {
    with(|s| match s.until.get(&user_id) {
        None => false,
        Some(until) if Instant::now() >= *until => {
            s.until.remove(&user_id);
            false
        }
        Some(_) => true,
    })
}

/// `_clear_garmin_cooldown`.
pub fn clear(user_id: i64) {
    with(|s| {
        s.until.remove(&user_id);
        s.step.remove(&user_id);
    })
}

/// The escalation step (how many consecutive 429s were seen).
pub fn step(user_id: i64) -> u32 {
    with(|s| s.step.get(&user_id).copied().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles_up_to_four_hours_and_clears() {
        let uid = 987_654;
        let delays: Vec<u64> = (0..6).map(|_| start(uid)).collect();
        assert_eq!(delays, [1800, 3600, 7200, 14400, 14400, 14400]);
        assert!(in_cooldown(uid));
        clear(uid);
        assert!(!in_cooldown(uid));
        assert_eq!(step(uid), 0);
        assert_eq!(start(uid), 1800);
        clear(uid);
    }
}
