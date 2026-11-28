//! `GET /activities/{activity_id}` (`app/routers/activities.py::api_activity_detail`).
//!
//! Besides reading, the original repairs data on the way: it back-fills the aerobic metrics of an
//! activity that lacks them and runs the lazy personal-record re-mine (`records::ensure_backfilled`).
//! Both writes are reproduced, and so is the on-demand GPS download from Garmin (`refetch_route`, through the
//! Garmin sidecar; the request is no longer handed to the original for it). Only the personal-record re-mine
//! can still hand the request to the original (see `records::ensure_backfilled`).

use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use chrono::{Duration, NaiveDate, NaiveDateTime};
use serde_json::{Map, Value, json};
use sqlx::Row;
use sqlx::sqlite::SqliteRow;

use super::adherence::{self, ActivityFacts, PlanDay, Step};
use super::pyval::{PyInt, int_param, json_response, unprocessable};
use super::utils::{parse_activity_charts, parse_activity_route, safe_json_loads, truthy};
use super::{dt_json, get_f, get_i, get_s, opt_f, opt_i, opt_s, records, streams};
use crate::clock;
use crate::error::ApiError;
use crate::fmt;
use crate::original;
use crate::state::AppState;
use crate::user::CurrentUser;

const RUN_WORKOUT_TYPES: [&str; 5] = ["easy", "tempo", "long", "interval", "race"];
const CROSS_CATEGORIES: [&str; 3] = ["bike", "swim", "walk"];
/// `PLAN_MATCH_MIN_DISTANCE_RATIO`
const PLAN_MATCH_MIN_DISTANCE_RATIO: f64 = 0.5;


const ACTIVITY_COLUMNS: &str = "id, garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_hr, \
    max_hr, min_hr, avg_pace_min_km, calories, elevation_gain, elevation_loss, max_elevation, min_elevation, \
    avg_cadence, max_cadence, avg_stride, training_effect_aerobic, training_effect_anaerobic, vo2max, avg_power, \
    normalized_power, training_stress_score, intensity_factor, avg_ground_contact_time, avg_vertical_oscillation, \
    avg_vertical_ratio, avg_speed, max_speed, avg_respiration_rate, max_respiration_rate, run_time_sec, \
    walk_time_sec, decoupling_pct, efficiency_factor, laps_json, splits_json, hr_zones_json, weather_json, \
    raw_json, power_zones_json, feedback_rating, feedback_tags, feedback_text, rpe";

/// An object with its keys in the given order (the response models' field order).
fn obj(fields: Vec<(&str, Value)>) -> Value {
    Value::Object(fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn fail<T>(why: &str) -> Result<T, ApiError> {
    Err(ApiError::Internal(why.to_string()))
}

/// `local_today()`: today's date in the configured TIMEZONE.
fn local_today(state: &AppState) -> NaiveDate {
    let now = clock::utc_now();
    match state.settings.timezone.parse::<chrono_tz::Tz>() {
        Ok(tz) => now.and_utc().with_timezone(&tz).date_naive(),
        Err(_) => now.date(),
    }
}

// ---- weather (app/weather.py) --------------------------------------------------------------------

/// `float(v)` for the weather fields; `None` where Python's `float()` raises.
fn weather_float(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::String(s) => s.trim().replace('_', "").parse().ok(),
        _ => None,
    }
}

fn weather_field<'a>(data: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| data.get(*k).filter(|v| !v.is_null()))
}

/// `(adjusted pace, penalty s/km, description)`.
type WeatherInfo = (Option<f64>, Option<f64>, Option<String>);

