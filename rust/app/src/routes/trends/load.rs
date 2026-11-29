//! `app/training_load.py`: the persisted CTL/ATL/TSB series behind `GET /training-load`
//! (`compute_load_series` line 489, `_ensure_series_current` line 303) and the classification
//! helpers of `app/schemas.py` (`classify_tsb`, `classify_acwr`).

use chrono::{Duration, NaiveDate, NaiveDateTime};
use serde_json::{Map, Value, json};
use sqlx::Row;

use super::pyval::{date_iso, dt_isoformat, dt_param, parse_dt, round_to};
use super::{local_today, utcnow_micros};
use crate::error::ApiError;
use crate::state::AppState;

const CTL_DAYS: f64 = 42.0;
const ATL_DAYS: f64 = 7.0;
const DEFAULT_IF: f64 = 0.70;
const MAX_IF: f64 = 1.50;
const WATERMARK_KEY: &str = "training_load_watermark";

/// One `TrainingLoadPoint` (app/schemas.py:355).
pub struct Point {
    date: NaiveDate,
    tss: f64,
    ctl: f64,
    atl: f64,
    tsb: f64,
    acwr: Option<f64>,
    ramp_rate_7d: Option<f64>,
    ramp_rate_28d: Option<f64>,
    injury_risk: String,
    sport_breakdown: Option<Map<String, Value>>,
}

/// `classify_tsb` (app/schemas.py:304).
fn classify_tsb(tsb: f64) -> (&'static str, &'static str) {
    if tsb > 15.0 {
        ("very_fresh", "Very fresh — detraining risk")
    } else if tsb > 5.0 {
        ("fresh", "Fresh, tapered")
    } else if tsb >= -10.0 {
        ("neutral", "Neutral — race-ready range")
    } else if tsb >= -30.0 {
        ("productive_fatigue", "Productive training fatigue")
    } else {
        ("high_fatigue", "High fatigue — overreaching risk")
    }
}

/// `classify_acwr` (app/schemas.py:318).
fn classify_acwr(acwr: f64) -> (&'static str, &'static str, &'static str) {
    if acwr > 1.5 {
        (
            "overreaching",
            "Overreaching — large load spike",
            "ACWR is above 1.5 — large load spike — significant overreaching. \
             Prioritize recovery and avoid hard sessions until the ratio comes down.",
        )
    } else if acwr > 1.3 {
        (
            "overreaching",
            "Overreaching — elevated load",
            "ACWR is elevated (1.3–1.5) — elevated load — monitor fatigue. \
             Hold your current load rather than ramping further this week.",
        )
    } else if acwr >= 0.8 {
        (
            "productive",
            "Productive — steady progression",
            "ACWR is in the 0.8–1.3 range — steady progression with load \
             well-balanced for fitness gains. Keep building at this rate.",
        )
    } else {
        (
            "detraining",
            "Detraining",
            "ACWR is below 0.8 — recent load is low relative to your base. \
             Consider gradually increasing volume to avoid losing fitness.",
        )
    }
}

impl Point {
    /// The pydantic dump, in field order, with the derived zones (`_derive_rsb_zones`).
    pub fn to_json(&self) -> Value {
        let (form_zone, form_label) = classify_tsb(self.tsb);
        let rsb = self.acwr.map(classify_acwr);
        json!({
            "date": date_iso(self.date),
            "tss": self.tss,
            "ctl": self.ctl,
            "atl": self.atl,
            "tsb": self.tsb,
            "acwr": self.acwr,
            "ramp_rate_7d": self.ramp_rate_7d,
            "ramp_rate_28d": self.ramp_rate_28d,
            "injury_risk": self.injury_risk,
            "sport_breakdown": self.sport_breakdown,
            "form_zone": form_zone,
            "form_zone_label": form_label,
            "rsb_zone": rsb.map(|r| r.0),
            "rsb_zone_label": rsb.map(|r| r.1),
            "rsb_recommendation": rsb.map(|r| r.2),
        })
    }
}

