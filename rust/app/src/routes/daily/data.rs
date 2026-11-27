//! Row readers and response shapes shared by the `daily` and `calendar` groups
//! (`app/schemas.py`: ActivitySummary, InsightResponse, DailySummaryResponse, CalendarEventResponse,
//! PersonalRecordResponse, RaceInfo, DailyCheckinResponse, FuellingGuidance), plus the small
//! helpers of `app/routers/_shared.py` they need.

use chrono::NaiveDate;
use serde_json::{Value, json};
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqlitePool};

use super::pyval::{Py, parse_json, parse_workout_steps};
use super::validate::{Reject, internal, py_round};
use crate::fmt;

// ---- row access --------------------------------------------------------------------------------

pub fn s(r: &SqliteRow, c: &str) -> Option<String> {
    r.try_get_unchecked::<Option<String>, _>(c).ok().flatten()
}

pub fn i(r: &SqliteRow, c: &str) -> Option<i64> {
    r.try_get_unchecked::<Option<i64>, _>(c).ok().flatten()
}

pub fn f(r: &SqliteRow, c: &str) -> Option<f64> {
    r.try_get_unchecked::<Option<f64>, _>(c).ok().flatten()
}

/// A stored `YYYY-MM-DD` as the date it holds.
pub fn parse_date_col(text: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d").ok()
}

/// A date as SQLAlchemy binds it (`YYYY-MM-DD`, four-digit year).
pub fn date_str(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// `datetime.combine(d, datetime.min.time())` as SQLAlchemy binds it.
pub fn midnight(d: NaiveDate) -> String {
    format!("{} 00:00:00.000000", date_str(d))
}

fn iso_dt(v: Option<String>) -> Result<Value, Reject> {
    match v {
        None => Ok(Value::Null),
        Some(t) => fmt::iso_datetime(&t).map(Value::String).ok_or_else(|| internal("bad stored datetime")),
    }
}

fn iso_d(v: Option<String>) -> Result<Value, Reject> {
    match v {
        None => Err(internal("missing stored date")),
        Some(t) => fmt::iso_date(&t).map(Value::String).ok_or_else(|| internal("bad stored date")),
    }
}

// ---- Python's float summation, categories ------------------------------------------------------

/// `sum()` of floats: Python 3.12 uses Neumaier compensated summation.
pub fn py_sum(values: &[f64]) -> f64 {
    let mut total = 0.0f64;
    let mut c = 0.0f64;
    for &x in values {
        let t = total + x;
        if total.abs() >= x.abs() {
            c += (total - t) + x;
        } else {
            c += (x - t) + total;
        }
        total = t;
    }
    if c != 0.0 && c.is_finite() { total + c } else { total }
}

/// `_categorize_activity_type` (`app/routers/_shared.py:35`).
pub fn categorize(activity_type: Option<&str>) -> &'static str {
    let Some(t) = activity_type.filter(|t| !t.is_empty()) else { return "other" };
    let t = t.to_lowercase();
    if t.contains("run") {
        "run"
    } else if t.contains("cycling") || t.contains("biking") {
        "bike"
    } else if t.contains("swim") {
        "swim"
    } else if t.contains("walk") || t.contains("hik") {
        "walk"
    } else if t.contains("strength") {
        "strength"
    } else {
        "other"
    }
}

// ---- activities --------------------------------------------------------------------------------

/// `ActivitySummary`, mutable fields included.
pub struct Act {
    pub id: i64,
    pub garmin_id: Option<i64>,
    pub activity_type: Option<String>,
    pub name: Option<String>,
    pub started_at: Option<String>,
    pub duration_sec: Option<f64>,
    pub distance_m: Option<f64>,
    pub avg_hr: Option<i64>,
    pub max_hr: Option<i64>,
    pub avg_pace_min_km: Option<f64>,
    pub calories: Option<f64>,
    pub elevation_gain: Option<f64>,
    pub workout_tag: Option<String>,
    pub matched_plan_day_id: Option<i64>,
    pub personal_records: Option<Vec<Value>>,
}

impl Act {
    pub fn from_row(r: &SqliteRow) -> Self {
        Self {
            id: i(r, "id").unwrap_or(0),
            garmin_id: i(r, "garmin_id"),
            activity_type: s(r, "activity_type"),
            name: s(r, "name"),
            started_at: s(r, "started_at"),
            duration_sec: f(r, "duration_sec"),
            distance_m: f(r, "distance_m"),
            avg_hr: i(r, "avg_hr"),
            max_hr: i(r, "max_hr"),
            avg_pace_min_km: f(r, "avg_pace_min_km"),
            calories: f(r, "calories"),
            elevation_gain: f(r, "elevation_gain"),
            workout_tag: None,
            matched_plan_day_id: None,
            personal_records: None,
        }
    }

