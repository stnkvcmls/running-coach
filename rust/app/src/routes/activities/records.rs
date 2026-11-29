//! Personal records: the response rows (`app/routers/_shared.py::_to_pr_response`,
//! `app/records.py` labels) and the lazy history re-mine the activity detail triggers
//! (`app/records.py::ensure_records_backfilled`).

use std::collections::HashMap;

use serde_json::{Value, json};
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, Sqlite, Transaction};

use super::{dt_json, get_f, get_i, get_s, opt_f, opt_i, opt_s, streams};
use crate::clock;
use crate::error::ApiError;
use crate::state::AppState;

const BACKFILL_STATUS_KEY: &str = "personal_records_backfill_version";
const BACKFILL_VERSION: i64 = 2;
/// `streams.DISTANCE_EFFORTS_BACKFILL_CHUNK`
const DISTANCE_EFFORTS_CHUNK: i64 = 200;

// ---- labels (app/records.py:380-440) ----------------------------------------------------------

fn duration_label(duration_sec: i64) -> String {
    if duration_sec < 60 {
        return format!("{duration_sec}-sec");
    }
    let mins = duration_sec as f64 / 60.0;
    if mins == mins.trunc() { format!("{}-min", mins as i64) } else { format!("{mins:.1}-min") }
}

fn pace_from_speed(speed: Option<f64>) -> String {
    let Some(speed) = speed.filter(|s| *s > 0.0) else { return "n/a".to_string() };
    let pace = (1000.0 / speed) / 60.0;
    let mut m = pace.trunc() as i64;
    let mut s = ((pace - m as f64) * 60.0).round_ties_even() as i64;
    if s == 60 {
        m += 1;
        s = 0;
    }
    format!("{m}:{s:02}/km")
}

