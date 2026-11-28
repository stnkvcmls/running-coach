//! `_format_activity_context` and the zone classifiers (context.py:65-289).

use serde_json::Value;
use sqlx::SqlitePool;

use super::model::{Activity, MetricZone, ZoneConfig, truthy_f};
use super::pyfmt::{Fail, Num, R, divmod, fixed, int_of, int_text, py_err, py_str, swallow, title, truthy};
use super::{records, weather};

/// The metric zones grouped by `metric_key`, in first-seen key order (`_load_zones`).
pub type ZonesByMetric = Vec<(String, Vec<MetricZone>)>;

/// `zones_by_metric.get(key, [])`.
fn zones_for<'a>(zones: &'a ZonesByMetric, key: &str) -> &'a [MetricZone] {
    zones.iter().find(|(k, _)| k == key).map_or(&[], |(_, v)| v.as_slice())
}

fn zone_text(zone: &MetricZone) -> String {
    let label = title(&zone.zone_name.replace('_', " "));
    format!(" ({label} zone, {} percentile)", zone.percentile_label)
}

/// `_classify_metric` (context.py:65): the percentile zone a value falls in, as ` (Label zone, N percentile)`.
pub fn classify_metric(value: f64, zones: &[MetricZone]) -> String {
    for zone in zones {
        let above_min = zone.min_value.is_none_or(|m| value >= m);
        let below_max = zone.max_value.is_none_or(|m| value < m);
        if above_min && below_max {
            return zone_text(zone);
        }
    }
    // Check unbounded max zones
    for zone in zones {
        if zone.max_value.is_none() {
            let above_min = zone.min_value.is_none_or(|m| value >= m);
            if above_min {
                return zone_text(zone);
            }
        }
    }
    String::new()
}

/// `_classify_by_zones` (context.py:83): ` (Zone N: Name)` against threshold-anchored configs.
fn classify_by_zones(value: f64, configs: &[ZoneConfig], threshold: Option<f64>) -> String {
    let Some(threshold) = threshold.filter(|t| *t != 0.0 && *t > 0.0) else {
        return String::new();
    };
    if configs.is_empty() {
        return String::new();
    }
    let mut sorted: Vec<&ZoneConfig> = configs.iter().collect();
    sorted.sort_by_key(|c| c.zone_number);
    for cfg in sorted {
        let above_min = cfg.min_pct.is_none_or(|p| value >= threshold * p / 100.0);
        let below_max = cfg.max_pct.is_none_or(|p| value < threshold * p / 100.0);
        if above_min && below_max {
            return format!(" (Zone {}: {})", cfg.zone_number, cfg.zone_name);
        }
    }
    String::new()
}

/// `f"{p_min}:{p_sec:02d}"` of `int(pace)` / `int((pace - p_min) * 60)`.
pub fn pace_text(pace_min_km: f64) -> R<String> {
    let p_min = int_text(pace_min_km)?;
    // `pace - p_min` subtracts the exactly representable integer part
    let p_sec = int_of((pace_min_km - pace_min_km.trunc()) * 60.0)?;
    Ok(format!("{p_min}:{p_sec:02}"))
}

/// `{int(x // 60)}`.
fn whole_minutes(secs: f64) -> R<String> {
    int_text(divmod(secs, 60.0).0)
}

/// The inputs `_format_activity_context` takes besides the activity.
pub struct Zones<'a> {
    pub by_metric: Option<&'a ZonesByMetric>,
    pub hr: &'a [ZoneConfig],
    pub pace: &'a [ZoneConfig],
    pub threshold_hr: Option<i64>,
    pub threshold_pace: Option<f64>,
}

/// `json.loads` plus the `except (JSONDecodeError, TypeError)` of the callers: `None` when invalid.
fn loads(text: &str) -> Option<Value> {
    serde_json::from_str(text).ok()
}

/// `z.get(key, default)` for an element that must be a dict (`AttributeError` otherwise).
fn zget<'a>(z: &'a Value, key: &str) -> R<Option<&'a Value>> {
    match z {
        Value::Object(m) => Ok(m.get(key)),
        other => py_err(format!(
            "AttributeError: '{}' object has no attribute 'get'",
            super::pyfmt::type_name(other)
        )),
    }
}

