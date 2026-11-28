//! The athlete context a plan generation sends (plans.py:251-589): plan adherence, race periodization directives,
//! recent weekly volume, upcoming races, the season skeleton, next to the profile / threshold / load / readiness blocks
//! `coach/context.rs` already formats.

use chrono::{Datelike, Duration, NaiveDate};
use sqlx::{Row, SqlitePool, sqlite::SqliteRow};

use crate::coach::context::{self, DailySummary, fixed};
use crate::routes::plan::realign::{bind_date, bind_day_start, stored_date};
use crate::routes::plan::season;

type Sql = sqlx::Error;

fn text(r: &SqliteRow, col: &str) -> Result<Option<String>, Sql> {
    r.try_get_unchecked::<Option<String>, _>(col)
}

fn real(r: &SqliteRow, col: &str) -> Result<Option<f64>, Sql> {
    r.try_get_unchecked::<Option<f64>, _>(col)
}

fn date_of(text: &str) -> Result<NaiveDate, Sql> {
    stored_date(text).map_err(|e| Sql::Protocol(format!("{e:?}")))
}

/// Python truthiness of an optional string column.
fn non_empty(v: &Option<String>) -> Option<&str> {
    v.as_deref().filter(|s| !s.is_empty())
}

/// `_next_monday(ref)` (plans.py:586): the Monday on or after `ref`, a week on when `ref` is a Monday.
pub fn next_monday(reference: NaiveDate) -> NaiveDate {
    let ahead = (7 - i64::from(reference.weekday().num_days_from_monday())) % 7;
    reference + Duration::days(if ahead != 0 { ahead } else { 7 })
}

/// `_build_plan_adherence_context(db, reference_date, user_id)` (plans.py:251).
pub async fn plan_adherence_context(
    db: &SqlitePool,
    reference_date: NaiveDate,
    user_id: i64,
) -> Result<Option<String>, Sql> {
    // `SELECT *` like the ORM, so ties on `generated_at` resolve through the same query plan.
    let plan = sqlx::query("SELECT * FROM training_plans WHERE user_id = ? ORDER BY generated_at DESC LIMIT 1")
        .bind(user_id)
        .fetch_optional(db)
        .await?;
    let Some(plan) = plan else { return Ok(None) };
    let plan_id: i64 = plan.try_get_unchecked("id")?;
    let past_days = sqlx::query(
        "SELECT * FROM training_plan_days WHERE plan_id = ? AND day_date < ? AND workout_type != 'rest' \
         ORDER BY day_date ASC",
    )
    .bind(plan_id)
    .bind(bind_date(reference_date))
    .fetch_all(db)
    .await?;
    if past_days.is_empty() {
        return Ok(None);
    }
    let (mut completed, mut missed) = (0usize, 0usize);
    let mut rows = Vec::new();
    for day in &past_days {
        let day_date = date_of(&text(day, "day_date")?.unwrap_or_default())?;
        let workout_type = text(day, "workout_type")?.unwrap_or_default();
        let target = real(day, "target_distance_m")?.filter(|t| *t != 0.0);
        let activity = sqlx::query(
            "SELECT * FROM activities WHERE user_id = ? AND started_at >= ? AND started_at < ? LIMIT 1",
        )
        .bind(user_id)
        .bind(bind_day_start(day_date))
        .bind(bind_day_start(day_date + Duration::days(1)))
        .fetch_optional(db)
        .await?;
        let day_text = bind_date(day_date);
        match activity {
            Some(activity) => {
                completed += 1;
                let mut note = String::new();
                if let (Some(planned), Some(done)) = (target, real(&activity, "distance_m")?.filter(|d| *d != 0.0)) {
                    let pct = (done / planned) * 100.0;
                    note = format!(" ({}% of planned {} km)", fixed(pct, 0), fixed(planned / 1000.0, 1));
                }
                rows.push(format!("- {day_text} [{workout_type}] COMPLETED{note}"));
            }
            None => {
                missed += 1;
                let note = target.map(|t| format!(" (planned {} km)", fixed(t / 1000.0, 1))).unwrap_or_default();
                rows.push(format!("- {day_text} [{workout_type}] MISSED{note}"));
            }
        }
    }
    let total = completed + missed;
    if total == 0 {
        return Ok(None);
    }
    let rate = (completed as f64 / total as f64) * 100.0;
    let mut lines = vec![
        format!("## Current Plan Adherence ({total} scheduled sessions)"),
        format!("Completed: {completed}/{total} ({}%)", fixed(rate, 0)),
    ];
    lines.extend(rows);
    Ok(Some(lines.join("\n")))
}