    #[cfg(test)]
    pub fn blank(id: i64) -> Self {
        Self {
            id,
            garmin_id: None,
            activity_type: None,
            name: None,
            started_at: None,
            duration_sec: None,
            distance_m: None,
            avg_hr: None,
            max_hr: None,
            avg_pace_min_km: None,
            calories: None,
            elevation_gain: None,
            workout_tag: None,
            matched_plan_day_id: None,
            personal_records: None,
        }
    }

    pub fn to_value(&self) -> Result<Value, Reject> {
        Ok(json!({
            "id": self.id,
            "garmin_id": self.garmin_id,
            "activity_type": self.activity_type,
            "name": self.name,
            "started_at": iso_dt(self.started_at.clone())?,
            "duration_sec": self.duration_sec,
            "distance_m": self.distance_m,
            "avg_hr": self.avg_hr,
            "max_hr": self.max_hr,
            "avg_pace_min_km": self.avg_pace_min_km,
            "calories": self.calories,
            "elevation_gain": self.elevation_gain,
            "workout_tag": self.workout_tag,
            "matched_plan_day_id": self.matched_plan_day_id,
            "personal_records": self.personal_records,
        }))
    }
}

// ---- insights, summaries, check-ins ------------------------------------------------------------

pub fn insight_value(r: &SqliteRow) -> Result<Value, Reject> {
    Ok(json!({
        "id": i(r, "id"),
        "created_at": iso_dt(s(r, "created_at"))?,
        "trigger_type": s(r, "trigger_type"),
        "trigger_id": i(r, "trigger_id"),
        "content": s(r, "content"),
        "summary": s(r, "summary"),
        "category": s(r, "category"),
    }))
}

pub fn summary_value(r: &SqliteRow) -> Result<Value, Reject> {
    Ok(json!({
        "id": i(r, "id"),
        "date": iso_d(s(r, "date"))?,
        "steps": i(r, "steps"),
        "total_calories": i(r, "total_calories"),
        "active_calories": i(r, "active_calories"),
        "resting_hr": i(r, "resting_hr"),
        "max_hr": i(r, "max_hr"),
        "stress_avg": i(r, "stress_avg"),
        "sleep_seconds": i(r, "sleep_seconds"),
        "sleep_score": f(r, "sleep_score"),
        "body_battery_high": i(r, "body_battery_high"),
        "body_battery_low": i(r, "body_battery_low"),
        "intensity_minutes": i(r, "intensity_minutes"),
        "floors_climbed": f(r, "floors_climbed"),
        "hrv_avg": f(r, "hrv_avg"),
        "hrv_weekly_avg": f(r, "hrv_weekly_avg"),
        "hrv_status": s(r, "hrv_status"),
        "hrv_baseline_low": f(r, "hrv_baseline_low"),
        "hrv_baseline_high": f(r, "hrv_baseline_high"),
    }))
}

pub fn checkin_value(r: &SqliteRow) -> Result<Value, Reject> {
    Ok(json!({
        "date": iso_d(s(r, "date"))?,
        "soreness": i(r, "soreness"),
        "energy": i(r, "energy"),
        "mood": i(r, "mood"),
        "soreness_note": s(r, "soreness_note"),
    }))
}

// ---- calendar events ---------------------------------------------------------------------------

/// `_enrich_event_with_steps` (`app/routers/_shared.py:112`): the event plus its parsed workout steps.
pub fn event_value(r: &SqliteRow, guidance: Option<Value>) -> Result<Value, Reject> {
    let event_type = s(r, "event_type");
    let mut steps = Value::Null;
    if event_type.as_deref() == Some("workout")
        && let Some(raw) = s(r, "raw_json").filter(|t| !t.is_empty())
    {
        let parsed = parse_workout_steps(raw).map_err(internal)?;
        if !parsed.is_empty() {
            steps = Value::Array(parsed);
        }
    }
    Ok(json!({
        "id": i(r, "id"),
        "event_type": event_type,
        "date": iso_d(s(r, "date"))?,
        "title": s(r, "title"),
        "distance_m": f(r, "distance_m"),
        "distance_label": s(r, "distance_label"),
        "goal_time_sec": i(r, "goal_time_sec"),
        "priority": s(r, "priority"),
        "workout_type": s(r, "workout_type"),
        "workout_description": s(r, "workout_description"),
        "workout_steps": steps,
        "fuelling_guidance": guidance,
    }))
}

