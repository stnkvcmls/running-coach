//! `app/records.py` (personal records) and the two `app/streams.py` backfills the trends routes
//! trigger (`backfill_missing_aerobic_metrics` line 632, `backfill_missing_distance_efforts`
//! line 718), which write to `activities` before the routes read.

use chrono::{Duration, NaiveDateTime};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

use super::pyval::{dt_param, json_dumps, parse_dt, py_float, py_int_str};
use super::streams::{RACE_DISTANCES_M, aerobic_metrics_from_details, compute_curves_from_details};
use super::utcnow_micros;
use crate::error::ApiError;
use crate::state::AppState;

const BACKFILL_STATUS_KEY: &str = "personal_records_backfill_version";
const BACKFILL_VERSION: i64 = 2;
const DISTANCE_EFFORTS_BACKFILL_CHUNK: i64 = 200;
const DURATION_METRICS: [&str; 2] = ["power", "gap_speed"];

/// `(activity id, decoupling_pct, efficiency_factor)` to store.
pub type AerobicUpdate = (i64, Option<f64>, Option<f64>);

/// `backfill_missing_aerobic_metrics`: the updates the original would stage. `Err` carries the
/// updates staged before an exception (which the route swallows) and its text.
pub async fn aerobic_backfill_updates(
    conn: &mut SqliteConnection,
    user_id: i64,
) -> Result<Result<Vec<AerobicUpdate>, (Vec<AerobicUpdate>, String)>, ApiError> {
    let rows = sqlx::query(
        "SELECT id, laps_json FROM activities WHERE decoupling_pct IS NULL AND laps_json IS NOT NULL \
         AND user_id = ? ORDER BY started_at DESC LIMIT 500",
    )
    .bind(user_id)
    .fetch_all(&mut *conn)
    .await?;
    let mut updates = Vec::new();
    for r in &rows {
        let laps: String = r.try_get("laps_json")?;
        let Ok(details) = serde_json::from_str::<Value>(&laps) else { continue };
        match aerobic_metrics_from_details(&details) {
            Ok((dec, ef)) if dec.is_some() || ef.is_some() => updates.push((r.try_get("id")?, dec, ef)),
            Ok(_) => {}
            Err(why) => return Ok(Err((updates, why))),
        }
    }
    Ok(Ok(updates))
}

// ---- record detection ---------------------------------------------------------------------------

pub(crate) struct Rec {
    pub(crate) record_type: &'static str,
    pub(crate) metric: Option<&'static str>,
    pub(crate) duration_sec: Option<i64>,
    pub(crate) distance_label: Option<String>,
    pub(crate) value: f64,
    pub(crate) previous_value: Option<f64>,
    pub(crate) activity_id: i64,
    pub(crate) achieved_at: NaiveDateTime,
}

#[derive(Default)]
pub(crate) struct BestState {
    duration_best: Vec<((&'static str, i64), f64)>,
    distance_best: Vec<(String, f64)>,
}

fn get_best<K: PartialEq + Copy>(list: &[(K, f64)], key: K) -> Option<f64> {
    list.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

fn set_best<K: PartialEq + Clone>(list: &mut Vec<(K, f64)>, key: &K, v: f64) {
    match list.iter_mut().find(|(k, _)| k == key) {
        Some(slot) => slot.1 = v,
        None => list.push((key.clone(), v)),
    }
}

/// `_is_run` (line 69).
pub fn is_run(activity_type: Option<&str>) -> bool {
    activity_type.filter(|t| !t.is_empty()).is_some_and(|t| {
        let t = t.to_lowercase();
        t.contains("run") || t.contains("treadmill")
    })
}

fn parse_curve(mean_max_json: Option<&str>) -> Result<Option<serde_json::Map<String, Value>>, ApiError> {
    let Some(text) = mean_max_json.filter(|t| !t.is_empty()) else { return Ok(None) };
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(m)) => Ok(Some(m)),
        Ok(_) => Err(ApiError::Internal("AttributeError: mean_max_json is not a dict".into())),
        Err(_) => Ok(None),
    }
}

/// `_duration_curve` (line 77): `{duration: value}` in stored order.
fn duration_curve(curve: &serde_json::Map<String, Value>, metric: &str) -> Result<Vec<(i64, f64)>, ApiError> {
    let sub = match curve.get(metric) {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(o)) => o,
        Some(Value::Array(a)) if a.is_empty() => return Ok(Vec::new()),
        Some(_) => return Err(ApiError::Internal("AttributeError: curve has no attribute 'items'".into())),
    };
    let mut out: Vec<(i64, f64)> = Vec::new();
    for (dur, val) in sub {
        if let (Some(d), Some(v)) = (py_int_str(dur), py_float(val)) {
            set_best(&mut out, &d, v);
        }
    }
    Ok(out)
}

