//! The workout adherence score for a matched plan day: `parse_workout_steps` and
//! `compute_adherence` of `app/adherence.py`, reduced to what the training-plan response shows
//! (`adherence_score`). Display-only strings that never feed the score are not built.
//!
//! Every place where Python would raise (a step that is not a dict, a value `float()` or `int()`
//! rejects, a non-string description) is an `Err(())`, which the route answers with a bare 500
//! like the original (no handler there catches it).

use serde_json::{Map, Value};

use super::pyparse::{first_truthy, py_float, py_number, py_sum, round_n, truthy};

#[derive(Clone, Debug, Default)]
pub struct Step {
    pub step_type: String,
    pub end_condition: Option<&'static str>,
    pub end_condition_value: Option<f64>,
    pub target_type: Option<&'static str>,
    pub target_display: Option<String>,
    pub activity_type: &'static str,
    pub repeat_count: Option<i64>,
    pub steps: Option<Vec<Step>>,
}

type Res<T> = Result<T, ()>;

/// `_garmin_str` (adherence.py:44).
fn garmin_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Object(map) => {
            for (k, v) in map {
                if k.ends_with("Key")
                    && let Value::String(s) = v
                {
                    return s.clone();
                }
            }
            map.values().find_map(|v| v.as_str().map(str::to_string)).unwrap_or_default()
        }
        _ => String::new(),
    }
}

/// `_format_pace` (adherence.py:36), `m:ss/km`.
fn format_pace(meters_per_sec: f64) -> String {
    if meters_per_sec <= 0.0 {
        return String::new();
    }
    let total = (1000.0 / meters_per_sec).round_ties_even() as i64;
    format!("{}:{:02}/km", total.div_euclid(60), total.rem_euclid(60))
}

/// Python `int(x)` succeeding, as a number (`None` where it raises).
fn py_int_value(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
        Value::Bool(b) => Some(i64::from(*b)),
        Value::String(s) => {
            let t = s.trim();
            let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
            (!digits.is_empty() && !digits.starts_with('_') && !digits.ends_with('_') && !digits.contains("__")
                && digits.chars().all(|c| c.is_ascii_digit() || c == '_'))
            .then(|| t.replace('_', "").parse().ok())
            .flatten()
        }
        _ => None,
    }
}

/// `_parse_step_target` (adherence.py:57): (target_type, display). Only a pace display is ever
/// read back, so zone labels are kept short.
fn parse_step_target(step: &Map<String, Value>) -> Res<(&'static str, Option<String>)> {
    let get = |k: &str| step.get(k).unwrap_or(&Value::Null);
    let raw = garmin_str(first_truthy(&[get("targetType"), get("type"), &Value::String(String::new())]));
    let lower = raw.to_lowercase().replace('.', "_");
    if lower.contains("pace") || lower.contains("speed") {
        let val1 = first_truthy(&[get("targetValueOne"), get("targetValue")]);
        let val2 = get("targetValueTwo");
        if let Some(v1) = py_number(val1).filter(|v| truthy(val1) && *v > 0.0) {
            let pace1 = format_pace(v1);
            if let Some(v2) = py_number(val2).filter(|v| truthy(val2) && *v > 0.0 && *v != v1) {
                let pace2 = format_pace(v2);
                return Ok(("pace", Some(if v2 > v1 { format!("{pace2} - {pace1}") } else { format!("{pace1} - {pace2}") })));
            }
            return Ok(("pace", Some(pace1)));
        }
        let zone = first_truthy(&[get("targetValueOne"), get("zoneNumber")]);
        return Ok(("pace", truthy(zone).then(|| "Pace Zone".to_string())));
    }
    if lower.contains("heart") {
        let zone = first_truthy(&[get("zoneNumber"), get("targetValueOne")]);
        if truthy(zone) {
            py_int_value(zone).ok_or(())?;
        }
        return Ok(("heart_rate", truthy(zone).then(|| "HR Zone".to_string())));
    }
    Ok(("open", None))
}

