//! Garmin JSON -> row values (`app/garmin_sync.py`: `_extract_activity_fields`, `_parse_garmin_ts`,
//! `_daily_summary_fields`, the calendar parsing and merge rules). No I/O.
//!
//! Python types are reproduced where they decide the outcome: a payload of the wrong type fails with the same
//! kind of exception (`TypeError`, `AttributeError`) at the same place, which the callers' `try/except` structure
//! then turns into the same partial result.

use chrono::{Datelike, NaiveDate, NaiveDateTime};
use serde_json::{Map, Value, json};

use super::canary::{self, ACTIVITY_SUMMARY, CALENDAR_RESPONSE};
use super::pyval::{self, db_dt, dget, num, or_chain, or_default, py_str, strptime, strptime_date, truthy};
use super::{Fault, Res};
use crate::routes::activities::pyval::dumps_py;

/// The payloads `_fetch_activity_details` collected (`None` where the endpoint failed).
#[derive(Default, Clone)]
pub struct Details {
    pub activity_summary: Option<Value>,
    pub splits: Option<Value>,
    pub hr_zones: Option<Value>,
    pub weather: Option<Value>,
    pub typed_splits: Option<Value>,
}

/// `_parse_garmin_ts`: `None` for anything that is not one of the three formats.
pub fn parse_garmin_ts(v: &Value) -> Option<NaiveDateTime> {
    if !truthy(v) {
        return None;
    }
    let s = v.as_str()?;
    ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S.%f", "%Y-%m-%dT%H:%M:%S"].iter().find_map(|f| strptime(s, f))
}

/// The activity columns `_extract_activity_fields` builds, in its order (`started_at` as the stored text).
pub fn extract_activity_fields(summary: &Value, details: &Details) -> Res<Vec<(&'static str, Value)>> {
    canary::check_payload_fields(summary, ACTIVITY_SUMMARY, "activity_summary");
    let get = |k: &str| dget(summary, k).cloned();
    let activity_id = get("activityId")?;
    let duration = get("duration")?;
    let distance = get("distance")?;

    let avg_pace = if truthy(&distance) && truthy(&duration) {
        // `distance > 0` raises TypeError for a string; a list/dict is truthy and also unorderable.
        let d = num(&distance, "'>' not supported between instances")?;
        if d > 0.0 {
            let dur = num(&duration, "unsupported operand type(s) for /")?;
            json!((dur / 60.0) / (d / 1000.0))
        } else {
            Value::Null
        }
    } else {
        Value::Null
    };

    // `summary.get("activityType", {}).get("typeKey", "unknown")`
    let activity_type = if pyval::has_key(summary, "activityType") {
        let at = dget(summary, "activityType")?;
        if pyval::has_key(at, "typeKey") { dget(at, "typeKey")?.clone() } else { dget(at, "typeKey").map(|_| json!("unknown"))? }
    } else {
        json!("unknown")
    };
    let name = if pyval::has_key(summary, "activityName") { get("activityName")? } else { json!("") };
    let started_at = match parse_garmin_ts(&get("startTimeLocal")?) {
        Some(at) => Value::String(db_dt(at)),
        None => Value::Null,
    };
    let avg_stride = match get("avgStrideLength")? {
        Value::Null => Value::Null,
        v => json!(num(&v, "unsupported operand type(s) for /: 'str' and 'int'")? / 100.0),
    };

    let mut fields: Vec<(&'static str, Value)> = vec![
        ("garmin_id", activity_id),
        ("activity_type", activity_type),
        ("name", name),
        ("started_at", started_at),
        ("duration_sec", duration),
        ("distance_m", distance),
        ("avg_hr", get("averageHR")?),
        ("max_hr", get("maxHR")?),
        ("avg_pace_min_km", avg_pace),
        ("calories", get("calories")?),
        ("elevation_gain", get("elevationGain")?),
        ("elevation_loss", get("elevationLoss")?),
        ("avg_cadence", get("averageRunningCadenceInStepsPerMinute")?),
        ("avg_stride", avg_stride),
        ("training_effect_aerobic", get("aerobicTrainingEffect")?),
        ("training_effect_anaerobic", get("anaerobicTrainingEffect")?),
        ("vo2max", get("vO2MaxValue")?),
        ("avg_power", get("avgPower")?),
    ];

    // Prefer the detailed summary, fall back to the list item for the extra fields.
    let src = match &details.activity_summary {
        Some(a) if truthy(a) => a,
        _ => summary,
    };
    let from = |k: &str| dget(src, k).cloned();
    fields.extend([
        ("avg_ground_contact_time", from("avgGroundContactTime")?),
        ("avg_vertical_oscillation", from("avgVerticalOscillation")?),
        ("avg_vertical_ratio", from("avgVerticalRatio")?),
        ("normalized_power", from("normPower")?),
        ("training_stress_score", from("trainingStressScore")?),
        ("intensity_factor", from("intensityFactor")?),
        ("avg_respiration_rate", from("avgRespirationRate")?),
        ("max_respiration_rate", from("maxRespirationRate")?),
        ("avg_speed", from("averageSpeed")?),
        ("max_speed", from("maxSpeed")?),
        ("min_hr", from("minHR")?),
        ("max_elevation", from("maxElevation")?),
        ("min_elevation", from("minElevation")?),
        ("max_cadence", from("maxRunningCadenceInStepsPerMinute")?),
    ]);
    Ok(fields)
}

