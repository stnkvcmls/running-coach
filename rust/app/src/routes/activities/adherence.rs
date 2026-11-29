//! Workout adherence for the activity detail: `app/adherence.py` (step parsing, line 89-181;
//! `compute_adherence`, 595; interval alignment, 336-565), the plan-day translation it falls back
//! to (`app/workout_translator.py::translate_plan_day`, only the steps), and the calendar event
//! enrichment (`app/routers/_shared.py::_enrich_event_with_steps`).
//!
//! Every Python exception on odd stored data (a failing `float()`/`int()`, a pydantic validation
//! error) is `Err(())`, which the route answers with a bare 500 like the original.

use serde_json::{Map, Value, json};

use super::utils::{num, truthy};

pub type Res<T> = Result<T, ()>;

#[derive(Clone, Debug)]
pub struct Step {
    pub step_type: String,
    pub end_condition: Option<String>,
    pub end_condition_value: Option<f64>,
    pub end_condition_display: Option<String>,
    pub target_type: Option<String>,
    pub target_display: Option<String>,
    pub description: Option<String>,
    pub activity_type: String,
    pub repeat_count: Option<i64>,
    pub steps: Option<Vec<Step>>,
    pub order: i64,
}

impl Step {
    /// `WorkoutStepResponse`.
    pub fn to_json(&self) -> Value {
        json!({
            "step_order": self.order,
            "step_type": self.step_type,
            "end_condition": self.end_condition,
            "end_condition_value": self.end_condition_value,
            "end_condition_display": self.end_condition_display,
            "target_type": self.target_type,
            "target_display": self.target_display,
            "description": self.description,
            "activity_type": self.activity_type,
            "repeat_count": self.repeat_count,
            "steps": self.steps.as_ref().map(|s| s.iter().map(Self::to_json).collect::<Vec<_>>()),
        })
    }
}

// ---- Python-flavoured value helpers --------------------------------------------------------------

static NULL: Value = Value::Null;

fn get<'a>(m: &'a Map<String, Value>, key: &str) -> &'a Value {
    m.get(key).unwrap_or(&NULL)
}

/// `a or b`.
fn or<'a>(a: &'a Value, b: &'a Value) -> &'a Value {
    if truthy(a) { a } else { b }
}

fn garmin_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(o) => {
            for (k, x) in o {
                if k.ends_with("Key")
                    && let Value::String(s) = x
                {
                    return s.clone();
                }
            }
            o.values().find_map(|x| x.as_str().map(str::to_string)).unwrap_or_default()
        }
        _ => String::new(),
    }
}

/// `float(v)`.
fn py_float(v: &Value) -> Res<f64> {
    match v {
        Value::Number(n) => n.as_f64().ok_or(()),
        Value::Bool(b) => Ok(f64::from(u8::from(*b))),
        Value::String(s) => s.trim().replace('_', "").parse().map_err(|_| ()),
        _ => Err(()),
    }
}

/// `int(v)`.
fn py_int(v: &Value) -> Res<i64> {
    match v {
        Value::Number(n) => match n.as_i64() {
            Some(i) => Ok(i),
            None => {
                let f = n.as_f64().ok_or(())?;
                if f.is_finite() { Ok(f.trunc() as i64) } else { Err(()) }
            }
        },
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::String(s) => s.trim().replace('_', "").parse().map_err(|_| ()),
        _ => Err(()),
    }
}

/// `str(v)` for a JSON scalar (what an f-string prints).
fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) if n.is_f64() => super::pyval::repr_float(n.as_f64().unwrap_or(0.0)),
        Value::Bool(b) => String::from(if *b { "True" } else { "False" }),
        Value::Null => "None".to_string(),
        other => other.to_string(),
    }
}