/// `_parse_single_step` (adherence.py:89).
fn parse_single_step(step: &Value) -> Res<Step> {
    let step = step.as_object().ok_or(())?;
    let get = |k: &str| step.get(k).unwrap_or(&Value::Null);
    let raw = garmin_str(first_truthy(&[get("stepType"), get("type"), &Value::String("interval".into())])).to_lowercase();
    let step_type = match raw.as_str() {
        "warmup" | "warm_up" | "warm up" => "warmup".to_string(),
        "cooldown" | "cool_down" | "cool down" => "cooldown".to_string(),
        "interval" | "active" | "other" => "interval".to_string(),
        "rest" | "recovery" | "recover" => "rest".to_string(),
        "repeat" => "repeat".to_string(),
        other => other.to_string(),
    };

    let condition = garmin_str(first_truthy(&[get("endCondition"), get("conditionType"), &Value::String(String::new())]))
        .to_lowercase()
        .replace('.', "_");
    let end_value = first_truthy(&[get("endConditionValue"), get("conditionValue")]);
    let value_f = if truthy(end_value) { Some(py_float(end_value).ok_or(())?) } else { None };
    let end_condition = if condition.contains("distance") && truthy(end_value) {
        Some("distance")
    } else if condition.contains("time") && truthy(end_value) {
        Some("time")
    } else if condition.contains("lap") {
        Some("lap_button")
    } else {
        None
    };

    let (target_type, target_display) = parse_step_target(step)?;
    // `description: str | None`: any other truthy value fails validation.
    let description = first_truthy(&[get("description"), get("stepDescription")]);
    if truthy(description) && !description.is_string() {
        return Err(());
    }

    let (mut repeat_count, mut nested) = (None, None);
    if step_type == "repeat" {
        let raw_count = first_truthy(&[get("repeatCount"), get("numberOfIterations")]);
        repeat_count = if truthy(raw_count) {
            Some(py_int_value(raw_count).ok_or(())?)
        } else if raw_count.is_null() || raw_count == &Value::Bool(false) || py_number(raw_count) == Some(0.0) {
            None
        } else {
            return Err(()); // "" / [] / {} are not valid for `int | None`
        };
        let empty = Value::Array(vec![]);
        let children = first_truthy(&[get("workoutSteps"), get("steps"), &empty]);
        if let Value::Array(list) = children
            && !list.is_empty()
        {
            nested = Some(list.iter().map(parse_single_step).collect::<Res<Vec<_>>>()?);
        }
    }
    Ok(Step {
        activity_type: if step_type == "rest" { "rest" } else { "run" },
        step_type,
        end_condition,
        end_condition_value: value_f,
        target_type: Some(target_type),
        target_display,
        repeat_count,
        steps: nested,
    })
}

/// `parse_workout_steps` (adherence.py:148) for a decoded document. Not an object: `data.get`
/// raises in Python.
pub fn parse_workout_steps(data: &Value) -> Res<Vec<Step>> {
    let data = data.as_object().ok_or(())?;
    let get = |k: &str| data.get(k).unwrap_or(&Value::Null);
    let mut steps_raw = first_truthy(&[get("workoutSteps"), get("steps"), &Value::Array(vec![])]).clone();
    if !truthy(&steps_raw) {
        let empty = Value::Array(vec![]);
        let segments = first_truthy(&[get("workoutSegments"), &empty]);
        let mut collected = Vec::new();
        match segments {
            Value::Array(list) => {
                for seg in list {
                    if let Value::Object(seg) = seg {
                        let sg = |k: &str| seg.get(k).unwrap_or(&Value::Null);
                        if let Value::Array(inner) = first_truthy(&[sg("workoutSteps"), sg("steps"), &Value::Array(vec![])]) {
                            collected.extend(inner.iter().cloned());
                        }
                    }
                }
            }
            Value::Object(_) | Value::String(_) => {} // iterating keys/characters: never dicts
            _ => return Err(()),                       // not iterable
        }
        steps_raw = Value::Array(collected);
    }
    let Value::Array(list) = steps_raw else { return Ok(vec![]) };
    list.iter().filter(|s| s.is_object()).map(parse_single_step).collect()
}