/// `weather_pace_info`.
pub fn weather_pace_info(
    weather: Option<&Value>,
    avg_pace: Option<f64>,
) -> Result<WeatherInfo, ApiError> {
    let none = Ok((None, None, None));
    let (Some(weather), Some(avg)) = (weather.filter(|w| truthy(w)), avg_pace) else { return none };
    let data = match weather {
        Value::Object(o) => o,
        Value::Array(_) => return none, // no key can be found in a list of dicts
        // `"temp" in "text"` is a substring test: a hit then fails on `data["temp"]`.
        Value::String(s) => {
            let keys = ["temp", "temperature", "apparentTemperature", "dewPoint", "dew_point"];
            return if keys.iter().any(|k| s.contains(k)) { fail("weather text") } else { none };
        }
        _ => return fail("weather of an unsupported type"),
    };
    let (raw_temp, raw_dp) = (weather_field(data, &["temp", "temperature", "apparentTemperature"]), weather_field(data, &["dewPoint", "dew_point"]));
    let to_c = |v: Option<&Value>| match v {
        None => Ok(None),
        Some(v) => weather_float(v).map(|f| Some((f - 32.0) * 5.0 / 9.0)).ok_or(()),
    };
    let (Ok(temp), Ok(dp)) = (to_c(raw_temp), to_c(raw_dp)) else { return none };
    if temp.is_none() && dp.is_none() {
        return none;
    }
    let (t, d) = (temp.unwrap_or(10.0), dp.unwrap_or(5.0));
    let total_pct = (0.0f64).max((t - 10.0) * 0.4) + (0.0f64).max((d - 10.0) * 0.6);
    let factor = 1.0 + total_pct / 100.0;
    let adjusted = avg / factor;
    let penalty = (avg - adjusted) * 60.0;
    if penalty < 2.0 {
        return none;
    }
    let rounded = penalty.round_ties_even();
    let temp_str = temp.map_or_else(|| "hot conditions".to_string(), |t| format!("{t:.0}°C"));
    let conditions = match dp.filter(|d| *d > 10.0) {
        Some(d) => format!("{temp_str} / dew point {d:.0}°C"),
        None => temp_str,
    };
    let description = format!("{conditions} — ~{} s/km heat penalty, effort was stronger than the clock", rounded as i64);
    Ok((Some(adjusted), Some(rounded), Some(description)))
}

// ---- plan-day matching (app/routers/_shared.py) -------------------------------------------------

fn categorize(activity_type: Option<&str>) -> &'static str {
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

fn fulfils(workout_type: &str, category: &str) -> bool {
    if RUN_WORKOUT_TYPES.contains(&workout_type) {
        return category == "run";
    }
    match workout_type {
        "strength" => category == "strength",
        "cross" => CROSS_CATEGORIES.contains(&category),
        _ => false,
    }
}

struct DayActivity {
    id: i64,
    activity_type: Option<String>,
    distance_m: Option<f64>,
    started_at: Option<NaiveDateTime>,
}

/// `_select_plan_day_activity`: the activity that completed the plan day, if any.
fn select_plan_day_activity(day: &PlanDay, day_date: NaiveDate, today: NaiveDate, candidates: &[DayActivity]) -> Option<i64> {
    if day.workout_type == "rest" || day_date > today {
        return None;
    }
    let mut eligible: Vec<&DayActivity> =
        candidates.iter().filter(|a| fulfils(&day.workout_type, categorize(a.activity_type.as_deref()))).collect();
    let target = if RUN_WORKOUT_TYPES.contains(&day.workout_type.as_str()) { day.target_distance_m } else { None }
        .filter(|t| *t > 0.0);
    if let Some(t) = target {
        let min_distance = t * PLAN_MATCH_MIN_DISTANCE_RATIO;
        eligible.retain(|a| a.distance_m.unwrap_or(0.0) >= min_distance);
    }
    let rank = |a: &DayActivity| {
        let gap = target.map_or(0.0, |t| (a.distance_m.unwrap_or(0.0) - t).abs());
        (gap, a.started_at.unwrap_or(NaiveDateTime::MAX))
    };
    let mut best: Option<(&DayActivity, (f64, NaiveDateTime))> = None;
    for a in eligible {
        let r = rank(a);
        if best.as_ref().is_none_or(|(_, b)| r.0 < b.0 || (r.0 == b.0 && r.1 < b.1)) {
            best = Some((a, r));
        }
    }
    best.map(|(a, _)| a.id)
}

// ---- response pieces -----------------------------------------------------------------------------

struct Event {
    id: i64,
    event_type: Option<String>,
    date: String,
    title: Option<String>,
    distance_m: Option<f64>,
    distance_label: Option<String>,
    goal_time_sec: Option<i64>,
    priority: Option<String>,
    workout_type: Option<String>,
    workout_description: Option<String>,
    raw_json: Option<String>,
}

