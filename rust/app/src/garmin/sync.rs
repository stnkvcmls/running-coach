//! The Garmin sync functions (`app/garmin_sync.py:313-1531`, `app/main.py:246-345`): which endpoints to call and in
//! which order, what to swallow, what lands in which table. Python source line references are in the doc comments.
//!
//! Exception structure is reproduced faithfully: `Fault::is_rate_limited` is `GarminConnectTooManyRequestsError`
//! (re-raised where Python re-raises), every other `Fault` is an ordinary `Exception` (logged and swallowed where
//! Python swallows). Sleeps match (0.3 s per detail fetch/month, 0.5 s in backfills).

use std::time::Duration;

use chrono::{Datelike, NaiveDate, NaiveDateTime};
use serde_json::{Map, Value, json};
use sqlx::Row;

use super::account::{self, GUser, get_garmin_client, scope_uid};
use super::canary::{self, ACTIVITY_STREAM, DAILY_STATS, HRV_DATA, SLEEP_DATA, now_iso};
use super::parse::{self, Details, Event};
use super::pyval::{self, bind, db_dt, dget, dget_or_empty, num, truthy};
use super::sidecar::GarminClient;
use super::{Fault, Res, cooldown};
use crate::clock;
use crate::routes::activities::pyval::dumps_py;
use crate::routes::activities::streams;
use crate::routes::trends;
use crate::state::AppState;

async fn pause(seconds: f64) {
    tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
}

fn log(msg: &str) {
    eprintln!("garmin: {msg}");
}

fn local_today(state: &AppState) -> NaiveDate {
    trends::local_today(state)
}

// ---- sync_status ------------------------------------------------------------------------------------------------

/// `_get_sync_status`.
pub async fn get_sync_status(state: &AppState, key: &str, user_id: i64) -> Result<Option<String>, sqlx::Error> {
    let value: Option<Option<String>> = sqlx::query_scalar("SELECT value FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1")
        .bind(user_id)
        .bind(key)
        .fetch_optional(&state.db)
        .await?;
    Ok(value.flatten())
}

/// `_set_sync_status`.
pub async fn set_sync_status(state: &AppState, key: &str, value: &str, user_id: i64) -> Result<(), sqlx::Error> {
    let now = db_dt(clock::utc_now());
    let updated = sqlx::query("UPDATE sync_status SET value = ?, updated_at = ? WHERE user_id = ? AND key = ?")
        .bind(value)
        .bind(&now)
        .bind(user_id)
        .bind(key)
        .execute(&state.db)
        .await?;
    if updated.rows_affected() == 0 {
        sqlx::query("INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (?, ?, ?, ?)")
            .bind(user_id)
            .bind(key)
            .bind(value)
            .bind(&now)
            .execute(&state.db)
            .await?;
    }
    Ok(())
}

/// `str(datetime.now(timezone.utc).isoformat())`.
async fn mark_synced(state: &AppState, key: &str, uid: i64) -> Result<(), sqlx::Error> {
    set_sync_status(state, key, &now_iso(), uid).await
}

/// Iterating a decoded payload the way a Python `for` does.
fn py_iter(v: &Value) -> Res<Vec<Value>> {
    match v {
        Value::Array(a) => Ok(a.clone()),
        Value::Object(o) => Ok(o.keys().map(|k| Value::String(k.clone())).collect()),
        Value::String(s) => Ok(s.chars().map(|c| Value::String(c.to_string())).collect()),
        other => Err(Fault::py("TypeError", format!("'{}' object is not iterable", pyval::type_name(other)))),
    }
}

/// A generic `INSERT` of `(column, value)` pairs; returns the new rowid.
async fn insert_row(state: &AppState, table: &str, cols: &[(&str, Value)]) -> Res<i64> {
    let names: Vec<&str> = cols.iter().map(|(n, _)| *n).collect();
    let marks = vec!["?"; cols.len()].join(", ");
    let sql = format!("INSERT INTO {table} ({}) VALUES ({marks})", names.join(", "));
    let mut q = sqlx::query(&sql);
    for (_, v) in cols {
        q = bind(q, v)?;
    }
    Ok(q.execute(&state.db).await?.last_insert_rowid())
}

// ---- activities -------------------------------------------------------------------------------------------------

/// A newly stored activity, as much of it as the callers read.
#[derive(Clone, Debug)]
pub struct NewActivity {
    pub id: i64,
    pub garmin_id: Value,
    pub activity_type: Option<String>,
    pub started_at: Option<NaiveDateTime>,
}

/// `_fetch_activity_details` (:498): every detail endpoint, each failure swallowed.
pub async fn fetch_activity_details(client: &GarminClient<'_>, activity_id: &Value) -> Details {
    let activity_summary = client.activity("get_activity", activity_id).await.ok();
    let splits = client.activity("get_activity_splits", activity_id).await.ok();
    let hr_zones = client.activity("get_activity_hr_in_timezones", activity_id).await.ok();
    let weather = client.activity("get_activity_weather", activity_id).await.ok();
    let _split_summaries = client.activity("get_activity_split_summaries", activity_id).await.ok();
    let typed_splits = client.activity("get_activity_typed_splits", activity_id).await.ok();
    Details { activity_summary, splits, hr_zones, weather, typed_splits }
}

async fn activity_exists(state: &AppState, uid: i64, garmin_id: &Value) -> Res<bool> {
    let q = bind(sqlx::query("SELECT id FROM activities WHERE user_id = ? AND garmin_id = ? LIMIT 1").bind(uid), garmin_id)?;
    Ok(q.fetch_optional(&state.db).await?.is_some())
}

