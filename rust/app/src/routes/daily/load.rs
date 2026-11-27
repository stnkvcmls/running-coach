//! The training-load series and readiness the Today view reads (`app/training_load.py`).
//! `current_load` is a read that also WRITES: it extends or repairs the persisted
//! `daily_load_series` and the `training_load_watermark` row, exactly as the original does, so a
//! later request answered by Python finds the same rows.

use std::collections::HashMap;

use chrono::{Duration, NaiveDate, NaiveDateTime};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use sqlx::sqlite::SqliteRow;

use super::data::{date_str, f, i, midnight, parse_date_col, s};
use super::pyval::repr_float;
use super::validate::{Reject, internal, local_today, py_round};
use crate::clock;
use crate::fmt;

const CTL_DAYS: f64 = 42.0;
const ATL_DAYS: f64 = 7.0;
const WATERMARK_KEY: &str = "training_load_watermark";

fn alpha(days: f64) -> f64 {
    // Computed at run time with the platform's exp, like `math.exp` in the original.
    1.0 - std::hint::black_box(-1.0 / days).exp()
}

// ---- classification (app/schemas.py:313) -------------------------------------------------------

pub fn classify_tsb(tsb: f64) -> (&'static str, &'static str) {
    if tsb > 15.0 {
        ("very_fresh", "Very fresh \u{2014} detraining risk")
    } else if tsb > 5.0 {
        ("fresh", "Fresh, tapered")
    } else if tsb >= -10.0 {
        ("neutral", "Neutral \u{2014} race-ready range")
    } else if tsb >= -30.0 {
        ("productive_fatigue", "Productive training fatigue")
    } else {
        ("high_fatigue", "High fatigue \u{2014} overreaching risk")
    }
}

pub fn classify_acwr(acwr: f64) -> (&'static str, &'static str, &'static str) {
    if acwr > 1.5 {
        (
            "overreaching",
            "Overreaching \u{2014} large load spike",
            "ACWR is above 1.5 \u{2014} large load spike \u{2014} significant overreaching. Prioritize recovery and avoid hard sessions until the ratio comes down.",
        )
    } else if acwr > 1.3 {
        (
            "overreaching",
            "Overreaching \u{2014} elevated load",
            "ACWR is elevated (1.3\u{2013}1.5) \u{2014} elevated load \u{2014} monitor fatigue. Hold your current load rather than ramping further this week.",
        )
    } else if acwr >= 0.8 {
        (
            "productive",
            "Productive \u{2014} steady progression",
            "ACWR is in the 0.8\u{2013}1.3 range \u{2014} steady progression with load well-balanced for fitness gains. Keep building at this rate.",
        )
    } else {
        (
            "detraining",
            "Detraining",
            "ACWR is below 0.8 \u{2014} recent load is low relative to your base. Consider gradually increasing volume to avoid losing fitness.",
        )
    }
}

fn injury_risk(acwr: Option<f64>, ramp_7d: Option<f64>) -> &'static str {
    if acwr.is_some_and(|a| a > 1.5) || ramp_7d.is_some_and(|r| r > 10.0) {
        "high"
    } else if acwr.is_some_and(|a| a > 1.3) || ramp_7d.is_some_and(|r| r > 7.0) {
        "moderate"
    } else {
        "low"
    }
}

// ---- points ------------------------------------------------------------------------------------

/// `TrainingLoadPoint`.
pub struct LoadPoint {
    pub date: NaiveDate,
    pub tss: f64,
    pub ctl: f64,
    pub atl: f64,
    pub tsb: f64,
    pub acwr: Option<f64>,
    pub ramp_rate_7d: Option<f64>,
    pub ramp_rate_28d: Option<f64>,
    pub injury_risk: String,
    pub sport_breakdown: Option<Vec<(String, f64)>>,
}

