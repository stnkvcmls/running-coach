//! `GET /season-plan` (`app/routers/plan.py:234`) and the rule-based generator it runs inline
//! (`app/season_plan.py`: `select_goal_race`, `ensure_season_plan`, `generate_season_plan`).
//! The read persists a fresh skeleton when the goal race is new or has changed, like the original.

use chrono::{Duration, Datelike, NaiveDate};
use serde_json::{Value, json};

use super::realign::{bind_date, bind_day_start, stored_date};
use crate::clock;
use crate::error::ApiError;
use sqlx::SqlitePool;
use crate::fmt::iso_datetime;

/// (date, title, distance_m, priority) of a calendar race.
type RaceRow = (String, Option<String>, Option<f64>, Option<String>);
/// (id, generated_at, start_date, goal title, goal date, goal distance, peak km) of a stored plan.
type PlanRow = (i64, Option<String>, String, Option<String>, String, Option<f64>, Option<f64>);
/// The same without the id.
type PlanByIdRow = (Option<String>, String, Option<String>, String, Option<f64>, Option<f64>);
/// (week_number, week_start, phase, target_weekly_km, notes).
type WeekDbRow = (i64, String, String, Option<f64>, Option<String>);

struct GoalRace {
    date: NaiveDate,
    title: Option<String>,
    distance_m: Option<f64>,
    source: &'static str,
}

/// `_race_distance_category` (season_plan.py:67) as (taper weeks, recovery weeks).
fn category_weeks(distance_m: Option<f64>) -> (i64, i64) {
    match distance_m {
        Some(d) if d != 0.0 && d >= 30000.0 => (3, 2),
        Some(d) if d != 0.0 && d >= 18000.0 => (2, 2),
        _ => (1, 1),
    }
}

/// The Monday strictly after `ref_date`'s weekday arithmetic: `_next_monday` (season_plan.py:56).
fn next_monday(ref_date: NaiveDate) -> NaiveDate {
    let ahead = (7 - i64::from(ref_date.weekday().num_days_from_monday())) % 7;
    ref_date + Duration::days(if ahead != 0 { ahead } else { 7 })
}

fn week_monday(day: NaiveDate) -> NaiveDate {
    day - Duration::days(i64::from(day.weekday().num_days_from_monday()))
}

/// `_split_phases` (season_plan.py:121): (base, build, peak) week counts.
fn split_phases(build_weeks: i64) -> (i64, i64, i64) {
    if build_weeks <= 0 {
        return (0, 0, 0);
    }
    if build_weeks < 3 {
        return (build_weeks, 0, 0);
    }
    let peak = 1.max((build_weeks as f64 * 0.20).round_ties_even() as i64);
    let build = 1.max((build_weeks as f64 * 0.35).round_ties_even() as i64);
    (build_weeks - peak - build, build, peak)
}

struct WeekRow {
    week_number: i64,
    week_start: NaiveDate,
    phase: &'static str,
    target_weekly_km: Option<f64>,
    notes: String,
}