fn race_time(seconds: f64) -> String {
    let total = seconds.round_ties_even() as i64;
    let (h, rem) = (total.div_euclid(3600), total.rem_euclid(3600));
    let (m, s) = (rem / 60, rem % 60);
    if h != 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

pub struct Record {
    id: i64,
    record_type: String,
    metric: Option<String>,
    duration_sec: Option<i64>,
    distance_label: Option<String>,
    value: f64,
    previous_value: Option<f64>,
    activity_id: i64,
    achieved_at: String,
}

pub const COLUMNS: &str = "id, record_type, metric, duration_sec, distance_label, value, previous_value, activity_id, achieved_at";

impl Record {
    pub fn from_row(row: &SqliteRow) -> Result<Self, ApiError> {
        Ok(Self {
            id: row.try_get_unchecked("id")?,
            record_type: get_s(row, "record_type")?.unwrap_or_default(),
            metric: get_s(row, "metric")?,
            duration_sec: get_i(row, "duration_sec")?,
            distance_label: get_s(row, "distance_label")?,
            value: get_f(row, "value")?.unwrap_or_default(),
            previous_value: get_f(row, "previous_value")?,
            activity_id: row.try_get_unchecked("activity_id")?,
            achieved_at: get_s(row, "achieved_at")?.unwrap_or_default(),
        })
    }

    fn label(&self) -> Result<String, ApiError> {
        if self.record_type == "duration" {
            let d = self.duration_sec.ok_or_else(|| ApiError::Internal("duration record without duration".into()))?;
            let metric = if self.metric.as_deref() == Some("power") { "power" } else { "GAP-pace" };
            return Ok(format!("{} {metric}", duration_label(d)));
        }
        Ok(self.distance_label.clone().unwrap_or_default())
    }

    fn display_value(&self) -> String {
        if self.record_type == "duration" {
            return if self.metric.as_deref() == Some("power") {
                format!("{:.0} W", self.value)
            } else {
                pace_from_speed(Some(self.value))
            };
        }
        race_time(self.value)
    }

    /// `PersonalRecordResponse`.
    pub fn to_json(&self) -> Result<Value, ApiError> {
        Ok(json!({
            "id": self.id,
            "record_type": self.record_type,
            "metric": opt_s(self.metric.clone()),
            "duration_sec": opt_i(self.duration_sec),
            "distance_label": opt_s(self.distance_label.clone()),
            "value": opt_f(Some(self.value)),
            "previous_value": opt_f(self.previous_value),
            "activity_id": self.activity_id,
            "achieved_at": dt_json(Some(self.achieved_at.clone()))?,
            "label": self.label()?,
            "display_value": self.display_value(),
        }))
    }
}

/// `_personal_records_by_activity`: the user's records for a page of activities, grouped by id.
pub async fn by_activity(state: &AppState, user_id: i64, ids: &[i64]) -> Result<HashMap<i64, Vec<Value>>, ApiError> {
    let mut out: HashMap<i64, Vec<Value>> = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let marks = vec!["?"; ids.len()].join(", ");
    let sql = format!("SELECT {COLUMNS} FROM personal_records WHERE user_id = ? AND activity_id IN ({marks})");
    let mut q = sqlx::query(&sql).bind(user_id);
    for id in ids {
        q = q.bind(*id);
    }
    for row in q.fetch_all(&state.db).await? {
        let r = Record::from_row(&row)?;
        out.entry(r.activity_id).or_default().push(r.to_json()?);
    }
    Ok(out)
}

/// The records one activity set, as the detail response lists them.
pub async fn for_activity(state: &AppState, user_id: i64, activity_id: i64) -> Result<Vec<Value>, ApiError> {
    let sql = format!("SELECT {COLUMNS} FROM personal_records WHERE user_id = ? AND activity_id = ?");
    let rows = sqlx::query(&sql).bind(user_id).bind(activity_id).fetch_all(&state.db).await?;
    rows.iter().map(|r| Record::from_row(r)?.to_json()).collect()
}

// ---- the lazy re-mine --------------------------------------------------------------------------

fn is_run(activity_type: Option<&str>) -> bool {
    activity_type.is_some_and(|t| {
        let t = t.to_lowercase();
        t.contains("run") || t.contains("treadmill")
    })
}

/// `int(str)`: surrounding whitespace, a sign, digits with single underscores.
fn py_int_key(s: &str) -> Option<i64> {
    let t = s.trim();
    let body = t.strip_prefix(['+', '-']).unwrap_or(t);
    if body.is_empty() || body.starts_with('_') || body.ends_with('_') || body.contains("__") {
        return None;
    }
    if !body.chars().all(|c| c.is_ascii_digit() || c == '_') {
        return None;
    }
    t.replace('_', "").parse().ok()
}

/// `float(val)` for a JSON number or numeric string.
fn py_float(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::String(s) => s.trim().replace('_', "").parse().ok(),
        _ => None,
    }
}

/// `_duration_curve`: `{duration: value}` for one metric of a stored curve (`Err` where the
/// source raises, which aborts the whole lazy re-mine).
fn duration_curve(curve: &Value, metric: &str) -> Result<Vec<(i64, f64)>, ()> {
    let Value::Object(top) = curve else { return Err(()) };
    let sub = match top.get(metric) {
        None => return Ok(Vec::new()),
        Some(v) if !super::utils::truthy(v) => return Ok(Vec::new()),
        Some(Value::Object(sub)) => sub,
        Some(_) => return Err(()),
    };
    let mut out: Vec<(i64, f64)> = Vec::new();
    for (k, v) in sub {
        let (Some(d), Some(x)) = (py_int_key(k), py_float(v)) else { continue };
        match out.iter_mut().find(|(dd, _)| *dd == d) {
            Some(slot) => slot.1 = x,
            None => out.push((d, x)),
        }
    }
    Ok(out)
}