impl LoadPoint {
    pub fn to_value(&self) -> Value {
        let (form_zone, form_label) = classify_tsb(self.tsb);
        let rsb = self.acwr.map(classify_acwr);
        let breakdown = self
            .sport_breakdown
            .as_ref()
            .map(|b| Value::Object(b.iter().map(|(k, v)| (k.clone(), json!(v))).collect()));
        json!({
            "date": date_str(self.date),
            "tss": self.tss,
            "ctl": self.ctl,
            "atl": self.atl,
            "tsb": self.tsb,
            "acwr": self.acwr,
            "ramp_rate_7d": self.ramp_rate_7d,
            "ramp_rate_28d": self.ramp_rate_28d,
            "injury_risk": self.injury_risk,
            "sport_breakdown": breakdown,
            "form_zone": form_zone,
            "form_zone_label": form_label,
            "rsb_zone": rsb.map(|r| r.0),
            "rsb_zone_label": rsb.map(|r| r.1),
            "rsb_recommendation": rsb.map(|r| r.2),
        })
    }
}

fn point_from_row(r: &SqliteRow) -> Result<LoadPoint, Reject> {
    let breakdown = match s(r, "sport_breakdown_json").filter(|t| !t.is_empty()) {
        None => None,
        Some(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(m)) => Some(m.iter().map(|(k, v)| (k.clone(), v.as_f64().unwrap_or(0.0))).collect()),
            _ => return Err(internal("bad sport_breakdown_json")),
        },
    };
    Ok(LoadPoint {
        date: s(r, "date").as_deref().and_then(parse_date_col).ok_or_else(|| internal("bad series date"))?,
        tss: f(r, "tss").unwrap_or(0.0),
        ctl: f(r, "ctl").unwrap_or(0.0),
        atl: f(r, "atl").unwrap_or(0.0),
        tsb: f(r, "tsb").unwrap_or(0.0),
        acwr: f(r, "acwr"),
        ramp_rate_7d: f(r, "ramp_rate_7d"),
        ramp_rate_28d: f(r, "ramp_rate_28d"),
        injury_risk: s(r, "injury_risk").filter(|t| !t.is_empty()).unwrap_or_else(|| "low".to_string()),
        sport_breakdown: breakdown,
    })
}

/// `_load_series_points`.
async fn series_points(
    db: &SqlitePool,
    user_id: i64,
    end: NaiveDate,
    start: Option<NaiveDate>,
) -> Result<Vec<LoadPoint>, Reject> {
    let rows = match start {
        Some(start) => {
            sqlx::query("SELECT * FROM daily_load_series WHERE user_id = ? AND date <= ? AND date >= ? ORDER BY date")
                .bind(user_id)
                .bind(date_str(end))
                .bind(date_str(start))
                .fetch_all(db)
                .await?
        }
        None => {
            sqlx::query("SELECT * FROM daily_load_series WHERE user_id = ? AND date <= ? ORDER BY date")
                .bind(user_id)
                .bind(date_str(end))
                .fetch_all(db)
                .await?
        }
    };
    rows.iter().map(point_from_row).collect()
}

// ---- TSS estimate (app/training_load.py:95) ----------------------------------------------------

/// The profile columns the estimate reads.
pub struct Thresholds {
    pace: Option<f64>,
    hr: Option<i64>,
    max_hr: Option<i64>,
}

fn sport_category(activity_type: Option<&str>) -> &'static str {
    let Some(t) = activity_type.filter(|t| !t.is_empty()) else { return "other" };
    let t = t.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| t.contains(w));
    if has(&["run", "treadmill"]) {
        "run"
    } else if has(&["cycling", "biking", "bike"]) {
        "ride"
    } else if has(&["swim"]) {
        "swim"
    } else if has(&["strength", "yoga", "pilates"]) {
        "strength"
    } else {
        "other"
    }
}

fn intensity_to_tss(duration_hr: f64, intensity: f64) -> f64 {
    let intensity = if intensity < 1.5 { intensity } else { 1.5 };
    duration_hr * intensity.powf(2.0) * 100.0
}

fn truthy_f(v: Option<f64>) -> Option<f64> {
    v.filter(|x| *x != 0.0)
}