/// `_store_activity` (:534): the new row, or `None` when it is already stored.
pub async fn store_activity(
    state: &AppState,
    summary: &Value,
    details: &Details,
    skip_ai: bool,
    uid: i64,
    client: &GarminClient<'_>,
) -> Res<Option<NewActivity>> {
    let garmin_id = dget(summary, "activityId")?.clone();
    if !truthy(&garmin_id) {
        return Ok(None);
    }
    if activity_exists(state, uid, &garmin_id).await? {
        return Ok(None);
    }
    let fields = parse::extract_activity_fields(summary, details)?;

    let (run_time, walk_time) = match &details.typed_splits {
        Some(t) => parse::run_walk_seconds(t)?,
        None => (Value::Null, Value::Null),
    };
    let empty = json!({});
    let act_summary = match &details.activity_summary {
        Some(a) if truthy(a) => a,
        _ => &empty,
    };
    let power_zones = dget(act_summary, "powerZoneSummaries")?.clone();

    // The per-sample streams (maxchart/maxpoly 10000: mean-maximal curves and the GPS route).
    let laps = client.get_activity_details(&garmin_id).await.ok();
    let (mut mean_max, mut decoupling, mut efficiency) = (Value::Null, Value::Null, Value::Null);
    if let Some(l) = laps.as_ref().filter(|l| truthy(l)) {
        canary::check_payload_fields(l, ACTIVITY_STREAM, "activity_stream");
        let activity_type = fields.iter().find(|(n, _)| *n == "activity_type").and_then(|(_, v)| v.as_str());
        if let Some(curves) = streams::compute_curves_from_details(l, activity_type).filter(truthy) {
            mean_max = Value::String(dumps_py(&curves));
        }
        let (dec, ef) = streams::compute_aerobic_metrics_from_details(l);
        decoupling = dec.map_or(Value::Null, |v| json!(v));
        efficiency = ef.map_or(Value::Null, |v| json!(v));
    }

    let mut cols: Vec<(&str, Value)> = fields.clone();
    cols.push(("user_id", json!(uid)));
    cols.push(("run_time_sec", run_time));
    cols.push(("walk_time_sec", walk_time));
    cols.push(("laps_json", parse::dumps_if_truthy(laps.as_ref())));
    cols.push(("splits_json", parse::dumps_if_truthy(details.splits.as_ref())));
    cols.push(("hr_zones_json", parse::dumps_if_truthy(details.hr_zones.as_ref())));
    cols.push(("weather_json", parse::dumps_if_truthy(details.weather.as_ref())));
    cols.push(("typed_splits_json", parse::dumps_if_truthy(details.typed_splits.as_ref())));
    cols.push(("power_zones_json", parse::dumps_if_truthy(Some(&power_zones))));
    cols.push(("mean_max_json", mean_max));
    cols.push(("decoupling_pct", decoupling));
    cols.push(("efficiency_factor", efficiency));
    cols.push(("raw_json", Value::String(dumps_py(summary))));
    cols.push(("synced_at", Value::String(db_dt(clock::utc_now()))));
    cols.push(("ai_analyzed", json!(i64::from(skip_ai))));
    let id = insert_row(state, "activities", &cols).await?;

    let started_at = fields.iter().find(|(n, _)| *n == "started_at").and_then(|(_, v)| v.as_str()).and_then(trends_parse_dt);
    let activity_type = fields.iter().find(|(n, _)| *n == "activity_type").and_then(|(_, v)| v.as_str()).map(str::to_string);
    log(&format!("stored activity {garmin_id}"));
    Ok(Some(NewActivity { id, garmin_id, activity_type, started_at }))
}

fn trends_parse_dt(s: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(s.trim(), "%Y-%m-%d %H:%M:%S%.f").ok()
}