/// `_distance_efforts`.
fn distance_efforts(curve: &Value) -> Result<Vec<(String, f64)>, ()> {
    let Value::Object(top) = curve else { return Err(()) };
    match top.get("distance_efforts") {
        Some(Value::Object(e)) => Ok(e
            .iter()
            .filter_map(|(k, v)| match v {
                Value::Number(n) => n.as_f64().map(|x| (k.clone(), x)),
                Value::Bool(b) => Some((k.clone(), f64::from(u8::from(*b)))),
                _ => None,
            })
            .collect()),
        Some(v) if super::utils::truthy(v) => Err(()),
        _ => Ok(Vec::new()),
    }
}

struct NewRecord {
    record_type: &'static str,
    metric: Option<&'static str>,
    duration_sec: Option<i64>,
    distance_label: Option<String>,
    value: f64,
    previous_value: Option<f64>,
}

/// `rebuild_personal_records` replayed over `(activity_type, started_at, mean_max_json)` rows in
/// chronological order: `(activity_id, new records)` for each activity that set any. `Err` carries what the activities BEFORE
/// the one the source raises on had produced (the source has added those to its session by then).
type Replayed = Vec<(i64, String, Vec<NewRecord>)>;
fn replay(rows: &[(i64, Option<String>, String, Option<String>)]) -> Result<Replayed, Replayed> {
    let mut duration_best: Vec<((&'static str, i64), f64)> = Vec::new();
    let mut distance_best: Vec<(String, f64)> = Vec::new();
    let mut out = Vec::new();
    for (id, kind, started_at, mean_max) in rows {
        if !is_run(kind.as_deref()) {
            continue;
        }
        let mut made = Vec::new();
        // json.loads failure and a missing curve both give {} in the source; any other
        // non-object document makes `.get` raise.
        let parsed: Option<Value> =
            mean_max.as_deref().filter(|m| !m.is_empty()).and_then(|t| serde_json::from_str(t).ok());
        for metric in ["power", "gap_speed"] {
            let Ok(items) = parsed.as_ref().map_or(Ok(Vec::new()), |c| duration_curve(c, metric)) else { return Err(out) };
            for (duration, value) in items {
                let key = (metric, duration);
                let prior = duration_best.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
                if prior.is_none_or(|p| value > p) {
                    made.push(NewRecord {
                        record_type: "duration",
                        metric: Some(metric),
                        duration_sec: Some(duration),
                        distance_label: None,
                        value,
                        previous_value: prior,
                    });
                    match duration_best.iter_mut().find(|(k, _)| *k == key) {
                        Some(slot) => slot.1 = value,
                        None => duration_best.push((key, value)),
                    }
                }
            }
        }
        let Ok(efforts) = parsed.as_ref().map_or(Ok(Vec::new()), distance_efforts) else { return Err(out) };
        for (label, seconds) in efforts {
            let prior = distance_best.iter().find(|(k, _)| *k == label).map(|(_, v)| *v);
            if prior.is_none_or(|p| seconds < p) {
                made.push(NewRecord {
                    record_type: "distance",
                    metric: None,
                    duration_sec: None,
                    distance_label: Some(label.clone()),
                    value: seconds,
                    previous_value: prior,
                });
                match distance_best.iter_mut().find(|(k, _)| *k == label) {
                    Some(slot) => slot.1 = seconds,
                    None => distance_best.push((label, seconds)),
                }
            }
        }
        if !made.is_empty() {
            out.push((*id, started_at.clone(), made));
        }
    }
    Ok(out)
}

/// `rebuild_personal_records`: replace the user's records by a chronological replay of history.
/// Where the source raises midway, its session holds the records of the activities before the failure (and not the user's
/// old ones, which it has deleted) and is never committed: `Ok(Some(records))` is what the detail of `activity_id` then
/// lists (read before the caller rolls the transaction back); `Ok(None)` is a completed rebuild.
async fn rebuild(tx: &mut Transaction<'_, Sqlite>, user_id: i64, activity_id: i64) -> Result<Option<Vec<Value>>, ApiError> {
    sqlx::query("DELETE FROM personal_records WHERE user_id = ?").bind(user_id).execute(&mut **tx).await?;
    let rows = sqlx::query(
        "SELECT id, activity_type, started_at, mean_max_json FROM activities \
         WHERE user_id = ? AND started_at IS NOT NULL ORDER BY started_at ASC",
    )
    .bind(user_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut input = Vec::with_capacity(rows.len());
    for r in &rows {
        let started = get_s(r, "started_at")?.unwrap_or_default();
        let started = crate::fmt::iso_datetime(&started)
            .map(|s| s.replace('T', " "))
            .ok_or_else(|| ApiError::Internal("bad started_at".into()))?;
        input.push((r.try_get_unchecked("id")?, get_s(r, "activity_type")?, normalise(&started), get_s(r, "mean_max_json")?));
    }
    let (found, failed) = match replay(&input) {
        Ok(found) => (found, false),
        Err(partial) => (partial, true),
    };
    for (record_activity, achieved_at, records) in found {
        for r in records {
            let created = clock::db_timestamp(clock::utc_now());
            sqlx::query(
                "INSERT INTO personal_records (user_id, record_type, metric, duration_sec, distance_label, \
                 value, previous_value, activity_id, achieved_at, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(user_id)
            .bind(r.record_type)
            .bind(r.metric)
            .bind(r.duration_sec)
            .bind(r.distance_label)
            .bind(r.value)
            .bind(r.previous_value)
            .bind(record_activity)
            .bind(&achieved_at)
            .bind(created)
            .execute(&mut **tx)
            .await?;
        }
    }
    if !failed {
        return Ok(None);
    }
    let sql = format!("SELECT {COLUMNS} FROM personal_records WHERE user_id = ? AND activity_id = ?");
    let rows = sqlx::query(&sql).bind(user_id).bind(activity_id).fetch_all(&mut **tx).await?;
    rows.iter().map(|r| Record::from_row(r)?.to_json()).collect::<Result<Vec<_>, _>>().map(Some)
}

/// A datetime text as SQLAlchemy writes it (`YYYY-MM-DD HH:MM:SS.ffffff`).
fn normalise(spaced: &str) -> String {
    chrono::NaiveDateTime::parse_from_str(spaced, "%Y-%m-%d %H:%M:%S%.f")
        .map_or_else(|_| spaced.to_string(), clock::db_timestamp)
}

/// `streams.backfill_missing_distance_efforts`: recompute curves that predate distance efforts.
async fn backfill_distance_efforts(state: &AppState, user_id: i64) -> Result<i64, ApiError> {
    let rows = sqlx::query(
        "SELECT id, activity_type, laps_json FROM activities WHERE laps_json IS NOT NULL \
         AND (mean_max_json IS NULL OR mean_max_json NOT LIKE '%distance_efforts%') AND user_id = ? \
         ORDER BY started_at DESC LIMIT ?",
    )
    .bind(user_id)
    .bind(DISTANCE_EFFORTS_CHUNK)
    .fetch_all(&state.db)
    .await?;
    let mut updates: Vec<(i64, String)> = Vec::new();
    for r in &rows {
        let Some(laps) = get_s(r, "laps_json")? else { continue };
        let Ok(details) = serde_json::from_str::<Value>(&laps) else { continue };
        if let Some(curves) = streams::compute_curves_from_details(&details, get_s(r, "activity_type")?.as_deref()) {
            updates.push((r.try_get_unchecked("id")?, super::pyval::dumps_py(&curves)));
        }
    }
    if !updates.is_empty() {
        let mut tx = state.db.begin().await?;
        for (id, text) in &updates {
            sqlx::query("UPDATE activities SET mean_max_json = ? WHERE id = ?").bind(text).bind(id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
    }
    Ok(updates.len() as i64)
}

/// `ensure_records_backfilled`.
/// `Ok(Some(records))` where the source raises midway through the re-mine: its session then holds half-built records (never
/// committed) and the detail of `activity_id` lists those, see `rebuild`. `Ok(None)`: the records table is as stored.
pub async fn ensure_backfilled(state: &AppState, user_id: i64, activity_id: i64) -> Result<Option<Vec<Value>>, ApiError> {
    let status: Option<(i64, Option<String>)> =
        sqlx::query_as("SELECT id, value FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1")
            .bind(user_id)
            .bind(BACKFILL_STATUS_KEY)
            .fetch_optional(&state.db)
            .await?;
    let current = match status.as_ref().and_then(|(_, v)| v.as_deref()).filter(|v| !v.is_empty()) {
        Some(v) => v.trim().parse::<i64>().map_err(|_| ApiError::Internal("bad backfill version".into()))?,
        None => 0,
    };
    if current >= BACKFILL_VERSION {
        return Ok(None);
    }
    let has_history: Option<i64> =
        sqlx::query_scalar("SELECT id FROM activities WHERE user_id = ? AND started_at IS NOT NULL LIMIT 1")
            .bind(user_id)
            .fetch_optional(&state.db)
            .await?;
    if has_history.is_some() {
        let updated = backfill_distance_efforts(state, user_id).await?;
        if updated >= DISTANCE_EFFORTS_CHUNK {
            return Ok(None); // more activities likely still need recomputing
        }
        let mut tx = state.db.begin().await?;
        match rebuild(&mut tx, user_id, activity_id).await? {
            None => tx.commit().await?,
            Some(half_built) => {
                tx.rollback().await?;
                return Ok(Some(half_built)); // the version stays stale: the next request retries
            }
        }
    }
    let now = clock::db_timestamp(clock::utc_now());
    match status {
        Some((id, _)) => {
            sqlx::query("UPDATE sync_status SET value = ?, updated_at = ? WHERE id = ?")
                .bind(BACKFILL_VERSION.to_string())
                .bind(now)
                .bind(id)
                .execute(&state.db)
                .await?;
        }
        None => {
            sqlx::query("INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (?, ?, ?, ?)")
                .bind(user_id)
                .bind(BACKFILL_STATUS_KEY)
                .bind(BACKFILL_VERSION.to_string())
                .bind(now)
                .execute(&state.db)
                .await?;
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_values_match_the_source() {
        assert_eq!(duration_label(20), "20-sec");
        assert_eq!(duration_label(1200), "20-min");
        assert_eq!(duration_label(90), "1.5-min");
        assert_eq!(pace_from_speed(Some(3.5)), "4:46/km");
        assert_eq!(pace_from_speed(None), "n/a");
        assert_eq!(race_time(5.0 * 3600.0 + 62.5), "5:01:02");
        assert_eq!(race_time(1262.5), "21:02");
    }

    #[test]
    fn replay_records_each_new_best_once() {
        let a = r#"{"power":{"5":100.0,"15":90.0},"distance_efforts":{"5K":1500.0}}"#;
        let b = r#"{"power":{"5":120.0,"15":80.0},"distance_efforts":{"5K":1400.0,"10K":3000.0}}"#;
        let rows = vec![
            (1, Some("running".to_string()), "2024-01-01 10:00:00.000000".to_string(), Some(a.to_string())),
            (2, Some("running".to_string()), "2024-01-02 10:00:00.000000".to_string(), Some(b.to_string())),
            (3, Some("cycling".to_string()), "2024-01-03 10:00:00.000000".to_string(), Some(a.to_string())),
        ];
        let out = replay(&rows).unwrap_or_default();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].2.len(), 3);
        let second: Vec<_> = out[1].2.iter().map(|r| (r.value, r.previous_value)).collect();
        assert_eq!(second, vec![(120.0, Some(100.0)), (1400.0, Some(1500.0)), (3000.0, None)]);
    }

    #[test]
    fn a_malformed_curve_aborts_the_replay() {
        let rows = vec![(1, Some("running".to_string()), "2024-01-01 10:00:00.000000".to_string(), Some(r#"{"power":[1]}"#.to_string()))];
        assert!(replay(&rows).is_err());
    }
}