/// Run and walk seconds from typed splits (`_store_activity`): `(run, walk)` as the columns store them.
pub fn run_walk_seconds(typed: &Value) -> Res<(Value, Value)> {
    let Value::Array(items) = typed else { return Ok((Value::Null, Value::Null)) };
    let (mut run, mut walk) = (0.0_f64, 0.0_f64);
    for s in items {
        let st = dget(s, "splitType")?;
        let split_type = if truthy(st) {
            match st {
                Value::String(t) => t.to_uppercase(),
                other => return Err(Fault::py("AttributeError", format!("'{}' object has no attribute 'upper'", pyval::type_name(other)))),
            }
        } else {
            String::new()
        };
        let d = dget(s, "totalElapsedDuration")?;
        let dur = if truthy(d) { num(d, "unsupported operand type(s) for +=")? } else { 0.0 };
        if split_type.contains("RUNNING") {
            run += dur;
        } else if split_type.contains("WALKING") || split_type.contains("WALK") {
            walk += dur;
        }
    }
    Ok((if run > 0.0 { json!(run) } else { Value::Null }, if walk > 0.0 { json!(walk) } else { Value::Null }))
}

/// `json.dumps(v)` of a payload (default separators).
pub fn dumps(v: &Value) -> String {
    dumps_py(v)
}

/// `json.dumps(v) if v else None`.
pub fn dumps_if_truthy(v: Option<&Value>) -> Value {
    match v {
        Some(x) if truthy(x) => Value::String(dumps(x)),
        _ => Value::Null,
    }
}

/// `_hrv_baseline_range`: Garmin's balanced range, `None` for anything missing or non-numeric.
pub fn hrv_baseline_range(hrv_summary: &Value) -> (Value, Value) {
    let ms = |v: Option<&Value>| match v {
        Some(Value::Number(n)) => match n.as_f64() {
            Some(f) if f.is_finite() => json!(f),
            _ => Value::Null,
        },
        _ => Value::Null,
    };
    match hrv_summary.get("baseline") {
        Some(b @ Value::Object(_)) => (ms(b.get("balancedLow")), ms(b.get("balancedUpper"))),
        _ => (Value::Null, Value::Null),
    }
}

// ---- calendar ---------------------------------------------------------------------------------------------------

