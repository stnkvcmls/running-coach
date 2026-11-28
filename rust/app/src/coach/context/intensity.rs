//! `app/intensity.py`: weekly time-in-zone aggregation and its prompt block
//! (`aggregate_weekly_intensity` line 107, `format_intensity_context` line 178), HR zones only.
//! The aggregation is a copy of the one in `routes/trends/intensity.rs`, which is tied to `AppState`.

use std::collections::BTreeMap;

use chrono::{Datelike, NaiveDate};
use serde_json::Value;
use sqlx::SqlitePool;

use super::model::{dt, s};
use super::pyfmt::{R, fixed, shift_date};
use super::pyval::{date_iso, dt_param, py_sum, round_to};

/// `_parse_garmin_zones` (line 80): `{zone_number: seconds}` in first-seen order.
fn parse_garmin_zones(zones_json: &str) -> Vec<(i64, f64)> {
    if zones_json.is_empty() {
        return Vec::new();
    }
    let Ok(Value::Array(zones)) = serde_json::from_str::<Value>(zones_json) else {
        return Vec::new();
    };
    let mut result: Vec<(i64, f64)> = Vec::new();
    for z in &zones {
        let Some(z) = z.as_object() else { continue };
        let num = match z.get("zoneNumber") {
            Some(Value::Number(n)) if !n.is_f64() => n.as_i64(),
            Some(Value::Bool(b)) => Some(i64::from(*b)),
            _ => None,
        };
        let secs = match z.get("secsInZone") {
            Some(Value::Number(n)) => n.as_f64(),
            Some(Value::Bool(b)) => Some(f64::from(u8::from(*b))),
            _ => None,
        };
        if let (Some(num), Some(secs)) = (num, secs)
            && secs > 0.0
        {
            match result.iter_mut().find(|(k, _)| *k == num) {
                Some(slot) => slot.1 = secs,
                None => result.push((num, secs)),
            }
        }
    }
    result
}

/// One weekly bucket (`aggregate_weekly_intensity` returns these as dicts).
#[derive(Debug, PartialEq)]
pub struct Week {
    pub week_start: NaiveDate,
    /// `{str(zone): round(seconds, 1)}` sorted by zone number.
    pub zone_seconds: Vec<(i64, f64)>,
    pub total_seconds: f64,
    pub easy_pct: Option<f64>,
    pub moderate_pct: Option<f64>,
    pub hard_pct: Option<f64>,
}

/// `_polarization` (line 98): `(easy, moderate, hard)` percentages for zones 1-5.
fn polarization(zone_secs: &[(i64, f64)]) -> (Option<f64>, Option<f64>, Option<f64>) {
    let values: Vec<f64> = zone_secs.iter().map(|(_, v)| *v).collect();
    let total = py_sum(&values).unwrap_or(0.0);
    if total <= 0.0 {
        return (None, None, None);
    }
    let get = |k: i64| zone_secs.iter().find(|(n, _)| *n == k).map_or(0.0, |(_, v)| *v);
    let easy = get(1) + get(2);
    let moderate = get(3);
    let hard = get(4) + get(5);
    let pct = |x: f64| Some(round_to(100.0 * x / total, 1));
    (pct(easy), pct(moderate), pct(hard))
}