// ---- race periodization (plans.py:330-467) -----------------------------------------------------

/// `_race_distance_category` (plans.py:366): `marathon >= 30 km`, `half >= 18 km`, `10k >= 8 km`, else `short`.
pub fn race_distance_category(distance_m: Option<f64>) -> &'static str {
    match distance_m.filter(|d| *d != 0.0) {
        None => "short",
        Some(d) if d >= 30000.0 => "marathon",
        Some(d) if d >= 18000.0 => "half",
        Some(d) if d >= 8000.0 => "10k",
        Some(_) => "short",
    }
}

fn taper_weeks(category: &str) -> i64 {
    match category {
        "marathon" => 3,
        "half" => 2,
        _ => 1,
    }
}

fn recovery_weeks(category: &str) -> i64 {
    match category {
        "marathon" | "half" => 2,
        _ => 1,
    }
}

const RACE_WEEK_GUIDANCE: &str = "cap weekly volume at ~40-50% of a normal build week; only easy shakeout runs plus short race-pace strides; no hard efforts within 4 days of race day";

fn taper_guidance(weeks_before: i64) -> &'static str {
    match weeks_before {
        2 => "target ~80-85% of peak weekly volume, begin trimming the long run, keep one quality session but shorten it",
        3 => "target ~85-90% of peak weekly volume, start easing off big long runs while keeping intensity",
        _ => "final taper week \u{2014} target ~65-75% of peak weekly volume, cut the long run to ~50-60% of its peak length, one short race-pace tune-up early in the week, nothing hard in the final 4 days",
    }
}

fn recovery_guidance(weeks_since: i64) -> &'static str {
    match weeks_since {
        2 => "~55-70% of the pre-race weekly volume, still easy/moderate only, no quality sessions until this week is complete",
        _ => "days 1-3 rest or easy cross-training only; days 4-7 easy running at ~30-40% of the pre-race weekly volume; no quality sessions",
    }
}

/// A tracked race (`GarminCalendarEvent` with `event_type == "race"`).
pub struct Race {
    pub date: NaiveDate,
    pub title: Option<String>,
    pub distance_m: Option<f64>,
    pub distance_label: Option<String>,
    pub priority: Option<String>,
}

impl Race {
    fn from_row(r: &SqliteRow) -> Result<Self, Sql> {
        Ok(Self {
            date: date_of(&text(r, "date")?.unwrap_or_default())?,
            title: text(r, "title")?,
            distance_m: real(r, "distance_m")?,
            distance_label: text(r, "distance_label")?,
            priority: text(r, "priority")?,
        })
    }

    fn name(&self) -> &str {
        non_empty(&self.title).unwrap_or("race")
    }
}

/// `ceil(days / 7)` for positive `days`: `-(-days // 7)`.
fn ceil_weeks(days: i64) -> i64 {
    -((-days).div_euclid(7))
}

