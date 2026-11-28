//! `app/training_load.py` as `context.py` uses it: the persisted CTL/ATL/TSB series (a read that
//! also WRITES, like the original), readiness, and the two prompt blocks.
//!
//! The series maths are a copy of the proven `routes/daily/load.rs` (that module is private to the
//! `daily` route group and tied to its error type), adapted to this module's `R` type.

use std::collections::HashMap;

use chrono::{Duration, NaiveDate, NaiveDateTime};
use sqlx::SqlitePool;
use sqlx::sqlite::SqliteRow;

use super::model::{Activity, Checkin, DailySummary, Profile, date, f, s};
use super::pyfmt::{R, fixed, shift_date, signed};
use super::pyval::{date_iso, dt_param, float_repr, parse_dt, round_to};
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

/// `TrainingLoadPoint` (schemas.py:355), the fields the prompt reads.
#[derive(Clone, Debug)]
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
}

fn point_from_row(r: &SqliteRow) -> R<LoadPoint> {
    Ok(LoadPoint {
        date: date(r, "date")?.ok_or(sqlx::Error::Protocol("bad daily_load_series date".into()))?,
        tss: f(r, "tss")?.unwrap_or(0.0),
        ctl: f(r, "ctl")?.unwrap_or(0.0),
        atl: f(r, "atl")?.unwrap_or(0.0),
        tsb: f(r, "tsb")?.unwrap_or(0.0),
        acwr: f(r, "acwr")?,
        ramp_rate_7d: f(r, "ramp_rate_7d")?,
        ramp_rate_28d: f(r, "ramp_rate_28d")?,
        injury_risk: s(r, "injury_risk")?
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "low".to_string()),
    })
}

/// `_load_series_points` (training_load.py:211).
async fn series_points(db: &SqlitePool, user_id: i64, end: NaiveDate, start: Option<NaiveDate>) -> R<Vec<LoadPoint>> {
    let rows = match start {
        Some(start) => {
            sqlx::query("SELECT * FROM daily_load_series WHERE user_id = ? AND date <= ? AND date >= ? ORDER BY date")
                .bind(user_id)
                .bind(date_iso(end))
                .bind(date_iso(start))
                .fetch_all(db)
                .await?
        }
        None => {
            sqlx::query("SELECT * FROM daily_load_series WHERE user_id = ? AND date <= ? ORDER BY date")
                .bind(user_id)
                .bind(date_iso(end))
                .fetch_all(db)
                .await?
        }
    };
    rows.iter().map(point_from_row).collect()
}

// ---- TSS estimate (training_load.py:95) --------------------------------------------------------

fn sport_category(activity_type: Option<&str>) -> &'static str {
    let Some(t) = activity_type.filter(|t| !t.is_empty()) else {
        return "other";
    };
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

/// `is_run` (training_load.py:92).
pub fn is_run(activity_type: Option<&str>) -> bool {
    sport_category(activity_type) == "run"
}

fn intensity_to_tss(duration_hr: f64, intensity: f64) -> f64 {
    let intensity = if intensity < 1.5 { intensity } else { 1.5 };
    duration_hr * intensity.powf(2.0) * 100.0
}

/// The profile columns `estimate_tss` reads.
pub struct Thresholds {
    pace: Option<f64>,
    hr: Option<i64>,
    max_hr: Option<i64>,
}

impl Thresholds {
    pub fn of(p: &Profile) -> Self {
        Self {
            pace: p.threshold_pace_min_km,
            hr: p.threshold_hr,
            max_hr: p.max_hr,
        }
    }
}