/// `_load_series_points` (line 214): persisted rows with `start <= date <= end`, oldest first.
async fn load_series_points(
    state: &AppState,
    user_id: i64,
    end: NaiveDate,
    start: Option<NaiveDate>,
) -> Result<Vec<Point>, ApiError> {
    let rows = sqlx::query(
        "SELECT date, CAST(tss AS REAL) AS tss, CAST(ctl AS REAL) AS ctl, CAST(atl AS REAL) AS atl, \
         CAST(tsb AS REAL) AS tsb, CAST(acwr AS REAL) AS acwr, CAST(ramp_rate_7d AS REAL) AS r7, \
         CAST(ramp_rate_28d AS REAL) AS r28, injury_risk, sport_breakdown_json \
         FROM daily_load_series WHERE user_id = ? AND date <= ? AND date >= ? ORDER BY date",
    )
    .bind(user_id)
    .bind(date_iso(end))
    .bind(start.map_or_else(|| "0000-01-01".to_string(), date_iso))
    .fetch_all(&state.db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let date: String = r.try_get("date")?;
        let date = NaiveDate::parse_from_str(&date, "%Y-%m-%d").map_err(|e| ApiError::Internal(e.to_string()))?;
        let injury: Option<String> = r.try_get("injury_risk")?;
        let breakdown: Option<String> = r.try_get("sport_breakdown_json")?;
        let sport_breakdown = match breakdown.filter(|b| !b.is_empty()) {
            Some(b) => match serde_json::from_str::<Value>(&b) {
                Ok(Value::Object(m)) => {
                    Some(m.into_iter().map(|(k, v)| (k, json!(v.as_f64().unwrap_or(0.0)))).collect())
                }
                _ => return Err(ApiError::Internal("sport_breakdown_json is not an object".into())),
            },
            None => None,
        };
        out.push(Point {
            date,
            tss: r.try_get("tss")?,
            ctl: r.try_get("ctl")?,
            atl: r.try_get("atl")?,
            tsb: r.try_get("tsb")?,
            acwr: r.try_get("acwr")?,
            ramp_rate_7d: r.try_get("r7")?,
            ramp_rate_28d: r.try_get("r28")?,
            injury_risk: injury.filter(|i| !i.is_empty()).unwrap_or_else(|| "low".to_string()),
            sport_breakdown,
        });
    }
    Ok(out)
}

/// `compute_load_series` (line 489).
pub async fn compute_load_series(
    state: &AppState,
    end_date: NaiveDate,
    days: i64,
    user_id: i64,
) -> Result<Vec<Point>, ApiError> {
    ensure_series_current(state, end_date, user_id).await?;
    // `end_date - timedelta(days=days - 1)` overflows below year 1: an uncaught OverflowError.
    let start = end_date
        .checked_sub_signed(Duration::days(days - 1))
        .filter(|d| chrono::Datelike::year(d) >= 1)
        .ok_or_else(|| ApiError::Internal("OverflowError: date value out of range".into()))?;
    load_series_points(state, user_id, end_date, Some(start)).await
}

// ---- TSS estimation (line 98) -------------------------------------------------------------------

struct Profile {
    threshold_pace_min_km: Option<f64>,
    threshold_hr: Option<i64>,
    max_hr: Option<i64>,
}

struct Act {
    activity_type: Option<String>,
    started_at: NaiveDateTime,
    training_stress_score: Option<f64>,
    duration_sec: Option<f64>,
    avg_pace_min_km: Option<f64>,
    avg_hr: Option<i64>,
    rpe: Option<i64>,
}

/// `sport_category` (line 77).
fn sport_category(activity_type: Option<&str>) -> &'static str {
    let Some(t) = activity_type.filter(|t| !t.is_empty()) else { return "other" };
    let t = t.to_lowercase();
    let rules: [(&str, &[&str]); 4] = [
        ("run", &["run", "treadmill"]),
        ("ride", &["cycling", "biking", "bike"]),
        ("swim", &["swim"]),
        ("strength", &["strength", "yoga", "pilates"]),
    ];
    rules.iter().find(|(_, kws)| kws.iter().any(|k| t.contains(k))).map_or("other", |(c, _)| c)
}