/// The skeleton weeks for a goal (the loop in `generate_season_plan`, season_plan.py:199-243).
fn build_weeks(goal: &GoalRace, start: NaiveDate, baseline_km: Option<f64>, peak_km: Option<f64>) -> Vec<WeekRow> {
    let race_week_start = week_monday(goal.date);
    let total_weeks_to_race = (race_week_start - start).num_days().div_euclid(7) + 1;
    let (taper_by_category, recovery_weeks) = category_weeks(goal.distance_m);
    let weeks_before_race = total_weeks_to_race - 1;
    let taper_weeks = taper_by_category.min(weeks_before_race);
    let build_weeks = 0.max(weeks_before_race - taper_weeks);
    let (base_n, build_n, peak_n) = split_phases(build_weeks);
    let ramp_weeks = base_n + build_n + peak_n;
    let peak_truthy = peak_km.filter(|p| *p != 0.0);

    let mut weeks = Vec::new();
    for idx in 0..total_weeks_to_race {
        let week_number = idx + 1;
        let week_start = start + Duration::days(7 * idx);
        let (phase, target, notes);
        if idx < ramp_weeks {
            phase = if idx < base_n { "base" } else if idx < base_n + build_n { "build" } else { "peak" };
            let mut t = None;
            if ramp_weeks > 0
                && let (Some(base), Some(peak)) = (baseline_km, peak_km)
            {
                let progress = (idx + 1) as f64 / ramp_weeks as f64;
                let mut v = base + (peak - base) * progress;
                if week_number % 4 == 0 {
                    v *= 0.8;
                }
                t = Some(v);
            }
            target = t;
            notes = match phase {
                "base" => "Base — aerobic volume build",
                "build" => "Build — quality + volume",
                _ => "Peak — race-specific sharpening",
            }
            .to_string();
        } else if idx < ramp_weeks + taper_weeks {
            let weeks_before = taper_weeks - (idx - ramp_weeks);
            phase = "taper";
            let pct = match weeks_before {
                1 => 0.70,
                2 => 0.825,
                _ => 0.90,
            };
            target = peak_truthy.map(|p| p * pct);
            notes = format!("Taper — {weeks_before} week{} out", if weeks_before != 1 { "s" } else { "" });
        } else {
            phase = "race";
            target = peak_truthy.map(|p| p * 0.45);
            notes = "Race week".to_string();
        }
        weeks.push(WeekRow { week_number, week_start, phase, target_weekly_km: target, notes });
    }
    for i in 0..recovery_weeks {
        let since = i + 1;
        let pct = if since == 1 { 0.35 } else { 0.625 };
        weeks.push(WeekRow {
            week_number: total_weeks_to_race + since,
            week_start: start + Duration::days(7 * (total_weeks_to_race + i)),
            phase: "recovery",
            target_weekly_km: peak_truthy.map(|p| p * pct),
            notes: format!("Recovery — week {since} post-race"),
        });
    }
    weeks
}

async fn select_goal_race(db: &SqlitePool, user_id: i64, reference: NaiveDate) -> Result<Option<GoalRace>, ApiError> {
    let races: Vec<RaceRow> = sqlx::query_as(
        "SELECT CAST(date AS TEXT), title, distance_m, priority FROM garmin_calendar_events \
         WHERE user_id = ? AND event_type = 'race' AND date >= ? ORDER BY date ASC",
    )
    .bind(user_id)
    .bind(bind_date(reference))
    .fetch_all(db)
    .await?;
    let chosen = races.iter().find(|r| r.3.as_deref() == Some("A")).or(races.first());
    if let Some((date, title, distance_m, _)) = chosen {
        return Ok(Some(GoalRace { date: stored_date(date)?, title: title.clone(), distance_m: *distance_m, source: "garmin_calendar" }));
    }
    let profile: Option<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT CAST(goal_race_date AS TEXT), goal_race FROM athlete_profiles WHERE user_id = ? LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(db)
    .await?;
    if let Some((Some(date), title)) = profile {
        let date = stored_date(&date)?;
        if date >= reference {
            return Ok(Some(GoalRace { date, title, distance_m: None, source: "profile" }));
        }
    }
    Ok(None)
}