// ---- personal records --------------------------------------------------------------------------

/// `_format_duration_label` (`app/records.py:383`).
pub fn format_duration_label(duration_sec: i64) -> String {
    if duration_sec < 60 {
        return format!("{duration_sec}-sec");
    }
    let mins = duration_sec as f64 / 60.0;
    if mins == mins.trunc() { format!("{}-min", mins as i64) } else { format!("{mins:.1}-min") }
}

/// `_format_pace_from_speed` (`app/records.py:390`).
pub fn format_pace_from_speed(speed: Option<f64>) -> String {
    let Some(speed) = speed.filter(|s| *s > 0.0) else { return "n/a".to_string() };
    let pace = (1000.0 / speed) / 60.0;
    let mut m = pace.trunc() as i64;
    let mut sec = ((pace - m as f64) * 60.0).round_ties_even() as i64;
    if sec == 60 {
        m += 1;
        sec = 0;
    }
    format!("{m}:{sec:02}/km")
}

/// `_format_race_time` (`app/records.py:402`).
pub fn format_race_time(seconds: Option<f64>) -> String {
    let Some(seconds) = seconds else { return "n/a".to_string() };
    let total = seconds.round_ties_even() as i64;
    let (h, rem) = (total.div_euclid(3600), total.rem_euclid(3600));
    let (m, sec) = (rem.div_euclid(60), rem.rem_euclid(60));
    if h != 0 { format!("{h}:{m:02}:{sec:02}") } else { format!("{m}:{sec:02}") }
}

/// `PersonalRecordResponse` for a `personal_records` row (`_to_pr_response`).
pub fn record_value(r: &SqliteRow) -> Result<Value, Reject> {
    let record_type = s(r, "record_type");
    let metric = s(r, "metric");
    let duration_sec = i(r, "duration_sec");
    let distance_label = s(r, "distance_label");
    let value = f(r, "value");
    let is_duration = record_type.as_deref() == Some("duration");
    let (label, display) = if is_duration {
        let secs = duration_sec.ok_or_else(|| internal("TypeError: duration_sec is None"))?;
        let power = metric.as_deref() == Some("power");
        let label = format!("{} {}", format_duration_label(secs), if power { "power" } else { "GAP-pace" });
        let display = match value {
            None => "n/a".to_string(),
            Some(v) if power => format!("{v:.0} W"),
            Some(v) => format_pace_from_speed(Some(v)),
        };
        (label, display)
    } else {
        (distance_label.clone().unwrap_or_default(), format_race_time(value))
    };
    Ok(json!({
        "id": i(r, "id"),
        "record_type": record_type,
        "metric": metric,
        "duration_sec": duration_sec,
        "distance_label": distance_label,
        "value": value,
        "previous_value": f(r, "previous_value"),
        "activity_id": i(r, "activity_id"),
        "achieved_at": iso_dt(s(r, "achieved_at"))?,
        "label": label,
        "display_value": display,
    }))
}

/// `_personal_records_by_activity`: one IN-query, grouped by activity id.
pub async fn records_by_activity(
    db: &SqlitePool,
    user_id: i64,
    ids: &[i64],
) -> Result<std::collections::HashMap<i64, Vec<Value>>, Reject> {
    let mut out: std::collections::HashMap<i64, Vec<Value>> = std::collections::HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let marks = vec!["?"; ids.len()].join(",");
    let sql = format!("SELECT * FROM personal_records WHERE user_id = ? AND activity_id IN ({marks})");
    let mut q = sqlx::query(&sql).bind(user_id);
    for id in ids {
        q = q.bind(id);
    }
    for row in q.fetch_all(db).await? {
        let key = i(&row, "activity_id").unwrap_or(0);
        out.entry(key).or_default().push(record_value(&row)?);
    }
    Ok(out)
}

// ---- fuelling guidance and heat stress ---------------------------------------------------------

fn fuel_duration(duration_sec: f64) -> String {
    let total_min = (duration_sec / 60.0).round_ties_even() as i64;
    let (hours, minutes) = (total_min.div_euclid(60), total_min.rem_euclid(60));
    if hours != 0 && minutes != 0 {
        format!("{hours}h{minutes:02}m")
    } else if hours != 0 {
        format!("{hours}h")
    } else {
        format!("{minutes}m")
    }
}