/// `_distance_efforts` (line 91): `{label: seconds}` for numeric entries.
fn distance_efforts(curve: &serde_json::Map<String, Value>) -> Vec<(String, f64)> {
    match curve.get("distance_efforts") {
        Some(Value::Object(o)) => o
            .iter()
            .filter_map(|(label, s)| match s {
                Value::Number(n) => n.as_f64().map(|v| (label.clone(), v)),
                Value::Bool(b) => Some((label.clone(), f64::from(u8::from(*b)))),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// `_check_and_record` (line 132).
fn check_and_record(
    id: i64,
    activity_type: Option<&str>,
    started_at: NaiveDateTime,
    mean_max_json: Option<&str>,
    state: &mut BestState,
) -> Result<Vec<Rec>, ApiError> {
    if !is_run(activity_type) {
        return Ok(Vec::new());
    }
    let Some(curve) = parse_curve(mean_max_json)? else { return Ok(Vec::new()) };
    let mut records = Vec::new();
    for metric in DURATION_METRICS {
        for (duration, value) in duration_curve(&curve, metric)? {
            let key = (metric, duration);
            let prior = get_best(&state.duration_best, key);
            if prior.is_none_or(|p| value > p) {
                records.push(Rec {
                    record_type: "duration",
                    metric: Some(metric),
                    duration_sec: Some(duration),
                    distance_label: None,
                    value,
                    previous_value: prior,
                    activity_id: id,
                    achieved_at: started_at,
                });
                set_best(&mut state.duration_best, &key, value);
            }
        }
    }
    for (label, seconds) in distance_efforts(&curve) {
        let prior = state.distance_best.iter().find(|(l, _)| *l == label).map(|(_, v)| *v);
        if prior.is_none_or(|p| seconds < p) {
            records.push(Rec {
                record_type: "distance",
                metric: None,
                duration_sec: None,
                distance_label: Some(label.clone()),
                value: seconds,
                previous_value: prior,
                activity_id: id,
                achieved_at: started_at,
            });
            set_best(&mut state.distance_best, &label, seconds);
        }
    }
    Ok(records)
}

fn internal<E: std::fmt::Display>(e: E) -> ApiError {
    ApiError::Internal(e.to_string())
}

/// `backfill_missing_distance_efforts` (streams.py:718): how many activities were updated, or the
/// Python exception text (the caller leaves the version stale and the staged work is dropped).
async fn backfill_missing_distance_efforts(state: &AppState, user_id: i64) -> Result<Result<i64, String>, ApiError> {
    let rows = sqlx::query(
        "SELECT id, activity_type, laps_json FROM activities WHERE laps_json IS NOT NULL \
         AND (mean_max_json IS NULL OR mean_max_json NOT LIKE '%distance_efforts%') AND user_id = ? \
         ORDER BY started_at DESC LIMIT ?",
    )
    .bind(user_id)
    .bind(DISTANCE_EFFORTS_BACKFILL_CHUNK)
    .fetch_all(&state.db)
    .await?;
    let mut updates: Vec<(i64, String)> = Vec::new();
    for r in &rows {
        let laps: String = r.try_get("laps_json")?;
        let Ok(details) = serde_json::from_str::<Value>(&laps) else { continue };
        let activity_type: Option<String> = r.try_get("activity_type")?;
        match compute_curves_from_details(&details, activity_type.as_deref()) {
            Ok(Some(curves)) => updates.push((r.try_get("id")?, json_dumps(&curves))),
            Ok(None) => {}
            Err(why) => return Ok(Err(why)),
        }
    }
    let updated = i64::try_from(updates.len()).unwrap_or(i64::MAX);
    if !updates.is_empty() {
        let mut tx = state.db.begin().await?;
        for (id, json) in &updates {
            sqlx::query("UPDATE activities SET mean_max_json = ? WHERE id = ?").bind(json).bind(id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
    }
    Ok(Ok(updated))
}

/// `rebuild_personal_records` (line 211): replay every activity, oldest first.
async fn rebuild_personal_records(state: &AppState, user_id: i64) -> Result<(), ApiError> {
    let mut tx = state.db.begin().await?;
    sqlx::query("DELETE FROM personal_records WHERE user_id = ?").bind(user_id).execute(&mut *tx).await?;
    let rows = sqlx::query(
        "SELECT id, activity_type, started_at, mean_max_json FROM activities \
         WHERE user_id = ? AND started_at IS NOT NULL ORDER BY started_at ASC",
    )
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;
    let mut state_best = BestState::default();
    let created = dt_param(utcnow_micros());
    for r in &rows {
        let started: String = r.try_get("started_at")?;
        let Some(started_at) = parse_dt(&started) else { continue };
        let activity_type: Option<String> = r.try_get("activity_type")?;
        let mean_max: Option<String> = r.try_get("mean_max_json")?;
        let records =
            check_and_record(r.try_get("id")?, activity_type.as_deref(), started_at, mean_max.as_deref(), &mut state_best)?;
        for rec in records {
            sqlx::query(
                "INSERT INTO personal_records (user_id, record_type, metric, duration_sec, distance_label, value, \
                 previous_value, activity_id, achieved_at, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(user_id)
            .bind(rec.record_type)
            .bind(rec.metric)
            .bind(rec.duration_sec)
            .bind(&rec.distance_label)
            .bind(rec.value)
            .bind(rec.previous_value)
            .bind(rec.activity_id)
            .bind(dt_param(rec.achieved_at))
            .bind(&created)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

/// `ensure_records_backfilled` (line 237).
async fn ensure_records_backfilled(state: &AppState, user_id: i64) -> Result<(), ApiError> {
    let status: Option<Option<String>> =
        sqlx::query_scalar("SELECT value FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1")
            .bind(user_id)
            .bind(BACKFILL_STATUS_KEY)
            .fetch_optional(&state.db)
            .await?;
    let current_version = match status.as_ref().and_then(|v| v.as_deref()).filter(|v| !v.is_empty()) {
        Some(v) => v.trim().parse::<i64>().map_err(internal)?,
        None => 0,
    };
    if current_version >= BACKFILL_VERSION {
        return Ok(());
    }
    let has_history: Option<i64> =
        sqlx::query_scalar("SELECT id FROM activities WHERE user_id = ? AND started_at IS NOT NULL LIMIT 1")
            .bind(user_id)
            .fetch_optional(&state.db)
            .await?;
    if has_history.is_some() {
        match backfill_missing_distance_efforts(state, user_id).await? {
            Ok(updated) if updated >= DISTANCE_EFFORTS_BACKFILL_CHUNK => return Ok(()),
            Ok(_) => {
                if rebuild_personal_records(state, user_id).await.is_err() {
                    return Ok(()); // "Lazy personal-record backfill failed": version stays stale
                }
            }
            Err(_) => return Ok(()),
        }
    }
    let now = dt_param(utcnow_micros());
    let version = BACKFILL_VERSION.to_string();
    if status.is_some() {
        sqlx::query("UPDATE sync_status SET value = ?, updated_at = ? WHERE user_id = ? AND key = ?")
            .bind(&version)
            .bind(&now)
            .bind(user_id)
            .bind(BACKFILL_STATUS_KEY)
            .execute(&state.db)
            .await?;
    } else {
        sqlx::query("INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (?, ?, ?, ?)")
            .bind(user_id)
            .bind(BACKFILL_STATUS_KEY)
            .bind(&version)
            .bind(&now)
            .execute(&state.db)
            .await?;
    }
    Ok(())
}

// ---- formatting (line 380) ------------------------------------------------------------------------

fn format_duration_label(duration_sec: i64) -> String {
    if duration_sec < 60 {
        return format!("{duration_sec}-sec");
    }
    let mins = duration_sec as f64 / 60.0;
    if mins == mins.trunc() { format!("{}-min", mins as i64) } else { format!("{mins:.1}-min") }
}

fn format_pace_from_speed(speed_ms: Option<f64>) -> String {
    let Some(speed) = speed_ms.filter(|s| *s != 0.0 && *s > 0.0) else { return "n/a".to_string() };
    let pace_min_km = (1000.0 / speed) / 60.0;
    let mut m = pace_min_km.trunc() as i64;
    let mut s = ((pace_min_km - m as f64) * 60.0).round_ties_even() as i64;
    if s == 60 {
        m += 1;
        s = 0;
    }
    format!("{m}:{s:02}/km")
}

fn format_race_time(seconds: Option<f64>) -> String {
    let Some(seconds) = seconds else { return "n/a".to_string() };
    let seconds = seconds.round_ties_even() as i64;
    let (h, rem) = (seconds.div_euclid(3600), seconds.rem_euclid(3600));
    let (m, s) = (rem.div_euclid(60), rem.rem_euclid(60));
    if h != 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// A `PersonalRecord` row as `PersonalRecordResponse` prints it (`_to_pr_response`).
struct Pr {
    id: i64,
    record_type: String,
    metric: Option<String>,
    pub(crate) duration_sec: Option<i64>,
    pub(crate) distance_label: Option<String>,
    pub(crate) value: f64,
    pub(crate) previous_value: Option<f64>,
    pub(crate) activity_id: i64,
    achieved_at: String,
}

impl Pr {
    fn label(&self) -> String {
        if self.record_type == "duration" {
            let metric = if self.metric.as_deref() == Some("power") { "power" } else { "GAP-pace" };
            format!("{} {metric}", format_duration_label(self.duration_sec.unwrap_or(0)))
        } else {
            self.distance_label.clone().unwrap_or_default()
        }
    }

    fn display_value(&self) -> String {
        if self.record_type == "duration" {
            if self.metric.as_deref() == Some("power") {
                format!("{:.0} W", self.value)
            } else {
                format_pace_from_speed(Some(self.value))
            }
        } else {
            format_race_time(Some(self.value))
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "record_type": self.record_type,
            "metric": self.metric,
            "duration_sec": self.duration_sec,
            "distance_label": self.distance_label,
            "value": self.value,
            "previous_value": self.previous_value,
            "activity_id": self.activity_id,
            "achieved_at": self.achieved_at,
            "label": self.label(),
            "display_value": self.display_value(),
        })
    }
}

fn pr_from_row(r: &sqlx::sqlite::SqliteRow) -> Result<Pr, ApiError> {
    let achieved: String = r.try_get("achieved_at")?;
    Ok(Pr {
        id: r.try_get("id")?,
        record_type: r.try_get("record_type")?,
        metric: r.try_get("metric")?,
        duration_sec: r.try_get("duration_sec")?,
        distance_label: r.try_get("distance_label")?,
        value: r.try_get("value")?,
        previous_value: r.try_get("previous_value")?,
        activity_id: r.try_get("activity_id")?,
        achieved_at: crate::fmt::iso_datetime(&achieved).ok_or_else(|| internal("bad achieved_at"))?,
    })
}

const PR_COLUMNS: &str = "id, record_type, metric, CAST(duration_sec AS INTEGER) AS duration_sec, distance_label, \
     CAST(value AS REAL) AS value, CAST(previous_value AS REAL) AS previous_value, activity_id, achieved_at";

/// `get_current_bests` (line 322): the latest record per key, first-seen key order.
async fn current_bests(state: &AppState, user_id: i64) -> Result<Vec<Pr>, ApiError> {
    let rows = sqlx::query(&format!(
        "SELECT {PR_COLUMNS} FROM personal_records WHERE user_id = ? ORDER BY achieved_at ASC"
    ))
    .bind(user_id)
    .fetch_all(&state.db)
    .await?;
    type Key = (String, Option<String>, Option<i64>, Option<String>);
    let mut latest: Vec<(Key, Pr)> = Vec::new();
    for r in &rows {
        let pr = pr_from_row(r)?;
        let key: Key = (pr.record_type.clone(), pr.metric.clone(), pr.duration_sec, pr.distance_label.clone());
        match latest.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = pr,
            None => latest.push((key, pr)),
        }
    }
    Ok(latest.into_iter().map(|(_, p)| p).collect())
}

/// `get_recent_records` (line 338).
async fn recent_records(state: &AppState, user_id: i64, days: i64) -> Result<Vec<Pr>, ApiError> {
    let cutoff = utcnow_micros() - Duration::days(days);
    let rows = sqlx::query(&format!(
        "SELECT {PR_COLUMNS} FROM personal_records WHERE user_id = ? AND achieved_at >= ? ORDER BY achieved_at DESC"
    ))
    .bind(user_id)
    .bind(dt_param(cutoff))
    .fetch_all(&state.db)
    .await?;
    rows.iter().map(pr_from_row).collect()
}

/// `get_distance_top_n` (line 350) with `top_n=3`: transient records keyed by activity id.
async fn distance_top_n(state: &AppState, user_id: i64) -> Result<Vec<(String, Vec<Pr>)>, ApiError> {
    let rows = sqlx::query(
        "SELECT id, activity_type, started_at, mean_max_json FROM activities \
         WHERE user_id = ? AND started_at IS NOT NULL AND mean_max_json IS NOT NULL",
    )
    .bind(user_id)
    .fetch_all(&state.db)
    .await?;
    type Entry = (f64, NaiveDateTime, String, i64);
    let mut by_label: Vec<(String, Vec<Entry>)> = Vec::new();
    for r in &rows {
        let activity_type: Option<String> = r.try_get("activity_type")?;
        if !is_run(activity_type.as_deref()) {
            continue;
        }
        let started: String = r.try_get("started_at")?;
        let started_at = parse_dt(&started).ok_or_else(|| internal("bad started_at"))?;
        let mean_max: Option<String> = r.try_get("mean_max_json")?;
        let Some(curve) = parse_curve(mean_max.as_deref())? else { continue };
        let id: i64 = r.try_get("id")?;
        let iso = crate::fmt::iso_datetime(&started).ok_or_else(|| internal("bad started_at"))?;
        for (label, seconds) in distance_efforts(&curve) {
            match by_label.iter_mut().find(|(l, _)| *l == label) {
                Some(slot) => slot.1.push((seconds, started_at, iso.clone(), id)),
                None => by_label.push((label, vec![(seconds, started_at, iso.clone(), id)])),
            }
        }
    }
    Ok(by_label
        .into_iter()
        .map(|(label, mut entries)| {
            entries.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal).then(a.1.cmp(&b.1)).then(a.3.cmp(&b.3)));
            let prs = entries
                .into_iter()
                .take(3)
                .map(|(seconds, _, iso, id)| Pr {
                    id,
                    record_type: "distance".into(),
                    metric: None,
                    duration_sec: None,
                    distance_label: Some(label.clone()),
                    value: seconds,
                    previous_value: None,
                    activity_id: id,
                    achieved_at: iso,
                })
                .collect();
            (label, prs)
        })
        .collect())
}

/// The `PersonalRecordsResponse` body of `GET /personal-records`.
pub async fn personal_records_body(state: &AppState, user_id: i64, days: i64) -> Result<Value, ApiError> {
    ensure_records_backfilled(state, user_id).await?;
    let mut bests = current_bests(state, user_id).await?;
    let recent = recent_records(state, user_id, days).await?;
    let top = distance_top_n(state, user_id).await?;
    bests.sort_by(|a, b| {
        (a.record_type.as_str(), a.duration_sec.unwrap_or(0), a.distance_label.as_deref().unwrap_or(""))
            .cmp(&(b.record_type.as_str(), b.duration_sec.unwrap_or(0), b.distance_label.as_deref().unwrap_or("")))
    });
    let distance_bests: serde_json::Map<String, Value> =
        top.iter().map(|(label, prs)| (label.clone(), Value::Array(prs.iter().map(Pr::to_json).collect()))).collect();
    let labels: Vec<&str> = RACE_DISTANCES_M.iter().map(|(l, _)| *l).collect();
    Ok(json!({
        "current_bests": bests.iter().map(Pr::to_json).collect::<Vec<_>>(),
        "recent": recent.iter().map(Pr::to_json).collect::<Vec<_>>(),
        "recent_days": days,
        "distance_bests": distance_bests,
        "distance_labels": labels,
    }))
}

// ---- the Garmin sync's view (`crate::garmin::sync`) ---------------------------------------------------------------

/// `records._accumulate`: fold a stored activity into the running bests without generating records.
pub(crate) fn accumulate(state: &mut BestState, activity_type: Option<&str>, mean_max_json: Option<&str>) -> Result<(), String> {
    if !is_run(activity_type) {
        return Ok(());
    }
    let Some(curve) = parse_curve(mean_max_json).map_err(|e| format!("{e:?}"))? else { return Ok(()) };
    for metric in DURATION_METRICS {
        for (duration, value) in duration_curve(&curve, metric).map_err(|e| format!("{e:?}"))? {
            let key = (metric, duration);
            if get_best(&state.duration_best, key).is_none_or(|p| value > p) {
                set_best(&mut state.duration_best, &key, value);
            }
        }
    }
    for (label, seconds) in distance_efforts(&curve) {
        if state.distance_best.iter().find(|(l, _)| *l == label).is_none_or(|(_, p)| seconds < *p) {
            set_best(&mut state.distance_best, &label, seconds);
        }
    }
    Ok(())
}

/// `records._check_and_record` for one activity.
pub(crate) fn check(
    id: i64,
    activity_type: Option<&str>,
    started_at: NaiveDateTime,
    mean_max_json: Option<&str>,
    state: &mut BestState,
) -> Result<Vec<Rec>, String> {
    check_and_record(id, activity_type, started_at, mean_max_json, state).map_err(|e| format!("{e:?}"))
}

/// `records.rebuild_personal_records`.
pub(crate) async fn rebuild(state: &AppState, user_id: i64) -> Result<(), String> {
    rebuild_personal_records(state, user_id).await.map_err(|e| format!("{e:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_values_format_like_python() {
        assert_eq!(format_duration_label(30), "30-sec");
        assert_eq!(format_duration_label(1200), "20-min");
        assert_eq!(format_duration_label(90), "1.5-min");
        assert_eq!(format_pace_from_speed(Some(3.0)), "5:33/km");
        assert_eq!(format_pace_from_speed(Some(0.0)), "n/a");
        assert_eq!(format_pace_from_speed(None), "n/a");
        assert_eq!(format_race_time(Some(5530.4)), "1:32:10");
        assert_eq!(format_race_time(Some(59.5)), "1:00");
        assert_eq!(format_race_time(Some(0.5)), "0:00");
    }

    #[test]
    fn a_faster_effort_beats_the_state_in_stored_order() {
        let mut state = BestState::default();
        let at = NaiveDateTime::default();
        let json1 = r#"{"power":{"5":300.0,"15":280.0},"gap_speed":{},"distance_efforts":{"5K":1500.0}}"#;
        let first = check_and_record(1, Some("running"), at, Some(json1), &mut state).ok().unwrap_or_default();
        assert_eq!(first.len(), 3);
        assert_eq!(first[0].duration_sec, Some(5));
        let json2 = r#"{"power":{"5":290.0,"15":290.0},"distance_efforts":{"5K":1400.0}}"#;
        let second = check_and_record(2, Some("running"), at, Some(json2), &mut state).ok().unwrap_or_default();
        assert_eq!(second.iter().map(|r| (r.duration_sec, r.previous_value)).collect::<Vec<_>>(), vec![(Some(15), Some(280.0)), (None, Some(1500.0))]);
        assert!(check_and_record(3, Some("cycling"), at, Some(json2), &mut state).ok().unwrap_or_default().is_empty());
    }
}