/// `_build_race_periodization_context(db, week_start, plan_weeks, user_id)` (plans.py:382).
pub async fn race_periodization_context(
    db: &SqlitePool,
    week_start: NaiveDate,
    plan_weeks: i64,
    user_id: i64,
) -> Result<Option<String>, Sql> {
    let window_start = week_start - Duration::days(21);
    let window_end = week_start + Duration::days(7 * plan_weeks + 21);
    let rows = sqlx::query(
        "SELECT * FROM garmin_calendar_events WHERE user_id = ? AND event_type = 'race' AND date >= ? AND date <= ? \
         ORDER BY date ASC",
    )
    .bind(user_id)
    .bind(bind_date(window_start))
    .bind(bind_date(window_end))
    .fetch_all(db)
    .await?;
    let races = rows.iter().map(Race::from_row).collect::<Result<Vec<_>, _>>()?;
    if races.is_empty() {
        return Ok(None);
    }
    let mut lines = Vec::new();
    for week_idx in 0..plan_weeks {
        let w_start = week_start + Duration::days(7 * week_idx);
        let w_end = w_start + Duration::days(6);
        let span = format!("{}\u{2013}{}", bind_date(w_start), bind_date(w_end));
        let number = week_idx + 1;

        if let Some(race) = races.iter().find(|r| w_start <= r.date && r.date <= w_end) {
            let priority = non_empty(&race.priority).map(|p| format!(" (Priority {p})")).unwrap_or_default();
            lines.push(format!(
                "- Week {number} ({span}): RACE WEEK \u{2014} {}{priority} on {}. {RACE_WEEK_GUIDANCE}.",
                race.name(),
                bind_date(race.date)
            ));
            continue;
        }

        // Recovery takes priority over taper (safety first) when both could apply.
        let mut recovery: Option<(&Race, i64)> = None;
        for r in &races {
            if r.date >= w_start {
                continue;
            }
            let since = ceil_weeks((w_start - r.date).num_days());
            if (1..=recovery_weeks(race_distance_category(r.distance_m))).contains(&since)
                && recovery.is_none_or(|(_, best)| since < best)
            {
                recovery = Some((r, since));
            }
        }
        if let Some((r, since)) = recovery {
            lines.push(format!(
                "- Week {number} ({span}): RECOVERY (week {since} post-race) \u{2014} after {} on {}. {}.",
                r.name(),
                bind_date(r.date),
                recovery_guidance(since)
            ));
            continue;
        }

        let mut taper: Option<(&Race, i64)> = None;
        for r in &races {
            if r.date <= w_end {
                continue;
            }
            let before = ceil_weeks((r.date - w_end).num_days());
            if (1..=taper_weeks(race_distance_category(r.distance_m))).contains(&before)
                && taper.is_none_or(|(_, best)| before < best)
            {
                taper = Some((r, before));
            }
        }
        if let Some((r, before)) = taper {
            let plural = if before != 1 { "s" } else { "" };
            lines.push(format!(
                "- Week {number} ({span}): TAPER ({before} week{plural} out) \u{2014} {} on {}. {}.",
                r.name(),
                bind_date(r.date),
                taper_guidance(before)
            ));
        }
    }
    if lines.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!(
        "## Race Periodization Directives (mandatory \u{2014} override default progression for these weeks)\n{}",
        lines.join("\n")
    )))
}

// ---- the whole context (plans.py:470) ------------------------------------------------------------