/// The `PZ` / `Z` zone parts: `Ok(None)` is a swallowed `TypeError`, `Err` an uncaught exception.
fn zone_parts(zones: &[Value], prefix: &str, min_of_secs: bool) -> R<Option<Vec<String>>> {
    let mut parts = Vec::new();
    for z in zones {
        let secs = zget(z, "secsInZone")?;
        // `z.get("secsInZone", 0) > 0`: a missing key counts as 0, a non-number is a TypeError.
        let n = match secs {
            None => Num::Int(0),
            Some(v) => match Num::of(v) {
                Some(n) => n,
                None => return Ok(None),
            },
        };
        if !n.positive() {
            continue;
        }
        let zone_num = zget(z, "zoneNumber")?.map_or_else(|| "?".to_string(), py_str);
        let minutes = n.floordiv(60);
        let shown = if min_of_secs {
            minutes.int_text()?
        } else {
            minutes.to_string()
        };
        parts.push(format!("{prefix}{zone_num}: {shown}m"));
    }
    Ok(Some(parts))
}

/// `_format_activity_context` (context.py:95). `db` is `None` when the original passes `db=None`.
pub async fn format_activity_context(a: &Activity, zones: &Zones<'_>, db: Option<&SqlitePool>) -> R<String> {
    let mut parts: Vec<String> = Vec::new();
    parts.push(format!(
        "**{}** ({})",
        a.name.as_deref().unwrap_or("None"),
        a.activity_type.as_deref().unwrap_or("None")
    ));
    parts.push(format!(
        "Date: {}",
        a.started_at
            .map_or_else(|| "unknown".to_string(), |d| d.format("%Y-%m-%d %H:%M").to_string())
    ));
    // The cadence/GCT/vertical-oscillation classifiers are only consulted when zones_by_metric is non-empty.
    let metric_zones = zones.by_metric.filter(|z| !z.is_empty());
    let metric_zone_str = |value: f64, key: &str| -> String {
        metric_zones.map_or_else(String::new, |z| classify_metric(value, zones_for(z, key)))
    };

    if let Some(d) = truthy_f(a.distance_m) {
        parts.push(format!("Distance: {} km", fixed(d / 1000.0, 2)));
    }
    if let Some(d) = truthy_f(a.duration_sec) {
        let mins = whole_minutes(d)?;
        let secs = int_of(divmod(d, 60.0).1)?;
        parts.push(format!("Duration: {mins}:{secs:02}"));
    }
    if let Some(pace) = truthy_f(a.avg_pace_min_km) {
        let zone_str = classify_by_zones(pace, zones.pace, zones.threshold_pace);
        parts.push(format!("Avg Pace: {} /km{zone_str}", pace_text(pace)?));
    }
    if let Some(hr) = a.avg_hr.filter(|h| *h != 0) {
        let zone_str = classify_by_zones(hr as f64, zones.hr, zones.threshold_hr.map(|t| t as f64));
        parts.push(format!("Avg HR: {hr} bpm{zone_str}"));
    }
    if let Some(hr) = a.max_hr.filter(|h| *h != 0) {
        parts.push(format!("Max HR: {hr} bpm"));
    }
    if let Some(c) = truthy_f(a.avg_cadence) {
        parts.push(format!("Cadence: {} spm{}", fixed(c, 0), metric_zone_str(c, "cadence")));
    }
    if let Some(s) = truthy_f(a.avg_stride) {
        parts.push(format!("Stride: {} m", fixed(s, 2)));
    }
    if let Some(gain) = truthy_f(a.elevation_gain) {
        let loss = truthy_f(a.elevation_loss).unwrap_or(0.0);
        parts.push(format!("Elevation: +{}m / -{}m", fixed(gain, 0), fixed(loss, 0)));
    }
    if let Some(v) = truthy_f(a.training_effect_aerobic) {
        parts.push(format!("Aerobic TE: {}", fixed(v, 1)));
    }
    if let Some(v) = truthy_f(a.training_effect_anaerobic) {
        parts.push(format!("Anaerobic TE: {}", fixed(v, 1)));
    }
    if let Some(v) = truthy_f(a.vo2max) {
        parts.push(format!("VO2max: {}", fixed(v, 1)));
    }
    if let Some(v) = truthy_f(a.calories) {
        parts.push(format!("Calories: {}", fixed(v, 0)));
    }

    // Running dynamics
    if let Some(v) = truthy_f(a.avg_ground_contact_time) {
        parts.push(format!(
            "Ground Contact Time: {} ms{}",
            fixed(v, 0),
            metric_zone_str(v, "gct")
        ));
    }
    if let Some(v) = truthy_f(a.avg_vertical_oscillation) {
        parts.push(format!(
            "Vertical Oscillation: {} cm{}",
            fixed(v, 1),
            metric_zone_str(v, "vert_osc")
        ));
    }
    if let Some(v) = truthy_f(a.avg_vertical_ratio) {
        parts.push(format!(
            "Vertical Ratio: {}%{}",
            fixed(v, 1),
            metric_zone_str(v, "vert_ratio")
        ));
    }

    // Power metrics
    if let Some(v) = truthy_f(a.normalized_power) {
        parts.push(format!("Normalized Power: {} W", fixed(v, 0)));
    }
    if let Some(v) = truthy_f(a.training_stress_score) {
        parts.push(format!("TSS: {}", fixed(v, 1)));
    }
    if let Some(v) = truthy_f(a.intensity_factor) {
        parts.push(format!("Intensity Factor: {}", fixed(v, 2)));
    }

    // Respiration
    if let Some(v) = truthy_f(a.avg_respiration_rate) {
        parts.push(format!("Avg Respiration: {} br/min", fixed(v, 1)));
    }
    if let Some(v) = truthy_f(a.max_respiration_rate) {
        parts.push(format!("Max Respiration: {} br/min", fixed(v, 1)));
    }

    // Speed
    if let Some(v) = truthy_f(a.avg_speed) {
        parts.push(format!("Avg Speed: {} km/h", fixed(v * 3.6, 1)));
    }
    if let Some(v) = truthy_f(a.max_speed) {
        parts.push(format!("Max Speed: {} km/h", fixed(v * 3.6, 1)));
    }

    // Additional HR & elevation
    if let Some(v) = a.min_hr.filter(|h| *h != 0) {
        parts.push(format!("Min HR: {v} bpm"));
    }
    if let (Some(max_e), Some(min_e)) = (a.max_elevation, a.min_elevation) {
        parts.push(format!("Elevation Range: {}m - {}m", fixed(min_e, 0), fixed(max_e, 0)));
    }
    if let Some(v) = truthy_f(a.max_cadence) {
        parts.push(format!("Max Cadence: {} spm", fixed(v, 0)));
    }
    match (truthy_f(a.run_time_sec), truthy_f(a.walk_time_sec)) {
        (Some(run), Some(walk)) => {
            parts.push(format!(
                "Run/Walk: {}min run / {}min walk",
                whole_minutes(run)?,
                whole_minutes(walk)?
            ));
        }
        (Some(run), None) => parts.push(format!("Run Time: {}min", whole_minutes(run)?)),
        _ => {}
    }
    if let Some(text) = a.power_zones_json.as_deref().filter(|t| !t.is_empty())
        && let Some(Value::Array(pz)) = loads(text)
        && let Some(zone_parts) = zone_parts(&pz, "PZ", true)?
        && !zone_parts.is_empty()
    {
        parts.push(format!("Power Zones: {}", zone_parts.join(", ")));
    }

    // Aerobic coupling metrics
    if let Some(d) = a.decoupling_pct {
        let coupling = if d < 3.0 {
            "excellent aerobic durability"
        } else if d < 5.0 {
            "good aerobic durability"
        } else if d < 8.0 {
            "moderate cardiac drift"
        } else {
            "significant cardiac drift"
        };
        parts.push(format!("Aerobic Decoupling: {}% \u{2014} {coupling}", fixed(d, 1)));
    }
    if let Some(e) = a.efficiency_factor {
        // Convert m/s per bpm to a more readable format (multiply by 1000 -> mm/s per bpm)
        parts.push(format!("Efficiency Factor: {} mm/s/bpm", fixed(e * 1000.0, 2)));
    }

    // Add lap data if available
    if let Some(text) = a.laps_json.as_deref().filter(|t| !t.is_empty()) {
        match loads(text) {
            Some(Value::Object(_)) => parts.push("(Detailed lap/metric data available)".to_string()),
            Some(Value::Array(laps)) => parts.push(format!("Laps: {}", laps.len())),
            _ => {}
        }
    }

    // Add HR zones
    if let Some(text) = a.hr_zones_json.as_deref().filter(|t| !t.is_empty())
        && let Some(Value::Array(zs)) = loads(text)
        && let Some(zone_strs) = zone_parts(&zs, "Z", false)?
        && !zone_strs.is_empty()
    {
        parts.push(format!("HR Zones: {}", zone_strs.join(", ")));
    }

    // Add splits
    if let Some(text) = a.splits_json.as_deref().filter(|t| !t.is_empty()) {
        match loads(text) {
            Some(Value::Array(splits)) if !splits.is_empty() => {
                parts.push(format!("Splits: {} segments", splits.len()));
            }
            Some(Value::Object(m)) => {
                if let Some(details) = split_details(m.get("lapDTOs"))?
                    && !details.is_empty()
                {
                    parts.push(format!("Split details:\n  {}", details.join("\n  ")));
                }
            }
            _ => {}
        }
    }

    // Weather-adjusted pace
    if let Some(text) = a.weather_json.as_deref().filter(|t| !t.is_empty()) {
        let parsed = weather::parse_weather(text);
        if let Some(info) = swallow(weather::weather_pace_info(parsed.as_ref(), a.avg_pace_min_km))
            .map_err(Fail::Sql)?
            .flatten()
        {
            parts.push(format!("Weather: {}", info.description));
        }
    }

    // Personal records set by this activity (app.records)
    if let Some(db) = db.filter(|_| a.id != 0) {
        let user_id = a.user_id.filter(|u| *u != 0).unwrap_or(1);
        if let Some(pr_context) =
            swallow(records::format_activity_pr_context(db, a.id, user_id).await).map_err(Fail::Sql)?
            && !pr_context.is_empty()
        {
            parts.push(pr_context);
        }
    }

    Ok(parts.join("\n"))
}