/// `_weekly_baseline_and_peak` (season_plan.py:137).
async fn baseline_and_peak(db: &SqlitePool, user_id: i64, reference: NaiveDate) -> Result<(Option<f64>, Option<f64>), ApiError> {
    let profile: Option<(Option<f64>, Option<f64>, Option<String>)> = sqlx::query_as(
        "SELECT weekly_mileage_km, target_weekly_km, training_volume FROM athlete_profiles WHERE user_id = ? LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(db)
    .await?;
    let (stated, target, volume) = profile.clone().unwrap_or((None, None, None));
    let mut baseline = stated.filter(|v| *v != 0.0);
    if baseline.is_none() {
        let total: Option<f64> = sqlx::query_scalar(
            "SELECT sum(distance_m) FROM activities WHERE user_id = ? AND started_at >= ? AND started_at < ?",
        )
        .bind(user_id)
        .bind(bind_day_start(reference - Duration::days(28)))
        .bind(bind_day_start(reference))
        .fetch_one(db)
        .await?;
        if let Some(total_m) = total.filter(|t| *t != 0.0) {
            baseline = Some((total_m / 1000.0) / 4.0);
        }
    }
    let peak = if let Some(t) = target.filter(|t| *t != 0.0) {
        Some(t)
    } else {
        baseline.map(|b| {
            let factor = match (profile.is_some(), volume.as_deref()) {
                (true, Some("gradual")) => 1.15,
                (true, Some("progressive")) => 1.4,
                _ => 1.25,
            };
            b * factor
        })
    };
    Ok((baseline, peak))
}

struct StoredPlan {
    id: i64,
    generated_at: Option<String>,
    start_date: String,
    goal_race_title: Option<String>,
    goal_race_date: String,
    goal_race_distance_m: Option<f64>,
    peak_weekly_km: Option<f64>,
}

async fn latest_plan(db: &SqlitePool, user_id: i64) -> Result<Option<StoredPlan>, ApiError> {
    let row: Option<PlanRow> = sqlx::query_as(
        "SELECT id, CAST(generated_at AS TEXT), CAST(start_date AS TEXT), goal_race_title, CAST(goal_race_date AS TEXT), \
         goal_race_distance_m, peak_weekly_km FROM season_plans WHERE user_id = ? ORDER BY generated_at DESC LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(id, generated_at, start_date, goal_race_title, goal_race_date, goal_race_distance_m, peak_weekly_km)| StoredPlan {
        id,
        generated_at,
        start_date,
        goal_race_title,
        goal_race_date,
        goal_race_distance_m,
        peak_weekly_km,
    }))
}

