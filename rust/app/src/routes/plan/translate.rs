//! `translate_plan_day` (`app/workout_translator.py:209`): a plan day as a Garmin structured
//! workout. The adherence score parses this payload back, so only its `workoutSegments` steps are
//! built here (the name, description and duration estimate are not read by anything).

use serde_json::{Value, json};

use super::pyparse::round_n;

fn step_type(id: i64, key: &str) -> Value {
    json!({"stepTypeId": id, "stepTypeKey": key, "displayOrder": id})
}

fn end_condition(id: i64, key: &str, displayable: bool) -> Value {
    json!({"conditionTypeId": id, "conditionTypeKey": key, "displayOrder": id, "displayable": displayable})
}

/// `_pace_target`: the step-level value bounds (fast end in m/s, slow end), 5% either side.
fn pace_bounds(pace_min_km: f64) -> (f64, f64) {
    let center = 1000.0 / (pace_min_km * 60.0);
    (round_n(center * (1.0 + 0.05), 4), round_n(center * (1.0 - 0.05), 4))
}

/// `_make_step`: an `ExecutableStepDTO` with an optional pace-zone target.
fn make_step(kind: Value, order: i64, end: Value, end_value: f64, target: Option<(f64, f64)>) -> Value {
    let (target_type, extra) = match target {
        Some(bounds) => (json!({"workoutTargetTypeId": 6, "workoutTargetTypeKey": "pace.zone", "displayOrder": 6}), Some(bounds)),
        None => (json!({"workoutTargetTypeId": 1, "workoutTargetTypeKey": "no.target", "displayOrder": 1}), None),
    };
    let mut step = json!({
        "type": "ExecutableStepDTO", "stepOrder": order, "stepType": kind,
        "endCondition": end, "endConditionValue": end_value, "targetType": target_type,
    });
    if let (Some((fast, slow)), Some(map)) = (extra, step.as_object_mut()) {
        map.insert("targetValueOne".into(), json!(fast));
        map.insert("targetValueTwo".into(), json!(slow));
    }
    step
}

fn by_distance(kind: Value, order: i64, distance_m: f64, target: Option<(f64, f64)>) -> Value {
    make_step(kind, order, end_condition(3, "distance", true), round_n(distance_m, 1), target)
}

fn by_time(kind: Value, order: i64, seconds: i64) -> Value {
    make_step(kind, order, end_condition(2, "time", true), seconds as f64, None)
}

fn warmup() -> Value {
    step_type(1, "warmup")
}
fn cooldown() -> Value {
    step_type(2, "cooldown")
}
fn interval() -> Value {
    step_type(3, "interval")
}

/// The pace target when a (truthy) pace is known.
fn target_for(pace: Option<f64>) -> Option<(f64, f64)> {
    pace.filter(|p| *p != 0.0).map(pace_bounds)
}

fn build_easy(dist: f64) -> Vec<Value> {
    let wu = 1000.0_f64.min(dist * 0.12);
    let cd = 800.0_f64.min(dist * 0.10);
    let main = (dist - wu - cd).max(dist * 0.78);
    vec![by_distance(warmup(), 1, wu, None), by_distance(interval(), 2, main, None), by_distance(cooldown(), 3, cd, None)]
}

fn build_long(dist: f64) -> Vec<Value> {
    let wu = 1500.0_f64.min(dist * 0.08);
    let cd = 1500.0_f64.min(dist * 0.08);
    let main = (dist - wu - cd).max(dist * 0.84);
    vec![by_distance(warmup(), 1, wu, None), by_distance(interval(), 2, main, None), by_distance(cooldown(), 3, cd, None)]
}

fn build_tempo(dist: f64, pace: Option<f64>) -> Vec<Value> {
    let wu = 2000.0_f64.min(dist * 0.20);
    let cd = 2000.0_f64.min(dist * 0.20);
    let tempo = (dist - wu - cd).max(dist * 0.60);
    vec![
        by_distance(warmup(), 1, wu, None),
        by_distance(interval(), 2, tempo, target_for(pace)),
        by_distance(cooldown(), 3, cd, None),
    ]
}

fn build_interval(dist: f64, pace: Option<f64>) -> Vec<Value> {
    let wu = 2000.0_f64.min(dist * 0.20);
    let cd = 2000.0_f64.min(dist * 0.20);
    let work = (dist - wu - cd).max(dist * 0.60);
    let rep_m = if work <= 4000.0 {
        400.0
    } else if work <= 8000.0 {
        1000.0
    } else {
        1600.0
    };
    let reps = 3.max(8.min((work / rep_m).round_ties_even() as i64));
    let recovery_secs = 60.max((rep_m * 0.09) as i64);
    let children = vec![by_distance(interval(), 1, rep_m, target_for(pace)), by_time(step_type(5, "rest"), 2, recovery_secs)];
    let repeat = json!({
        "type": "RepeatGroupDTO", "stepOrder": 2, "stepType": step_type(6, "repeat"),
        "endCondition": end_condition(7, "iterations", false), "endConditionValue": reps as f64,
        "numberOfIterations": reps, "smartRepeat": false, "workoutSteps": children,
    });
    vec![by_distance(warmup(), 1, wu, None), repeat, by_distance(cooldown(), 3, cd, None)]
}