/// `compute_fuelling_guidance` (`app/nutrition.py:67`), as the response JSON.
pub fn fuelling_guidance(duration_sec: f64, intensity_race: bool, weight_kg: Option<f64>, heat: bool) -> Option<Value> {
    if duration_sec < 3600.0 {
        return None;
    }
    let hours = duration_sec / 3600.0;
    let mut carbs = if hours < 1.5 {
        30
    } else if hours < 2.5 {
        60
    } else {
        90
    };
    if intensity_race {
        carbs += 15;
    }
    let weight = weight_kg.filter(|w| *w > 0.0).unwrap_or(70.0);
    let mut fluid = 6.5 * weight;
    if heat {
        fluid *= 1.15;
    }
    let fluid_per_hour = (fluid / 25.0).round_ties_even() as i64 * 25;
    let total_carbs = (carbs as f64 * hours).round_ties_even() as i64;
    let total_fluid = (fluid_per_hour as f64 * hours / 25.0).round_ties_even() as i64 * 25;
    let mut note = format!(
        "~{carbs} g carbs/hr and ~{fluid_per_hour} ml fluid/hr over this {} effort",
        fuel_duration(duration_sec)
    );
    if heat {
        note.push_str(" \u{2014} recent heat means extra fluid");
    }
    Some(json!({
        "duration_sec": duration_sec,
        "carbs_g_per_hour": carbs,
        "fluid_ml_per_hour": fluid_per_hour,
        "total_carbs_g": total_carbs,
        "total_fluid_ml": total_fluid,
        "note": note,
    }))
}

/// `_fahrenheit_to_celsius` / `extract_temp_dewpoint_c` / `weather_pace_info` (`app/weather.py`):
/// the heat penalty in seconds per km, or `None` when conditions are neutral or data is missing.
pub fn heat_penalty_sec(weather_json: &str, avg_pace_min_km: Option<f64>) -> Option<f64> {
    let Ok(Some(Py::Dict(weather))) = parse_json(weather_json) else { return None };
    let pace = avg_pace_min_km?;
    if weather.is_empty() {
        return None;
    }
    let field = |keys: &[&str]| {
        keys.iter().find_map(|k| weather.iter().find(|(n, v)| n == k && !matches!(v, Py::None)).map(|(_, v)| v))
    };
    let to_c = |v: Option<&Py>| -> Result<Option<f64>, ()> {
        match v {
            None => Ok(None),
            Some(v) => super::pyval::float_of(v).map(|x| Some((x - 32.0) * 5.0 / 9.0)).map_err(|_| ()),
        }
    };
    let (Ok(temp), Ok(dp)) = (
        to_c(field(&["temp", "temperature", "apparentTemperature"])),
        to_c(field(&["dewPoint", "dew_point"])),
    ) else {
        return None;
    };
    if temp.is_none() && dp.is_none() {
        return None;
    }
    let t = temp.unwrap_or(10.0);
    let d = dp.unwrap_or(5.0);
    let temp_penalty = if (t - 10.0) * 0.4 > 0.0 { (t - 10.0) * 0.4 } else { 0.0 };
    let dp_penalty = if (d - 10.0) * 0.6 > 0.0 { (d - 10.0) * 0.6 } else { 0.0 };
    let factor = 1.0 + (temp_penalty + dp_penalty) / 100.0;
    let adjusted = pace / factor;
    let penalty = (pace - adjusted) * 60.0;
    if penalty < 2.0 { None } else { Some(penalty) }
}

/// `recent_heat_stress` (`app/coach/context.py:508`): any of the last 3 weathered activities of the
/// past 7 days with a heat penalty of 5 s/km or more.
pub async fn recent_heat_stress(db: &SqlitePool, reference: NaiveDate, user_id: i64) -> Result<bool, Reject> {
    let cutoff = super::validate::add_days(reference, -7)?;
    let rows = sqlx::query(
        "SELECT * FROM activities WHERE user_id = ? AND started_at >= ? AND weather_json IS NOT NULL \
         ORDER BY started_at DESC LIMIT 3",
    )
    .bind(user_id)
    .bind(midnight(cutoff))
    .fetch_all(db)
    .await?;
    Ok(rows.iter().any(|r| {
        let weather = s(r, "weather_json").unwrap_or_default();
        heat_penalty_sec(&weather, f(r, "avg_pace_min_km")).is_some_and(|p| p >= 5.0)
    }))
}

/// `round(x, 1)` of a km total (`WeeklyMileage`).
pub fn km1(x: f64) -> f64 {
    py_round(x, 1)
}