/// `generate_season_plan` + `_store_season_plan`: `None` when the goal race is not after the start.
async fn generate(db: &SqlitePool, user_id: i64, reference: NaiveDate) -> Result<Option<StoredPlan>, ApiError> {
    let Some(goal) = select_goal_race(db, user_id, reference).await? else { return Ok(None) };
    let start = next_monday(reference);
    if goal.date < start {
        return Ok(None);
    }
    let (baseline, peak) = baseline_and_peak(db, user_id, reference).await?;
    let weeks = build_weeks(&goal, start, baseline, peak);

    let mut tx = db.begin().await?;
    let plan_id = sqlx::query(
        "INSERT INTO season_plans (user_id, generated_at, start_date, goal_race_title, goal_race_date, \
         goal_race_distance_m, goal_race_source, peak_weekly_km) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(user_id)
    .bind(clock::db_timestamp(clock::utc_now()))
    .bind(bind_date(start))
    .bind(&goal.title)
    .bind(bind_date(goal.date))
    .bind(goal.distance_m)
    .bind(goal.source)
    .bind(peak)
    .execute(&mut *tx)
    .await?
    .last_insert_rowid();
    for w in &weeks {
        sqlx::query(
            "INSERT INTO season_plan_weeks (user_id, season_plan_id, week_number, week_start, phase, target_weekly_km, notes) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(plan_id)
        .bind(w.week_number)
        .bind(bind_date(w.week_start))
        .bind(w.phase)
        .bind(w.target_weekly_km)
        .bind(&w.notes)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    latest_by_id(db, plan_id).await
}

async fn latest_by_id(db: &SqlitePool, id: i64) -> Result<Option<StoredPlan>, ApiError> {
    let row: Option<PlanByIdRow> = sqlx::query_as(
        "SELECT CAST(generated_at AS TEXT), CAST(start_date AS TEXT), goal_race_title, CAST(goal_race_date AS TEXT), \
         goal_race_distance_m, peak_weekly_km FROM season_plans WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(generated_at, start_date, goal_race_title, goal_race_date, goal_race_distance_m, peak_weekly_km)| StoredPlan {
        id,
        generated_at,
        start_date,
        goal_race_title,
        goal_race_date,
        goal_race_distance_m,
        peak_weekly_km,
    }))
}

/// `ensure_season_plan` (season_plan.py:287): the stored plan, regenerated when the goal changed.
async fn ensure(db: &SqlitePool, user_id: i64, reference: NaiveDate) -> Result<Option<StoredPlan>, ApiError> {
    let goal = select_goal_race(db, user_id, reference).await?;
    let existing = latest_plan(db, user_id).await?;
    let Some(goal) = goal else { return Ok(existing) };
    if let Some(plan) = existing
        && stored_date(&plan.goal_race_date)? == goal.date
    {
        return Ok(Some(plan));
    }
    generate(db, user_id, reference).await
}

fn date_json(text: &str) -> Result<Value, ApiError> {
    crate::fmt::iso_date(text).map(Value::String).ok_or_else(|| ApiError::Internal(format!("bad date {text:?}")))
}

/// The `SeasonPlanResponse` body, or JSON `null` when there is no goal race.
pub async fn season_plan(db: &SqlitePool, user_id: i64, today: NaiveDate) -> Result<Value, ApiError> {
    let Some(plan) = ensure(db, user_id, today).await? else { return Ok(Value::Null) };
    let weeks: Vec<WeekDbRow> = sqlx::query_as(
        "SELECT week_number, CAST(week_start AS TEXT), phase, target_weekly_km, notes FROM season_plan_weeks \
         WHERE season_plan_id = ? AND user_id = ? ORDER BY week_start ASC",
    )
    .bind(plan.id)
    .bind(user_id)
    .fetch_all(db)
    .await?;
    let mut rows = Vec::new();
    for (week_number, week_start, phase, target, notes) in weeks {
        rows.push(json!({
            "week_number": week_number, "week_start": date_json(&week_start)?, "phase": phase,
            "target_weekly_km": target, "notes": notes,
        }));
    }
    let generated = plan
        .generated_at
        .as_deref()
        .and_then(iso_datetime)
        .ok_or_else(|| ApiError::Internal("season plan without generated_at".into()))?;
    Ok(json!({
        "id": plan.id,
        "generated_at": generated,
        "start_date": date_json(&plan.start_date)?,
        "goal_race_title": plan.goal_race_title,
        "goal_race_date": date_json(&plan.goal_race_date)?,
        "goal_race_distance_m": plan.goal_race_distance_m,
        "peak_weekly_km": plan.peak_weekly_km,
        "weeks": rows,
    }))
}

/// `build_season_plan_context` (`season_plan.py:312`): the skeleton weeks inside the 4-week plan window as prompt
/// text, `None` when there is no season plan or no week falls inside the window. Persists the plan like
/// `ensure_season_plan` does.
pub async fn season_plan_context(
    db: &SqlitePool,
    user_id: i64,
    window_start: NaiveDate,
    window_weeks: i64,
    reference: NaiveDate,
) -> Result<Option<String>, ApiError> {
    let Some(plan) = ensure(db, user_id, reference).await? else { return Ok(None) };
    let window_end = window_start + Duration::days(7 * window_weeks);
    let weeks: Vec<(String, String, Option<f64>, Option<String>)> = sqlx::query_as(
        "SELECT CAST(week_start AS TEXT), phase, target_weekly_km, notes FROM season_plan_weeks \
         WHERE season_plan_id = ? AND user_id = ? AND week_start >= ? AND week_start < ? ORDER BY week_start ASC",
    )
    .bind(plan.id)
    .bind(user_id)
    .bind(bind_date(window_start))
    .bind(bind_date(window_end))
    .fetch_all(db)
    .await?;
    if weeks.is_empty() {
        return Ok(None);
    }
    let mut lines = Vec::new();
    for (week_start, phase, target, notes) in &weeks {
        let mut line = format!("- Week of {}: {}", bind_date(stored_date(week_start)?), phase.to_uppercase());
        if let Some(km) = target.filter(|t| *t != 0.0) {
            line.push_str(&format!(", target ~{} km", crate::coach::context::fixed(km, 0)));
        }
        if let Some(n) = notes.as_deref().filter(|n| !n.is_empty()) {
            line.push_str(&format!(" \u{2014} {n}"));
        }
        lines.push(line);
    }
    let title = plan.goal_race_title.as_deref().filter(|t| !t.is_empty()).unwrap_or("race");
    Ok(Some(format!(
        "## Season Plan Skeleton (guides phase & target weekly volume for these weeks; detailed workouts still follow the rules above)\n{}\n\nGoal race: {title} on {}.",
        lines.join("\n"),
        bind_date(stored_date(&plan.goal_race_date)?)
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap_or_default()
    }

    #[test]
    fn next_monday_is_strictly_later() {
        assert_eq!(next_monday(d(2026, 6, 23)), d(2026, 6, 29)); // Tuesday
        assert_eq!(next_monday(d(2026, 6, 22)), d(2026, 6, 29)); // a Monday goes a week on
        assert_eq!(next_monday(d(2026, 6, 28)), d(2026, 6, 29)); // Sunday
        assert_eq!(week_monday(d(2026, 9, 21)), d(2026, 9, 21));
    }

    #[test]
    fn phases_split_45_35_20() {
        assert_eq!([0, -2, 1, 2].map(split_phases), [(0, 0, 0), (0, 0, 0), (1, 0, 0), (2, 0, 0)]);
        assert_eq!(split_phases(3), (1, 1, 1));
        assert_eq!(split_phases(10), (4, 4, 2)); // 3.5 rounds to 4 (ties to even), 2.0 to 2
        assert_eq!(split_phases(12), (6, 4, 2)); // 4.2 -> 4, 2.4 -> 2
    }

    #[test]
    fn berlin_skeleton_matches_the_recording() {
        let goal = GoalRace { date: d(2026, 9, 21), title: None, distance_m: Some(42195.0), source: "garmin_calendar" };
        let weeks = build_weeks(&goal, d(2026, 6, 29), Some(65.0), Some(81.3165625));
        assert_eq!(weeks.len(), 13 + 2);
        assert_eq!((weeks[0].phase, weeks[0].notes.as_str()), ("base", "Base — aerobic volume build"));
        assert_eq!([weeks[3].phase, weeks[4].phase, weeks[6].phase, weeks[7].phase], ["base", "build", "build", "peak"]);
        assert_eq!(weeks[8].phase, "peak");
        assert_eq!(weeks[9].notes, "Taper — 3 weeks out");
        assert_eq!(weeks[11].notes, "Taper — 1 week out");
        assert_eq!(weeks[12].notes, "Race week");
        assert_eq!((weeks[13].notes.as_str(), weeks[13].week_number), ("Recovery — week 1 post-race", 14));
        assert_eq!(weeks[14].week_start, d(2026, 6, 29) + Duration::days(7 * 14));
        // week 4 is a cutback: 0.8 x the ramp value (4 of 9 ramp steps)
        assert!((weeks[3].target_weekly_km.unwrap_or(0.0) - (65.0 + 16.3165625 * 4.0 / 9.0) * 0.8).abs() < 1e-9);
    }

    #[test]
    fn no_peak_means_no_targets() {
        let goal = GoalRace { date: d(2026, 7, 20), title: None, distance_m: None, source: "profile" };
        let weeks = build_weeks(&goal, d(2026, 6, 29), None, None);
        assert!(weeks.iter().all(|w| w.target_weekly_km.is_none()));
        assert_eq!(weeks.last().map(|w| w.notes.as_str()), Some("Recovery — week 1 post-race"));
    }
}