/// `format(x, 'g')`.
fn fmt_g(x: f64) -> String {
    if x == 0.0 {
        return "0".to_string();
    }
    let sci = format!("{:.5e}", x);
    let (mant, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    if (-4..6).contains(&exp) {
        let s = format!("{:.*}", (5 - exp).max(0) as usize, x);
        let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
        return s;
    }
    let m = if mant.contains('.') { mant.trim_end_matches('0').trim_end_matches('.') } else { mant };
    format!("{m}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
}

fn round_to(x: f64, digits: usize) -> f64 {
    if x.is_finite() { format!("{x:.digits$}").parse().unwrap_or(x) } else { x }
}

// ---- step parsing (app/adherence.py:18-181) ------------------------------------------------------

fn format_step_distance(meters: f64) -> Res<String> {
    if meters >= 1000.0 {
        let km = meters / 1000.0;
        if !km.is_finite() {
            return Err(());
        }
        return Ok(if km == km.trunc() { format!("{}km", fmt_g(km)) } else { format!("{km:.1}km") });
    }
    Ok(format!("{}m", meters.trunc() as i64))
}

fn format_step_duration(seconds: f64) -> Res<String> {
    if !seconds.is_finite() {
        return Err(());
    }
    let seconds = seconds.trunc() as i64;
    if seconds >= 60 {
        let (m, s) = (seconds / 60, seconds % 60);
        return Ok(if s > 0 { format!("{m}:{s:02}") } else { format!("{m} min") });
    }
    Ok(format!("{seconds}s"))
}

fn format_pace(mps: f64) -> String {
    if mps <= 0.0 {
        return String::new();
    }
    let total = (1000.0 / mps).round_ties_even() as i64;
    format!("{}:{:02}/km", total.div_euclid(60), total.rem_euclid(60))
}

fn positive_number(v: &Value) -> Option<f64> {
    num(v).filter(|x| *x > 0.0).filter(|_| truthy(v))
}

fn parse_step_target(step: &Map<String, Value>) -> Res<(Option<String>, Option<String>)> {
    let raw = garmin_str(or(or(get(step, "targetType"), get(step, "type")), &Value::String(String::new())));
    let lower = if raw.is_empty() { String::new() } else { raw.to_lowercase().replace('.', "_") };
    if lower.contains("pace") || lower.contains("speed") {
        let val1 = or(get(step, "targetValueOne"), get(step, "targetValue"));
        let val2 = get(step, "targetValueTwo");
        if let Some(v1) = positive_number(val1) {
            let pace1 = format_pace(v1);
            if let Some(v2) = positive_number(val2).filter(|v2| *v2 != v1) {
                let pace2 = format_pace(v2);
                let text = if v2 > v1 { format!("{pace2} - {pace1}") } else { format!("{pace1} - {pace2}") };
                return Ok((Some("pace".into()), Some(text)));
            }
            return Ok((Some("pace".into()), Some(pace1)));
        }
        let zone = or(get(step, "targetValueOne"), get(step, "zoneNumber"));
        if truthy(zone) {
            return Ok((Some("pace".into()), Some(format!("Pace Zone {}", py_str(zone)))));
        }
        return Ok((Some("pace".into()), None));
    }
    if lower.contains("heart") {
        let zone = or(get(step, "zoneNumber"), get(step, "targetValueOne"));
        if truthy(zone) {
            return Ok((Some("heart_rate".into()), Some(format!("HR Zone {}", py_int(zone)?))));
        }
        return Ok((Some("heart_rate".into()), None));
    }
    Ok((Some("open".into()), None))
}

fn parse_single_step(step: &Value, order: i64) -> Res<Step> {
    let Value::Object(step) = step else { return Err(()) };
    let interval = Value::String("interval".into());
    let empty = Value::String(String::new());
    let raw_type = garmin_str(or(or(get(step, "stepType"), get(step, "type")), &interval)).to_lowercase();
    let step_type = match raw_type.as_str() {
        "warmup" | "warm_up" | "warm up" => "warmup",
        "cooldown" | "cool_down" | "cool down" => "cooldown",
        "interval" | "active" | "other" => "interval",
        "rest" | "recovery" | "recover" => "rest",
        "repeat" => "repeat",
        other => other,
    }
    .to_string();

    let cond = garmin_str(or(or(get(step, "endCondition"), get(step, "conditionType")), &empty)).to_lowercase().replace('.', "_");
    let end_value = or(get(step, "endConditionValue"), get(step, "conditionValue"));

    let (mut end_condition, mut end_display) = (None, None);
    if cond.contains("distance") && truthy(end_value) {
        end_condition = Some("distance".to_string());
        end_display = Some(format_step_distance(py_float(end_value)?)?);
    } else if cond.contains("time") && truthy(end_value) {
        end_condition = Some("time".to_string());
        end_display = Some(format_step_duration(py_float(end_value)?)?);
    } else if cond.contains("lap") {
        end_condition = Some("lap_button".to_string());
        end_display = Some("Lap Button".to_string());
    }

    let (target_type, target_display) = parse_step_target(step)?;
    let description = match or(or(get(step, "description"), get(step, "stepDescription")), &NULL) {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        _ => return Err(()),
    };

    let (mut repeat_count, mut nested) = (None, None);
    if step_type == "repeat" {
        let rc = or(get(step, "repeatCount"), get(step, "numberOfIterations"));
        repeat_count = if truthy(rc) {
            Some(py_int(rc)?)
        } else {
            match rc {
                Value::Null => None,
                Value::Number(_) | Value::Bool(_) => Some(0),
                _ => return Err(()),
            }
        };
        let none_list = Value::Array(Vec::new());
        if let Value::Array(children) = or(or(get(step, "workoutSteps"), get(step, "steps")), &none_list)
            && !children.is_empty()
        {
            nested = Some(
                children
                    .iter()
                    .enumerate()
                    .map(|(i, s)| parse_single_step(s, i as i64 + 1))
                    .collect::<Res<Vec<_>>>()?,
            );
        }
    }

    let activity_type = if matches!(step_type.as_str(), "rest" | "recovery" | "recover") { "rest" } else { "run" };
    Ok(Step {
        order,
        end_condition_value: if truthy(end_value) { Some(py_float(end_value)?) } else { None },
        step_type,
        end_condition,
        end_condition_display: end_display,
        target_type,
        target_display,
        description,
        activity_type: activity_type.to_string(),
        repeat_count,
        steps: nested,
    })
}

/// `parse_workout_steps` over already-decoded JSON.
pub fn parse_steps_value(data: &Value) -> Res<Vec<Step>> {
    let Value::Object(d) = data else { return Err(()) };
    let none_list = Value::Array(Vec::new());
    let mut steps_raw = or(or(get(d, "workoutSteps"), get(d, "steps")), &none_list).clone();
    if !truthy(&steps_raw) {
        let mut collected = Vec::new();
        match get(d, "workoutSegments") {
            Value::Array(segments) => {
                for seg in segments {
                    if let Value::Object(seg) = seg
                        && let Value::Array(items) = or(or(get(seg, "workoutSteps"), get(seg, "steps")), &none_list)
                    {
                        collected.extend(items.iter().cloned());
                    }
                }
            }
            Value::Null | Value::Object(_) | Value::String(_) => {}
            other if !truthy(other) => {}
            _ => return Err(()),
        }
        steps_raw = Value::Array(collected);
    }
    let Value::Array(items) = steps_raw else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    for s in items.iter().filter(|s| s.is_object()) {
        out.push(parse_single_step(s, out.len() as i64 + 1)?);
    }
    Ok(out)
}

/// `parse_workout_steps(raw_json_str)`: unparseable text gives no steps.
pub fn parse_workout_steps(raw: &str) -> Res<Vec<Step>> {
    match serde_json::from_str::<Value>(raw) {
        Ok(data) => parse_steps_value(&data),
        Err(_) => Ok(Vec::new()),
    }
}

// ---- plan day translation (app/workout_translator.py) --------------------------------------------

pub struct PlanDay {
    pub workout_type: String,
    pub target_distance_m: Option<f64>,
    pub target_pace_min_km: Option<f64>,
}

fn kind(id: i64, key: &str) -> Value {
    json!({"stepTypeId": id, "stepTypeKey": key, "displayOrder": id})
}

fn end_distance() -> Value {
    json!({"conditionTypeId": 3, "conditionTypeKey": "distance", "displayOrder": 3, "displayable": true})
}

fn pace_step(kind: Value, order: i64, distance_m: f64, pace: Option<f64>) -> Value {
    let mut step = json!({
        "type": "ExecutableStepDTO",
        "stepOrder": order,
        "stepType": kind,
        "endCondition": end_distance(),
        "endConditionValue": round_to(distance_m, 1),
        "targetType": {"workoutTargetTypeId": 1, "workoutTargetTypeKey": "no.target", "displayOrder": 1},
    });
    if let (Some(p), Value::Object(m)) = (pace.filter(|p| *p != 0.0), &mut step) {
        let center = 1000.0 / (p * 60.0);
        m.insert("targetType".into(), json!({"workoutTargetTypeId": 6, "workoutTargetTypeKey": "pace.zone", "displayOrder": 6}));
        m.insert("targetValueOne".into(), json!(round_to(center * 1.05, 4)));
        m.insert("targetValueTwo".into(), json!(round_to(center * 0.95, 4)));
    }
    step
}

fn build_steps(wtype: &str, dist: f64, pace: Option<f64>) -> Option<Vec<Value>> {
    let (warm, cool, main_kind, tempo_pace);
    match wtype {
        "easy" => {
            let (wu, cd) = (1000f64.min(dist * 0.12), 800f64.min(dist * 0.10));
            return Some(vec![
                pace_step(kind(1, "warmup"), 1, wu, None),
                pace_step(kind(3, "interval"), 2, (dist - wu - cd).max(dist * 0.78), None),
                pace_step(kind(2, "cooldown"), 3, cd, None),
            ]);
        }
        "long" => {
            let (wu, cd) = (1500f64.min(dist * 0.08), 1500f64.min(dist * 0.08));
            return Some(vec![
                pace_step(kind(1, "warmup"), 1, wu, None),
                pace_step(kind(3, "interval"), 2, (dist - wu - cd).max(dist * 0.84), None),
                pace_step(kind(2, "cooldown"), 3, cd, None),
            ]);
        }
        "tempo" => {
            let (wu, cd) = (2000f64.min(dist * 0.20), 2000f64.min(dist * 0.20));
            warm = pace_step(kind(1, "warmup"), 1, wu, None);
            cool = pace_step(kind(2, "cooldown"), 3, cd, None);
            main_kind = kind(3, "interval");
            tempo_pace = (dist - wu - cd).max(dist * 0.60);
            return Some(vec![warm, pace_step(main_kind, 2, tempo_pace, pace), cool]);
        }
        "interval" => {}
        _ => return None,
    }
    let (wu, cd) = (2000f64.min(dist * 0.20), 2000f64.min(dist * 0.20));
    let work = (dist - wu - cd).max(dist * 0.60);
    let rep_m = if work <= 4000.0 {
        400.0
    } else if work <= 8000.0 {
        1000.0
    } else {
        1600.0
    };
    let reps = ((work / rep_m).round_ties_even() as i64).clamp(3, 8);
    let recovery = ((rep_m * 0.09) as i64).max(60);
    let children = vec![
        pace_step(kind(3, "interval"), 1, rep_m, pace),
        json!({
            "type": "ExecutableStepDTO", "stepOrder": 2, "stepType": kind(5, "rest"),
            "endCondition": {"conditionTypeId": 2, "conditionTypeKey": "time", "displayOrder": 2, "displayable": true},
            "endConditionValue": recovery as f64,
            "targetType": {"workoutTargetTypeId": 1, "workoutTargetTypeKey": "no.target", "displayOrder": 1},
        }),
    ];
    Some(vec![
        pace_step(kind(1, "warmup"), 1, wu, None),
        json!({
            "type": "RepeatGroupDTO", "stepOrder": 2, "stepType": kind(6, "repeat"),
            "endCondition": {"conditionTypeId": 7, "conditionTypeKey": "iterations", "displayOrder": 7, "displayable": false},
            "endConditionValue": reps as f64, "numberOfIterations": reps, "smartRepeat": false,
            "workoutSteps": children,
        }),
        pace_step(kind(2, "cooldown"), 3, cd, None),
    ])
}

/// `translate_plan_day` followed by `parse_workout_steps(json.dumps(translated))`; empty for a
/// day that does not translate (not an easy/long/tempo/interval run).
pub fn plan_day_steps(day: &PlanDay, threshold_pace_min_km: Option<f64>) -> Res<Vec<Step>> {
    let wtype = day.workout_type.to_lowercase();
    let mut dist = day.target_distance_m;
    let mut pace = day.target_pace_min_km;
    if dist.is_none_or(|d| d <= 0.0) {
        dist = Some(8000.0);
    }
    if pace.is_none()
        && let Some(t) = threshold_pace_min_km.filter(|t| *t != 0.0)
    {
        pace = Some(t * 1.20);
    }
    let Some(steps) = build_steps(&wtype, dist.unwrap_or(8000.0), pace) else { return Ok(Vec::new()) };
    parse_steps_value(&json!({"workoutSegments": [{"segmentOrder": 1, "workoutSteps": steps}]}))
}

// ---- adherence (app/adherence.py:184-780) ---------------------------------------------------------

fn flatten(steps: &[Step]) -> Vec<Step> {
    let mut out = Vec::new();
    for s in steps {
        match (&s.steps, s.repeat_count) {
            (Some(children), Some(n)) if s.step_type == "repeat" && !children.is_empty() && n != 0 => {
                for _ in 0..n.max(0) {
                    out.extend(flatten(children));
                }
            }
            _ => out.push(s.clone()),
        }
    }
    out
}

fn parse_single_pace(s: &str) -> Option<f64> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() != 2 {
        return None;
    }
    let p = |x: &str| x.trim().replace('_', "").parse::<i64>().ok();
    Some((p(parts[0])? * 60 + p(parts[1])?) as f64)
}

fn format_pace_sec(pace: Option<f64>) -> Option<String> {
    let p = pace.filter(|p| *p > 0.0)?;
    let (mins, secs) = ((p / 60.0).floor() as i64, (p % 60.0) as i64);
    Some(format!("{mins}:{secs:02}/km"))
}

fn parse_pace_display(display: &str) -> Option<f64> {
    if display.is_empty() || !display.contains("/km") {
        return None;
    }
    let pace = display.replace("/km", "");
    let pace = pace.trim();
    if pace.contains(" - ") {
        let valid: Vec<f64> = pace.split(" - ").filter_map(|p| parse_single_pace(p.trim())).collect();
        return if valid.is_empty() { None } else { Some(valid.iter().sum::<f64>() / valid.len() as f64) };
    }
    parse_single_pace(pace)
}

fn step_distance_m(step: &Step, pace_sec_per_km: Option<f64>) -> Option<f64> {
    let value = step.end_condition_value.filter(|v| *v != 0.0)?;
    match step.end_condition.as_deref() {
        Some("distance") => Some(value),
        Some("time") => pace_sec_per_km.filter(|p| *p != 0.0).map(|p| value / p * 1000.0),
        _ => None,
    }
}

/// What the adherence needs of an activity row.
pub struct ActivityFacts {
    pub splits_json: Option<String>,
    pub laps_json: Option<String>,
    pub avg_pace_min_km: Option<f64>,
    pub distance_m: Option<f64>,
}

#[derive(Clone)]
struct Lap {
    distance: f64,
    duration: Option<f64>,
    intensity: String,
    is_rest: bool,
}

fn is_easy(intensity: &str) -> bool {
    matches!(intensity, "WARMUP" | "WARM_UP" | "COOLDOWN" | "COOL_DOWN")
}

/// The positive distance and duration of a lap dict, or `None` for a lap the source skips.
fn lap_numbers(lap: &Value) -> Option<(f64, Option<f64>, String)> {
    let Value::Object(l) = lap else { return None };
    let dist = num(get(l, "distance")).filter(|d| *d > 0.0)?;
    let intensity = match get(l, "intensityType") {
        v if !truthy(v) => String::new(),
        v => py_str(v),
    }
    .to_uppercase();
    let dur = or(or(get(l, "duration"), get(l, "movingDuration")), get(l, "elapsedDuration"));
    Some((dist, num(dur).filter(|d| *d > 0.0), intensity))
}

fn lap_dtos(splits_json: Option<&str>) -> Vec<Value> {
    let data = splits_json.filter(|s| !s.is_empty()).and_then(|s| serde_json::from_str::<Value>(s).ok());
    match data {
        Some(Value::Object(mut o)) => match o.remove("lapDTOs") {
            Some(Value::Array(a)) => a,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// `_actual_from_splits`: `(running_dist, rest_dist, work_pace_sec_per_km)`.
fn actual_from_splits(a: &ActivityFacts) -> (Option<f64>, Option<f64>, Option<f64>) {
    let (mut running, mut rest, mut work_dist, mut work_dur, mut run_dist, mut run_dur) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    let mut saw = false;
    for lap in lap_dtos(a.splits_json.as_deref()) {
        let Some((dist, dur, intensity)) = lap_numbers(&lap) else { continue };
        saw = true;
        if matches!(intensity.as_str(), "REST" | "RECOVERY") {
            rest += dist;
            continue;
        }
        running += dist;
        let dur = dur.unwrap_or(0.0);
        run_dist += dist;
        run_dur += dur;
        if !is_easy(&intensity) {
            work_dist += dist;
            work_dur += dur;
        }
    }
    if !saw {
        let pace = a.avg_pace_min_km.filter(|p| *p != 0.0).map(|p| p * 60.0);
        return (a.distance_m, None, pace);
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

fn ordered_laps(splits_json: Option<&str>) -> Vec<Lap> {
    lap_dtos(splits_json)
        .iter()
        .filter_map(lap_numbers)
        .map(|(distance, duration, intensity)| Lap {
            is_rest: matches!(intensity.as_str(), "REST" | "RECOVERY"),
            distance,
            duration,
            intensity,
        })
        .collect()
}

struct Segment {
    distance: f64,
    pace_sec: Option<f64>,
}

fn step_channel(s: &Step) -> usize {
    match (s.step_type.as_str(), s.activity_type.as_str()) {
        ("warmup", _) => 0,
        ("cooldown", _) => 3,
        (_, "rest") | ("rest", _) => 2,
        _ => 1,
    }
}

fn lap_channel(l: &Lap) -> usize {
    if l.intensity.contains("WARM") {
        0
    } else if l.intensity.contains("COOL") {
        3
    } else if l.is_rest {
        2
    } else {
        1
    }
}

fn consume(laps: &[Lap], start: usize, planned: Option<f64>) -> (Segment, usize) {
    let mut total_dist = laps[start].distance;
    let mut total_dur = laps[start].duration.unwrap_or(0.0);
    let mut end = start + 1;
    if let Some(p) = planned {
        let threshold = p * 0.85;
        while end < laps.len() && total_dist < threshold {
            total_dist += laps[end].distance;
            total_dur += laps[end].duration.unwrap_or(0.0);
            end += 1;
        }
    }
    let pace_sec = (total_dur != 0.0 && total_dist != 0.0).then(|| total_dur / (total_dist / 1000.0));
    (Segment { distance: total_dist, pace_sec }, end)
}

struct Interval {
    step_order: i64,
    label: String,
    step_type: String,
    planned_distance_m: Option<f64>,
    actual_distance_m: Option<f64>,
    planned_pace_display: Option<String>,
    actual_pace_display: Option<String>,
    pace_delta: Option<f64>,
    distance_delta: Option<f64>,
    matched: bool,
    score: Option<f64>,
}

fn align_intervals(flat: &[Step], laps: &[Lap]) -> Vec<Interval> {
    let structure = flat.iter().filter(|s| matches!(s.step_type.as_str(), "interval" | "rest")).count() >= 2;
    if !structure || laps.is_empty() {
        return Vec::new();
    }
    let mut queues: [Vec<Lap>; 4] = Default::default();
    for l in laps {
        queues[lap_channel(l)].push(l.clone());
    }
    let mut cursor = [0usize; 4];
    let (mut n_interval, mut n_rest) = (0, 0);
    let mut rows = Vec::new();
    for (i, step) in flat.iter().enumerate() {
        let base = match step.step_type.as_str() {
            "warmup" => "Warmup".to_string(),
            "cooldown" => "Cooldown".to_string(),
            "interval" | "repeat" => "Interval".to_string(),
            "rest" => "Recovery".to_string(),
            other => title_case(other),
        };
        let label = match step.step_type.as_str() {
            "interval" => {
                n_interval += 1;
                format!("{base} {n_interval}")
            }
            "rest" => {
                n_rest += 1;
                format!("{base} {n_rest}")
            }
            _ => base,
        };
        let own_pace = match (&step.target_type, &step.target_display) {
            (Some(t), Some(d)) if t == "pace" && !d.is_empty() => parse_pace_display(d),
            _ => None,
        };
        let planned = step_distance_m(step, own_pace);
        let is_rest = step.activity_type == "rest";
        let planned_pace_display = own_pace.and_then(|_| step.target_display.clone());
        let ch = step_channel(step);
        let seg = if cursor[ch] < queues[ch].len() {
            let (seg, next) = consume(&queues[ch], cursor[ch], planned);
            cursor[ch] = next;
            Some(seg)
        } else {
            None
        };
        let Some(seg) = seg else {
            rows.push(Interval {
                step_order: i as i64 + 1,
                label,
                step_type: step.step_type.clone(),
                planned_distance_m: planned,
                actual_distance_m: None,
                planned_pace_display,
                actual_pace_display: None,
                pace_delta: None,
                distance_delta: None,
                matched: false,
                score: None,
            });
            continue;
        };
        let actual_pace_display = if is_rest { None } else { format_pace_sec(seg.pace_sec) };
        let pace_delta = match (own_pace, seg.pace_sec) {
            (Some(o), Some(a)) if !is_rest => Some(round_to(a - o, 1)),
            _ => None,
        };
        let distance_delta = planned.map(|p| round_to(seg.distance - p, 1));
        let mut score = None;
        if step.step_type == "interval" && !is_rest {
            let mut parts = Vec::new();
            if let (Some(o), Some(a)) = (own_pace, seg.pace_sec) {
                parts.push((100.0 - ((a - o).abs() / 30.0) * 50.0).max(0.0));
            }
            if let Some(p) = planned {
                parts.push(((seg.distance / p) * 100.0).min(100.0));
            }
            if !parts.is_empty() {
                score = Some(round_to(parts.iter().sum::<f64>() / parts.len() as f64, 1));
            }
        }
        rows.push(Interval {
            step_order: i as i64 + 1,
            label,
            step_type: step.step_type.clone(),
            planned_distance_m: planned,
            actual_distance_m: Some(seg.distance),
            planned_pace_display,
            actual_pace_display,
            pace_delta,
            distance_delta,
            matched: true,
            score,
        });
    }
    rows
}

/// `str.title()` for the unlabelled step types.
fn title_case(s: &str) -> String {
    let mut out = String::new();
    let mut start = true;
    for c in s.chars() {
        if c.is_alphabetic() {
            out.extend(if start { c.to_uppercase().collect::<Vec<_>>() } else { c.to_lowercase().collect() });
            start = false;
        } else {
            out.push(c);
            start = true;
        }
    }
    out
}

fn interval_pace_score(intervals: &[Interval]) -> Option<f64> {
    let (mut weighted, mut total, mut graded) = (0.0, 0.0, false);
    for iv in intervals.iter().filter(|iv| iv.step_type == "interval") {
        let weight = iv.planned_distance_m.filter(|w| *w != 0.0).unwrap_or(1.0);
        if !iv.matched {
            total += weight;
            graded = true;
        } else if let Some(s) = iv.score {
            weighted += s * weight;
            total += weight;
            graded = true;
        }
    }
    (graded && total != 0.0).then(|| weighted / total)
}

fn f(x: Option<f64>) -> Value {
    x.map_or(Value::Null, |v| json!(v))
}

/// `compute_adherence`: the `WorkoutAdherence` JSON, or `None` without steps.
pub fn compute_adherence(a: &ActivityFacts, steps: &[Step]) -> Option<Value> {
    if steps.is_empty() {
        return None;
    }
    let flat = flatten(steps);

    // Planned pace: distance-weighted average of the interval pace targets.
    let (mut num_, mut den) = (0.0, 0.0);
    for s in &flat {
        if s.step_type != "interval" || s.target_type.as_deref() != Some("pace") {
            continue;
        }
        let Some(display) = s.target_display.as_deref().filter(|d| !d.is_empty()) else { continue };
        let Some(parsed) = parse_pace_display(display) else { continue };
        let dist = step_distance_m(s, Some(parsed)).filter(|d| *d != 0.0).unwrap_or(1.0);
        num_ += parsed * dist;
        den += dist;
    }
    let planned_pace_sec = (den > 0.0).then(|| num_ / den);
    let planned_pace_display = planned_pace_sec.and_then(|p| format_pace_sec(Some(p)));

    // Planned distance: running periods only; rest tracked separately.
    let (mut planned_distance, mut planned_rest): (Option<f64>, Option<f64>) = (None, None);
    for s in &flat {
        let step_pace = s.target_display.as_deref().filter(|d| !d.is_empty()).and_then(parse_pace_display);
        let pace = step_pace.filter(|p| *p != 0.0).or(planned_pace_sec);
        let Some(dist) = step_distance_m(s, pace) else { continue };
        if s.activity_type == "rest" {
            planned_rest = Some(planned_rest.unwrap_or(0.0) + dist);
        } else {
            planned_distance = Some(planned_distance.unwrap_or(0.0) + dist);
        }
    }
    let n_intervals = flat.iter().filter(|s| s.step_type == "interval").count();
    let planned_intervals = (n_intervals != 0).then_some(n_intervals as i64);

    let actual_laps = a
        .laps_json
        .as_deref()
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
        .and_then(|v| v.as_array().map(|l| l.len() as i64));

    let (actual_distance, actual_rest, actual_pace_sec) = actual_from_splits(a);
    let actual_pace_display = format_pace_sec(actual_pace_sec);

    let distance_pct = match (planned_distance.filter(|v| *v != 0.0), actual_distance.filter(|v| *v != 0.0)) {
        (Some(p), Some(act)) => Some(((act / p) * 100.0).min(100.0)),
        _ => None,
    };
    let pace_delta = match (actual_pace_sec, planned_pace_sec) {
        (Some(act), Some(p)) => Some(act - p),
        _ => None,
    };

    let intervals = align_intervals(&flat, &ordered_laps(a.splits_json.as_deref()));
    let mut components: Vec<f64> = distance_pct.into_iter().collect();
    let aggregate = |d: f64| (100.0 - (d.abs() / 30.0) * 50.0).max(0.0);
    if !intervals.is_empty() {
        match interval_pace_score(&intervals) {
            Some(s) => components.push(s),
            None => components.extend(pace_delta.map(aggregate)),
        }
    } else {
        components.extend(pace_delta.map(aggregate));
    }
    let score = if components.is_empty() { 100.0 } else { components.iter().sum::<f64>() / components.len() as f64 };

    let mut parts: Vec<String> = Vec::new();
    if let Some(p) = distance_pct {
        parts.push(format!("{p:.0}% of planned distance"));
    }
    if let Some(d) = pace_delta {
        let direction = if d > 0.0 { "slower" } else { "faster" };
        let abs = d.abs();
        let text = if abs >= 60.0 {
            format!("{}:{:02}", (abs / 60.0).floor() as i64, (abs % 60.0) as i64)
        } else {
            format!("{}s", abs as i64)
        };
        parts.push(format!("{text}/km {direction} than target"));
    }
    if parts.is_empty() {
        parts.push("Workout completed (no distance/pace plan to compare)".to_string());
    }
    if let Some(r) = actual_rest.filter(|r| *r != 0.0) {
        parts.push(format!("{} m in rest", r.round_ties_even() as i64));
    }

    let intervals_json = (!intervals.is_empty()).then(|| {
        intervals
            .iter()
            .map(|iv| {
                json!({
                    "step_order": iv.step_order,
                    "label": iv.label,
                    "step_type": iv.step_type,
                    "planned_distance_m": f(iv.planned_distance_m),
                    "actual_distance_m": f(iv.actual_distance_m),
                    "planned_pace_display": iv.planned_pace_display,
                    "actual_pace_display": iv.actual_pace_display,
                    "pace_delta_sec_per_km": f(iv.pace_delta),
                    "distance_delta_m": f(iv.distance_delta),
                    "matched": iv.matched,
                    "interval_score": f(iv.score),
                })
            })
            .collect::<Vec<_>>()
    });
    Some(json!({
        "planned_distance_m": f(planned_distance),
        "planned_rest_distance_m": f(planned_rest),
        "actual_distance_m": f(actual_distance),
        "actual_rest_distance_m": f(actual_rest),
        "distance_pct": f(distance_pct.map(|p| round_to(p, 1))),
        "planned_pace_display": planned_pace_display,
        "actual_pace_display": actual_pace_display,
        "pace_delta_sec_per_km": f(pace_delta.map(|d| round_to(d, 1))),
        "planned_intervals": planned_intervals,
        "actual_laps": actual_laps,
        "adherence_score": round_to(score, 1),
        "summary": parts.join(", "),
        "intervals": intervals_json,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(splits: Value) -> ActivityFacts {
        ActivityFacts { splits_json: Some(splits.to_string()), laps_json: None, avg_pace_min_km: Some(5.0), distance_m: Some(9000.0) }
    }

    #[test]
    fn steps_parse_like_the_source() {
        let raw = json!({"workoutSteps": [
            {"stepType": "warmup", "endCondition": "distance", "endConditionValue": 1500, "targetType": "open"},
            {"stepType": "repeat", "numberOfIterations": 2, "workoutSteps": [
                {"stepType": "interval", "endCondition": "distance", "endConditionValue": 800, "targetType": "pace",
                 "targetValueOne": 4.0, "targetValueTwo": 3.6},
                {"stepType": "rest", "endCondition": "time", "endConditionValue": 150}]},
        ]});
        let steps = parse_steps_value(&raw).unwrap_or_default();
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].end_condition_display.as_deref(), Some("1.5km"));
        assert_eq!(steps[0].target_type.as_deref(), Some("open"));
        assert_eq!(steps[1].repeat_count, Some(2));
        let kids = steps[1].steps.clone().unwrap_or_default();
        assert_eq!(kids[0].target_display.as_deref(), Some("4:10/km - 4:38/km"));
        assert_eq!(kids[1].end_condition_display.as_deref(), Some("2:30"));
        assert_eq!(kids[1].activity_type, "rest");
        assert_eq!(flatten(&steps).len(), 5);
    }

    #[test]
    fn formatting_helpers() {
        assert_eq!(fmt_g(10.0), "10");
        assert_eq!(fmt_g(1500.0), "1500");
        assert_eq!(fmt_g(12345678.0), "1.23457e+07");
        assert_eq!(format_step_distance(2000.0), Ok("2km".to_string()));
        assert_eq!(format_step_distance(950.7), Ok("950m".to_string()));
        assert_eq!(format_step_duration(90.0), Ok("1:30".to_string()));
        assert_eq!(format_step_duration(45.0), Ok("45s".to_string()));
        assert_eq!(format_pace(3.5), "4:46/km");
        assert_eq!(parse_pace_display("4:25 - 4:35/km"), Some(270.0));
        assert_eq!(format_pace_sec(Some(270.0)).as_deref(), Some("4:30/km"));
        assert_eq!(title_case("hello world"), "Hello World");
    }

    #[test]
    fn plan_days_translate_to_steps() {
        let day = PlanDay { workout_type: "Interval".into(), target_distance_m: Some(10000.0), target_pace_min_km: Some(4.5) };
        let steps = plan_day_steps(&day, None).unwrap_or_default();
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[1].step_type, "repeat");
        assert_eq!(steps[1].repeat_count, Some(6));
        assert_eq!(steps[0].end_condition_display.as_deref(), Some("2km"));
        let easy = PlanDay { workout_type: "easy".into(), target_distance_m: None, target_pace_min_km: None };
        assert_eq!(plan_day_steps(&easy, None).map(|s| s.len()), Ok(3));
        let rest = PlanDay { workout_type: "rest".into(), target_distance_m: None, target_pace_min_km: None };
        assert_eq!(plan_day_steps(&rest, None).map(|s| s.len()), Ok(0));
    }

    #[test]
    fn adherence_scores_distance_and_pace() {
        let steps = parse_steps_value(&json!({"workoutSteps": [
            {"stepType": "warmup", "endCondition": "distance", "endConditionValue": 1500, "targetType": "open"},
            {"stepType": "interval", "endCondition": "distance", "endConditionValue": 800, "targetType": "pace", "targetValueOne": 4.2},
            {"stepType": "rest", "endCondition": "distance", "endConditionValue": 400},
            {"stepType": "interval", "endCondition": "distance", "endConditionValue": 800, "targetType": "pace", "targetValueOne": 4.2},
        ]})).unwrap_or_default();
        let splits = json!({"lapDTOs": [
            {"distance": 1500, "duration": 522.0, "intensityType": "WARMUP"},
            {"distance": 800, "duration": 192.0, "intensityType": "ACTIVE"},
            {"distance": 400, "duration": 156.0, "intensityType": "REST"},
            {"distance": 800, "duration": 192.0, "intensityType": "ACTIVE"},
        ]});
        let adh = compute_adherence(&facts(splits), &steps).unwrap_or_default();
        assert_eq!(adh["planned_distance_m"], json!(3100.0));
        assert_eq!(adh["actual_rest_distance_m"], json!(400.0));
        assert_eq!(adh["planned_pace_display"], json!("3:58/km"));
        assert_eq!(adh["intervals"].as_array().map(Vec::len), Some(4));
        assert_eq!(adh["intervals"][1]["label"], json!("Interval 1"));
        assert!(adh["summary"].as_str().unwrap_or("").ends_with("400 m in rest"));
        assert_eq!(compute_adherence(&facts(json!({})), &[]), None);
    }
}