/// `estimate_tss` (training_load.py:95): the TSS only (the source label is unused here).
pub fn estimate_tss(a: &Activity, profile: Option<&Thresholds>) -> f64 {
    if let Some(tss) = a.training_stress_score.filter(|t| *t > 0.0) {
        return tss;
    }
    let duration_hr = a.duration_sec.filter(|d| *d != 0.0).unwrap_or(0.0) / 3600.0;
    if duration_hr <= 0.0 {
        return 0.0;
    }
    let thr_pace = profile.and_then(|p| p.pace).filter(|p| *p != 0.0);
    if is_run(a.activity_type.as_deref())
        && let (Some(thr), Some(pace)) = (thr_pace, a.avg_pace_min_km.filter(|p| *p != 0.0))
        && pace > 0.0
    {
        return intensity_to_tss(duration_hr, thr / pace);
    }
    let thr_hr = profile.and_then(|p| {
        p.hr.filter(|h| *h != 0).or_else(|| {
            p.max_hr
                .filter(|m| *m != 0)
                .map(|m| (m as f64 * 0.9).round_ties_even() as i64)
        })
    });
    if let (Some(thr), Some(hr)) = (thr_hr.filter(|t| *t != 0), a.avg_hr.filter(|h| *h != 0))
        && hr > 0
    {
        return intensity_to_tss(duration_hr, hr as f64 / thr as f64);
    }
    if let Some(rpe) = a.rpe.filter(|r| *r > 0) {
        return intensity_to_tss(duration_hr, rpe as f64 / 10.0);
    }
    intensity_to_tss(duration_hr, 0.70)
}

// ---- watermark ---------------------------------------------------------------------------------

pub fn parse_watermark(value: &str) -> Option<NaiveDateTime> {
    let t = value.trim();
    ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"]
        .iter()
        .find_map(|fmt| NaiveDateTime::parse_from_str(t, fmt).ok())
        .or_else(|| {
            NaiveDate::parse_from_str(t, "%Y-%m-%d")
                .ok()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
        })
}

async fn get_watermark(db: &SqlitePool, user_id: i64) -> R<Option<NaiveDateTime>> {
    let value: Option<Option<String>> =
        sqlx::query_scalar("SELECT value FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1")
            .bind(user_id)
            .bind(WATERMARK_KEY)
            .fetch_optional(db)
            .await?;
    Ok(value
        .flatten()
        .filter(|v| !v.is_empty())
        .and_then(|v| parse_watermark(&v)))
}

async fn find_dirty_date(db: &SqlitePool, user_id: i64, watermark: Option<NaiveDateTime>) -> R<Option<NaiveDate>> {
    let Some(w) = watermark else { return Ok(None) };
    let min: Option<String> = sqlx::query_scalar(
        "SELECT min(started_at) FROM activities WHERE user_id = ? AND started_at IS NOT NULL AND synced_at > ?",
    )
    .bind(user_id)
    .bind(clock::db_timestamp(w))
    .fetch_one(db)
    .await?;
    Ok(min.and_then(|m| parse_dt(&m)).map(|d| d.date()))
}