/// `_flatten_steps`: repeat blocks expanded `repeat_count` times.
fn flatten(steps: &[Step]) -> Vec<Step> {
    let mut flat = Vec::new();
    for step in steps {
        match (&step.steps, step.repeat_count) {
            (Some(children), Some(n)) if step.step_type == "repeat" && n != 0 && !children.is_empty() => {
                for _ in 0..n.max(0) {
                    flat.extend(flatten(children));
                }
            }
            _ => flat.push(step.clone()),
        }
    }
    flat
}

/// `_parse_single_pace`: `m:ss` to seconds.
fn parse_single_pace(text: &str) -> Option<f64> {
    let parts: Vec<&str> = text.split(':').collect();
    if parts.len() != 2 {
        return None;
    }
    let minutes: i64 = parts[0].trim().parse().ok()?;
    let seconds: i64 = parts[1].trim().parse().ok()?;
    Some((minutes * 60 + seconds) as f64)
}

/// `_parse_pace_display`: `4:30/km` or `4:25 - 4:35/km` to seconds per km.
fn parse_pace_display(display: &str) -> Option<f64> {
    if display.is_empty() || !display.contains("/km") {
        return None;
    }
    let text = display.replace("/km", "");
    let text = text.trim();
    if text.contains(" - ") {
        let valid: Vec<f64> = text.split(" - ").filter_map(|p| parse_single_pace(p.trim())).collect();
        return (!valid.is_empty()).then(|| py_sum(valid.iter().copied()) / valid.len() as f64);
    }
    parse_single_pace(text)
}

/// `_step_distance_m`: a distance step's value, or a time step's value at `pace` (s/km).
fn step_distance_m(step: &Step, pace_sec_per_km: Option<f64>) -> Option<f64> {
    let value = step.end_condition_value.filter(|v| *v != 0.0)?;
    match step.end_condition {
        Some("distance") => Some(value),
        Some("time") => pace_sec_per_km.filter(|p| *p != 0.0).map(|p| value / p * 1000.0),
        _ => None,
    }
}

#[derive(Clone, Debug)]
struct Lap {
    distance: f64,
    duration: Option<f64>,
    intensity: String,
    is_rest: bool,
}

/// `str(x or "").upper()` for an `intensityType`.
fn intensity_of(value: &Value) -> String {
    match value {
        v if !truthy(v) => String::new(),
        Value::String(s) => s.to_uppercase(),
        other => other.to_string().to_uppercase(),
    }
}

/// The laps of a `splits_json` document: (distance, raw duration or 0, intensity) per lap with
/// a positive numeric distance. `None` when there is no `lapDTOs` list.
/// One lap of a `lapDTOs` list: distance, duration (0 when unusable), intensity, usable duration.
type RawLap = (f64, f64, String, Option<f64>);

fn lap_dtos(splits_json: Option<&str>) -> Option<Vec<RawLap>> {
    let text = splits_json.filter(|t| !t.is_empty())?;
    let data: Value = serde_json::from_str(text).ok()?;
    let laps = data.as_object()?.get("lapDTOs")?.as_array()?;
    let mut out = Vec::new();
    for lap in laps {
        let Some(lap) = lap.as_object() else { continue };
        let get = |k: &str| lap.get(k).unwrap_or(&Value::Null);
        let Some(distance) = py_number(get("distance")).filter(|d| *d > 0.0) else { continue };
        let raw = first_truthy(&[get("duration"), get("movingDuration"), get("elapsedDuration")]);
        let duration = py_number(raw).filter(|d| *d > 0.0);
        out.push((distance, duration.unwrap_or(0.0), intensity_of(get("intensityType")), duration));
    }
    Some(out)
}

const REST: [&str; 2] = ["REST", "RECOVERY"];
const EASY: [&str; 4] = ["WARMUP", "WARM_UP", "COOLDOWN", "COOL_DOWN"];

