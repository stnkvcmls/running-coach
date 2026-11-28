//! `app/workout_translator.py`: a plan day or a race pacing plan as the Garmin structured-workout JSON that is
//! uploaded. The complete payload (name, description, estimates, steps) is built: Garmin receives all of it, and the
//! proof compares the uploaded bytes. (`routes/plan/translate.rs` builds only the steps, which is all adherence reads.)

use serde_json::{Map, Value, json};

use super::pyval::round_n;

fn sport_running() -> Value {
    json!({"sportTypeId": 1, "sportTypeKey": "running", "displayOrder": 1})
}

fn step_type(id: i64, key: &str) -> Value {
    json!({"stepTypeId": id, "stepTypeKey": key, "displayOrder": id})
}

fn end_condition(id: i64, key: &str, displayable: bool) -> Value {
    json!({"conditionTypeId": id, "conditionTypeKey": key, "displayOrder": id, "displayable": displayable})
}

/// `_pace_target`: `(fast m/s, slow m/s)` centred on the pace, `tolerance` either side.
fn pace_target(pace_min_km: f64, tolerance: f64) -> (f64, f64) {
    let center = 1000.0 / (pace_min_km * 60.0);
    (round_n(center * (1.0 + tolerance), 4), round_n(center * (1.0 - tolerance), 4))
}

/// `_make_step`.
fn make_step(kind: Value, order: i64, end: Value, end_value: f64, target: Option<(f64, f64)>) -> Value {
    let mut step = Map::new();
    step.insert("type".into(), json!("ExecutableStepDTO"));
    step.insert("stepOrder".into(), json!(order));
    step.insert("stepType".into(), kind);
    step.insert("endCondition".into(), end);
    step.insert("endConditionValue".into(), json!(end_value));
    match target {
        Some((fast, slow)) => {
            step.insert("targetType".into(), json!({"workoutTargetTypeId": 6, "workoutTargetTypeKey": "pace.zone", "displayOrder": 6}));
            step.insert("targetValueOne".into(), json!(fast));
            step.insert("targetValueTwo".into(), json!(slow));
        }
        None => {
            step.insert("targetType".into(), json!({"workoutTargetTypeId": 1, "workoutTargetTypeKey": "no.target", "displayOrder": 1}));
        }
    }
    Value::Object(step)
}

fn by_distance(kind: Value, order: i64, distance_m: f64, target: Option<(f64, f64)>) -> Value {
    make_step(kind, order, end_condition(3, "distance", true), round_n(distance_m, 1), target)
}

fn by_time(kind: Value, order: i64, seconds: i64) -> Value {
    make_step(kind, order, end_condition(2, "time", true), seconds as f64, None)
}

fn target_for(pace: Option<f64>) -> Option<(f64, f64)> {
    pace.filter(|p| *p != 0.0).map(|p| pace_target(p, 0.05))
}

fn build_easy(dist: f64) -> Vec<Value> {
    let wu = 1000.0_f64.min(dist * 0.12);
    let cd = 800.0_f64.min(dist * 0.10);
    let main = (dist - wu - cd).max(dist * 0.78);
    vec![by_distance(step_type(1, "warmup"), 1, wu, None), by_distance(step_type(3, "interval"), 2, main, None), by_distance(step_type(2, "cooldown"), 3, cd, None)]
}

fn build_long(dist: f64) -> Vec<Value> {
    let wu = 1500.0_f64.min(dist * 0.08);
    let cd = 1500.0_f64.min(dist * 0.08);
    let main = (dist - wu - cd).max(dist * 0.84);
    vec![by_distance(step_type(1, "warmup"), 1, wu, None), by_distance(step_type(3, "interval"), 2, main, None), by_distance(step_type(2, "cooldown"), 3, cd, None)]
}

fn build_tempo(dist: f64, pace: Option<f64>) -> Vec<Value> {
    let wu = 2000.0_f64.min(dist * 0.20);
    let cd = 2000.0_f64.min(dist * 0.20);
    let tempo = (dist - wu - cd).max(dist * 0.60);
    vec![
        by_distance(step_type(1, "warmup"), 1, wu, None),
        by_distance(step_type(3, "interval"), 2, tempo, target_for(pace)),
        by_distance(step_type(2, "cooldown"), 3, cd, None),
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
    let children = vec![by_distance(step_type(3, "interval"), 1, rep_m, target_for(pace)), by_time(step_type(5, "rest"), 2, recovery_secs)];
    let repeat = json!({
        "type": "RepeatGroupDTO", "stepOrder": 2, "stepType": step_type(6, "repeat"),
        "endCondition": end_condition(7, "iterations", false), "endConditionValue": reps as f64,
        "numberOfIterations": reps, "smartRepeat": false, "workoutSteps": children,
    });
    vec![by_distance(step_type(1, "warmup"), 1, wu, None), repeat, by_distance(step_type(2, "cooldown"), 3, cd, None)]
}

/// `plan_workout_label`.
pub fn plan_workout_label(workout_type: &str) -> String {
    let w = workout_type.to_lowercase();
    match w.as_str() {
        "easy" => "Easy Run".to_string(),
        "long" => "Long Run".to_string(),
        "tempo" => "Tempo Run".to_string(),
        "interval" => "Intervals".to_string(),
        "strength" => "Strength".to_string(),
        "cross" => "Cross-training".to_string(),
        "" => "Workout".to_string(),
        other => other.split(' ').map(|word| {
            let mut c = word.chars();
            c.next().map_or_else(String::new, |f| f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase())
        }).collect::<Vec<_>>().join(" "),
    }
}

/// The plan-day columns the translator reads.
pub struct PlanDayIn<'a> {
    pub workout_type: &'a str,
    pub target_distance_m: Option<f64>,
    pub target_pace_min_km: Option<f64>,
    pub description: Option<&'a str>,
}