const EVENT_COLUMNS: &str = "id, event_type, date, title, distance_m, distance_label, goal_time_sec, priority, \
    workout_type, workout_description, raw_json";

impl Event {
    fn from_row(r: &SqliteRow) -> Result<Self, ApiError> {
        Ok(Self {
            id: r.try_get_unchecked("id")?,
            event_type: get_s(r, "event_type")?,
            date: get_s(r, "date")?.unwrap_or_default(),
            title: get_s(r, "title")?,
            distance_m: get_f(r, "distance_m")?,
            distance_label: get_s(r, "distance_label")?,
            goal_time_sec: get_i(r, "goal_time_sec")?,
            priority: get_s(r, "priority")?,
            workout_type: get_s(r, "workout_type")?,
            workout_description: get_s(r, "workout_description")?,
            raw_json: get_s(r, "raw_json")?,
        })
    }

    /// `_enrich_event_with_steps`: the `CalendarEventResponse` and whether it carries steps.
    fn response(&self) -> Result<(Value, bool), ApiError> {
        let date = fmt::iso_date(&self.date).ok_or_else(|| ApiError::Internal("bad event date".into()))?;
        let mut steps: Option<Vec<Step>> = None;
        if self.event_type.as_deref() == Some("workout")
            && let Some(raw) = self.raw_json.as_deref().filter(|r| !r.is_empty())
        {
            let parsed = adherence::parse_workout_steps(raw).map_err(|()| ApiError::Internal("workout steps".into()))?;
            if !parsed.is_empty() {
                steps = Some(parsed);
            }
        }
        let has_steps = steps.is_some();
        let body = json!({
            "id": self.id,
            "event_type": opt_s(self.event_type.clone()),
            "date": date,
            "title": opt_s(self.title.clone()),
            "distance_m": opt_f(self.distance_m),
            "distance_label": opt_s(self.distance_label.clone()),
            "goal_time_sec": opt_i(self.goal_time_sec),
            "priority": opt_s(self.priority.clone()),
            "workout_type": opt_s(self.workout_type.clone()),
            "workout_description": opt_s(self.workout_description.clone()),
            "workout_steps": steps.map(|s| s.iter().map(Step::to_json).collect::<Vec<_>>()),
            "fuelling_guidance": null,
        });
        Ok((body, has_steps))
    }
}