/// `_actual_from_splits` (adherence.py:253): (running distance, rest distance, work pace s/km).
fn actual_from_splits(
    splits_json: Option<&str>,
    distance_m: Option<f64>,
    avg_pace_min_km: Option<f64>,
) -> (Option<f64>, Option<f64>, Option<f64>) {
    let (mut running, mut rest, mut work_dist, mut work_dur, mut run_dist, mut run_dur) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let mut saw_lap = false;
    for (dist, dur, intensity, _) in lap_dtos(splits_json).unwrap_or_default() {
        saw_lap = true;
        if REST.contains(&intensity.as_str()) {
            rest += dist;
            continue;
        }
        running += dist;
        run_dist += dist;
        run_dur += dur;
        if !EASY.contains(&intensity.as_str()) {
            work_dist += dist;
            work_dur += dur;
        }
    }
    if !saw_lap {
        return (distance_m, None, avg_pace_min_km.filter(|p| *p != 0.0).map(|p| p * 60.0));
    }
    let pace = if work_dist > 0.0 && work_dur > 0.0 {
        Some(work_dur / (work_dist / 1000.0))
    } else if run_dist > 0.0 && run_dur > 0.0 {
        Some(run_dur / (run_dist / 1000.0))
    } else {
        None
    };
    (Some(running).filter(|v| *v != 0.0), Some(rest).filter(|v| *v != 0.0), pace)
}

/// `_ordered_laps` (adherence.py:336).
fn ordered_laps(splits_json: Option<&str>) -> Vec<Lap> {
    lap_dtos(splits_json)
        .unwrap_or_default()
        .into_iter()
        .map(|(distance, _, intensity, duration)| Lap {
            distance,
            duration,
            is_rest: REST.contains(&intensity.as_str()),
            intensity,
        })
        .collect()
}

fn step_channel(step: &Step) -> usize {
    match step.step_type.as_str() {
        "warmup" => 0,
        "cooldown" => 3,
        _ if step.activity_type == "rest" || step.step_type == "rest" => 2,
        _ => 1,
    }
}

fn lap_channel(lap: &Lap) -> usize {
    if lap.intensity.contains("WARM") {
        0
    } else if lap.intensity.contains("COOL") {
        3
    } else if lap.is_rest {
        2
    } else {
        1
    }
}

struct Row {
    step_type: String,
    planned_distance_m: Option<f64>,
    matched: bool,
    interval_score: Option<f64>,
}

/// `_consume_channel_laps`: (distance, pace) of the laps taken for one planned step, and the
/// next cursor.
fn consume(laps: &[&Lap], start: usize, planned: Option<f64>) -> (f64, Option<f64>, usize) {
    let mut total_dist = laps[start].distance;
    let mut total_dur = laps[start].duration.unwrap_or(0.0);
    let mut end = start + 1;
    if let Some(planned) = planned {
        let threshold = planned * 0.85;
        while end < laps.len() && total_dist < threshold {
            total_dist += laps[end].distance;
            total_dur += laps[end].duration.unwrap_or(0.0);
            end += 1;
        }
    }
    let pace = (total_dur != 0.0 && total_dist != 0.0).then(|| total_dur / (total_dist / 1000.0));
    (total_dist, pace, end)
}