/// `_build_plan_context(db, reference_date, user_id, week_start, plan_weeks)`.
pub async fn plan_context(
    db: &SqlitePool,
    reference_date: NaiveDate,
    user_id: i64,
    week_start: Option<NaiveDate>,
    plan_weeks: i64,
) -> Result<String, Sql> {
    let mut sections = vec![format!("Today's date: {}", bind_date(reference_date))];

    let profile = context::load_profile(db, user_id).await?;
    if let Some(p) = &profile {
        let ctx = context::format_athlete_profile_context(p, Some(reference_date))?;
        if !ctx.is_empty() {
            sections.push(ctx);
        }
    }

    let thresholds = context::threshold_context(db, profile.as_ref(), user_id).await?;
    if !thresholds.is_empty() {
        sections.push(thresholds);
    }

    let load_point = context::current_load(db, reference_date, user_id).await?;
    let load_ctx = context::format_training_load_context(load_point.as_ref());
    if !load_ctx.is_empty() {
        sections.push(load_ctx);
    }

    let today_row = sqlx::query("SELECT * FROM daily_summaries WHERE user_id = ? AND date = ? LIMIT 1")
        .bind(user_id)
        .bind(bind_date(reference_date))
        .fetch_optional(db)
        .await?;
    let today_summary = today_row.as_ref().map(DailySummary::from_row).transpose()?;
    let rhr_rows = sqlx::query(
        "SELECT resting_hr FROM daily_summaries WHERE user_id = ? AND date >= ? AND date < ? AND resting_hr IS NOT NULL",
    )
    .bind(user_id)
    .bind(bind_date(reference_date - Duration::days(7)))
    .bind(bind_date(reference_date))
    .fetch_all(db)
    .await?;
    let mut recent_rhr = Vec::new();
    for r in &rhr_rows {
        if let Some(v) = r.try_get_unchecked::<Option<i64>, _>("resting_hr")? {
            recent_rhr.push(v);
        }
    }
    let readiness = context::compute_readiness(today_summary.as_ref(), load_point.as_ref(), &recent_rhr, None);
    let readiness_ctx = context::format_readiness_context(readiness.as_ref());
    if !readiness_ctx.is_empty() {
        sections.push(readiness_ctx);
    }

    // Weekly volume, last 8 weeks
    let mut weeks = Vec::new();
    for w in 0..8i64 {
        let vol_start = reference_date - Duration::days(i64::from(reference_date.weekday().num_days_from_monday()) + 7 * w);
        let vol_end = vol_start + Duration::days(7);
        let row = sqlx::query(
            "SELECT count(id) AS n, sum(distance_m) AS dist FROM activities \
             WHERE user_id = ? AND started_at >= ? AND started_at < ? LIMIT 1",
        )
        .bind(user_id)
        .bind(bind_day_start(vol_start))
        .bind(bind_day_start(vol_end))
        .fetch_one(db)
        .await?;
        let count = row.try_get_unchecked::<Option<i64>, _>("n")?.unwrap_or(0);
        let dist = real(&row, "dist")?.unwrap_or(0.0);
        if count > 0 {
            weeks.push(format!("- Week of {}: {count} runs, {} km", bind_date(vol_start), fixed(dist / 1000.0, 1)));
        }
    }
    if !weeks.is_empty() {
        sections.push(format!("## Recent Weekly Volume\n{}", weeks.join("\n")));
    }

    if let Some(adherence) = plan_adherence_context(db, reference_date, user_id).await? {
        sections.push(adherence);
    }

    // Upcoming races
    let upcoming = sqlx::query(
        "SELECT * FROM garmin_calendar_events WHERE user_id = ? AND event_type = 'race' AND date >= ? ORDER BY date ASC",
    )
    .bind(user_id)
    .bind(bind_date(reference_date))
    .fetch_all(db)
    .await?;
    if !upcoming.is_empty() {
        let mut race_lines = Vec::new();
        for r in &upcoming {
            let race = Race::from_row(r)?;
            let priority = non_empty(&race.priority).map(|p| format!(" [Priority {p}]")).unwrap_or_default();
            race_lines.push(format!(
                "- {} ({}) on {} ({} days away){priority}",
                race.title.as_deref().unwrap_or("None"),
                non_empty(&race.distance_label).unwrap_or("?"),
                bind_date(race.date),
                (race.date - reference_date).num_days()
            ));
        }
        sections.push(format!("## Upcoming Races\n{}", race_lines.join("\n")));
    }

    let resolved_week_start = week_start.unwrap_or_else(|| next_monday(reference_date));
    if let Some(periodization) = race_periodization_context(db, resolved_week_start, plan_weeks, user_id).await? {
        sections.push(periodization);
    }

    // Season-long periodization skeleton (deterministic, no AI call)
    let season_ctx = season::season_plan_context(db, user_id, resolved_week_start, plan_weeks, reference_date)
        .await
        .map_err(|e| Sql::Protocol(format!("{e:?}")))?;
    if let Some(season_ctx) = season_ctx {
        sections.push(season_ctx);
    }
    Ok(sections.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap_or_default()
    }

    #[test]
    fn next_monday_goes_a_week_on_from_a_monday() {
        assert_eq!(next_monday(d(2026, 6, 23)), d(2026, 6, 29)); // Tuesday
        assert_eq!(next_monday(d(2026, 6, 29)), d(2026, 7, 6)); // Monday
        assert_eq!(next_monday(d(2026, 6, 28)), d(2026, 6, 29)); // Sunday
    }

    #[test]
    fn race_categories() {
        let cats = [None, Some(0.0), Some(5000.0), Some(8000.0), Some(17999.0), Some(18000.0), Some(29999.0), Some(30000.0)]
            .map(race_distance_category);
        assert_eq!(cats, ["short", "short", "short", "10k", "10k", "half", "half", "marathon"]);
        assert_eq!([3, 2, 1, 1].map(|n| n), [taper_weeks("marathon"), taper_weeks("half"), taper_weeks("10k"), taper_weeks("short")]);
        assert_eq!([2, 2, 1, 1], [recovery_weeks("marathon"), recovery_weeks("half"), recovery_weeks("10k"), recovery_weeks("short")]);
    }

    #[test]
    fn ceil_division_of_days() {
        assert_eq!([1, 6, 7, 8, 14, 15].map(ceil_weeks), [1, 1, 1, 2, 2, 3]);
    }
}