/// `adherence_for_activity` and the scheduled workout, for an activity that has a start time.
async fn scheduled_and_adherence(
    state: &AppState,
    user_id: i64,
    activity_id: i64,
    started_at: &str,
    facts: &ActivityFacts,
) -> Result<(Value, Value), ApiError> {
    let started = fmt::iso_datetime(started_at).ok_or_else(|| ApiError::Internal("bad started_at".into()))?;
    let activity_date = NaiveDate::parse_from_str(&started[..10], "%Y-%m-%d").map_err(|e| ApiError::Internal(e.to_string()))?;
    let date_text = activity_date.format("%Y-%m-%d").to_string();
    let event_sql = format!("SELECT {EVENT_COLUMNS} FROM garmin_calendar_events WHERE user_id = ? AND date = ? AND event_type = 'workout'");
    let first = sqlx::query(&format!("{event_sql} LIMIT 1")).bind(user_id).bind(&date_text).fetch_optional(&state.db).await?;
    let (mut scheduled, mut has_garmin_steps) = (Value::Null, false);
    if let Some(row) = first {
        let (body, has) = Event::from_row(&row)?.response()?;
        scheduled = body;
        has_garmin_steps = has;
    }

    let mut matched_plan_day: Option<(PlanDay, Option<f64>)> = None;
    if !has_garmin_steps {
        let day = sqlx::query(
            "SELECT d.id, d.workout_type, d.day_date, d.target_distance_m, d.target_pace_min_km \
             FROM training_plan_days d JOIN training_plans p ON p.id = d.plan_id \
             WHERE p.user_id = ? AND d.user_id = ? AND d.day_date = ? \
             ORDER BY p.generated_at DESC, p.id DESC, d.id DESC LIMIT 1",
        )
        .bind(user_id)
        .bind(user_id)
        .bind(&date_text)
        .fetch_optional(&state.db)
        .await?;
        if let Some(r) = day {
            let plan_day = PlanDay {
                workout_type: get_s(&r, "workout_type")?.unwrap_or_default(),
                target_distance_m: get_f(&r, "target_distance_m")?,
                target_pace_min_km: get_f(&r, "target_pace_min_km")?,
            };
            if RUN_WORKOUT_TYPES.contains(&plan_day.workout_type.as_str()) {
                let day_start = format!("{date_text} 00:00:00.000000");
                let day_end = format!("{} 00:00:00.000000", (activity_date + Duration::days(1)).format("%Y-%m-%d"));
                let rows = sqlx::query(
                    "SELECT id, activity_type, distance_m, started_at FROM activities \
                     WHERE user_id = ? AND started_at >= ? AND started_at < ?",
                )
                .bind(user_id)
                .bind(day_start)
                .bind(day_end)
                .fetch_all(&state.db)
                .await?;
                let mut candidates = Vec::new();
                for row in &rows {
                    candidates.push(DayActivity {
                        id: row.try_get_unchecked("id")?,
                        activity_type: get_s(row, "activity_type")?,
                        distance_m: get_f(row, "distance_m")?,
                        started_at: get_s(row, "started_at")?.and_then(|s| {
                            NaiveDateTime::parse_from_str(&s, "%Y-%m-%d %H:%M:%S%.f").ok()
                        }),
                    });
                }
                let today = local_today(state);
                if select_plan_day_activity(&plan_day, activity_date, today, &candidates) == Some(activity_id) {
                    let threshold: Option<Option<f64>> =
                        sqlx::query_scalar("SELECT threshold_pace_min_km FROM athlete_profiles WHERE user_id = ? LIMIT 1")
                            .bind(user_id)
                            .fetch_optional(&state.db)
                            .await?;
                    matched_plan_day = Some((plan_day, threshold.flatten()));
                }
            }
        }
    }

    // adherence_for_activity: the first calendar workout of the day that carries steps, else the plan day.
    let events = sqlx::query(&event_sql).bind(user_id).bind(&date_text).fetch_all(&state.db).await?;
    let mut steps: Vec<Step> = Vec::new();
    for row in &events {
        if let Some(raw) = get_s(row, "raw_json")?.filter(|r| !r.is_empty()) {
            let parsed = adherence::parse_workout_steps(&raw).map_err(|()| ApiError::Internal("workout steps".into()))?;
            if !parsed.is_empty() {
                steps = parsed;
                break;
            }
        }
    }
    if steps.is_empty()
        && let Some((day, threshold)) = &matched_plan_day
    {
        steps = adherence::plan_day_steps(day, *threshold).map_err(|()| ApiError::Internal("plan steps".into()))?;
    }
    let adherence = adherence::compute_adherence(facts, &steps).unwrap_or(Value::Null);
    Ok((scheduled, adherence))
}

/// The user's metric zones grouped by metric, in first-seen order.
async fn metric_zones(state: &AppState) -> Result<Value, ApiError> {
    let rows = sqlx::query("SELECT metric_key, zone_name, zone_color, percentile_label, min_value, max_value FROM metric_zones")
        .fetch_all(&state.db)
        .await?;
    let mut out = Map::new();
    for r in &rows {
        let key = get_s(r, "metric_key")?.unwrap_or_default();
        let zone = json!({
            "metric_key": key,
            "zone_name": get_s(r, "zone_name")?,
            "zone_color": get_s(r, "zone_color")?,
            "percentile_label": get_s(r, "percentile_label")?,
            "min_value": opt_f(get_f(r, "min_value")?),
            "max_value": opt_f(get_f(r, "max_value")?),
        });
        if let Some(Value::Array(list)) = out.get_mut(&key) {
            list.push(zone);
        } else {
            out.insert(key, Value::Array(vec![zone]));
        }
    }
    Ok(Value::Object(out))
}

/// `feedback_tags` as `ActivityDetail.parse_feedback_tags` validates it (`list[str] | None`), then
/// as the handler assigns it (`safe_json_loads`).
fn feedback_tags(raw: Option<&str>) -> Result<Value, ApiError> {
    let Some(raw) = raw else { return Ok(Value::Null) };
    let validated = match serde_json::from_str::<Value>(raw) {
        Ok(v) => v,
        Err(_) => return Ok(Value::Null),
    };
    let ok = match &validated {
        Value::Null => true,
        Value::Array(a) => a.iter().all(Value::is_string),
        _ => false,
    };
    if !ok {
        return fail("feedback_tags is not a list of strings");
    }
    Ok(safe_json_loads(Some(raw)).unwrap_or(Value::Null))
}