/// `_parse_calendar_date`.
pub fn parse_calendar_date(v: &Value) -> Option<NaiveDate> {
    match v {
        Value::Number(_) | Value::Bool(_) => {
            let ms = num(v, "date").ok()?;
            let secs = (ms / 1000.0).floor();
            if !secs.is_finite() || secs.abs() > 253_402_300_799.0 {
                return None;
            }
            chrono::DateTime::from_timestamp(secs as i64, 0).map(|d| d.date_naive()).filter(|d| (1..=9999).contains(&d.year()))
        }
        Value::String(s) => {
            for fmt in ["%Y-%m-%d", "%Y-%m-%dT%H:%M:%S.%f", "%Y-%m-%dT%H:%M:%S"] {
                let width = fmt.replace('%', "X").chars().count();
                let head: String = s.chars().take(width).collect();
                if let Some(d) = strptime_date(&head, fmt) {
                    return Some(d);
                }
            }
            let head: String = s.chars().take(10).collect();
            strptime_date(&head, "%Y-%m-%d")
        }
        _ => None,
    }
}

/// `_parse_race_priority`.
pub fn parse_race_priority(raw: &Value) -> Option<String> {
    match raw {
        Value::Null => None,
        Value::Bool(b) => ["", "A"].get(usize::from(*b)).filter(|s| !s.is_empty()).map(|s| (*s).to_string()),
        Value::Number(n) if !n.is_f64() => match n.as_i64() {
            Some(1) => Some("A".into()),
            Some(2) => Some("B".into()),
            Some(3) => Some("C".into()),
            _ => None,
        },
        Value::String(s) => {
            let upper = s.trim().to_uppercase();
            if ["A", "B", "C"].contains(&upper.as_str()) {
                return Some(upper);
            }
            let mapped = match upper.as_str() {
                "PRIMARY" | "GOAL" => Some("A"),
                "SECONDARY" | "SUPPORTING" => Some("B"),
                "TERTIARY" | "FUN" => Some("C"),
                _ => None,
            };
            match mapped {
                Some(m) => Some(m.to_string()),
                None => upper.chars().next().map(|c| c.to_string()),
            }
        }
        _ => None,
    }
}

/// `_race_distance_label`.
pub fn race_distance_label(distance_m: &Value) -> Res<Value> {
    if !truthy(distance_m) {
        return Ok(Value::Null);
    }
    let d = num(distance_m, "unsupported operand type(s) for -")?;
    for (threshold, label) in [(5000.0, "5K"), (10000.0, "10K"), (21097.5, "Half Marathon"), (42195.0, "Marathon")] {
        if (d - threshold).abs() < 500.0 {
            return Ok(json!(label));
        }
    }
    Ok(json!(format!("{:.1}km", d / 1000.0)))
}

/// `x.lower()` of `(x or "")`.
fn lower_of(v: &Value) -> Res<String> {
    if !truthy(v) {
        return Ok(String::new());
    }
    match v {
        Value::String(s) => Ok(s.to_lowercase()),
        other => Err(Fault::py("AttributeError", format!("'{}' object has no attribute 'lower'", pyval::type_name(other)))),
    }
}

/// `int(raw / 1000) if raw > 86400 else int(raw)` for a truthy numeric `raw`.
fn goal_seconds(raw: &Value) -> Res<i64> {
    let x = num(raw, "goal")?;
    Ok(pyval::int_trunc(if x > 86400.0 { x / 1000.0 } else { x }))
}

/// One calendar event as the dict `_parse_calendar_response` builds (insertion-ordered).
pub type Event = Map<String, Value>;