/// The `lapDTOs` branch of the splits block. `Ok(None)` is a swallowed `TypeError`; `Err` an
/// uncaught exception (`AttributeError` on a lap that is not a dict).
fn split_details(lap_list: Option<&Value>) -> R<Option<Vec<String>>> {
    // `splits.get("lapDTOs", [])`, then `if lap_list:`.
    let Some(lap_list) = lap_list.filter(|v| truthy(v)) else {
        return Ok(Some(Vec::new()));
    };
    let laps: Vec<&Value> = match lap_list {
        Value::Array(a) => a.iter().take(10).collect(),
        // `"text"[:10]` iterates characters, whose `.get` is an AttributeError.
        Value::String(_) => return py_err("AttributeError: 'str' object has no attribute 'get'"),
        // a non-empty dict is indexed with a slice, which Python 3.12 reports as a KeyError (not caught)
        Value::Object(_) => return py_err("KeyError: slice(None, 10, None)"),
        // slicing a number is a TypeError, which the original swallows
        _ => return Ok(None),
    };
    let mut details = Vec::new();
    for lap in laps {
        let dist = zget(lap, "distance")?.map_or(Some(Num::Int(0)), Num::of);
        let dur = zget(lap, "duration")?.map_or(Some(Num::Int(0)), Num::of);
        // `dist > 0 and dur > 0`: a non-number raises TypeError (swallowed); `dur` is only compared
        // when `dist > 0` held.
        let Some(dist) = dist else { return Ok(None) };
        if !dist.positive() {
            continue;
        }
        let Some(dur) = dur else { return Ok(None) };
        if !dur.positive() {
            continue;
        }
        let (dist, dur) = (dist.as_f64(), dur.as_f64());
        let pace = (dur / 60.0) / (dist / 1000.0);
        let p_min = int_of(pace)?;
        let p_sec = int_of((pace - p_min as f64) * 60.0)?;
        let hr = zget(lap, "averageHR")?.map_or_else(String::new, py_str);
        details.push(format!("{}km @ {p_min}:{p_sec:02}/km HR:{hr}", fixed(dist / 1000.0, 1)));
    }
    Ok(Some(details))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone(name: &str, label: &str, lo: Option<f64>, hi: Option<f64>) -> MetricZone {
        MetricZone {
            metric_key: "cadence".into(),
            zone_name: name.into(),
            percentile_label: label.into(),
            min_value: lo,
            max_value: hi,
        }
    }

    #[test]
    fn metric_zones_pick_the_first_match_then_unbounded() {
        let zones = [
            zone("excellent", ">95%", Some(185.0), None),
            zone("above_avg", "70-95%", Some(174.0), Some(185.0)),
            zone("average", "30-69%", Some(163.0), Some(173.0)),
            zone("poor", "<5%", None, Some(151.0)),
        ];
        assert_eq!(classify_metric(180.0, &zones), " (Above Avg zone, 70-95% percentile)");
        assert_eq!(classify_metric(190.0, &zones), " (Excellent zone, >95% percentile)");
        // 173.5 falls in the gap between 173 and 174: the unbounded-max fallback finds nothing below 185
        assert_eq!(classify_metric(173.5, &zones), "");
        assert_eq!(classify_metric(100.0, &zones), " (Poor zone, <5% percentile)");
        assert_eq!(classify_metric(1.0, &[]), "");
    }

    #[test]
    fn threshold_zones_need_a_positive_threshold() {
        let cfgs = [
            ZoneConfig {
                zone_type: "hr".into(),
                zone_number: 2,
                zone_name: "Aerobic".into(),
                min_pct: Some(81.0),
                max_pct: Some(90.0),
            },
            ZoneConfig {
                zone_type: "hr".into(),
                zone_number: 1,
                zone_name: "Recovery".into(),
                min_pct: None,
                max_pct: Some(81.0),
            },
        ];
        assert_eq!(classify_by_zones(150.0, &cfgs, Some(170.0)), " (Zone 2: Aerobic)");
        assert_eq!(classify_by_zones(100.0, &cfgs, Some(170.0)), " (Zone 1: Recovery)");
        assert_eq!(classify_by_zones(150.0, &cfgs, None), "");
        assert_eq!(classify_by_zones(150.0, &cfgs, Some(0.0)), "");
        assert_eq!(classify_by_zones(200.0, &cfgs, Some(170.0)), "");
    }

    #[test]
    fn pace_truncates_seconds() {
        assert_eq!(pace_text(5.5).ok().as_deref(), Some("5:30"));
        assert_eq!(pace_text(4.999).ok().as_deref(), Some("4:59"));
        assert!(pace_text(f64::NAN).is_err());
    }

    #[test]
    fn zone_minutes_keep_python_int_or_float_type() {
        let zs: Vec<Value> = serde_json::from_str(r#"[{"zoneNumber":1,"secsInZone":270.5},{"zoneNumber":2,"secsInZone":600},{"zoneNumber":3,"secsInZone":0},{"secsInZone":61}]"#)
            .unwrap_or_default();
        assert_eq!(
            zone_parts(&zs, "Z", false)
                .ok()
                .flatten()
                .map(|p| p.join(", "))
                .as_deref(),
            Some("Z1: 4.0m, Z2: 10m, Z?: 1m")
        );
        assert_eq!(
            zone_parts(&zs, "PZ", true)
                .ok()
                .flatten()
                .map(|p| p.join(", "))
                .as_deref(),
            Some("PZ1: 4m, PZ2: 10m, PZ?: 1m")
        );
        let bad: Vec<Value> = serde_json::from_str(r#"[{"secsInZone":"x"}]"#).unwrap_or_default();
        assert!(zone_parts(&bad, "Z", false).is_ok_and(|p| p.is_none()));
        let not_dict: Vec<Value> = serde_json::from_str("[1]").unwrap_or_default();
        assert!(zone_parts(&not_dict, "Z", false).is_err());
    }

    #[test]
    fn split_details_follow_the_lap_rules() {
        let v: Value = serde_json::from_str(
            r#"[{"distance":1000,"duration":300,"averageHR":150},{"distance":0,"duration":5},{"distance":1500.5,"duration":480}]"#,
        )
        .unwrap_or_default();
        let got = split_details(Some(&v)).ok().flatten().unwrap_or_default();
        assert_eq!(got, ["1.0km @ 5:00/km HR:150", "1.5km @ 5:19/km HR:"]);
        let none_dist: Value = serde_json::from_str(r#"[{"distance":null}]"#).unwrap_or_default();
        assert!(split_details(Some(&none_dist)).is_ok_and(|d| d.is_none()));
        assert!(split_details(Some(&Value::String("ab".into()))).is_err());
        assert!(split_details(Some(&serde_json::json!({"a": 1}))).is_err());
        assert!(split_details(Some(&serde_json::json!(5))).is_ok_and(|d| d.is_none()));
        assert!(split_details(None).is_ok_and(|d| d.is_some_and(|d| d.is_empty())));
    }
}
