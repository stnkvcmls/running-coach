//! `app/intensity.py`: weekly time-in-zone aggregation (`aggregate_weekly_intensity`, line 107).

use std::collections::BTreeMap;

use chrono::{Duration, NaiveDate};
use serde_json::{Value, json};
use sqlx::Row;

use super::pyval::{date_iso, dt_param, parse_dt, py_sum, round_to};
use crate::error::ApiError;
use crate::state::AppState;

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

/// `_polarization` (line 98): `(easy, moderate, hard)` percentages for zones 1-5.
fn polarization(zone_secs: &[(i64, f64)]) -> (Value, Value, Value) {
    let values: Vec<f64> = zone_secs.iter().map(|(_, v)| *v).collect();
    let total = py_sum(&values).unwrap_or(0.0);
    if total <= 0.0 {
        return (Value::Null, Value::Null, Value::Null);
    }
    let get = |k: i64| zone_secs.iter().find(|(n, _)| *n == k).map_or(0.0, |(_, v)| *v);
    let easy = get(1) + get(2);
    let moderate = get(3);
    let hard = get(4) + get(5);
    let pct = |x: f64| json!(round_to(100.0 * x / total, 1));
    (pct(easy), pct(moderate), pct(hard))
}

pub async fn aggregate_weekly_intensity(
    state: &AppState,
    days: i64,
    zone_type: &str,
    today: NaiveDate,
    user_id: i64,
) -> Result<Vec<Value>, ApiError> {
    let cutoff = (today - Duration::days(days)).and_hms_opt(0, 0, 0).unwrap_or_default();
    let ref_dt = (today + Duration::days(1)).and_hms_opt(0, 0, 0).unwrap_or_default();
    let column = if zone_type == "hr" { "hr_zones_json" } else { "power_zones_json" };
    let sql = format!(
        "SELECT started_at, {column} AS zones FROM activities WHERE user_id = ? AND started_at >= ? \
         AND started_at < ? AND {column} IS NOT NULL ORDER BY started_at ASC"
    );
    let rows = sqlx::query(&sql)
        .bind(user_id)
        .bind(dt_param(cutoff))
        .bind(dt_param(ref_dt))
        .fetch_all(&state.db)
        .await?;

    let mut weeks: BTreeMap<NaiveDate, Vec<(i64, f64)>> = BTreeMap::new();
    for r in &rows {
        let started: String = r.try_get("started_at")?;
        let zones: String = r.try_get("zones")?;
        let Some(started) = parse_dt(&started) else { continue };
        let act_date = started.date();
        let week_start = act_date - Duration::days(i64::from(chrono::Datelike::weekday(&act_date).num_days_from_monday()));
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
            let (easy, moderate, hard) = polarization(&zone_secs);
            let mut sorted = zone_secs.clone();
            sorted.sort_by_key(|(k, _)| *k);
            let zone_seconds: serde_json::Map<String, Value> =
                sorted.iter().map(|(k, v)| (k.to_string(), json!(round_to(*v, 1)))).collect();
            json!({
                "week_start": date_iso(week_start),
                "zone_seconds": zone_seconds,
                "total_seconds": round_to(total, 1),
                "easy_pct": easy,
                "moderate_pct": moderate,
                "hard_pct": hard,
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zones_keep_valid_entries_in_first_seen_order() {
        let z = r#"[{"zoneNumber":2,"secsInZone":10.5},{"zoneNumber":1,"secsInZone":3},{"zoneNumber":2,"secsInZone":4},
            {"zoneNumber":3,"secsInZone":0},{"zoneNumber":"4","secsInZone":9},{"zoneNumber":5.0,"secsInZone":9},7]"#;
        assert_eq!(parse_garmin_zones(z), vec![(2, 4.0), (1, 3.0)]);
        assert!(parse_garmin_zones("nope").is_empty());
        assert!(parse_garmin_zones("{}").is_empty());
    }

    #[test]
    fn polarization_splits_zones() {
        let (e, m, h) = polarization(&[(1, 50.0), (2, 10.0), (3, 20.0), (5, 20.0)]);
        assert_eq!((e, m, h), (json!(60.0), json!(20.0), json!(20.0)));
        assert_eq!(polarization(&[]).0, Value::Null);
    }
}