/// `_intensity_to_tss` (line 70).
fn intensity_to_tss(duration_hr: f64, intensity: f64) -> f64 {
    let intensity = if intensity < MAX_IF { intensity } else { MAX_IF };
    duration_hr * intensity.powf(2.0) * 100.0
}

/// `estimate_tss` (line 98): the TSS only (the source label is not used here).
fn estimate_tss(a: &Act, profile: Option<&Profile>) -> f64 {
    if let Some(t) = a.training_stress_score.filter(|t| *t > 0.0) {
        return t;
    }
    let duration_hr = a.duration_sec.unwrap_or(0.0) / 3600.0;
    if duration_hr <= 0.0 {
        return 0.0;
    }
    let thr_pace = profile.and_then(|p| p.threshold_pace_min_km).filter(|t| *t != 0.0);
    if sport_category(a.activity_type.as_deref()) == "run"
        && let (Some(thr), Some(pace)) = (thr_pace, a.avg_pace_min_km.filter(|p| *p > 0.0))
    {
        return intensity_to_tss(duration_hr, thr / pace);
    }
    let thr_hr = profile.and_then(|p| {
        p.threshold_hr.filter(|t| *t != 0).or_else(|| p.max_hr.filter(|m| *m != 0).map(|m| round_to(m as f64 * 0.9, 0) as i64))
    });
    if let (Some(thr), Some(hr)) = (thr_hr.filter(|t| *t != 0), a.avg_hr.filter(|h| *h > 0)) {
        return intensity_to_tss(duration_hr, hr as f64 / thr as f64);
    }
    if let Some(rpe) = a.rpe.filter(|r| *r > 0) {
        return intensity_to_tss(duration_hr, rpe as f64 / 10.0);
    }
    intensity_to_tss(duration_hr, DEFAULT_IF)
}

/// `_injury_risk` (line 276).
fn injury_risk(acwr: Option<f64>, ramp_7d: Option<f64>) -> &'static str {
    if acwr.is_some_and(|a| a > 1.5) || ramp_7d.is_some_and(|r| r > 10.0) {
        "high"
    } else if acwr.is_some_and(|a| a > 1.3) || ramp_7d.is_some_and(|r| r > 7.0) {
        "moderate"
    } else {
        "low"
    }
}