/// `aggregate_weekly_intensity(db, days, zone_type="hr", as_of, user_id)`.
pub async fn aggregate_weekly_intensity(db: &SqlitePool, days: i64, as_of: NaiveDate, user_id: i64) -> R<Vec<Week>> {
    let cutoff = shift_date(as_of, -days)?.and_hms_opt(0, 0, 0).unwrap_or_default();
    let ref_dt = shift_date(as_of, 1)?.and_hms_opt(0, 0, 0).unwrap_or_default();
    let rows = sqlx::query(
        "SELECT started_at, hr_zones_json FROM activities WHERE user_id = ? AND started_at >= ? \
         AND started_at < ? AND hr_zones_json IS NOT NULL ORDER BY started_at ASC",
    )
    .bind(user_id)
    .bind(dt_param(cutoff))
    .bind(dt_param(ref_dt))
    .fetch_all(db)
    .await?;

    let mut weeks: BTreeMap<NaiveDate, Vec<(i64, f64)>> = BTreeMap::new();
    for r in &rows {
        let Some(started) = dt(r, "started_at")? else { continue };
        let zones = s(r, "hr_zones_json")?.unwrap_or_default();
        let act_date = started.date();
        let week_start = shift_date(act_date, -i64::from(act_date.weekday().num_days_from_monday()))?;
        let zone_secs = parse_garmin_zones(&zones);
        if zone_secs.is_empty() {
            continue;
        }
        let bucket = weeks.entry(week_start).or_default();
        for (z, secs) in zone_secs {
            match bucket.iter_mut().find(|(k, _)| *k == z) {
                Some(slot) => slot.1 += secs,
                None => bucket.push((z, 0.0 + secs)),
            }
        }
    }

    Ok(weeks
        .into_iter()
        .map(|(week_start, zone_secs)| {
            let values: Vec<f64> = zone_secs.iter().map(|(_, v)| *v).collect();
            let total = py_sum(&values).unwrap_or(0.0);
            let (easy_pct, moderate_pct, hard_pct) = polarization(&zone_secs);
            let mut sorted = zone_secs.clone();
            sorted.sort_by_key(|(k, _)| *k);
            Week {
                week_start,
                zone_seconds: sorted.iter().map(|(k, v)| (*k, round_to(*v, 1))).collect(),
                total_seconds: round_to(total, 1),
                easy_pct,
                moderate_pct,
                hard_pct,
            }
        })
        .collect())
}

/// `format_intensity_context(weeks, zone_type="hr")` (line 178): the last 4 weeks.
pub fn format_intensity_context(weeks: &[Week]) -> String {
    if weeks.is_empty() {
        return String::new();
    }
    let recent = &weeks[weeks.len().saturating_sub(4)..];
    let mut lines = vec![format!(
        "## Intensity Distribution (HR zones, last {} weeks)",
        recent.len()
    )];
    for w in recent {
        let total_min = w.total_seconds / 60.0;
        let zone_parts: Vec<String> = w
            .zone_seconds
            .iter()
            .filter(|(_, v)| *v > 0.0)
            .map(|(k, v)| format!("Z{k}: {}m", fixed(v / 60.0, 0)))
            .collect();
        let polar = match (w.easy_pct, w.moderate_pct, w.hard_pct) {
            (Some(e), Some(m), Some(h)) => {
                format!(" | Easy:{}% Mod:{}% Hard:{}%", fixed(e, 0), fixed(m, 0), fixed(h, 0))
            }
            _ => String::new(),
        };
        lines.push(format!(
            "- Week of {}: {}min total ({}){polar}",
            date_iso(w.week_start),
            fixed(total_min, 0),
            zone_parts.join(", ")
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zones_keep_valid_entries_in_first_seen_order() {
        let z = parse_garmin_zones(
            r#"[{"zoneNumber":2,"secsInZone":60},{"zoneNumber":1,"secsInZone":30.5},{"zoneNumber":2,"secsInZone":90},
                {"zoneNumber":1.0,"secsInZone":5},{"zoneNumber":3,"secsInZone":0},"x",{"zoneNumber":4}]"#,
        );
        assert_eq!(z, [(2, 90.0), (1, 30.5)]);
        assert!(parse_garmin_zones("").is_empty() && parse_garmin_zones("{}").is_empty());
    }

    #[test]
    fn polarization_splits_zones() {
        let (e, m, h) = polarization(&[(1, 50.0), (2, 30.0), (3, 10.0), (5, 10.0)]);
        assert_eq!((e, m, h), (Some(80.0), Some(10.0), Some(10.0)));
        assert_eq!(polarization(&[]), (None, None, None));
    }

    #[test]
    fn block_shows_the_last_four_weeks() {
        let week = |day: u32, secs: f64| Week {
            week_start: NaiveDate::from_ymd_opt(2026, 6, day).unwrap_or_default(),
            zone_seconds: vec![(1, secs), (2, 0.04), (4, 600.0)],
            total_seconds: secs + 600.04,
            easy_pct: Some(61.5),
            moderate_pct: Some(0.0),
            hard_pct: Some(38.5),
        };
        let weeks: Vec<Week> = (1..=6).map(|d| week(d, 1800.0)).collect();
        let text = format_intensity_context(&weeks);
        assert!(text.starts_with("## Intensity Distribution (HR zones, last 4 weeks)\n- Week of 2026-06-03: 40min total (Z1: 30m, Z2: 0m, Z4: 10m) | Easy:62% Mod:0% Hard:38%"));
        assert_eq!(text.lines().count(), 5);
        assert_eq!(format_intensity_context(&[]), "");
    }
}