/// `_ensure_series_current` (training_load.py:306): extends or repairs `daily_load_series`.
async fn ensure_series_current(db: &SqlitePool, end_date: NaiveDate, user_id: i64) -> R<()> {
    let today = super::local_today();
    let compute_to = if end_date <= today { today } else { end_date };

    let watermark = get_watermark(db, user_id).await?;
    let dirty_date = find_dirty_date(db, user_id, watermark).await?;

    let last_row = sqlx::query("SELECT * FROM daily_load_series WHERE user_id = ? ORDER BY date DESC LIMIT 1")
        .bind(user_id)
        .fetch_optional(db)
        .await?;
    let last = match &last_row {
        Some(r) => {
            let p = point_from_row(r)?;
            Some((p.date, p.ctl, p.atl))
        }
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
            let first: Option<String> = sqlx::query_scalar("SELECT min(started_at) FROM activities WHERE user_id = ?")
                .bind(user_id)
                .fetch_one(db)
                .await?;
            let Some(first) = first else { return Ok(()) };
            recompute_from = parse_dt(&first)
                .ok_or(sqlx::Error::Protocol("bad started_at".into()))?
                .date();
            (ctl, atl) = (0.0, 0.0);
        }
        Some((last_date, _, _)) if dirty_date.is_some_and(|d| d <= last_date) => {
            recompute_from = dirty_date.unwrap_or(last_date);
            let prev = sqlx::query(
                "SELECT * FROM daily_load_series WHERE user_id = ? AND date < ? ORDER BY date DESC LIMIT 1",
            )
            .bind(user_id)
            .bind(date_iso(recompute_from))
            .fetch_optional(db)
            .await?;
            ctl = prev.as_ref().map(|r| f(r, "ctl")).transpose()?.flatten().unwrap_or(0.0);
            atl = prev.as_ref().map(|r| f(r, "atl")).transpose()?.flatten().unwrap_or(0.0);
        }
        Some((last_date, last_ctl, last_atl)) => {
            recompute_from = shift_date(last_date, 1)?;
            (ctl, atl) = (last_ctl, last_atl);
        }
    }
    if recompute_from > compute_to {
        return Ok(());
    }

    sqlx::query("DELETE FROM daily_load_series WHERE user_id = ? AND date >= ?")
        .bind(user_id)
        .bind(date_iso(recompute_from))
        .execute(db)
        .await?;

    let profile_row = sqlx::query("SELECT * FROM athlete_profiles WHERE user_id = ? LIMIT 1")
        .bind(user_id)
        .fetch_optional(db)
        .await?;
    let profile = match &profile_row {
        Some(r) => Some(Thresholds::of(&Profile::from_row(r)?)),
        None => None,
    };

    // _daily_tss_range: per-day TSS and its per-sport split, in the activities' query order.
    let end_exclusive = shift_date(compute_to, 1)?;
    let activities = sqlx::query(
        "SELECT * FROM activities WHERE user_id = ? AND started_at IS NOT NULL AND started_at >= ? AND started_at < ?",
    )
    .bind(user_id)
    .bind(dt_param(recompute_from.and_hms_opt(0, 0, 0).unwrap_or_default()))
    .bind(dt_param(end_exclusive.and_hms_opt(0, 0, 0).unwrap_or_default()))
    .fetch_all(db)
    .await?;
    let mut totals: HashMap<NaiveDate, f64> = HashMap::new();
    let mut sports: HashMap<NaiveDate, Vec<(&'static str, f64)>> = HashMap::new();
    for row in &activities {
        let a = Activity::from_row(row)?;
        let Some(day) = a.started_at.map(|d| d.date()) else {
            continue;
        };
        let tss = estimate_tss(&a, profile.as_ref());
        if tss > 0.0 {
            *totals.entry(day).or_insert(0.0) += tss;
            let by_sport = sports.entry(day).or_default();
            let cat = sport_category(a.activity_type.as_deref());
            match by_sport.iter_mut().find(|(k, _)| *k == cat) {
                Some(slot) => slot.1 += tss,
                None => by_sport.push((cat, tss)),
            }
        }
    }

    // The 28-day lookback for ramp rates, read back from the persisted table.
    let lookback_start = recompute_from - Duration::days(28);
    let mut ctls: Vec<f64> = series_points(db, user_id, recompute_from - Duration::days(1), Some(lookback_start))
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
        let acwr = (ctl > 1.0).then(|| round_to(atl / ctl, 3));
        let ramp_7d = (idx >= 7).then(|| round_to(ctl - ctls[idx - 7], 1));
        let ramp_28d = (idx >= 28).then(|| round_to(ctl - ctls[idx - 28], 1));
        let risk = injury_risk(acwr, ramp_7d);
        let breakdown: Vec<(String, f64)> = sports
            .get(&day)
            .map(|v| v.iter().map(|(k, x)| ((*k).to_string(), round_to(*x, 1))).collect())
            .unwrap_or_default();
        // json.dumps(dict): ", " and ": " separators, floats as repr.
        let breakdown_json = (!breakdown.is_empty()).then(|| {
            let parts: Vec<String> = breakdown
                .iter()
                .map(|(k, v)| format!("\"{k}\": {}", float_repr(*v)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        });
        let (r_ctl, r_atl) = (round_to(ctl, 1), round_to(atl, 1));
        sqlx::query(
            "INSERT INTO daily_load_series (user_id, date, tss, ctl, atl, tsb, acwr, ramp_rate_7d, \
             ramp_rate_28d, injury_risk, sport_breakdown_json, computed_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
        )
        .bind(user_id)
        .bind(date_iso(day))
        .bind(round_to(tss, 1))
        .bind(r_ctl)
        .bind(r_atl)
        .bind(round_to(ctl - atl, 1))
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

    let max_synced: Option<String> = sqlx::query_scalar("SELECT max(synced_at) FROM activities WHERE user_id = ?")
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

/// `current_load` (training_load.py:471): the snapshot as of `as_of` (the nearest earlier row
/// when none is exact).
pub async fn current_load(db: &SqlitePool, as_of: NaiveDate, user_id: i64) -> R<Option<LoadPoint>> {
    ensure_series_current(db, as_of, user_id).await?;
    let mut exact = series_points(db, user_id, as_of, Some(as_of)).await?;
    if let Some(p) = exact.pop() {
        return Ok(Some(p));
    }
    Ok(series_points(db, user_id, as_of, None).await?.pop())
}

// ---- readiness (training_load.py:560) ----------------------------------------------------------

/// A computed `TrainingReadiness` (schemas.py:384).
pub struct Readiness {
    pub score: i64,
    pub label: &'static str,
    pub verdict_label: &'static str,
    pub reasons: Vec<&'static str>,
    comps: [Option<i64>; 6],
}

/// `int(min(100, max(0, x)))`.
fn clamp_int(x: f64) -> i64 {
    let lo = if x > 0.0 { x } else { 0.0 };
    let hi = if lo < 100.0 { lo } else { 100.0 };
    hi.trunc() as i64
}

fn hrv_component(d: &DailySummary) -> Option<i64> {
    let avg = d.hrv_avg?;
    if let Some(baseline) = d.hrv_weekly_avg.filter(|b| *b != 0.0) {
        let ratio = avg / baseline;
        return Some(clamp_int(75.0 + (ratio - 1.0) * 250.0));
    }
    match d
        .hrv_status
        .as_deref()
        .filter(|t| !t.is_empty())?
        .to_uppercase()
        .as_str()
    {
        "BALANCED" => Some(85),
        "UNBALANCED" => Some(50),
        "LOW" => Some(30),
        "POOR" => Some(20),
        _ => None,
    }
}

fn subjective_component(c: &Checkin) -> Option<i64> {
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

/// `compute_readiness` (training_load.py:560): `None` when no component can be scored.
pub fn compute_readiness(
    daily: Option<&DailySummary>,
    load: Option<&LoadPoint>,
    recent_rhr: &[i64],
    checkin: Option<&Checkin>,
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
    let rhr = daily
        .and_then(|d| d.resting_hr.filter(|r| *r != 0))
        .and_then(|resting| {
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
    let verdict_label = if score >= 51 {
        "Train as planned"
    } else if score >= 31 {
        "Ease off today"
    } else {
        "Rest or go very easy"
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
    let mut low: Vec<(i64, usize)> = comps
        .iter()
        .enumerate()
        .filter_map(|(k, c)| c.filter(|v| *v < 50).map(|v| (v, k)))
        .collect();
    low.sort_by_key(|(v, _)| *v);
    let reasons = low.iter().take(2).map(|(_, k)| COPY[*k]).collect();
    Some(Readiness {
        score,
        label,
        verdict_label,
        reasons,
        comps,
    })
}

// ---- prompt blocks (training_load.py:697, 744) -------------------------------------------------

fn interpret_tsb(tsb: f64) -> &'static str {
    match classify_tsb(tsb).0 {
        "very_fresh" => "very fresh / detraining risk",
        "fresh" => "fresh, tapered",
        "neutral" => "neutral / race-ready range",
        "productive_fatigue" => "productive training fatigue",
        _ => "high fatigue \u{2014} overreaching risk",
    }
}

fn interpret_acwr(acwr: f64) -> &'static str {
    match classify_acwr(acwr).0 {
        "overreaching" => {
            if acwr > 1.5 {
                "large load spike \u{2014} significant overreaching"
            } else {
                "elevated load \u{2014} monitor fatigue"
            }
        }
        "productive" => "steady progression \u{2014} balanced training zone",
        _ => "low / detraining risk",
    }
}

/// `format_training_load_context` (training_load.py:709).
pub fn format_training_load_context(point: Option<&LoadPoint>) -> String {
    let Some(p) = point else { return String::new() };
    let mut lines = vec![
        "## Training Load".to_string(),
        format!("- Fitness (CTL, 42d): {}", fixed(p.ctl, 0)),
        format!("- Fatigue (ATL, 7d): {}", fixed(p.atl, 0)),
        format!(
            "- Form (TSB = CTL \u{2212} ATL): {} ({})",
            signed(p.tsb, 0),
            interpret_tsb(p.tsb)
        ),
    ];
    if let Some(acwr) = p.acwr {
        lines.push(format!(
            "- ACWR (ATL/CTL): {} \u{2014} {}",
            fixed(acwr, 2),
            interpret_acwr(acwr)
        ));
    }
    if let Some(r) = p.ramp_rate_7d {
        lines.push(format!("- Ramp rate (7d CTL change): {}", signed(r, 1)));
    }
    if let Some(r) = p.ramp_rate_28d {
        lines.push(format!("- Ramp rate (28d CTL change): {}", signed(r, 1)));
    }
    if !p.injury_risk.is_empty() {
        lines.push(format!("- Load spike level: {}", p.injury_risk));
    }
    if p.injury_risk == "high" {
        lines.push(
            "- **Load caution (mandatory)**: load spike is HIGH \u{2014} do not prescribe \
             or encourage hard/interval/tempo/long efforts until ACWR falls back \
             under 1.3; prioritize easy running and recovery."
                .to_string(),
        );
    }
    if let Some(acwr) = p.acwr {
        let (_, label, recommendation) = classify_acwr(acwr);
        lines.push(format!("- Running Stress Balance: {label}. {recommendation}"));
    }
    lines.join("\n")
}

/// `format_readiness_context` (training_load.py:752).
pub fn format_readiness_context(r: Option<&Readiness>) -> String {
    let Some(r) = r else { return String::new() };
    let mut lines = vec![
        format!("- Score: {}/100 ({})", r.score, r.label),
        format!("- Verdict: {}", r.verdict_label),
    ];
    if !r.reasons.is_empty() {
        lines.push(format!("- Why: {}", r.reasons.join(" ")));
    }
    let names = [
        "Sleep",
        "Recovery (stress/body battery)",
        "Freshness (fatigue)",
        "Resting HR trend",
        "HRV (vs baseline)",
        "How the athlete says they feel (check-in)",
    ];
    for (name, c) in names.iter().zip(r.comps) {
        if let Some(v) = c {
            lines.push(format!("- {name}: {v}/100"));
        }
    }
    format!("## Training Readiness\n{}", lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(tsb: f64, acwr: Option<f64>, risk: &str) -> LoadPoint {
        LoadPoint {
            date: NaiveDate::from_ymd_opt(2026, 6, 23).unwrap_or_default(),
            tss: 50.0,
            ctl: 62.4,
            atl: 70.6,
            tsb,
            acwr,
            ramp_rate_7d: Some(3.25),
            ramp_rate_28d: None,
            injury_risk: risk.to_string(),
        }
    }

    #[test]
    fn load_block_covers_zone_wording() {
        let text = format_training_load_context(Some(&point(-8.2, Some(1.131), "low")));
        assert_eq!(
            text,
            "## Training Load\n- Fitness (CTL, 42d): 62\n- Fatigue (ATL, 7d): 71\n\
             - Form (TSB = CTL \u{2212} ATL): -8 (neutral / race-ready range)\n\
             - ACWR (ATL/CTL): 1.13 \u{2014} steady progression \u{2014} balanced training zone\n\
             - Ramp rate (7d CTL change): +3.2\n- Load spike level: low\n\
             - Running Stress Balance: Productive \u{2014} steady progression. ACWR is in the 0.8\u{2013}1.3 range \u{2014} \
             steady progression with load well-balanced for fitness gains. Keep building at this rate."
        );
        let hot = format_training_load_context(Some(&point(-35.0, Some(1.62), "high")));
        assert!(hot.contains("(high fatigue \u{2014} overreaching risk)"));
        assert!(hot.contains("large load spike \u{2014} significant overreaching"));
        assert!(
            hot.contains("- **Load caution (mandatory)**: load spike is HIGH \u{2014} do not prescribe or encourage")
        );
        assert_eq!(format_training_load_context(None), "");
        assert!(!format_training_load_context(Some(&point(20.0, None, ""))).contains("Load spike level"));
    }

    #[test]
    fn tss_estimate_falls_back_pace_hr_rpe_duration() {
        let run = Activity {
            activity_type: Some("running".into()),
            duration_sec: Some(3600.0),
            avg_pace_min_km: Some(5.0),
            avg_hr: Some(150),
            ..Activity::default()
        };
        let profile = Thresholds {
            pace: Some(4.5),
            hr: Some(170),
            max_hr: None,
        };
        assert!((estimate_tss(&run, Some(&profile)) - 81.0).abs() < 1e-9);
        let ride = Activity {
            activity_type: Some("cycling".into()),
            ..run.clone()
        };
        let by_hr = estimate_tss(&ride, Some(&profile));
        assert!((by_hr - (150.0f64 / 170.0).powi(2) * 100.0).abs() < 1e-9);
        assert!((estimate_tss(&ride, None) - 49.0).abs() < 1e-9);
        let rpe = Activity {
            rpe: Some(5),
            avg_hr: None,
            ..ride.clone()
        };
        assert!((estimate_tss(&rpe, None) - 25.0).abs() < 1e-9);
        let power = Activity {
            training_stress_score: Some(77.5),
            ..ride
        };
        assert_eq!(estimate_tss(&power, None), 77.5);
        assert_eq!(estimate_tss(&Activity::default(), None), 0.0);
        assert!(is_run(Some("Treadmill_Running")) && !is_run(Some("cycling")) && !is_run(None));
    }

    #[test]
    fn readiness_components_and_text() {
        let d = DailySummary {
            sleep_score: Some(80.0),
            sleep_seconds: Some(8 * 3600),
            stress_avg: Some(30),
            body_battery_high: Some(60),
            resting_hr: Some(52),
            hrv_avg: Some(40.0),
            hrv_weekly_avg: Some(50.0),
            ..DailySummary::default()
        };
        let load = point(-12.0, None, "low");
        let c = Checkin {
            soreness: Some(1),
            energy: Some(2),
            mood: None,
            soreness_note: None,
        };
        let r = compute_readiness(Some(&d), Some(&load), &[50, 52, 51], Some(&c));
        let text = format_readiness_context(r.as_ref());
        assert!(text.starts_with("## Training Readiness\n- Score: "));
        assert!(text.contains("- Why: "));
        assert!(text.contains("- Sleep: 90/100"));
        assert!(text.contains("- Recovery (stress/body battery): 65/100"));
        assert!(text.contains("- Freshness (fatigue): 51/100"));
        assert!(text.contains("- How the athlete says they feel (check-in): 12/100"));
        assert!(compute_readiness(None, None, &[], None).is_none());
        assert_eq!(format_readiness_context(None), "");
    }

    #[test]
    fn wellness_fallbacks_and_half_even() {
        let status = DailySummary {
            hrv_avg: Some(30.0),
            hrv_status: Some("unbalanced".into()),
            ..DailySummary::default()
        };
        assert_eq!(hrv_component(&status), Some(50));
        let odd = DailySummary {
            hrv_avg: Some(30.0),
            hrv_status: Some("weird".into()),
            ..DailySummary::default()
        };
        assert_eq!(hrv_component(&odd), None);
        let tap = |s, e, m| Checkin {
            soreness: s,
            energy: e,
            mood: m,
            soreness_note: None,
        };
        // (2 - 1) / 4 * 100 = 25; (1+2)/2 = 1.5 -> 12.5 rounds to 12
        assert_eq!(subjective_component(&tap(Some(2), None, None)), Some(25));
        assert_eq!(subjective_component(&tap(Some(1), Some(2), None)), Some(12));
        assert_eq!(subjective_component(&tap(None, None, None)), None);
        assert_eq!(clamp_int(104.9), 100);
        assert_eq!(clamp_int(-3.0), 0);
    }
}