/// `_parse_calendar_response`.
pub fn parse_calendar_response(data: &Value) -> Res<Vec<Event>> {
    canary::check_payload_fields(data, CALENDAR_RESPONSE, "calendar_response");
    let empty = json!([]);
    let items = pyval::dget_or_empty(data, "calendarItems", &empty)?;
    let items: &[Value] = match items {
        Value::Array(a) => a,
        Value::Null => return Err(Fault::py("TypeError", "'NoneType' object is not iterable")),
        other if truthy(other) => return Err(Fault::py("AttributeError", "calendar items are not a list of dicts")),
        _ => &[],
    };
    let mut events = Vec::new();
    for item in items {
        let item_type = lower_of(dget(item, "itemType")?)?;
        let date_raw = or_chain(&[dget(item, "date")?, dget(item, "startDate")?, dget(item, "startTimestampLocal")?]);
        let Some(event_date) = parse_calendar_date(date_raw) else { continue };
        if !["race", "event", "workout"].contains(&item_type.as_str()) {
            continue;
        }
        let iso = event_date.format("%Y-%m-%d").to_string();
        let raw_json = Value::String(dumps(item));
        let mut evt = Event::new();
        if item_type == "race" || item_type == "event" {
            let event_id = or_default(&[dget(item, "eventId")?, dget(item, "id")?], json!(""));
            let mut distance_m = or_chain(&[dget(item, "distance")?, dget(item, "raceDistance")?]).clone();
            let completion = dget(item, "completionTarget")?;
            let completion = if truthy(completion) { completion.clone() } else { json!({}) };
            let ct_value = dget(&completion, "value")?.clone();
            let ct_unit = lower_of(dget(&completion, "unit")?)?;
            if !truthy(&distance_m) && truthy(&ct_value) && ["meter", "meters", "m"].contains(&ct_unit.as_str()) {
                distance_m = json!(match &ct_value {
                    Value::String(s) => s.trim().parse::<f64>().map_err(|_| Fault::py("ValueError", format!("could not convert string to float: '{s}'")))?,
                    other => num(other, "float()")?,
                });
            }
            let distance_label = race_distance_label(&distance_m)?;

            let mut goal_raw = or_chain(&[dget(item, "goalTimeInSeconds")?, dget(item, "raceGoalTime")?, dget(item, "duration")?]).clone();
            if !truthy(&goal_raw)
                && truthy(&ct_value)
                && ["second", "seconds", "s", "millisecond", "milliseconds", "ms"].contains(&ct_unit.as_str())
            {
                goal_raw = ct_value.clone();
            }
            let goal_time_sec = if truthy(&goal_raw) && pyval::is_number(&goal_raw) { json!(goal_seconds(&goal_raw)?) } else { Value::Null };

            let mut priority_raw = or_chain(&[dget(item, "priority")?, dget(item, "racePriority")?, dget(item, "eventPriority")?]).clone();
            if priority_raw.is_null() {
                match dget(item, "primaryEvent")? {
                    Value::Bool(true) => priority_raw = json!("PRIMARY"),
                    Value::Bool(false) => priority_raw = json!("SECONDARY"),
                    _ => {}
                }
            }
            let mut priority = parse_race_priority(&priority_raw);
            if priority.is_none() && dget(item, "primaryEvent")? == &Value::Bool(true) {
                priority = Some("A".into());
            }
            evt.insert("garmin_id".into(), json!(format!("race_{}_{iso}", py_str(&event_id))));
            evt.insert("event_type".into(), json!("race"));
            evt.insert("date".into(), json!(iso));
            evt.insert("title".into(), or_default(&[dget(item, "title")?, dget(item, "eventName")?], json!("Race")));
            evt.insert("distance_m".into(), distance_m);
            evt.insert("distance_label".into(), distance_label);
            evt.insert("goal_time_sec".into(), goal_time_sec);
            evt.insert("priority".into(), priority.map_or(Value::Null, Value::String));
            evt.insert("workout_type".into(), Value::Null);
            evt.insert("workout_description".into(), Value::Null);
            evt.insert("raw_json".into(), raw_json);
        } else {
            let workout_id = or_default(&[dget(item, "workoutId")?, dget(item, "id")?], json!(""));
            let workout_type = or_chain(&[dget(item, "workoutType")?, dget(item, "sportType")?]).clone();
            let mut description = dget(item, "workoutDescription")?.clone();
            if !truthy(&description) {
                description = json!("");
                let steps = or_default(&[dget(item, "workoutSteps")?, dget(item, "steps")?], json!([]));
                if let Value::Array(steps) = &steps {
                    let mut parts = Vec::new();
                    for s in steps {
                        let step_name = or_default(&[dget(s, "stepName")?, dget(s, "type")?], json!(""));
                        let duration = or_default(&[dget(s, "endConditionValue")?], json!(""));
                        if truthy(&step_name) {
                            parts.push(if truthy(&duration) { format!("{}: {}", py_str(&step_name), py_str(&duration)) } else { py_str(&step_name) });
                        }
                    }
                    description = json!(parts.join(" \u{2192} "));
                }
            }
            evt.insert("garmin_id".into(), json!(format!("workout_{}_{iso}", py_str(&workout_id))));
            evt.insert("event_type".into(), json!("workout"));
            evt.insert("date".into(), json!(iso));
            evt.insert("title".into(), or_default(&[dget(item, "title")?, dget(item, "workoutName")?], json!("Workout")));
            evt.insert("distance_m".into(), dget(item, "distance")?.clone());
            evt.insert("distance_label".into(), Value::Null);
            evt.insert("goal_time_sec".into(), Value::Null);
            evt.insert("priority".into(), Value::Null);
            evt.insert("workout_type".into(), workout_type);
            evt.insert("workout_description".into(), if truthy(&description) { description } else { Value::Null });
            evt.insert("raw_json".into(), raw_json);
        }
        events.push(evt);
    }
    Ok(events)
}