/// `translate_plan_day`: `None` for a day that is not an easy/long/tempo/interval run.
pub fn translate_plan_day(day: &PlanDayIn<'_>, threshold_pace_min_km: Option<f64>) -> Option<Value> {
    let kind = day.workout_type.to_lowercase();
    if !matches!(kind.as_str(), "easy" | "long" | "tempo" | "interval") {
        return None;
    }
    let dist = day.target_distance_m.filter(|d| *d > 0.0).unwrap_or(8000.0);
    let pace = match day.target_pace_min_km {
        Some(p) => Some(p),
        None => threshold_pace_min_km.filter(|t| *t != 0.0).map(|t| t * 1.20),
    };
    let steps = match kind.as_str() {
        "easy" => build_easy(dist),
        "long" => build_long(dist),
        "tempo" => build_tempo(dist, pace),
        _ => build_interval(dist, pace),
    };
    let default_mps = 1000.0 / (5.5 * 60.0);
    let speed = pace.filter(|p| *p != 0.0).map_or(default_mps, |p| 1000.0 / (p * 60.0));
    let est_duration = (dist / speed) as i64;
    let label = plan_workout_label(&kind);
    let mut name = format!("{label} \u{2014} {:.1} km", dist / 1000.0);
    if let Some(desc) = day.description.filter(|d| !d.is_empty()) {
        let head: String = desc.chars().take(60).collect();
        let excerpt = head.split('.').next().unwrap_or("");
        if !excerpt.is_empty() && !name.to_lowercase().contains(&excerpt.to_lowercase()) {
            name = format!("{name} ({excerpt})");
        }
    }
    Some(json!({
        "workoutName": name,
        "description": day.description.unwrap_or(""),
        "sportType": sport_running(),
        "estimatedDurationInSecs": est_duration,
        "estimatedDistanceInMeters": round_n(dist, 1),
        "author": {},
        "workoutSegments": [{"segmentOrder": 1, "sportType": sport_running(), "workoutSteps": steps}],
    }))
}

/// One split of a race pacing plan.
pub struct SplitIn {
    pub split_distance_m: f64,
    pub split_time_sec: f64,
    pub target_pace_min_km: f64,
}

/// CPython 3.12 `sum()` over floats (Neumaier-compensated).
fn py_sum(xs: impl Iterator<Item = f64>) -> f64 {
    let (mut sum, mut c) = (0.0_f64, 0.0_f64);
    for x in xs {
        let t = sum + x;
        if sum.abs() >= x.abs() {
            c += (sum - t) + x;
        } else {
            c += (x - t) + sum;
        }
        sum = t;
    }
    if c != 0.0 && c.is_finite() { sum + c } else { sum }
}

/// `translate_race_pacing`.
pub fn translate_race_pacing(race_name: &str, race_date: &str, splits: &[SplitIn]) -> Value {
    let steps: Vec<Value> = splits
        .iter()
        .enumerate()
        .map(|(i, s)| by_distance(step_type(3, "interval"), i as i64 + 1, s.split_distance_m, Some(pace_target(s.target_pace_min_km, 0.03))))
        .collect();
    let total_dist = py_sum(splits.iter().map(|s| s.split_distance_m));
    let total_time = py_sum(splits.iter().map(|s| s.split_time_sec));
    json!({
        "workoutName": format!("Race Pacing \u{2014} {race_name}"),
        "description": format!("Race day pacing plan for {race_name} on {race_date}"),
        "sportType": sport_running(),
        "estimatedDurationInSecs": total_time.round_ties_even() as i64,
        "estimatedDistanceInMeters": round_n(total_dist, 1),
        "author": {},
        "workoutSegments": [{"segmentOrder": 1, "sportType": sport_running(), "workoutSteps": steps}],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easy_run_payload() {
        let day = PlanDayIn { workout_type: "Easy", target_distance_m: Some(10000.0), target_pace_min_km: None, description: Some("Relaxed. Keep it easy") };
        let doc = translate_plan_day(&day, None).unwrap_or_default();
        assert_eq!(doc["workoutName"], "Easy Run \u{2014} 10.0 km (Relaxed)");
        assert_eq!(doc["estimatedDurationInSecs"], 3300);
        let steps = &doc["workoutSegments"][0]["workoutSteps"];
        assert_eq!(steps[0]["endConditionValue"], json!(1000.0));
        assert_eq!(steps[1]["endConditionValue"], json!(8200.0));
        assert!(translate_plan_day(&PlanDayIn { workout_type: "rest", target_distance_m: None, target_pace_min_km: None, description: None }, None).is_none());
    }

    #[test]
    fn interval_repeat_and_race_pacing() {
        let day = PlanDayIn { workout_type: "interval", target_distance_m: Some(12000.0), target_pace_min_km: Some(4.5), description: None };
        let doc = translate_plan_day(&day, None).unwrap_or_default();
        let repeat = &doc["workoutSegments"][0]["workoutSteps"][1];
        assert_eq!(repeat["numberOfIterations"], 8);
        assert_eq!(repeat["workoutSteps"][1]["endConditionValue"], json!(90.0));
        let race = translate_race_pacing("Park Half", "2026-06-30", &[SplitIn { split_distance_m: 1000.0, split_time_sec: 255.0, target_pace_min_km: 4.25 }]);
        assert_eq!(race["workoutName"], "Race Pacing \u{2014} Park Half");
        assert_eq!(race["estimatedDurationInSecs"], 255);
        assert_eq!(race["workoutSegments"][0]["workoutSteps"][0]["targetValueOne"], json!(round_n(1000.0 / 255.0 * 1.03, 4)));
    }
}