fn estimate_tss(a: &SqliteRow, profile: Option<&Thresholds>) -> f64 {
    if let Some(tss) = f(a, "training_stress_score").filter(|t| *t > 0.0) {
        return tss;
    }
    let duration_hr = f(a, "duration_sec").unwrap_or(0.0) / 3600.0;
    if duration_hr <= 0.0 {
        return 0.0;
    }
    let activity_type = s(a, "activity_type");
    let avg_pace = f(a, "avg_pace_min_km");
    let thr_pace = profile.and_then(|p| truthy_f(p.pace));
    if sport_category(activity_type.as_deref()) == "run"
        && let (Some(thr), Some(pace)) = (thr_pace, avg_pace)
        && pace > 0.0
    {
        return intensity_to_tss(duration_hr, thr / pace);
    }
    let thr_hr = profile.and_then(|p| {
        p.hr.filter(|h| *h != 0)
            .or_else(|| p.max_hr.filter(|m| *m != 0).map(|m| (m as f64 * 0.9).round_ties_even() as i64))
    });
    if let (Some(thr), Some(hr)) = (thr_hr.filter(|t| *t != 0), i(a, "avg_hr"))
        && hr > 0
    {
        return intensity_to_tss(duration_hr, hr as f64 / thr as f64);
    }
    if let Some(rpe) = i(a, "rpe").filter(|r| *r > 0) {
        return intensity_to_tss(duration_hr, rpe as f64 / 10.0);
    }
    intensity_to_tss(duration_hr, 0.70)
}

// ---- watermark ---------------------------------------------------------------------------------

fn parse_watermark(value: &str) -> Option<NaiveDateTime> {
    let t = value.trim();
    ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"]
        .iter()
        .find_map(|fmt| NaiveDateTime::parse_from_str(t, fmt).ok())
        .or_else(|| NaiveDate::parse_from_str(t, "%Y-%m-%d").ok().and_then(|d| d.and_hms_opt(0, 0, 0)))
}

async fn get_watermark(db: &SqlitePool, user_id: i64) -> Result<Option<NaiveDateTime>, Reject> {
    let value: Option<Option<String>> =
        sqlx::query_scalar("SELECT value FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1")
            .bind(user_id)
            .bind(WATERMARK_KEY)
            .fetch_optional(db)
            .await?;
    Ok(value.flatten().filter(|v| !v.is_empty()).and_then(|v| parse_watermark(&v)))
}

async fn find_dirty_date(
    db: &SqlitePool,
    user_id: i64,
    watermark: Option<NaiveDateTime>,
) -> Result<Option<NaiveDate>, Reject> {
    let Some(w) = watermark else { return Ok(None) };
    let min: Option<String> = sqlx::query_scalar(
        "SELECT min(started_at) FROM activities WHERE user_id = ? AND started_at IS NOT NULL AND synced_at > ?",
    )
    .bind(user_id)
    .bind(clock::db_timestamp(w))
    .fetch_one(db)
    .await?;
    Ok(min.and_then(|m| m.get(..10).and_then(parse_date_col)))
}

// ---- the incremental series compute (app/training_load.py:306) ---------------------------------

fn day_of(started: &str) -> Option<NaiveDate> {
    started.get(..10).and_then(parse_date_col)
}