/// `records.detect_new_records_for_activity` (records.py:166): the number of new records stored.
pub async fn detect_new_records(state: &AppState, uid: i64, activity: &NewActivity) -> Res<usize> {
    let Some(started_at) = activity.started_at else { return Ok(0) };
    let rows = sqlx::query(
        "SELECT activity_type, started_at, mean_max_json FROM activities \
         WHERE user_id = ? AND id != ? AND started_at IS NOT NULL AND started_at < ?",
    )
    .bind(uid)
    .bind(activity.id)
    .bind(db_dt(started_at))
    .fetch_all(&state.db)
    .await?;
    let mut best = trends::records_api::BestState::default();
    for r in &rows {
        let activity_type: Option<String> = r.try_get("activity_type")?;
        let mean_max: Option<String> = r.try_get("mean_max_json")?;
        trends::records_api::accumulate(&mut best, activity_type.as_deref(), mean_max.as_deref()).map_err(|e| Fault::py("AttributeError", e))?;
    }
    let me = sqlx::query("SELECT mean_max_json FROM activities WHERE id = ?").bind(activity.id).fetch_one(&state.db).await?;
    let mean_max: Option<String> = me.try_get("mean_max_json")?;
    let records = trends::records_api::check(activity.id, activity.activity_type.as_deref(), started_at, mean_max.as_deref(), &mut best)
        .map_err(|e| Fault::py("AttributeError", e))?;
    let created = db_dt(clock::utc_now());
    for rec in &records {
        sqlx::query(
            "INSERT INTO personal_records (user_id, record_type, metric, duration_sec, distance_label, value, previous_value, \
             activity_id, achieved_at, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(uid)
        .bind(rec.record_type)
        .bind(rec.metric)
        .bind(rec.duration_sec)
        .bind(&rec.distance_label)
        .bind(rec.value)
        .bind(rec.previous_value)
        .bind(rec.activity_id)
        .bind(db_dt(rec.achieved_at))
        .bind(&created)
        .execute(&state.db)
        .await?;
    }
    Ok(records.len())
}

/// `sync_activities` (:634): poll the 20 most recent activities, store the new ones. A 429 propagates; any other
/// failure is logged and the activities stored so far are returned.
pub async fn sync_activities(state: &AppState, user: Option<&GUser>) -> Res<Vec<NewActivity>> {
    log("syncing recent activities");
    let client = get_garmin_client(state, user).await?;
    let uid = scope_uid(state, user).await?;
    let mut new_activities = Vec::new();
    match sync_activities_inner(state, &client, uid, &mut new_activities).await {
        Ok(()) => Ok(new_activities),
        Err(e) if e.is_rate_limited() => Err(e),
        Err(e) => {
            log(&format!("Activity sync failed: {}: {}", e.type_name(), e.text()));
            Ok(new_activities)
        }
    }
}

async fn sync_activities_inner(state: &AppState, client: &GarminClient<'_>, uid: i64, out: &mut Vec<NewActivity>) -> Res<()> {
    let listing = client.get_activities(0, 20).await?;
    for summary in py_iter(&listing)? {
        let garmin_id = dget(&summary, "activityId")?.clone();
        if !truthy(&garmin_id) {
            continue;
        }
        if activity_exists(state, uid, &garmin_id).await? {
            continue;
        }
        pause(0.3).await;
        let details = fetch_activity_details(client, &garmin_id).await;
        if let Some(activity) = store_activity(state, &summary, &details, false, uid, client).await? {
            out.push(activity.clone());
            // Personal-record detection failures never stop the sync (`logger.exception`).
            // The whole block is Python's `try/except Exception` around detection AND the push: a failing push is logged
            // here too and does not stop the sync.
            let pushed = async {
                if detect_new_records(state, uid, &activity).await? == 0 {
                    return Ok(());
                }
                let lines = crate::coach::context::activity_record_lines(&state.db, activity.id, uid)
                    .await
                    .map_err(|e| Fault::from(e.into_sqlx()))?;
                let title = if lines.len() == 1 { "New personal record!".to_string() } else { format!("{} new personal records!", lines.len()) };
                account::notify(state, uid, "personal_record", &title, &lines.join("; "), Some(&format!("/activities/{}", activity.id))).await.map(|_| ())
            };
            if let Err(e) = pushed.await {
                log(&format!("Personal-record detection failed for activity {}: {}", activity.id, e.text()));
            }
        }
    }
    mark_synced(state, "last_activity_sync", uid).await?;
    log(&format!("Activity sync complete. {} new activities.", out.len()));
    Ok(())
}

// ---- daily summaries --------------------------------------------------------------------------------------------

/// What `sync_daily_summary` returns when it stored a day.
#[derive(Clone, Debug)]
pub struct DailyOut {
    pub date: NaiveDate,
}

/// `sync_daily_summary` (:758): the day's stats, heart rates, sleep, stress and HRV. `target_date = None` is
/// yesterday. A 429 propagates; any other failure is logged and answers `None`.
pub async fn sync_daily_summary(state: &AppState, target_date: Option<NaiveDate>, user: Option<&GUser>) -> Res<Option<DailyOut>> {
    let target = target_date.unwrap_or_else(|| local_today(state) - chrono::Duration::days(1));
    let date_str = target.format("%Y-%m-%d").to_string();
    log(&format!("syncing daily summary for {date_str}"));
    let client = get_garmin_client(state, user).await?;
    let uid = scope_uid(state, user).await?;
    match sync_daily_inner(state, &client, uid, target, &date_str).await {
        Ok(out) => Ok(Some(out)),
        Err(e) if e.is_rate_limited() => Err(e),
        Err(e) => {
            log(&format!("Daily summary sync failed for {date_str}: {}: {}", e.type_name(), e.text()));
            Ok(None)
        }
    }
}

async fn sync_daily_inner(state: &AppState, client: &GarminClient<'_>, uid: i64, target: NaiveDate, date_str: &str) -> Res<DailyOut> {
    let stats = client.day("get_stats", date_str).await?;
    canary::check_payload_fields(&stats, DAILY_STATS, "daily_stats");
    let user_summary = client.day("get_user_summary", date_str).await?;

    let mut raw = Map::new();
    raw.insert("stats".into(), stats.clone());
    raw.insert("user_summary".into(), user_summary);
    // The extras are best effort (`except Exception: pass` swallows even a 429).
    for (key, method) in [("heart_rates", "get_heart_rates"), ("sleep", "get_sleep_data"), ("stress", "get_all_day_stress"), ("hrv", "get_hrv_data")] {
        if let Ok(v) = client.day(method, date_str).await {
            raw.insert(key.into(), v);
        }
    }

    let (mut sleep_seconds, mut sleep_score) = (Value::Null, Value::Null);
    if let Some(sleep) = raw.get("sleep").filter(|s| truthy(s)) {
        canary::check_payload_fields(sleep, SLEEP_DATA, "sleep_data");
        let empty = json!({});
        let dto = dget_or_empty(sleep, "dailySleepDTO", &empty)?;
        sleep_seconds = dget(dto, "sleepTimeSeconds")?.clone();
        let dto2 = dget_or_empty(sleep, "dailySleepDTO", &empty)?;
        let scores = dget_or_empty(dto2, "sleepScores", &empty)?;
        let overall = dget_or_empty(scores, "overall", &empty)?;
        sleep_score = dget(overall, "value")?.clone();
    }

    let avg_stress = dget(&stats, "averageStressLevel")?;
    let stress_avg = if truthy(avg_stress) { avg_stress.clone() } else { Value::Null };

    let (mut hrv_avg, mut hrv_weekly, mut hrv_status, mut hrv_low, mut hrv_high) = (Value::Null, Value::Null, Value::Null, Value::Null, Value::Null);
    if let Some(hrv) = raw.get("hrv").filter(|h| truthy(h)) {
        canary::check_payload_fields(hrv, HRV_DATA, "hrv_data");
        let empty = json!({});
        let summary = dget_or_empty(hrv, "hrvSummary", &empty)?;
        let summary = if truthy(summary) { summary } else { &empty };
        hrv_avg = dget(summary, "lastNightAvg")?.clone();
        hrv_weekly = dget(summary, "weeklyAvg")?.clone();
        hrv_status = dget(summary, "status")?.clone();
        (hrv_low, hrv_high) = parse::hrv_baseline_range(summary);
    }

    let get = |k: &str| dget(&stats, k).cloned();
    let moderate = dget(&stats, "moderateIntensityMinutes")?;
    let vigorous = dget(&stats, "vigorousIntensityMinutes")?;
    let zero = json!(0);
    let intensity = pyval::add(if truthy(moderate) { moderate } else { &zero }, if truthy(vigorous) { vigorous } else { &zero })?;
    let fields: Vec<(&str, Value)> = vec![
        ("steps", get("totalSteps")?),
        ("total_calories", get("totalKilocalories")?),
        ("active_calories", get("activeKilocalories")?),
        ("resting_hr", get("restingHeartRate")?),
        ("max_hr", get("maxHeartRate")?),
        ("stress_avg", stress_avg),
        ("sleep_seconds", sleep_seconds),
        ("sleep_score", sleep_score),
        ("body_battery_high", get("bodyBatteryHighestValue")?),
        ("body_battery_low", get("bodyBatteryLowestValue")?),
        ("intensity_minutes", intensity),
        ("floors_climbed", get("floorsAscended")?),
        ("hrv_avg", hrv_avg),
        ("hrv_weekly_avg", hrv_weekly),
        ("hrv_status", hrv_status),
        ("hrv_baseline_low", hrv_low),
        ("hrv_baseline_high", hrv_high),
        ("raw_json", Value::String(dumps_py(&Value::Object(raw)))),
        ("synced_at", Value::String(db_dt(clock::utc_now()))),
        ("ai_analyzed", json!(0)),
    ];

    let day = target.format("%Y-%m-%d").to_string();
    let existing: Option<i64> =
        sqlx::query_scalar("SELECT id FROM daily_summaries WHERE user_id = ? AND date = ? LIMIT 1").bind(uid).bind(&day).fetch_optional(&state.db).await?;
    match existing {
        Some(id) => {
            let sets: Vec<String> = fields.iter().map(|(n, _)| format!("{n} = ?")).collect();
            let sql = format!("UPDATE daily_summaries SET {} WHERE id = ?", sets.join(", "));
            let mut q = sqlx::query(&sql);
            for (_, v) in &fields {
                q = bind(q, v)?;
            }
            q.bind(id).execute(&state.db).await?;
        }
        None => {
            let mut cols: Vec<(&str, Value)> = vec![("user_id", json!(uid)), ("date", json!(day))];
            cols.extend(fields);
            insert_row(state, "daily_summaries", &cols).await?;
        }
    }
    mark_synced(state, "last_daily_sync", uid).await?;
    log(&format!("Daily summary synced for {date_str}"));
    Ok(DailyOut { date: target })
}

// ---- athlete profile --------------------------------------------------------------------------------------------

/// `_fetch_latest_garmin_weight` (:874): grams, `None` on any failure.
async fn fetch_latest_weight(state: &AppState, client: &GarminClient<'_>) -> Option<Value> {
    let attempt = async {
        let today = local_today(state);
        let start = today - chrono::Duration::days(30);
        let data = client.get_body_composition(&start.format("%Y-%m-%d").to_string(), &today.format("%Y-%m-%d").to_string()).await?;
        let data = if truthy(&data) { data } else { json!({}) };
        let list = dget(&data, "dateWeightList")?;
        let mut latest = Value::Null;
        if truthy(list) {
            for m in py_iter(list)? {
                let w = dget(&m, "weight")?;
                if truthy(w) {
                    latest = w.clone();
                }
            }
        }
        Ok::<Value, Fault>(latest)
    };
    attempt.await.ok()
}

/// `_fetch_garmin_profile_fields` (:891).
async fn fetch_profile_fields(state: &AppState, client: &GarminClient<'_>) -> Res<Vec<(&'static str, Value)>> {
    let mut fields: Vec<(&'static str, Value)> = Vec::new();
    if let Ok(name) = client.get_full_name().await
        && truthy(&name)
    {
        fields.push(("name", name));
    }
    let mut user_data = json!({});
    if let Ok(settings) = client.get_user_profile().await {
        let settings = if truthy(&settings) { settings } else { json!({}) };
        if let Ok(ud) = dget(&settings, "userData") {
            user_data = if truthy(ud) { ud.clone() } else { json!({}) };
        }
    }
    if let Some(dob) = parse::parse_calendar_date(dget(&user_data, "birthDate")?) {
        fields.push(("date_of_birth", json!(dob.format("%Y-%m-%d").to_string())));
    }
    let w = dget(&user_data, "weight")?;
    let weight_g = if truthy(w) { Some(w.clone()) } else { fetch_latest_weight(state, client).await };
    if let Some(weight) = weight_g.filter(truthy) {
        let grams = num(&weight, "unsupported operand type(s) for /")?;
        fields.push(("weight_kg", json!(pyval::round_n(grams / 1000.0, 1))));
    }
    let attempt = async {
        for delta in [0_i64, 1] {
            let day = (local_today(state) - chrono::Duration::days(delta)).format("%Y-%m-%d").to_string();
            let stats = client.day("get_stats", &day).await?;
            let stats = if truthy(&stats) { stats } else { json!({}) };
            let rhr = dget(&stats, "restingHeartRate")?;
            if truthy(rhr) {
                return Ok::<Option<Value>, Fault>(Some(rhr.clone()));
            }
        }
        Ok(None)
    };
    if let Ok(Some(rhr)) = attempt.await {
        fields.push(("resting_hr", rhr));
    }
    Ok(fields)
}

/// `sync_athlete_profile` (:932): `Ok(true)` when a profile was stored.
pub async fn sync_athlete_profile(state: &AppState, user: Option<&GUser>) -> Res<bool> {
    log("syncing athlete profile from Garmin");
    let client = get_garmin_client(state, user).await?;
    let uid = scope_uid(state, user).await?;
    match sync_profile_inner(state, &client, uid).await {
        Ok(stored) => Ok(stored),
        Err(e) if e.is_rate_limited() => Err(e),
        Err(e) => {
            log(&format!("Athlete profile sync failed: {}: {}", e.type_name(), e.text()));
            Ok(false)
        }
    }
}

async fn sync_profile_inner(state: &AppState, client: &GarminClient<'_>, uid: i64) -> Res<bool> {
    let fields = fetch_profile_fields(state, client).await?;
    if fields.is_empty() {
        log("No Garmin profile fields available to sync");
        return Ok(false);
    }
    let stored = sqlx::query("SELECT id, name, date_of_birth, weight_kg, resting_hr FROM athlete_profiles WHERE user_id = ? LIMIT 1")
        .bind(uid)
        .fetch_optional(&state.db)
        .await?;
    let now = db_dt(clock::utc_now());
    match stored {
        None => {
            let mut cols: Vec<(&str, Value)> = vec![("user_id", json!(uid))];
            cols.extend(fields.iter().map(|(n, v)| (*n, v.clone())));
            cols.push(("created_at", json!(now)));
            cols.push(("updated_at", json!(now)));
            insert_row(state, "athlete_profiles", &cols).await?;
        }
        Some(row) => {
            // SQLAlchemy writes only the columns whose value differs, and bumps `updated_at` only then.
            let id: i64 = row.try_get("id")?;
            let mut changed: Vec<&(&str, Value)> = Vec::new();
            for f in &fields {
                if !same_as_stored(&row, f.0, &f.1) {
                    changed.push(f);
                }
            }
            if !changed.is_empty() {
                let mut sets: Vec<String> = changed.iter().map(|(n, _)| format!("{n} = ?")).collect();
                sets.push("updated_at = ?".to_string());
                let sql = format!("UPDATE athlete_profiles SET {} WHERE id = ?", sets.join(", "));
                let mut q = sqlx::query(&sql);
                for (_, v) in &changed {
                    q = bind(q, v)?;
                }
                q.bind(&now).bind(id).execute(&state.db).await?;
            }
        }
    }
    mark_synced(state, "last_profile_sync", uid).await?;
    log(&format!("Athlete profile synced from Garmin: {}", fields.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ")));
    Ok(true)
}

/// Whether the stored column already equals the new value (Python `==` between the loaded attribute and the new one).
fn same_as_stored(row: &sqlx::sqlite::SqliteRow, col: &str, new: &Value) -> bool {
    match new {
        Value::String(s) => row.try_get_unchecked::<Option<String>, _>(col).ok().flatten().as_deref() == Some(s.as_str()),
        Value::Number(n) => {
            let stored = row.try_get_unchecked::<Option<f64>, _>(col).ok().flatten();
            stored.is_some() && stored == n.as_f64()
        }
        _ => false,
    }
}

// ---- backfills --------------------------------------------------------------------------------------------------

/// `backfill_activities` (:971): all historical activities on first start, page by page, resumable.
pub async fn backfill_activities(state: &AppState) -> Res<()> {
    let uid = scope_uid(state, None).await?;
    if let Err(e) = backfill_activities_inner(state, uid).await {
        log(&format!("Activity backfill failed: {}: {}", e.type_name(), e.text()));
    }
    Ok(())
}

async fn backfill_activities_inner(state: &AppState, uid: i64) -> Res<()> {
    let status = get_sync_status(state, "backfill_activities", uid).await?;
    if status.as_deref() == Some("complete") {
        log("Activity backfill already complete");
        return Ok(());
    }
    let mut page: i64 = match status.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => s.trim().parse().unwrap_or(0),
        None => 0,
    };
    let client = get_garmin_client(state, None).await?;
    let page_size = 100;
    loop {
        let listing = client.get_activities(page * page_size, page_size).await?;
        if !truthy(&listing) {
            break;
        }
        let items = py_iter(&listing)?;
        for summary in &items {
            let garmin_id = dget(summary, "activityId")?.clone();
            if !truthy(&garmin_id) || activity_exists(state, uid, &garmin_id).await? {
                continue;
            }
            pause(0.5).await;
            let attempt = async {
                let details = fetch_activity_details(&client, &garmin_id).await;
                store_activity(state, summary, &details, true, uid, &client).await
            };
            if let Err(e) = attempt.await {
                log(&format!("Failed to backfill activity {garmin_id}: {}", e.text()));
            }
        }
        page += 1;
        set_sync_status(state, "backfill_activities", &page.to_string(), uid).await?;
        if (items.len() as i64) < page_size {
            break;
        }
    }
    set_sync_status(state, "backfill_activities", "complete", uid).await?;
    // Pages arrive newest-first: rebuild the personal-record history chronologically once everything is stored.
    if let Err(e) = trends::records_api::rebuild(state, uid).await {
        log(&format!("Personal-record rebuild failed after backfill: {e}"));
    }
    Ok(())
}

/// `backfill_daily_summaries` (:1042): the last 365 days, resumable.
pub async fn backfill_daily_summaries(state: &AppState) -> Res<()> {
    let uid = scope_uid(state, None).await?;
    if let Err(e) = backfill_daily_inner(state, uid).await {
        log(&format!("Daily summary backfill failed: {}: {}", e.type_name(), e.text()));
    }
    Ok(())
}

async fn backfill_daily_inner(state: &AppState, uid: i64) -> Res<()> {
    let status = get_sync_status(state, "backfill_daily", uid).await?;
    if status.as_deref() == Some("complete") {
        log("Daily summary backfill already complete");
        return Ok(());
    }
    let start: i64 = match status.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => s.trim().parse().unwrap_or(0),
        None => 0,
    };
    let today = local_today(state);
    for days_ago in start..366 {
        let target = today - chrono::Duration::days(days_ago);
        let day = target.format("%Y-%m-%d").to_string();
        let exists: Option<i64> =
            sqlx::query_scalar("SELECT id FROM daily_summaries WHERE user_id = ? AND date = ? LIMIT 1").bind(uid).bind(&day).fetch_optional(&state.db).await?;
        if exists.is_some() {
            continue;
        }
        pause(0.5).await;
        // `sync_daily_summary(target)`: no user, so the bootstrap client; every exception (a 429 too) is swallowed.
        if let Ok(Some(done)) = sync_daily_summary(state, Some(target), None).await {
            sqlx::query("UPDATE daily_summaries SET ai_analyzed = 1 WHERE user_id = ? AND date = ?")
                .bind(uid)
                .bind(done.date.format("%Y-%m-%d").to_string())
                .execute(&state.db)
                .await?;
        }
        if days_ago % 30 == 0 {
            set_sync_status(state, "backfill_daily", &days_ago.to_string(), uid).await?;
        }
    }
    set_sync_status(state, "backfill_daily", "complete", uid).await?;
    Ok(())
}

// ---- calendar ---------------------------------------------------------------------------------------------------

/// `int(x)` as the race detail fields use it; `None` where Python raises `TypeError`/`ValueError`.
fn py_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.is_finite()).map(pyval::int_trunc)),
        Value::Bool(b) => Some(i64::from(*b)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// `_fetch_workout_details` (:1275): the workout dict, `None` on a non-dict or a swallowed failure.
async fn fetch_workout_details(client: &GarminClient<'_>, workout_id: &Value) -> Res<Option<Value>> {
    match client.connectapi(&format!("/workout-service/workout/{}", pyval::py_str(workout_id))).await {
        Ok(d) if d.is_object() => Ok(Some(d)),
        Ok(_) => Ok(None),
        Err(e) if e.is_rate_limited() => Err(e),
        Err(_) => Ok(None),
    }
}

/// `_fetch_race_event_details` (:1288).
async fn fetch_race_event_details(client: &GarminClient<'_>, item: &Value) -> Res<Option<Value>> {
    let uuid = pyval::or_chain(&[dget(item, "shareableEventUuid")?, dget(item, "eventUuid")?]);
    if !truthy(uuid) {
        return Ok(None);
    }
    match client.connectapi(&format!("/calendar-service/event/{}/shareable", pyval::py_str(uuid))).await {
        Ok(d) if d.is_object() => Ok(Some(d)),
        Ok(_) => Ok(None),
        Err(e) if e.is_rate_limited() => Err(e),
        Err(_) => Ok(None),
    }
}

/// The `(year, month)` of the current and the next five months.
fn months_to_fetch(today: NaiveDate) -> Vec<(i32, u32)> {
    (0..6)
        .map(|offset| {
            let mut m = today.month() + offset;
            let mut y = today.year();
            while m > 12 {
                m -= 12;
                y += 1;
            }
            (y, m)
        })
        .collect()
}

/// `sync_calendar` (:1366): six months of races and workouts, with workout steps and race goal details. Returns the
/// number of events fetched; a 429 stops further fetches, the events fetched so far are stored, then it is raised.
pub async fn sync_calendar(state: &AppState, user: Option<&GUser>) -> Res<usize> {
    log("syncing Garmin calendar");
    let client = get_garmin_client(state, user).await?;
    let today = local_today(state);
    let mut all_events: Vec<Event> = Vec::new();
    let mut succeeded: Vec<(i32, u32)> = Vec::new();
    let mut rate_limit: Option<Fault> = None;

    for (year, month) in months_to_fetch(today) {
        let attempt = async {
            let data = client.connectapi(&format!("/calendar-service/year/{year}/month/{}", month - 1)).await?;
            let parsed = parse::parse_calendar_response(&data)?;
            all_events.extend(parsed);
            succeeded.push((year, month));
            pause(0.3).await;
            Ok::<(), Fault>(())
        };
        match attempt.await {
            Ok(()) => {}
            Err(e) if e.is_rate_limited() => {
                log(&format!("Garmin rate-limited (429) fetching calendar for {year}-{month:02}; stopping further fetches"));
                rate_limit = Some(e);
                break;
            }
            Err(e) => log(&format!("Failed to fetch calendar for {year}-{month:02}: {}", e.text())),
        }
    }

    // Workout steps.
    if rate_limit.is_none() {
        for evt in &mut all_events {
            if evt.get("event_type").and_then(Value::as_str) != Some("workout") {
                continue;
            }
            let raw = raw_of(evt)?;
            let workout_id = pyval::or_chain(&[dget(&raw, "workoutId")?, dget(&raw, "id")?]);
            if !truthy(workout_id) || truthy(dget(&raw, "workoutSteps")?) || truthy(dget(&raw, "workoutSegments")?) {
                continue;
            }
            pause(0.3).await;
            match fetch_workout_details(&client, workout_id).await {
                Ok(Some(data)) if truthy(&data) => {
                    evt.insert("raw_json".into(), Value::String(dumps_py(&data)));
                }
                Ok(_) => {}
                Err(e) => {
                    log("Garmin rate-limited (429) fetching workout details; keeping fetched events");
                    rate_limit = Some(e);
                    break;
                }
            }
        }
    }

    // Race goal time, priority and projections.
    if rate_limit.is_none() {
        for evt in &mut all_events {
            if evt.get("event_type").and_then(Value::as_str) != Some("race") {
                continue;
            }
            let mut raw = raw_of(evt)?;
            if !truthy(dget(&raw, "shareableEventUuid")?) {
                continue;
            }
            pause(0.3).await;
            let detail = match fetch_race_event_details(&client, &raw).await {
                Ok(d) => d,
                Err(e) => {
                    log("Garmin rate-limited (429) fetching race details; keeping fetched events");
                    rate_limit = Some(e);
                    break;
                }
            };
            let Some(detail) = detail.filter(truthy) else { continue };
            if !evt.get("goal_time_sec").is_some_and(truthy)
                && let Some(goal) = parse::extract_goal_time(&detail)?
            {
                evt.insert("goal_time_sec".into(), json!(goal));
            }
            let customization = dget(&detail, "eventCustomization")?;
            let customization = if truthy(customization) { customization.clone() } else { json!({}) };
            if !evt.get("priority").is_some_and(truthy) && dget(&customization, "isPrimaryEvent")? == &Value::Bool(true) {
                evt.insert("priority".into(), json!("A"));
            }
            let projected = dget(&customization, "projectedRaceTimeDurationSeconds")?.clone();
            let predicted = dget(&customization, "predictedRaceTimeDurationSeconds")?.clone();
            if truthy(&projected)
                && let Some(p) = py_int(&projected)
            {
                evt.insert("projected_race_time_sec".into(), json!(p));
            }
            if truthy(&predicted)
                && let Some(p) = py_int(&predicted)
            {
                evt.insert("predicted_race_time_sec".into(), json!(p));
            }
            if let Value::Object(o) = &mut raw {
                o.insert("_eventDetail".into(), detail);
            }
            evt.insert("raw_json".into(), Value::String(dumps_py(&raw)));
        }
    }

    let uid = scope_uid(state, user).await?;
    match store_calendar(state, uid, today, &all_events, &succeeded).await {
        Ok(()) => {
            if let Err(e) = mark_synced(state, "last_calendar_sync", uid).await {
                log(&format!("Calendar sync failed: {e}"));
            }
        }
        Err(e) => log(&format!("Calendar sync failed: {}: {}", e.type_name(), e.text())),
    }
    match rate_limit {
        Some(e) => Err(e),
        None => Ok(all_events.len()),
    }
}

/// `json.loads(evt["raw_json"]) if evt["raw_json"] else {}`.
fn raw_of(evt: &Event) -> Res<Value> {
    match evt.get("raw_json").and_then(Value::as_str).filter(|t| !t.is_empty()) {
        Some(text) => serde_json::from_str(text).map_err(|e| Fault::py("JSONDecodeError", e.to_string())),
        None => Ok(json!({})),
    }
}

const MERGE_COLUMNS: [&str; 12] = [
    "event_type",
    "date",
    "title",
    "distance_m",
    "distance_label",
    "goal_time_sec",
    "priority",
    "workout_type",
    "workout_description",
    "raw_json",
    "projected_race_time_sec",
    "predicted_race_time_sec",
];

/// The DB half of `sync_calendar` (:1480): upsert every event, drop stale future events of the months that were
/// fetched. All or nothing, like the single `db.commit()` of the original.
async fn store_calendar(state: &AppState, uid: i64, today: NaiveDate, events: &[Event], succeeded: &[(i32, u32)]) -> Res<()> {
    let mut tx = state.db.begin().await?;
    let mut seen: Vec<String> = Vec::new();
    let now = db_dt(clock::utc_now());
    for evt in events {
        let garmin_id = evt.get("garmin_id").and_then(Value::as_str).unwrap_or_default().to_string();
        seen.push(garmin_id.clone());
        let found = sqlx::query("SELECT id, raw_json, title, distance_m, distance_label, goal_time_sec, priority, workout_type, workout_description, projected_race_time_sec, predicted_race_time_sec FROM garmin_calendar_events WHERE user_id = ? AND garmin_id = ? LIMIT 1")
            .bind(uid)
            .bind(&garmin_id)
            .fetch_optional(&mut *tx)
            .await?;
        match found {
            Some(row) => {
                let id: i64 = row.try_get("id")?;
                let mut stored = Map::new();
                for col in MERGE_COLUMNS {
                    if let Ok(v) = row.try_get_unchecked::<Option<String>, _>(col) {
                        stored.insert(col.to_string(), v.map_or(Value::Null, Value::String));
                    }
                }
                let updates = parse::merge_updates(&stored, evt);
                let mut sets: Vec<String> = updates.iter().map(|(c, _)| format!("{c} = ?")).collect();
                sets.push("synced_at = ?".to_string());
                let sql = format!("UPDATE garmin_calendar_events SET {} WHERE id = ?", sets.join(", "));
                let mut q = sqlx::query(&sql);
                for (_, v) in &updates {
                    q = bind(q, v)?;
                }
                q.bind(&now).bind(id).execute(&mut *tx).await?;
            }
            None => {
                let mut names = vec!["user_id".to_string()];
                names.extend(evt.keys().cloned());
                names.push("synced_at".to_string());
                let sql = format!("INSERT INTO garmin_calendar_events ({}) VALUES ({})", names.join(", "), vec!["?"; names.len()].join(", "));
                let mut q = sqlx::query(&sql).bind(uid);
                for v in evt.values() {
                    q = bind(q, v)?;
                }
                q.bind(&now).execute(&mut *tx).await?;
            }
        }
    }
    if succeeded.is_empty() {
        log("Skipping stale calendar event cleanup: no calendar months fetched successfully");
    } else {
        let rows = sqlx::query("SELECT id, garmin_id, CAST(date AS TEXT) AS date FROM garmin_calendar_events WHERE user_id = ? AND date >= ?")
            .bind(uid)
            .bind(today.format("%Y-%m-%d").to_string())
            .fetch_all(&mut *tx)
            .await?;
        let mut removed = 0;
        for row in &rows {
            let garmin_id: String = row.try_get("garmin_id")?;
            let date: Option<String> = row.try_get("date")?;
            let in_month = date
                .as_deref()
                .and_then(|d| NaiveDate::parse_from_str(d.get(..10).unwrap_or(d), "%Y-%m-%d").ok())
                .is_some_and(|d| succeeded.contains(&(d.year(), d.month())));
            if in_month && !(seen.contains(&garmin_id) && !seen.is_empty()) {
                sqlx::query("DELETE FROM garmin_calendar_events WHERE id = ?").bind(row.try_get::<i64, _>("id")?).execute(&mut *tx).await?;
                removed += 1;
            }
        }
        if removed > 0 {
            log(&format!("Removed {removed} stale calendar events"));
        }
    }
    tx.commit().await?;
    Ok(())
}

// ---- per-user runs (app/main.py) ----------------------------------------------------------------------------------

/// `_auto_analyze_new_activities` (main.py:197): queue AI analysis for new runs of the last 48 hours.
pub async fn auto_analyze_new_activities(state: &AppState, user_id: i64, new_activities: &[NewActivity]) -> Res<()> {
    if !state.settings.auto_analyze_activities || new_activities.is_empty() {
        return Ok(());
    }
    let cutoff = clock::utc_now() - chrono::Duration::hours(48);
    for a in new_activities {
        let attempt = async {
            if !crate::coach::context::training_load_is_run(a.activity_type.as_deref()) {
                return Ok::<(), Fault>(());
            }
            let Some(started) = a.started_at else { return Ok(()) };
            if started < cutoff {
                return Ok(());
            }
            let existing: Option<i64> =
                sqlx::query_scalar("SELECT id FROM insights WHERE user_id = ? AND trigger_type = 'activity' AND trigger_id = ? LIMIT 1")
                    .bind(user_id)
                    .bind(a.id)
                    .fetch_optional(&state.db)
                    .await?;
            if existing.is_some() {
                return Ok(());
            }
            crate::coach::jobs::enqueue_job(&state.db, "analyze_activity", &json!({"activity_id": a.id}), user_id).await?;
            Ok(())
        };
        if let Err(e) = attempt.await {
            log(&format!("Auto-analyze enqueue failed for activity {} (user {user_id}): {}", a.id, e.text()));
        }
    }
    Ok(())
}

/// `run_activity_sync_for_user` (main.py:246).
pub async fn run_activity_sync_for_user(state: &AppState, user_id: i64, include_calendar: bool) -> Res<()> {
    let Some(user) = account::load_user(state, user_id).await? else { return Ok(()) };
    if !account::authenticate_or_flag(state, &user).await? {
        return Ok(());
    }
    let new_activities = match sync_activities(state, Some(&user)).await {
        Ok(n) => n,
        Err(e) if e.is_rate_limited() => {
            cooldown::start(user_id);
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    if let Err(e) = auto_analyze_new_activities(state, user_id, &new_activities).await {
        log(&format!("Auto-analyze check failed for user {user_id}: {}", e.text()));
    }
    if include_calendar {
        match sync_calendar(state, Some(&user)).await {
            Ok(_) => {}
            Err(e) if e.is_rate_limited() => {
                cooldown::start(user_id);
                return Ok(());
            }
            Err(e) => log(&format!("Calendar sync failed for user {user_id}: {}", e.text())),
        }
    }
    cooldown::clear(user_id);
    Ok(())
}

/// `run_daily_sync_for_user` (main.py:283): profile, calendar, then the rolling window of daily summaries.
pub async fn run_daily_sync_for_user(state: &AppState, user_id: i64) -> Res<()> {
    let Some(user) = account::load_user(state, user_id).await? else { return Ok(()) };
    if !account::authenticate_or_flag(state, &user).await? {
        return Ok(());
    }
    match sync_athlete_profile(state, Some(&user)).await {
        Ok(_) => {}
        Err(e) if e.is_rate_limited() => {
            cooldown::start(user_id);
            return Ok(());
        }
        Err(e) => log(&format!("Athlete profile sync failed for user {user_id}: {}", e.text())),
    }
    match sync_calendar(state, Some(&user)).await {
        Ok(_) => {}
        Err(e) if e.is_rate_limited() => {
            cooldown::start(user_id);
            return Ok(());
        }
        Err(e) => log(&format!("Calendar sync failed for user {user_id}: {}", e.text())),
    }
    let window = state.settings.daily_sync_window_days.max(1);
    let today = local_today(state);
    let mut today_summary = None;
    for offset in 0..window {
        let target = today - chrono::Duration::days(offset);
        match sync_daily_summary(state, Some(target), Some(&user)).await {
            Ok(s) => {
                if offset == 0 {
                    today_summary = s;
                }
            }
            Err(e) if e.is_rate_limited() => {
                cooldown::start(user_id);
                return Ok(());
            }
            Err(e) => return Err(e),
        }
    }
    cooldown::clear(user_id);
    super::tail::after_daily_sync(state, user_id, today_summary.as_ref()).await;
    Ok(())
}

/// `_sync_calendar_for_user` (routers/daily.py:528).
pub async fn sync_calendar_for_user(state: &AppState, user_id: i64) -> Res<()> {
    let Some(user) = account::load_user(state, user_id).await? else { return Ok(()) };
    match sync_calendar(state, Some(&user)).await {
        Ok(_) => Ok(()),
        Err(e) if e.is_rate_limited() => {
            cooldown::start(user_id);
            Ok(())
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_months_roll_over_the_year() {
        let d = NaiveDate::from_ymd_opt(2026, 11, 28).unwrap_or_default();
        assert_eq!(months_to_fetch(d), [(2026, 11), (2026, 12), (2027, 1), (2027, 2), (2027, 3), (2027, 4)]);
    }

    #[test]
    fn race_ints_follow_int() {
        assert_eq!(py_int(&json!(12900.4)), Some(12900));
        assert_eq!(py_int(&json!("bad")), None);
        assert_eq!(py_int(&json!(" 42 ")), Some(42));
        assert_eq!(py_int(&json!([1])), None);
    }
}
