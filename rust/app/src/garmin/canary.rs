//! The Garmin API schema-drift canary (`app/garmin_sync.py:340-428`): process state, like the Python module global.
//! Which fields each payload must carry; a sync records the latest check per source and `GET /health-detail` and
//! the canary alarm read it back.

use std::sync::Mutex;

use chrono::Timelike;
use serde_json::Value;

use crate::clock;

pub const ACTIVITY_SUMMARY: &[&str] = &[
    "activityId",
    "activityType",
    "activityName",
    "startTimeLocal",
    "duration",
    "distance",
    "averageHR",
    "maxHR",
    "calories",
    "elevationGain",
];
pub const DAILY_STATS: &[&str] =
    &["totalSteps", "totalKilocalories", "restingHeartRate", "moderateIntensityMinutes", "vigorousIntensityMinutes"];
pub const SLEEP_DATA: &[&str] = &["dailySleepDTO"];
pub const HRV_DATA: &[&str] = &["hrvSummary"];
pub const ACTIVITY_STREAM: &[&str] = &["metricDescriptors", "activityDetailMetrics"];
pub const CALENDAR_RESPONSE: &[&str] = &["calendarItems"];

#[derive(Clone, Debug, PartialEq)]
pub struct CanaryEntry {
    pub source: String,
    pub ok: bool,
    pub present: Vec<String>,
    pub missing: Vec<String>,
    pub checked_at: String,
}

/// Insertion-ordered, like a dict: a re-check keeps the source's first position.
static STATUS: Mutex<Vec<CanaryEntry>> = Mutex::new(Vec::new());

/// `datetime.now(timezone.utc).isoformat()`.
pub fn now_iso() -> String {
    let at = clock::utc_now();
    let base = at.format("%Y-%m-%dT%H:%M:%S").to_string();
    let micros = at.nanosecond() / 1000;
    if micros == 0 { format!("{base}+00:00") } else { format!("{base}.{micros:06}+00:00") }
}

/// `get_canary_status()`.
pub fn get_canary_status() -> Vec<CanaryEntry> {
    STATUS.lock().map(|s| s.clone()).unwrap_or_default()
}

/// Test helper: forget every check.
pub fn reset() {
    if let Ok(mut s) = STATUS.lock() {
        s.clear();
    }
}

fn record(entry: CanaryEntry) {
    if let Ok(mut all) = STATUS.lock() {
        match all.iter_mut().find(|e| e.source == entry.source) {
            Some(slot) => *slot = entry,
            None => all.push(entry),
        }
    }
}

/// `check_payload_fields`: whether `payload` carries every field of `contract`; records the result.
pub fn check_payload_fields(payload: &Value, contract: &[&str], source: &str) -> bool {
    let Some(map) = payload.as_object() else {
        record(CanaryEntry {
            source: source.to_string(),
            ok: false,
            present: vec![],
            missing: contract.iter().map(|s| (*s).to_string()).collect(),
            checked_at: now_iso(),
        });
        return false;
    };
    let present: Vec<String> = contract.iter().filter(|f| map.contains_key(**f)).map(|s| (*s).to_string()).collect();
    let missing: Vec<String> = contract.iter().filter(|f| !map.contains_key(**f)).map(|s| (*s).to_string()).collect();
    let ok = missing.is_empty();
    record(CanaryEntry { source: source.to_string(), ok, present, missing, checked_at: now_iso() });
    ok
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn records_missing_fields_and_keeps_first_position() {
        // global state is shared with parallel tests: look at this test's own sources only
        assert!(!check_payload_fields(&json!({"hrvSummary": {}}), SLEEP_DATA, "sleep_data"));
        assert!(check_payload_fields(&json!({"hrvSummary": {}}), HRV_DATA, "hrv_data"));
        assert!(check_payload_fields(&json!({"dailySleepDTO": {}}), SLEEP_DATA, "sleep_data"));
        let status: Vec<CanaryEntry> = get_canary_status().into_iter().filter(|e| e.source == "sleep_data" || e.source == "hrv_data").collect();
        assert_eq!(status.iter().map(|e| e.source.as_str()).collect::<Vec<_>>(), ["sleep_data", "hrv_data"]);
        assert!(status[0].ok && status[0].missing.is_empty());
        assert!(!check_payload_fields(&json!([1]), HRV_DATA, "hrv_data"));
        assert_eq!(get_canary_status().iter().find(|e| e.source == "hrv_data").map(|e| e.missing.clone()), Some(vec!["hrvSummary".to_string()]));
    }
}