/// `_extract_goal_time_from_details`.
pub fn extract_goal_time(detail: &Value) -> Res<Option<i64>> {
    let customization = dget(detail, "eventCustomization")?;
    let customization = if truthy(customization) { customization.clone() } else { json!({}) };
    let custom_goal = dget(&customization, "customGoal")?;
    let custom_goal = if truthy(custom_goal) { custom_goal.clone() } else { json!({}) };
    let cg_val = dget(&custom_goal, "value")?;
    let cg_unit = lower_of(&or_default(&[dget(&custom_goal, "unitType")?, dget(&custom_goal, "unit")?], json!("")))?;
    if truthy(cg_val) && pyval::is_number(cg_val) && cg_unit == "time" {
        return Ok(Some(pyval::int_trunc(num(cg_val, "goal")?)));
    }
    for field in ["goalTimeInSeconds", "raceGoalTime", "goalTime", "targetTime"] {
        let val = dget(detail, field)?;
        if truthy(val) && pyval::is_number(val) {
            return Ok(Some(goal_seconds(val)?));
        }
    }
    Ok(None)
}

const ENRICHED_MARKERS: [&str; 3] = ["workoutSteps", "workoutSegments", "_eventDetail"];

/// `_raw_is_enriched`.
pub fn raw_is_enriched(raw_json: Option<&str>) -> bool {
    let Some(text) = raw_json.filter(|t| !t.is_empty()) else { return false };
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(o)) => ENRICHED_MARKERS.iter().any(|k| o.get(*k).is_some_and(truthy)),
        _ => false,
    }
}