pub async fn ensure_series_current(
    db: &SqlitePool,
    timezone: &str,
    end_date: NaiveDate,
    user_id: i64,
) -> Result<(), Reject> {
    let today = local_today(timezone);
    let compute_to = if end_date <= today { today } else { end_date };

    let watermark = get_watermark(db, user_id).await?;
    let dirty_date = find_dirty_date(db, user_id, watermark).await?;

    let last_row = sqlx::query("SELECT * FROM daily_load_series WHERE user_id = ? ORDER BY date DESC LIMIT 1")
        .bind(user_id)
        .fetch_optional(db)
        .await?;
    let last = match &last_row {
        Some(r) => Some((
            s(r, "date").as_deref().and_then(parse_date_col).ok_or_else(|| internal("bad series date"))?,
            f(r, "ctl").unwrap_or(0.0),
            f(r, "atl").unwrap_or(0.0),
        )),
        None => None,
    };

    if let Some((last_date, _, _)) = last
        && dirty_date.is_none()
        && last_date >= compute_to
    {
        return Ok(());
    }

    let (recompute_from, mut ctl, mut atl);
    match last {
        None => {
            let first: Option<String> =
                sqlx::query_scalar("SELECT min(started_at) FROM activities WHERE user_id = ?")
                    .bind(user_id)
                    .fetch_one(db)
                    .await?;
            let Some(first) = first else { return Ok(()) };
            recompute_from = day_of(&first).ok_or_else(|| internal("bad started_at"))?;
            (ctl, atl) = (0.0, 0.0);
        }
        Some((last_date, _, _)) if dirty_date.is_some_and(|d| d <= last_date) => {
            recompute_from = dirty_date.unwrap_or(last_date);
            let prev = sqlx::query(
                "SELECT * FROM daily_load_series WHERE user_id = ? AND date < ? ORDER BY date DESC LIMIT 1",
            )
            .bind(user_id)
            .bind(date_str(recompute_from))
            .fetch_optional(db)
            .await?;
            ctl = prev.as_ref().and_then(|r| f(r, "ctl")).unwrap_or(0.0);
            atl = prev.as_ref().and_then(|r| f(r, "atl")).unwrap_or(0.0);
        }
        Some((last_date, last_ctl, last_atl)) => {
            recompute_from = last_date + Duration::days(1);
            (ctl, atl) = (last_ctl, last_atl);
        }
    }
    if recompute_from > compute_to {
        return Ok(());
    }

    sqlx::query("DELETE FROM daily_load_series WHERE user_id = ? AND date >= ?")
        .bind(user_id)
        .bind(date_str(recompute_from))
        .execute(db)
        .await?;

    let profile_row = sqlx::query("SELECT * FROM athlete_profiles WHERE user_id = ? LIMIT 1")
        .bind(user_id)
        .fetch_optional(db)
        .await?;
    let profile = profile_row.as_ref().map(|r| Thresholds {
        pace: f(r, "threshold_pace_min_km"),
        hr: i(r, "threshold_hr"),
        max_hr: i(r, "max_hr"),
    });

    // _daily_tss_range: per-day TSS and its per-sport split, in the activities' query order.
    let end_exclusive = compute_to + Duration::days(1);
    let activities = sqlx::query(
        "SELECT * FROM activities WHERE user_id = ? AND started_at IS NOT NULL AND started_at >= ? AND started_at < ?",
    )
    .bind(user_id)
    .bind(midnight(recompute_from))
    .bind(midnight(end_exclusive))
    .fetch_all(db)
    .await?;
    let mut totals: HashMap<NaiveDate, f64> = HashMap::new();
    let mut sports: HashMap<NaiveDate, Vec<(&'static str, f64)>> = HashMap::new();
    for a in &activities {
        let Some(day) = s(a, "started_at").as_deref().and_then(day_of) else { continue };
        let tss = estimate_tss(a, profile.as_ref());
        if tss > 0.0 {
            *totals.entry(day).or_insert(0.0) += tss;
            let by_sport = sports.entry(day).or_default();
            let cat = sport_category(s(a, "activity_type").as_deref());
            match by_sport.iter_mut().find(|(k, _)| *k == cat) {
                Some(slot) => slot.1 += tss,
                None => by_sport.push((cat, tss)),
            }
        }
    }

    // The 28-day lookback for ramp rates, read back from the persisted table.
    let lookback_start = recompute_from - Duration::days(28);
    let mut ctls: Vec<f64> =
        series_points(db, user_id, recompute_from - Duration::days(1), Some(lookback_start))
            .await?
            .iter()
            .map(|p| p.ctl)
            .collect();

    let (ctl_alpha, atl_alpha) = (alpha(CTL_DAYS), alpha(ATL_DAYS));
    let now_ts = clock::db_timestamp(clock::utc_now());
    let mut tx = db.begin().await?;
    let mut day = recompute_from;
    while day <= compute_to {
        let tss = totals.get(&day).copied().unwrap_or(0.0);
        ctl += (tss - ctl) * ctl_alpha;
        atl += (tss - atl) * atl_alpha;

        let idx = ctls.len();
        let acwr = (ctl > 1.0).then(|| py_round(atl / ctl, 3));
        let ramp_7d = (idx >= 7).then(|| py_round(ctl - ctls[idx - 7], 1));
        let ramp_28d = (idx >= 28).then(|| py_round(ctl - ctls[idx - 28], 1));
        let risk = injury_risk(acwr, ramp_7d);
        let breakdown: Vec<(String, f64)> = sports
            .get(&day)
            .map(|v| v.iter().map(|(k, x)| ((*k).to_string(), py_round(*x, 1))).collect())
            .unwrap_or_default();
        // json.dumps(dict): ", " and ": " separators, floats as repr.
        let breakdown_json = (!breakdown.is_empty()).then(|| {
            let parts: Vec<String> =
                breakdown.iter().map(|(k, v)| format!("\"{k}\": {}", repr_float(*v))).collect();
            format!("{{{}}}", parts.join(", "))
        });
        let (r_ctl, r_atl) = (py_round(ctl, 1), py_round(atl, 1));
        sqlx::query(
            "INSERT INTO daily_load_series (user_id, date, tss, ctl, atl, tsb, acwr, ramp_rate_7d, \
             ramp_rate_28d, injury_risk, sport_breakdown_json, computed_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
        )
        .bind(user_id)
        .bind(date_str(day))
        .bind(py_round(tss, 1))
        .bind(r_ctl)
        .bind(r_atl)
        .bind(py_round(ctl - atl, 1))
        .bind(acwr)
        .bind(ramp_7d)
        .bind(ramp_28d)
        .bind(risk)
        .bind(breakdown_json)
        .bind(&now_ts)
        .execute(&mut *tx)
        .await?;
        ctls.push(r_ctl);
        day += Duration::days(1);
    }

    let max_synced: Option<String> =
        sqlx::query_scalar("SELECT max(synced_at) FROM activities WHERE user_id = ?")
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;
    // `watermark.isoformat() if watermark else ""`
    let value = max_synced.as_deref().and_then(fmt::iso_datetime).unwrap_or_default();
    let updated_at = clock::db_timestamp(clock::utc_now());
    let existing: Option<i64> = sqlx::query_scalar("SELECT id FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1")
        .bind(user_id)
        .bind(WATERMARK_KEY)
        .fetch_optional(&mut *tx)
        .await?;
    match existing {
        Some(id) => {
            sqlx::query("UPDATE sync_status SET value = ?, updated_at = ? WHERE id = ?")
                .bind(&value)
                .bind(&updated_at)
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        None => {
            sqlx::query("INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (?, ?, ?, ?)")
                .bind(user_id)
                .bind(WATERMARK_KEY)
                .bind(&value)
                .bind(&updated_at)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

/// `current_load`: the snapshot as of `as_of` (the nearest earlier row when none is exact).
pub async fn current_load(
    db: &SqlitePool,
    timezone: &str,
    as_of: NaiveDate,
    user_id: i64,
) -> Result<Option<LoadPoint>, Reject> {
    ensure_series_current(db, timezone, as_of, user_id).await?;
    let mut exact = series_points(db, user_id, as_of, Some(as_of)).await?;
    if let Some(p) = exact.pop() {
        return Ok(Some(p));
    }
    Ok(series_points(db, user_id, as_of, None).await?.pop())
}

// ---- readiness (app/training_load.py:586) ------------------------------------------------------

/// The `DailySummary` columns readiness reads.
pub struct Wellness {
    pub sleep_score: Option<f64>,
    pub sleep_seconds: Option<i64>,
    pub stress_avg: Option<i64>,
    pub body_battery_high: Option<i64>,
    pub resting_hr: Option<i64>,
    pub hrv_avg: Option<f64>,
    pub hrv_weekly_avg: Option<f64>,
    pub hrv_status: Option<String>,
}

impl Wellness {
    pub fn from_row(r: &SqliteRow) -> Self {
        Self {
            sleep_score: f(r, "sleep_score"),
            sleep_seconds: i(r, "sleep_seconds"),
            stress_avg: i(r, "stress_avg"),
            body_battery_high: i(r, "body_battery_high"),
            resting_hr: i(r, "resting_hr"),
            hrv_avg: f(r, "hrv_avg"),
            hrv_weekly_avg: f(r, "hrv_weekly_avg"),
            hrv_status: s(r, "hrv_status"),
        }
    }
}

/// The check-in taps.
pub struct Taps {
    pub soreness: Option<i64>,
    pub energy: Option<i64>,
    pub mood: Option<i64>,
}

impl Taps {
    pub fn from_row(r: &SqliteRow) -> Self {
        Self { soreness: i(r, "soreness"), energy: i(r, "energy"), mood: i(r, "mood") }
    }
}

pub struct Readiness {
    pub score: i64,
    pub label: &'static str,
    pub verdict: &'static str,
    pub verdict_label: &'static str,
    pub reasons: Vec<&'static str>,
    comps: [Option<i64>; 6],
}

impl Readiness {
    pub fn to_value(&self) -> Value {
        json!({
            "score": self.score,
            "label": self.label,
            "verdict": self.verdict,
            "verdict_label": self.verdict_label,
            "reasons": self.reasons,
            "sleep_component": self.comps[0],
            "recovery_component": self.comps[1],
            "fatigue_component": self.comps[2],
            "rhr_component": self.comps[3],
            "hrv_component": self.comps[4],
            "subjective_component": self.comps[5],
        })
    }
}

/// `int(min(100, max(0, x)))`.
fn clamp_int(x: f64) -> i64 {
    let lo = if x > 0.0 { x } else { 0.0 };
    let hi = if lo < 100.0 { lo } else { 100.0 };
    hi.trunc() as i64
}

fn hrv_component(d: &Wellness) -> Option<i64> {
    let avg = d.hrv_avg?;
    if let Some(baseline) = d.hrv_weekly_avg.filter(|b| *b != 0.0) {
        let ratio = avg / baseline;
        return Some(clamp_int(75.0 + (ratio - 1.0) * 250.0));
    }
    match d.hrv_status.as_deref().filter(|t| !t.is_empty())?.to_uppercase().as_str() {
        "BALANCED" => Some(85),
        "UNBALANCED" => Some(50),
        "LOW" => Some(30),
        "POOR" => Some(20),
        _ => None,
    }
}

fn subjective_component(c: &Taps) -> Option<i64> {
    let taps: Vec<i64> = [c.soreness, c.energy, c.mood].into_iter().flatten().collect();
    if taps.is_empty() {
        return None;
    }
    let avg = taps.iter().sum::<i64>() as f64 / taps.len() as f64;
    Some(((avg - 1.0) / 4.0 * 100.0).round_ties_even() as i64)
}

fn int_mean(v: &[i64]) -> Option<i64> {
    (!v.is_empty()).then(|| (v.iter().sum::<i64>() as f64 / v.len() as f64) as i64)
}

pub fn compute_readiness(
    daily: Option<&Wellness>,
    load: Option<&LoadPoint>,
    recent_rhr: &[i64],
    checkin: Option<&Taps>,
) -> Option<Readiness> {
    const WEIGHTS: [f64; 6] = [0.25, 0.25, 0.20, 0.10, 0.20, 0.20];
    let mut sleep = Vec::new();
    let mut recovery = Vec::new();
    if let Some(d) = daily {
        if let Some(score) = d.sleep_score {
            sleep.push(clamp_int(score));
        }
        if let Some(secs) = d.sleep_seconds {
            let hours = secs as f64 / 3600.0;
            sleep.push(clamp_int((hours - 5.0) / 3.0 * 100.0));
        }
        if let Some(stress) = d.stress_avg {
            recovery.push(clamp_int((100 - stress) as f64));
        }
        if let Some(bb) = d.body_battery_high {
            recovery.push(clamp_int(bb as f64));
        }
    }
    let fatigue = load.map(|p| {
        let x = 75.0 + 2.0 * p.tsb;
        let lo = if x > 0.0 { x } else { 0.0 };
        (if lo < 100.0 { lo } else { 100.0 }).round_ties_even() as i64
    });
    let rhr = daily.and_then(|d| d.resting_hr.filter(|r| *r != 0)).and_then(|resting| {
        if recent_rhr.is_empty() {
            return None;
        }
        let avg = recent_rhr.iter().sum::<i64>() as f64 / recent_rhr.len() as f64;
        let delta = resting as f64 - avg;
        Some(clamp_int(75.0 - delta * 7.5))
    });
    let comps: [Option<i64>; 6] = [
        int_mean(&sleep),
        int_mean(&recovery),
        fatigue,
        rhr,
        daily.and_then(hrv_component),
        checkin.and_then(subjective_component),
    ];
    let (mut weighted, mut total) = (0.0f64, 0.0f64);
    for (c, w) in comps.iter().zip(WEIGHTS) {
        if let Some(c) = c {
            weighted += *c as f64 * w;
            total += w;
        }
    }
    if total == 0.0 {
        return None;
    }
    let score = (weighted / total).round_ties_even() as i64;
    let (verdict, verdict_label) = if score >= 51 {
        ("train", "Train as planned")
    } else if score >= 31 {
        ("ease", "Ease off today")
    } else {
        ("rest", "Rest or go very easy")
    };
    let label = if score >= 86 {
        "Excellent"
    } else if score >= 71 {
        "Very Good"
    } else if score >= 51 {
        "Good"
    } else if score >= 31 {
        "Fair"
    } else {
        "Low"
    };
    const COPY: [&str; 6] = [
        "Short or poor sleep last night.",
        "Body battery / stress show incomplete recovery.",
        "Recent training load is high.",
        "Resting heart rate is up on your recent average.",
        "Overnight HRV is below your baseline.",
        "Your check-in says you're not feeling great.",
    ];
    let mut low: Vec<(i64, usize)> =
        comps.iter().enumerate().filter_map(|(k, c)| c.filter(|v| *v < 50).map(|v| (v, k))).collect();
    low.sort_by_key(|(v, _)| *v);
    let reasons = low.iter().take(2).map(|(_, k)| COPY[*k]).collect();
    Some(Readiness { score, label, verdict, verdict_label, reasons, comps })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn well(sleep_score: f64, hrv: f64, base: f64) -> Wellness {
        Wellness {
            sleep_score: Some(sleep_score),
            sleep_seconds: Some(23962),
            stress_avg: Some(24),
            body_battery_high: Some(74),
            resting_hr: Some(49),
            hrv_avg: Some(hrv),
            hrv_weekly_avg: Some(base),
            hrv_status: None,
        }
    }

    #[test]
    fn readiness_components_and_reasons() {
        let r = compute_readiness(Some(&well(56.0, 42.0, 52.0)), None, &[48, 50], None).unwrap_or_else(|| unreachable!());
        // sleep (56 + 100)/2 = 78, recovery (76 + 74)/2 = 75, rhr 75, hrv 75 + (0.8077-1)*250 = 26
        assert_eq!(r.comps, [Some(78), Some(75), None, Some(75 - 0), Some(26), None]);
        assert_eq!(r.reasons, vec!["Overnight HRV is below your baseline."]);
        assert_eq!(r.label, "Good");
    }

    #[test]
    fn nothing_to_score_is_none() {
        assert!(compute_readiness(None, None, &[], None).is_none());
    }

    #[test]
    fn subjective_rounds_half_even() {
        let t = Taps { soreness: Some(2), energy: Some(3), mood: None };
        assert_eq!(subjective_component(&t), Some(38)); // (2.5-1)/4*100 = 37.5 -> 38
        let t = Taps { soreness: Some(1), energy: Some(2), mood: None };
        assert_eq!(subjective_component(&t), Some(12)); // 12.5 -> 12
    }

    #[test]
    fn zones_follow_the_schema() {
        assert_eq!(classify_tsb(5.0).0, "neutral");
        assert_eq!(classify_tsb(-10.1).0, "productive_fatigue");
        assert_eq!(classify_acwr(1.3).0, "productive");
        assert_eq!(injury_risk(Some(1.31), Some(8.0)), "moderate");
        assert_eq!(injury_risk(None, Some(10.5)), "high");
    }

    #[test]
    fn watermark_round_trips_isoformat() {
        let w = parse_watermark("2026-06-23T15:53:03.834498").unwrap_or_default();
        assert_eq!(clock::db_timestamp(w), "2026-06-23 15:53:03.834498");
        assert!(parse_watermark("").is_none());
    }
}