/// `_align_intervals` (adherence.py:446): `Err` where Python divides by a zero planned distance.
fn align_intervals(flat: &[Step], laps: &[Lap]) -> Res<Vec<Row>> {
    let structured = flat.iter().filter(|s| matches!(s.step_type.as_str(), "interval" | "rest")).count() >= 2;
    if !structured || laps.is_empty() {
        return Ok(vec![]);
    }
    let mut queues: [Vec<&Lap>; 4] = Default::default();
    for lap in laps {
        queues[lap_channel(lap)].push(lap);
    }
    let mut cursor = [0usize; 4];
    let mut rows = Vec::new();
    for step in flat {
        let own_pace = match (step.target_type, &step.target_display) {
            (Some("pace"), Some(d)) if !d.is_empty() => parse_pace_display(d),
            _ => None,
        };
        let planned = step_distance_m(step, own_pace);
        let is_rest = step.activity_type == "rest";
        let channel = step_channel(step);
        if cursor[channel] >= queues[channel].len() {
            rows.push(Row { step_type: step.step_type.clone(), planned_distance_m: planned, matched: false, interval_score: None });
            continue;
        }
        let (actual_dist, actual_pace, next) = consume(&queues[channel], cursor[channel], planned);
        cursor[channel] = next;
        let mut score = None;
        if step.step_type == "interval" && !is_rest {
            let mut parts = Vec::new();
            if let (Some(own), Some(actual)) = (own_pace, actual_pace) {
                parts.push((100.0 - ((actual - own).abs() / 30.0) * 50.0).max(0.0));
            }
            if let Some(planned) = planned {
                if planned == 0.0 {
                    return Err(());
                }
                parts.push(((actual_dist / planned) * 100.0).min(100.0));
            }
            if !parts.is_empty() {
                score = Some(round_n(py_sum(parts.iter().copied()) / parts.len() as f64, 1));
            }
        }
        rows.push(Row { step_type: step.step_type.clone(), planned_distance_m: planned, matched: true, interval_score: score });
    }
    Ok(rows)
}

/// `_compute_interval_pace_score`: distance-weighted score across interval rows, unmatched rows
/// counting 0; `None` when nothing is graded.
fn interval_pace_score(rows: &[Row]) -> Option<f64> {
    let (mut graded, mut weighted, mut total) = (false, 0.0, 0.0);
    for row in rows.iter().filter(|r| r.step_type == "interval") {
        let weight = row.planned_distance_m.filter(|d| *d != 0.0).unwrap_or(1.0);
        if !row.matched {
            total += weight;
            graded = true;
        } else if let Some(score) = row.interval_score {
            weighted += score * weight;
            total += weight;
            graded = true;
        }
    }
    (graded && total != 0.0).then(|| weighted / total)
}

/// The activity columns adherence reads.
pub struct ActivityLaps<'a> {
    pub splits_json: Option<&'a str>,
    pub distance_m: Option<f64>,
    pub avg_pace_min_km: Option<f64>,
}