/// `_merge_calendar_event`: the `(column, value)` updates for a stored event; a `None` never replaces a stored
/// value and an un-enriched `raw_json` never replaces an enriched one. `stored` is the existing row's columns.
pub fn merge_updates(stored: &Map<String, Value>, evt: &Event) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for (key, value) in evt {
        if key == "garmin_id" {
            continue;
        }
        if value.is_null() && stored.get(key).is_some_and(|s| !s.is_null()) {
            continue;
        }
        if key == "raw_json" {
            let new_text = value.as_str();
            if !raw_is_enriched(new_text) && raw_is_enriched(stored.get("raw_json").and_then(Value::as_str)) {
                continue;
            }
        }
        out.push((key.clone(), value.clone()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_parse_like_python() {
        let d = |v: Value| parse_calendar_date(&v).map(|d| d.to_string());
        assert_eq!(d(json!("2026-06-28")).as_deref(), Some("2026-06-28"));
        assert_eq!(d(json!("2026-06-28T09:00:00.0")).as_deref(), Some("2026-06-28"));
        assert_eq!(d(json!(1_782_000_000_000_i64)).as_deref(), Some("2026-06-21"));
        assert_eq!(d(json!("garbage")), None);
        assert_eq!(d(json!(null)), None);
        assert_eq!(d(json!([1])), None);
    }

    #[test]
    fn priorities_and_labels() {
        assert_eq!(parse_race_priority(&json!(2)).as_deref(), Some("B"));
        assert_eq!(parse_race_priority(&json!(true)).as_deref(), Some("A"));
        assert_eq!(parse_race_priority(&json!(false)), None);
        assert_eq!(parse_race_priority(&json!(" primary ")).as_deref(), Some("A"));
        assert_eq!(parse_race_priority(&json!("fun")).as_deref(), Some("C"));
        assert_eq!(parse_race_priority(&json!("zebra")).as_deref(), Some("Z"));
        assert_eq!(parse_race_priority(&json!(1.5)), None);
        assert_eq!(race_distance_label(&json!(42195)).ok(), Some(json!("Marathon")));
        assert_eq!(race_distance_label(&json!(9800)).ok(), Some(json!("10K")));
        assert_eq!(race_distance_label(&json!(7000)).ok(), Some(json!("7.0km")));
        assert_eq!(race_distance_label(&json!(0)).ok(), Some(Value::Null));
    }

    #[test]
    fn calendar_items() {
        let data = json!({"calendarItems": [
            {"itemType": "race", "date": "2026-09-27", "eventId": 1001, "title": "Berlin", "distance": 42195, "primaryEvent": true},
            {"itemType": "workout", "date": "2026-06-15", "workoutId": 5, "workoutSteps": [{"stepName": "Warm", "endConditionValue": 600}]},
            {"itemType": "sleep", "date": "2026-06-10"}, {"itemType": "race", "date": "nope"}]});
        let events = parse_calendar_response(&data).unwrap_or_default();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["garmin_id"], json!("race_1001_2026-09-27"));
        assert_eq!(events[0]["priority"], json!("A"));
        assert_eq!(events[1]["garmin_id"], json!("workout_5_2026-06-15"));
        assert_eq!(events[1]["workout_description"], json!("Warm: 600"));
        assert!(parse_calendar_response(&json!([1])).is_err());
    }

    #[test]
    fn merge_keeps_stored_values() {
        let stored: Map<String, Value> = json!({"goal_time_sec": 5400, "raw_json": "{\"workoutSteps\": [1]}", "title": "Old"})
            .as_object()
            .cloned()
            .unwrap_or_default();
        let evt: Event = json!({"garmin_id": "x", "goal_time_sec": null, "raw_json": "{\"a\": 1}", "title": "New"})
            .as_object()
            .cloned()
            .unwrap_or_default();
        assert_eq!(merge_updates(&stored, &evt), vec![("title".to_string(), json!("New"))]);
    }

    #[test]
    fn activity_fields_follow_the_original() {
        let summary = json!({"activityId": 7, "activityType": {"typeKey": "running"}, "activityName": "Run", "startTimeLocal": "2026-06-10 07:00:00",
            "duration": 3600, "distance": 10000, "avgStrideLength": 120});
        let f = extract_activity_fields(&summary, &Details::default()).unwrap_or_default();
        let get = |k: &str| f.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
        assert_eq!(get("avg_pace_min_km"), Some(json!(6.0)));
        assert_eq!(get("avg_stride"), Some(json!(1.2)));
        assert_eq!(get("started_at"), Some(json!("2026-06-10 07:00:00.000000")));
        assert!(extract_activity_fields(&json!({"distance": "10", "duration": 5}), &Details::default()).is_err());
        assert!(extract_activity_fields(&json!([1]), &Details::default()).is_err());
        let _ = NaiveDate::from_ymd_opt(2026, 1, 1);
    }
}