/// `datetime.fromisoformat` for the watermark text this module itself writes.
fn parse_iso(text: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(text.trim(), "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(text.trim(), "%Y-%m-%d %H:%M:%S%.f"))
        .ok()
}

fn internal<E: std::fmt::Display>(e: E) -> ApiError {
    ApiError::Internal(e.to_string())
}

fn day_after(d: NaiveDate) -> Result<NaiveDate, ApiError> {
    d.succ_opt().ok_or_else(|| ApiError::Internal("OverflowError: date value out of range".into()))
}

/// `_ensure_series_current` (line 303): bring `daily_load_series` up to date, incrementally.
async fn ensure_series_current(state: &AppState, end_date: NaiveDate, user_id: i64) -> Result<(), ApiError> {
    let today = local_today(state);
    let compute_to = if end_date <= today { today } else { end_date };

    let watermark: Option<NaiveDateTime> =
        sqlx::query_scalar::<_, Option<String>>("SELECT value FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1")
            .bind(user_id)
            .bind(WATERMARK_KEY)
            .fetch_optional(&state.db)
            .await?
            .flatten()
            .and_then(|v| parse_iso(&v));
    let dirty_date: Option<NaiveDate> = match watermark {
        None => None,
        Some(w) => sqlx::query_scalar::<_, Option<String>>(
            "SELECT min(started_at) FROM activities WHERE user_id = ? AND started_at IS NOT NULL AND synced_at > ?",
        )
        .bind(user_id)
        .bind(dt_param(w))
        .fetch_one(&state.db)
        .await?
        .and_then(|s| parse_dt(&s))
        .map(|d| d.date()),
    };
    let last_row: Option<(NaiveDate, f64, f64)> = {
        let row = sqlx::query(
            "SELECT date, CAST(ctl AS REAL) AS ctl, CAST(atl AS REAL) AS atl FROM daily_load_series \
             WHERE user_id = ? ORDER BY date DESC LIMIT 1",
        )
        .bind(user_id)
        .fetch_optional(&state.db)
        .await?;
        match row {
            Some(r) => {
                let d: String = r.try_get("date")?;
                Some((NaiveDate::parse_from_str(&d, "%Y-%m-%d").map_err(internal)?, r.try_get("ctl")?, r.try_get("atl")?))
            }
            None => None,
        }
    };

    if last_row.is_some_and(|(d, _, _)| d >= compute_to) && dirty_date.is_none() {
        return Ok(());
    }

    let (recompute_from, mut ctl, mut atl) = match last_row {
        None => {
            let first: Option<String> =
                sqlx::query_scalar("SELECT min(started_at) FROM activities WHERE user_id = ?")
                    .bind(user_id)
                    .fetch_one(&state.db)
                    .await?;
            let Some(first) = first.and_then(|s| parse_dt(&s)) else { return Ok(()) };
            (first.date(), 0.0, 0.0)
        }
        Some((last_date, ..)) if dirty_date.is_some_and(|d| d <= last_date) => {
            let from = dirty_date.unwrap_or(last_date);
            let prev = sqlx::query(
                "SELECT CAST(ctl AS REAL) AS ctl, CAST(atl AS REAL) AS atl FROM daily_load_series \
                 WHERE user_id = ? AND date < ? ORDER BY date DESC LIMIT 1",
            )
            .bind(user_id)
            .bind(date_iso(from))
            .fetch_optional(&state.db)
            .await?;
            match prev {
                Some(r) => (from, r.try_get("ctl")?, r.try_get("atl")?),
                None => (from, 0.0, 0.0),
            }
        }
        Some((last_date, c, a)) => (day_after(last_date)?, c, a),
    };
    if recompute_from > compute_to {
        return Ok(());
    }

    sqlx::query("DELETE FROM daily_load_series WHERE user_id = ? AND date >= ?")
        .bind(user_id)
        .bind(date_iso(recompute_from))
        .execute(&state.db)
        .await?;

    let profile = sqlx::query(
        "SELECT CAST(threshold_pace_min_km AS REAL) AS pace, CAST(threshold_hr AS INTEGER) AS thr, \
         CAST(max_hr AS INTEGER) AS max_hr FROM athlete_profiles WHERE user_id = ? LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(&state.db)
    .await?
    .map(|r| -> Result<Profile, sqlx::Error> {
        Ok(Profile { threshold_pace_min_km: r.try_get("pace")?, threshold_hr: r.try_get("thr")?, max_hr: r.try_get("max_hr")? })
    })
    .transpose()?;

    let (daily_tss, daily_sport) = daily_tss_range(state, recompute_from, compute_to, profile.as_ref(), user_id).await?;

    // The 28-day ramp-rate lookback, from the table as it stands after the delete.
    let history = load_series_points(
        state,
        user_id,
        recompute_from - Duration::days(1),
        Some(recompute_from - Duration::days(28)),
    )
    .await?;
    let mut ctls: Vec<f64> = history.iter().map(|p| p.ctl).collect();

    let ctl_alpha = 1.0 - (-1.0 / CTL_DAYS).exp();
    let atl_alpha = 1.0 - (-1.0 / ATL_DAYS).exp();
    let now_ts = dt_param(utcnow_micros());
    let mut tx = state.db.begin().await?;
    let mut day = recompute_from;
    while day <= compute_to {
        let tss = daily_tss.iter().find(|(d, _)| *d == day).map_or(0.0, |(_, t)| *t);
        ctl += (tss - ctl) * ctl_alpha;
        atl += (tss - atl) * atl_alpha;

        let idx = ctls.len();
        let acwr = (ctl > 1.0).then(|| round_to(atl / ctl, 3));
        let ramp_7d = (idx >= 7).then(|| round_to(ctl - ctls[idx - 7], 1));
        let ramp_28d = (idx >= 28).then(|| round_to(ctl - ctls[idx - 28], 1));
        let risk = injury_risk(acwr, ramp_7d);
        let breakdown: Map<String, Value> = daily_sport
            .iter()
            .find(|(d, _)| *d == day)
            .map(|(_, sports)| sports.iter().map(|(s, v)| (s.clone(), json!(round_to(*v, 1)))).collect())
            .unwrap_or_default();
        let breakdown_json = (!breakdown.is_empty()).then(|| super::pyval::json_dumps(&Value::Object(breakdown)));
        let (tss_r, ctl_r, atl_r, tsb_r) = (round_to(tss, 1), round_to(ctl, 1), round_to(atl, 1), round_to(ctl - atl, 1));
        sqlx::query(
            "INSERT INTO daily_load_series (user_id, date, tss, ctl, atl, tsb, acwr, ramp_rate_7d, ramp_rate_28d, \
             injury_risk, sport_breakdown_json, computed_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(date_iso(day))
        .bind(tss_r)
        .bind(ctl_r)
        .bind(atl_r)
        .bind(tsb_r)
        .bind(acwr)
        .bind(ramp_7d)
        .bind(ramp_28d)
        .bind(risk)
        .bind(breakdown_json)
        .bind(&now_ts)
        .execute(&mut *tx)
        .await?;
        ctls.push(ctl_r);
        day = day_after(day)?;
    }

    let max_synced: Option<String> = sqlx::query_scalar("SELECT max(synced_at) FROM activities WHERE user_id = ?")
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
    let value = max_synced.and_then(|s| parse_dt(&s)).map(dt_isoformat).unwrap_or_default();
    let updated = dt_param(utcnow_micros());
    let touched = sqlx::query("UPDATE sync_status SET value = ?, updated_at = ? WHERE user_id = ? AND key = ?")
        .bind(&value)
        .bind(&updated)
        .bind(user_id)
        .bind(WATERMARK_KEY)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if touched == 0 {
        sqlx::query("INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (?, ?, ?, ?)")
            .bind(user_id)
            .bind(WATERMARK_KEY)
            .bind(&value)
            .bind(&updated)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

type DailySport = Vec<(NaiveDate, Vec<(String, f64)>)>;

/// `_daily_tss_range` (line 233): the summed TSS per day, and the per-sport split in first-seen
/// order. Activities are visited in the order the query returns them (no `ORDER BY`, as in
/// the original), because the float sums depend on it.
async fn daily_tss_range(
    state: &AppState,
    start: NaiveDate,
    end: NaiveDate,
    profile: Option<&Profile>,
    user_id: i64,
) -> Result<(Vec<(NaiveDate, f64)>, DailySport), ApiError> {
    let start_dt = start.and_hms_opt(0, 0, 0).unwrap_or_default();
    let end_dt = day_after(end)?.and_hms_opt(0, 0, 0).unwrap_or_default();
    let rows = sqlx::query(
        "SELECT activity_type, started_at, CAST(training_stress_score AS REAL) AS tss, \
         CAST(duration_sec AS REAL) AS dur, CAST(avg_pace_min_km AS REAL) AS pace, \
         CAST(avg_hr AS INTEGER) AS avg_hr, CAST(rpe AS INTEGER) AS rpe FROM activities \
         WHERE user_id = ? AND started_at IS NOT NULL AND started_at >= ? AND started_at < ?",
    )
    .bind(user_id)
    .bind(dt_param(start_dt))
    .bind(dt_param(end_dt))
    .fetch_all(&state.db)
    .await?;
    let mut totals: Vec<(NaiveDate, f64)> = Vec::new();
    let mut sports: DailySport = Vec::new();
    for r in &rows {
        let started: String = r.try_get("started_at")?;
        let Some(started_at) = parse_dt(&started) else { continue };
        let act = Act {
            activity_type: r.try_get("activity_type")?,
            started_at,
            training_stress_score: r.try_get("tss")?,
            duration_sec: r.try_get("dur")?,
            avg_pace_min_km: r.try_get("pace")?,
            avg_hr: r.try_get("avg_hr")?,
            rpe: r.try_get("rpe")?,
        };
        let tss = estimate_tss(&act, profile);
        if tss > 0.0 {
            let day = act.started_at.date();
            match totals.iter_mut().find(|(d, _)| *d == day) {
                Some(slot) => slot.1 += tss,
                None => totals.push((day, 0.0 + tss)),
            }
            let sport = sport_category(act.activity_type.as_deref()).to_string();
            let at = match sports.iter().position(|(d, _)| *d == day) {
                Some(i) => i,
                None => {
                    sports.push((day, Vec::new()));
                    sports.len() - 1
                }
            };
            let entry = &mut sports[at].1;
            match entry.iter_mut().find(|(s, _)| *s == sport) {
                Some(slot) => slot.1 += tss,
                None => entry.push((sport, 0.0 + tss)),
            }
        }
    }
    Ok((totals, sports))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn act(kind: &str) -> Act {
        Act {
            activity_type: Some(kind.into()),
            started_at: NaiveDateTime::default(),
            training_stress_score: None,
            duration_sec: Some(3600.0),
            avg_pace_min_km: Some(5.0),
            avg_hr: Some(150),
            rpe: Some(5),
        }
    }

    #[test]
    fn zones_follow_the_schema_thresholds() {
        assert_eq!(classify_tsb(15.1).0, "very_fresh");
        assert_eq!(classify_tsb(15.0).0, "fresh");
        assert_eq!(classify_tsb(-10.0).0, "neutral");
        assert_eq!(classify_tsb(-10.1).0, "productive_fatigue");
        assert_eq!(classify_tsb(-30.1).0, "high_fatigue");
        assert_eq!(classify_acwr(1.51).1, "Overreaching — large load spike");
        assert_eq!(classify_acwr(1.31).1, "Overreaching — elevated load");
        assert_eq!(classify_acwr(0.8).0, "productive");
        assert_eq!(classify_acwr(0.79).0, "detraining");
    }

    #[test]
    fn tss_falls_back_pace_then_hr_then_rpe_then_duration() {
        let profile = Profile { threshold_pace_min_km: Some(4.0), threshold_hr: None, max_hr: Some(190) };
        // Pace for runs: IF = 4/5, 100 * 0.64.
        assert_eq!(estimate_tss(&act("running"), Some(&profile)), 1.0 * 0.8f64.powf(2.0) * 100.0);
        // A ride skips the pace branch: threshold HR = round(190 * 0.9) = 171.
        let hr = estimate_tss(&act("cycling"), Some(&profile));
        assert_eq!(hr, (150.0f64 / 171.0).powf(2.0) * 100.0);
        assert_eq!(estimate_tss(&act("cycling"), None), 0.5f64.powf(2.0) * 100.0);
        let mut plain = act("cycling");
        plain.rpe = None;
        assert_eq!(estimate_tss(&plain, None), 0.7f64.powf(2.0) * 100.0);
        plain.training_stress_score = Some(80.0);
        assert_eq!(estimate_tss(&plain, None), 80.0);
        plain.training_stress_score = None;
        plain.duration_sec = None;
        assert_eq!(estimate_tss(&plain, None), 0.0);
    }

    #[test]
    fn sport_categories_and_risk() {
        assert_eq!(sport_category(Some("Treadmill_Running")), "run");
        assert_eq!(sport_category(Some("indoor_cycling")), "ride");
        assert_eq!(sport_category(Some("yoga")), "strength");
        assert_eq!(sport_category(None), "other");
        assert_eq!(injury_risk(Some(1.6), None), "high");
        assert_eq!(injury_risk(None, Some(8.0)), "moderate");
        assert_eq!(injury_risk(Some(1.0), Some(1.0)), "low");
    }
}