/// The workout document for a plan day, or `None` for a day that is not an easy/long/tempo/
/// interval run. `threshold_pace_min_km` is the profile's, used 20% slower when the day has no pace.
pub fn translate_plan_day(
    workout_type: &str,
    target_distance_m: Option<f64>,
    target_pace_min_km: Option<f64>,
    threshold_pace_min_km: Option<f64>,
) -> Option<Value> {
    let kind = workout_type.to_lowercase();
    if !matches!(kind.as_str(), "easy" | "long" | "tempo" | "interval") {
        return None;
    }
    let dist = target_distance_m.filter(|d| *d > 0.0).unwrap_or(8000.0);
    let pace = match target_pace_min_km {
        Some(p) => Some(p),
        None => threshold_pace_min_km.filter(|t| *t != 0.0).map(|t| t * 1.20),
    };
    let steps = match kind.as_str() {
        "easy" => build_easy(dist),
        "long" => build_long(dist),
        "tempo" => build_tempo(dist, pace),
        _ => build_interval(dist, pace),
    };
    Some(json!({"workoutSegments": [{"segmentOrder": 1, "workoutSteps": steps}]}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(doc: &Value) -> Vec<Value> {
        doc["workoutSegments"][0]["workoutSteps"].as_array().cloned().unwrap_or_default()
    }

    #[test]
    fn only_run_days_translate() {
        for kind in ["rest", "strength", "cross", "race", ""] {
            assert!(translate_plan_day(kind, Some(8000.0), None, None).is_none(), "{kind}");
        }
        assert!(translate_plan_day("EASY", None, None, None).is_some());
    }

    #[test]
    fn easy_run_splits_into_warmup_main_cooldown() {
        let doc = translate_plan_day("easy", Some(9500.0), Some(5.7), None).unwrap_or_default();
        let s = steps(&doc);
        assert_eq!(s.iter().map(|x| x["endConditionValue"].as_f64().unwrap_or(0.0)).collect::<Vec<_>>(), [1000.0, 7700.0, 800.0]);
        assert_eq!(s[0]["stepType"]["stepTypeKey"], "warmup");
        assert_eq!(s[1]["targetType"]["workoutTargetTypeKey"], "no.target");
    }

    #[test]
    fn tempo_carries_a_pace_zone_with_5_percent_bounds() {
        let doc = translate_plan_day("tempo", Some(12000.0), Some(4.5), None).unwrap_or_default();
        let main = &steps(&doc)[1];
        assert_eq!(main["targetType"]["workoutTargetTypeKey"], "pace.zone");
        assert_eq!((main["targetValueOne"].as_f64(), main["targetValueTwo"].as_f64()), (Some(3.8889), Some(3.5185)));
        // no pace on the day: the profile's threshold pace, 20% slower
        let doc = translate_plan_day("tempo", Some(12000.0), None, Some(4.0)).unwrap_or_default();
        assert_eq!(steps(&doc)[1]["targetValueOne"].as_f64(), Some(pace_bounds(4.8).0));
        assert!(steps(&translate_plan_day("tempo", Some(12000.0), None, None).unwrap_or_default())[1].get("targetValueOne").is_none());
    }

    #[test]
    fn intervals_use_a_repeat_block() {
        // 9000 m: warmup/cooldown 1800, work 5400 -> 1000 m reps, round(5.4) = 5, recovery 90 s
        let doc = translate_plan_day("interval", Some(9000.0), Some(4.9), None).unwrap_or_default();
        let s = steps(&doc);
        assert_eq!(s[1]["numberOfIterations"], 5);
        assert_eq!(s[1]["workoutSteps"][0]["endConditionValue"], 1000.0);
        assert_eq!(s[1]["workoutSteps"][1]["endCondition"]["conditionTypeKey"], "time");
        assert_eq!(s[1]["workoutSteps"][1]["endConditionValue"], 90.0);
        // a long session caps at 8 reps of 1600 m, a short one floors at 3 reps of 400 m
        assert_eq!(steps(&translate_plan_day("interval", Some(30000.0), None, None).unwrap_or_default())[1]["numberOfIterations"], 8);
        assert_eq!(steps(&translate_plan_day("interval", Some(2000.0), None, None).unwrap_or_default())[1]["numberOfIterations"], 3);
    }

    #[test]
    fn missing_distance_defaults_to_8_km() {
        let doc = translate_plan_day("long", Some(0.0), None, None).unwrap_or_default();
        let total: f64 = steps(&doc).iter().map(|x| x["endConditionValue"].as_f64().unwrap_or(0.0)).sum();
        assert_eq!(total, 8000.0); // 640 + 6720 + 640
    }
}