/// The try-block of the on-demand GPS backfill (`routers/activities.py:104`): the activity's details with the
/// polyline from Garmin, and the route parsed from them. `None` for every failure (the original logs it and goes on).
async fn refetch_route(state: &AppState, garmin_id: i64) -> Option<(Value, Value)> {
    let client = crate::garmin::account::get_garmin_client(state, None).await.ok()?;
    let fresh = client.get_activity_details(&json!(garmin_id)).await.ok()?;
    let route = parse_activity_route(&fresh).ok()??;
    Some((fresh, route))
}

pub async fn detail(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(raw_id): Path<String>,
    req: Request,
) -> Result<Response, ApiError> {
    let id = match int_param("path", "activity_id", &raw_id, None, None) {
        Ok(id) => id,
        Err(e) => return Ok(unprocessable(vec![e])),
    };
    let PyInt::Small(id) = id else { return fail("id out of range") };
    let id = i64::try_from(id).or_else(|_| fail("id out of range"))?;

    let sql = format!("SELECT {ACTIVITY_COLUMNS} FROM activities WHERE id = ? AND user_id = ? LIMIT 1");
    let Some(row) = sqlx::query(&sql).bind(id).bind(user.id).fetch_optional(&state.db).await? else {
        return Err(ApiError::not_found("Activity not found"));
    };

    let splits = safe_json_loads(get_s(&row, "splits_json")?.as_deref());
    let hr_zones = safe_json_loads(get_s(&row, "hr_zones_json")?.as_deref());
    let weather = safe_json_loads(get_s(&row, "weather_json")?.as_deref());
    let power_zones = safe_json_loads(get_s(&row, "power_zones_json")?.as_deref());
    let mut laps = safe_json_loads(get_s(&row, "laps_json")?.as_deref());
    let mut route = match &laps {
        Some(l) => parse_activity_route(l).map_err(ApiError::Internal)?,
        None => None,
    };

    // On-demand GPS backfill: activities synced before route support lack the polyline. When the summary
    // advertises one, the details are fetched again from Garmin (the bootstrap client, like the original) and
    // cached back into laps_json. Any failure is swallowed (`except Exception: logger.debug`).
    if route.is_none()
        && let Some(garmin_id) = get_i(&row, "garmin_id")?.filter(|g| *g != 0)
    {
        let summary = safe_json_loads(get_s(&row, "raw_json")?.as_deref()).filter(truthy);
        let advertises_polyline = match &summary {
            None => false,
            Some(Value::Object(o)) => o.get("hasPolyline").is_some_and(truthy),
            Some(_) => return fail("raw_json is not a dict"),
        };
        if advertises_polyline && let Some((fresh, refreshed)) = refetch_route(&state, garmin_id).await {
            sqlx::query("UPDATE activities SET laps_json = ? WHERE id = ?")
                .bind(crate::garmin::parse::dumps(&fresh))
                .bind(id)
                .execute(&state.db)
                .await?;
            laps = Some(fresh);
            route = Some(refreshed);
        }
    }

    let chart_data = match &laps {
        Some(l) => parse_activity_charts(l).map_err(ApiError::Internal)?,
        None => json!({}),
    };

    // Back-fill aerobic metrics for activities synced before the feature landed.
    let (mut decoupling, mut efficiency) = (get_f(&row, "decoupling_pct")?, get_f(&row, "efficiency_factor")?);
    if decoupling.is_none()
        && let Some(l) = laps.as_ref().filter(|l| truthy(l))
    {
        let (dec, ef) = streams::compute_aerobic_metrics_from_details(l);
        if dec.is_some() || ef.is_some() {
            sqlx::query("UPDATE activities SET decoupling_pct = ?, efficiency_factor = ? WHERE id = ?")
                .bind(dec)
                .bind(ef)
                .bind(id)
                .execute(&state.db)
                .await?;
            (decoupling, efficiency) = (dec, ef);
        }
    }

    let insight = sqlx::query(
        "SELECT id, created_at, trigger_type, trigger_id, content, summary, category FROM insights \
         WHERE user_id = ? AND trigger_type = 'activity' AND trigger_id = ? LIMIT 1",
    )
    .bind(user.id)
    .bind(id)
    .fetch_optional(&state.db)
    .await?;
    let insight = match insight {
        None => Value::Null,
        Some(r) => json!({
            "id": r.try_get_unchecked::<i64, _>("id")?,
            "created_at": dt_json(get_s(&r, "created_at")?)?,
            "trigger_type": opt_s(get_s(&r, "trigger_type")?),
            "trigger_id": opt_i(get_i(&r, "trigger_id")?),
            "content": opt_s(get_s(&r, "content")?),
            "summary": opt_s(get_s(&r, "summary")?),
            "category": opt_s(get_s(&r, "category")?),
        }),
    };

    let zones = metric_zones(&state).await?;

    let started_at = get_s(&row, "started_at")?;
    let (scheduled, adherence_json) = match started_at.as_deref().filter(|s| !s.is_empty()) {
        Some(started) => {
            let facts = ActivityFacts {
                splits_json: get_s(&row, "splits_json")?,
                laps_json: get_s(&row, "laps_json")?,
                avg_pace_min_km: get_f(&row, "avg_pace_min_km")?,
                distance_m: get_f(&row, "distance_m")?,
            };
            scheduled_and_adherence(&state, user.id, id, started, &facts).await?
        }
        None => (Value::Null, Value::Null),
    };

    let (wx_pace, wx_penalty, wx_description) = weather_pace_info(weather.as_ref(), get_f(&row, "avg_pace_min_km")?)?;

    if !records::ensure_backfilled(&state, user.id).await? {
        return Ok(original::proxy(State(state.original.clone()), req).await);
    }
    let personal_records = records::for_activity(&state, user.id, id).await?;

    let f = |c: &str| get_f(&row, c).map(opt_f);
    let tags = feedback_tags(get_s(&row, "feedback_tags")?.as_deref())?;
    let null = || Value::Null;
    let body = obj(vec![
        ("id", json!(id)),
        ("garmin_id", opt_i(get_i(&row, "garmin_id")?)),
        ("activity_type", opt_s(get_s(&row, "activity_type")?)),
        ("name", opt_s(get_s(&row, "name")?)),
        ("started_at", dt_json(started_at)?),
        ("duration_sec", f("duration_sec")?),
        ("distance_m", f("distance_m")?),
        ("avg_hr", opt_i(get_i(&row, "avg_hr")?)),
        ("max_hr", opt_i(get_i(&row, "max_hr")?)),
        ("min_hr", opt_i(get_i(&row, "min_hr")?)),
        ("avg_pace_min_km", f("avg_pace_min_km")?),
        ("calories", f("calories")?),
        ("elevation_gain", f("elevation_gain")?),
        ("elevation_loss", f("elevation_loss")?),
        ("max_elevation", f("max_elevation")?),
        ("min_elevation", f("min_elevation")?),
        ("avg_cadence", f("avg_cadence")?),
        ("max_cadence", f("max_cadence")?),
        ("avg_stride", f("avg_stride")?),
        ("training_effect_aerobic", f("training_effect_aerobic")?),
        ("training_effect_anaerobic", f("training_effect_anaerobic")?),
        ("vo2max", f("vo2max")?),
        ("avg_power", f("avg_power")?),
        ("normalized_power", f("normalized_power")?),
        ("training_stress_score", f("training_stress_score")?),
        ("intensity_factor", f("intensity_factor")?),
        ("avg_ground_contact_time", f("avg_ground_contact_time")?),
        ("avg_vertical_oscillation", f("avg_vertical_oscillation")?),
        ("avg_vertical_ratio", f("avg_vertical_ratio")?),
        ("avg_speed", f("avg_speed")?),
        ("max_speed", f("max_speed")?),
        ("avg_respiration_rate", f("avg_respiration_rate")?),
        ("max_respiration_rate", f("max_respiration_rate")?),
        ("run_time_sec", f("run_time_sec")?),
        ("walk_time_sec", f("walk_time_sec")?),
        ("decoupling_pct", opt_f(decoupling)),
        ("efficiency_factor", opt_f(efficiency)),
        ("weather_adjusted_pace_min_km", opt_f(wx_pace)),
        ("weather_penalty_sec_per_km", opt_f(wx_penalty)),
        ("weather_description", opt_s(wx_description)),
        ("splits", splits.unwrap_or_else(null)),
        ("hr_zones", hr_zones.unwrap_or_else(null)),
        ("weather", weather.unwrap_or_else(null)),
        ("power_zones", power_zones.unwrap_or_else(null)),
        ("chart_data", chart_data),
        ("route", route.unwrap_or_else(null)),
        ("metric_zones", zones),
        ("feedback_rating", opt_s(get_s(&row, "feedback_rating")?)),
        ("feedback_tags", tags),
        ("feedback_text", opt_s(get_s(&row, "feedback_text")?)),
        ("rpe", opt_i(get_i(&row, "rpe")?)),
        ("insight", insight),
        ("scheduled_workout", scheduled),
        ("adherence", adherence_json),
        ("personal_records", if personal_records.is_empty() { Value::Null } else { Value::Array(personal_records) }),
    ]);
    Ok(json_response(StatusCode::OK, &body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(t: &str, target: Option<f64>) -> PlanDay {
        PlanDay { workout_type: t.into(), target_distance_m: target, target_pace_min_km: None }
    }

    fn act(id: i64, kind: &str, dist: f64, at: &str) -> DayActivity {
        DayActivity {
            id,
            activity_type: Some(kind.into()),
            distance_m: Some(dist),
            started_at: NaiveDateTime::parse_from_str(at, "%Y-%m-%d %H:%M:%S").ok(),
        }
    }

    #[test]
    fn plan_day_goes_to_the_run_closest_to_target() {
        let d = NaiveDate::from_ymd_opt(2026, 6, 23).unwrap_or_default();
        let list = [
            act(1, "running", 2000.0, "2026-06-23 07:00:00"),
            act(2, "running", 9500.0, "2026-06-23 18:00:00"),
            act(3, "cycling", 9000.0, "2026-06-23 12:00:00"),
            act(4, "running", 8800.0, "2026-06-23 09:00:00"),
        ];
        assert_eq!(select_plan_day_activity(&day("interval", Some(9000.0)), d, d, &list), Some(4));
        assert_eq!(select_plan_day_activity(&day("rest", None), d, d, &list), None);
        let tomorrow = d + Duration::days(1);
        assert_eq!(select_plan_day_activity(&day("easy", None), tomorrow, d, &list), None);
        assert_eq!(select_plan_day_activity(&day("easy", None), d, d, &list), Some(1));
        assert_eq!(select_plan_day_activity(&day("cross", None), d, d, &list), Some(3));
    }

    #[test]
    fn weather_penalty_needs_heat() {
        let hot = json!({"temp": 86, "dewPoint": 70});
        let (pace, penalty, text) = weather_pace_info(Some(&hot), Some(5.0)).unwrap_or_default();
        assert!(pace.is_some_and(|p| p < 5.0));
        assert_eq!(penalty, Some(38.0));
        assert_eq!(text.as_deref(), Some("30°C / dew point 21°C — ~38 s/km heat penalty, effort was stronger than the clock"));
        let cool = json!({"temp": 45});
        assert_eq!(weather_pace_info(Some(&cool), Some(5.0)).unwrap_or_default(), (None, None, None));
        assert_eq!(weather_pace_info(None, Some(5.0)).unwrap_or_default(), (None, None, None));
    }

    #[test]
    fn feedback_tags_must_be_a_list_of_strings() {
        assert_eq!(feedback_tags(Some(r#"["a","b"]"#)).ok(), Some(json!(["a", "b"])));
        assert_eq!(feedback_tags(Some("not json")).ok(), Some(Value::Null));
        assert_eq!(feedback_tags(None).ok(), Some(Value::Null));
        assert!(feedback_tags(Some("[1]")).is_err());
    }

    #[test]
    fn categories() {
        assert_eq!(categorize(Some("Trail Running")), "run");
        assert_eq!(categorize(Some("hiking")), "walk");
        assert_eq!(categorize(None), "other");
    }
}