/// `compute_adherence(...).adherence_score` (adherence.py:595); `None` without steps.
pub fn adherence_score(activity: &ActivityLaps, steps: &[Step]) -> Res<Option<f64>> {
    if steps.is_empty() {
        return Ok(None);
    }
    let flat = flatten(steps);

    let (mut pace_num, mut pace_den) = (0.0, 0.0);
    for step in &flat {
        if step.step_type != "interval" || step.target_type != Some("pace") {
            continue;
        }
        let Some(display) = step.target_display.as_deref().filter(|d| !d.is_empty()) else { continue };
        let Some(parsed) = parse_pace_display(display) else { continue };
        let dist = step_distance_m(step, Some(parsed)).filter(|d| *d != 0.0).unwrap_or(1.0);
        pace_num += parsed * dist;
        pace_den += dist;
    }
    let planned_pace_sec = (pace_den > 0.0).then(|| pace_num / pace_den);

    let mut planned_distance: Option<f64> = None;
    for step in &flat {
        let step_pace = step.target_display.as_deref().filter(|d| !d.is_empty()).and_then(parse_pace_display);
        let pace = step_pace.filter(|p| *p != 0.0).or(planned_pace_sec);
        let Some(dist) = step_distance_m(step, pace) else { continue };
        if step.activity_type != "rest" {
            planned_distance = Some(planned_distance.unwrap_or(0.0) + dist);
        }
    }

    let (actual_distance, _, actual_pace) = actual_from_splits(activity.splits_json, activity.distance_m, activity.avg_pace_min_km);
    let distance_pct = match (planned_distance.filter(|d| *d != 0.0), actual_distance.filter(|d| *d != 0.0)) {
        (Some(planned), Some(actual)) => Some(((actual / planned) * 100.0).min(100.0)),
        _ => None,
    };
    let pace_delta = match (actual_pace, planned_pace_sec) {
        (Some(actual), Some(planned)) => Some(actual - planned),
        _ => None,
    };

    let rows = align_intervals(&flat, &ordered_laps(activity.splits_json))?;
    let aggregate = |delta: f64| (100.0 - (delta.abs() / 30.0) * 50.0).max(0.0);
    let mut components: Vec<f64> = distance_pct.into_iter().collect();
    if !rows.is_empty() {
        if let Some(per_interval) = interval_pace_score(&rows) {
            components.push(per_interval);
        } else if let Some(delta) = pace_delta {
            components.push(aggregate(delta));
        }
    } else if let Some(delta) = pace_delta {
        components.push(aggregate(delta));
    }
    let score = if components.is_empty() { 100.0 } else { py_sum(components.iter().copied()) / components.len() as f64 };
    Ok(Some(round_n(score, 1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn steps(doc: Value) -> Vec<Step> {
        parse_workout_steps(&doc).unwrap_or_default()
    }

    fn laps_doc(laps: Value) -> String {
        json!({"lapDTOs": laps}).to_string()
    }

    #[test]
    fn seed_style_workout_parses() {
        let doc = json!({"workoutSteps": [
            {"stepType": "warmup", "endCondition": "distance", "endConditionValue": 1500, "targetType": "open"},
            {"stepType": "repeat", "numberOfIterations": 6, "workoutSteps": [
                {"stepType": "interval", "endCondition": "distance", "endConditionValue": 800, "targetType": "pace", "targetValueOne": 4.16},
                {"stepType": "rest", "endCondition": "distance", "endConditionValue": 400, "targetType": "open"}]},
            {"stepType": "cooldown", "endCondition": "distance", "endConditionValue": 1300, "targetType": "open"}]});
        let parsed = steps(doc);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[1].repeat_count, Some(6));
        let child = &parsed[1].steps.clone().unwrap_or_default()[0];
        assert_eq!(child.target_display.as_deref(), Some("4:00/km")); // 1000 / 4.16 = 240.4 s
        assert_eq!(flatten(&parsed).len(), 2 + 12);
    }

    #[test]
    fn garmin_payload_shapes_parse_like_python() {
        let doc = json!({"workoutSegments": [{"workoutSteps": [
            {"stepType": {"stepTypeId": 3, "stepTypeKey": "interval"}, "endCondition": {"conditionTypeKey": "distance"},
             "endConditionValue": 9000.0, "targetType": {"workoutTargetTypeKey": "pace.zone"},
             "targetValueOne": 3.5, "targetValueTwo": 3.0}]}]});
        let s = &steps(doc)[0];
        assert_eq!((s.step_type.as_str(), s.end_condition, s.end_condition_value), ("interval", Some("distance"), Some(9000.0)));
        assert_eq!(s.target_display.as_deref(), Some("4:46/km - 5:33/km"));
        assert_eq!(parse_pace_display("4:46/km - 5:33/km"), Some(309.5));
        assert_eq!(parse_pace_display("Pace Zone 3"), None);
    }

    #[test]
    fn errors_where_python_raises() {
        assert!(parse_workout_steps(&json!([1])).is_err());
        assert!(parse_workout_steps(&json!({"workoutSteps": [{"endCondition": "time", "endConditionValue": "x"}]})).is_err());
        assert!(parse_workout_steps(&json!({"workoutSteps": [{"description": 5}]})).is_err());
        assert!(parse_workout_steps(&json!({"workoutSteps": [{"stepType": "repeat", "repeatCount": "x"}]})).is_err());
        assert_eq!(parse_workout_steps(&json!({"workoutSteps": "abc"})).map(|v| v.len()), Ok(0));
        assert_eq!(parse_workout_steps(&json!({"workoutSteps": [1, "a", null]})).map(|v| v.len()), Ok(0));
        assert!(parse_workout_steps(&json!({"workoutSegments": 5})).is_err());
    }

    #[test]
    fn simple_distance_score() {
        let s = steps(json!({"workoutSteps": [{"stepType": "interval", "endCondition": "distance", "endConditionValue": 10000, "targetType": "open"}]}));
        let act = |d| ActivityLaps { splits_json: None, distance_m: Some(d), avg_pace_min_km: Some(5.0) };
        assert_eq!(adherence_score(&act(9000.0), &s), Ok(Some(90.0)));
        assert_eq!(adherence_score(&act(12000.0), &s), Ok(Some(100.0))); // capped at 100
        assert_eq!(adherence_score(&act(9000.0), &[]), Ok(None));
    }

    #[test]
    fn pace_component_for_a_single_target() {
        let s = steps(json!({"workoutSteps": [{"stepType": "interval", "endCondition": "distance", "endConditionValue": 5000,
                                              "targetType": "pace", "targetValueOne": 3.3333}]}));
        // target 5:00/km (300 s); actual 5:15 -> pace score 100 - 15/30*50 = 75; distance 100 -> 87.5
        let act = ActivityLaps { splits_json: None, distance_m: Some(5000.0), avg_pace_min_km: Some(5.25) };
        assert_eq!(adherence_score(&act, &s), Ok(Some(87.5)));
    }

    #[test]
    fn intervals_are_aligned_by_channel() {
        let s = steps(json!({"workoutSteps": [
            {"stepType": "warmup", "endCondition": "distance", "endConditionValue": 1000, "targetType": "open"},
            {"stepType": "interval", "endCondition": "distance", "endConditionValue": 1000, "targetType": "pace", "targetValueOne": 3.3333},
            {"stepType": "rest", "endCondition": "time", "endConditionValue": 60, "targetType": "open"},
            {"stepType": "interval", "endCondition": "distance", "endConditionValue": 1000, "targetType": "pace", "targetValueOne": 3.3333}]}));
        let laps = laps_doc(json!([
            {"distance": 1000, "duration": 360, "intensityType": "WARMUP"},
            {"distance": 1000, "duration": 300, "intensityType": "INTERVAL"},
            {"distance": 100, "duration": 60, "intensityType": "RECOVERY"},
            {"distance": 1000, "duration": 330, "intensityType": "INTERVAL"}]));
        let act = ActivityLaps { splits_json: Some(&laps), distance_m: Some(3100.0), avg_pace_min_km: None };
        // interval 1: pace 100 and distance 100 -> 100; interval 2: 330 s vs 300 s -> pace 50, distance 100 -> 75;
        // equal weights -> 87.5. Planned running distance 3000 (rest excluded) = actual 3000 -> 100.
        // (100 + 87.5) / 2 = 93.75, a binary-exact tie that Python round() sends to the even 93.8.
        assert_eq!(adherence_score(&act, &s), Ok(Some(93.8)));
    }

    #[test]
    fn missed_intervals_count_as_zero() {
        let rows = vec![
            Row { step_type: "interval".into(), planned_distance_m: Some(1000.0), matched: true, interval_score: Some(80.0) },
            Row { step_type: "interval".into(), planned_distance_m: Some(1000.0), matched: false, interval_score: None },
            Row { step_type: "rest".into(), planned_distance_m: None, matched: false, interval_score: None },
        ];
        assert_eq!(interval_pace_score(&rows), Some(40.0));
        assert_eq!(interval_pace_score(&rows[2..]), None);
    }

    #[test]
    fn splits_totals_and_fallbacks() {
        let laps = laps_doc(json!([
            {"distance": 2000, "duration": 600, "intensityType": "WARMUP"},
            {"distance": 1000, "duration": 240, "intensityType": "ACTIVE"},
            {"distance": 400, "duration": 150, "intensityType": "REST"},
            {"distance": 0, "intensityType": "ACTIVE"}, {"distance": "x"}, 5]));
        assert_eq!(actual_from_splits(Some(&laps), Some(9.0), None), (Some(3000.0), Some(400.0), Some(240.0)));
        assert_eq!(actual_from_splits(Some("nope"), Some(9000.0), Some(5.0)), (Some(9000.0), None, Some(300.0)));
        let easy_only = laps_doc(json!([{"distance": 1000, "duration": 300, "intensityType": "WARMUP"}]));
        assert_eq!(actual_from_splits(Some(&easy_only), None, None), (Some(1000.0), None, Some(300.0)));
    }
}
