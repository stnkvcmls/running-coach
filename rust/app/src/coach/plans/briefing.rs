//! `_build_briefing_trigger_data` (plans.py:967): today's scheduled session, the season phase, the fuelling target of a
//! long run and last night's daily summary, as the trigger text of a briefing.

use sqlx::{Row, SqlitePool, sqlite::SqliteRow};

use crate::coach::context::{self, DailySummary, fixed};
use crate::routes::plan::realign::bind_date;
use crate::routes::plan::training_plan::fuelling_guidance;

type Sql = sqlx::Error;

fn text(r: &SqliteRow, col: &str) -> Result<Option<String>, Sql> {
    r.try_get_unchecked::<Option<String>, _>(col)
}

fn real(r: &SqliteRow, col: &str) -> Result<Option<f64>, Sql> {
    r.try_get_unchecked::<Option<f64>, _>(col)
}

/// The non-empty text of a column (`if plan_day.description:`).
fn present(r: &SqliteRow, col: &str) -> Result<Option<String>, Sql> {
    Ok(text(r, col)?.filter(|s| !s.is_empty()))
}

/// `_build_briefing_trigger_data(db, plan, plan_day, user_id)`; `plan` is the day's `training_plans` row.
pub async fn briefing_trigger_data(
    db: &SqlitePool,
    plan: Option<&SqliteRow>,
    plan_day: &SqliteRow,
    user_id: i64,
) -> Result<String, Sql> {
    let day_date = crate::routes::plan::realign::stored_date(&text(plan_day, "day_date")?.unwrap_or_default())
        .map_err(|e| Sql::Protocol(format!("{e:?}")))?;
    let workout_type = text(plan_day, "workout_type")?.unwrap_or_default();
    let mut parts = vec![
        format!(
            "**Scheduled session for {} ({})**",
            bind_date(day_date),
            text(plan_day, "day_of_week")?.unwrap_or_default()
        ),
        format!("Workout type: {workout_type}"),
    ];
    let distance = real(plan_day, "target_distance_m")?.filter(|d| *d != 0.0);
    if let Some(d) = distance {
        parts.push(format!("Target distance: {} km", fixed(d / 1000.0, 1)));
    }
    if let Some(pace) = present(plan_day, "target_pace_display")? {
        parts.push(format!("Target pace: {pace}"));
    }
    if let Some(v) = present(plan_day, "description")? {
        parts.push(format!("Description: {v}"));
    }
    if let Some(v) = present(plan_day, "notes")? {
        parts.push(format!("Coach notes: {v}"));
    }
    if let Some(v) = present(plan_day, "week_theme")? {
        parts.push(format!("Week theme: {v}"));
    }

    if let Some(plan) = plan {
        let mut phase_line = present(plan, "phase")?.map(|p| format!("Season phase: {p}")).unwrap_or_default();
        if let Some(overview) = present(plan, "overview")? {
            if !phase_line.is_empty() {
                phase_line.push_str(" \u{2014} ");
            }
            phase_line.push_str(&overview);
        }
        if !phase_line.is_empty() {
            parts.push(phase_line);
        }
    }

    // Fuelling guidance for long efforts (the same helper as the plan-day API response).
    let pace = real(plan_day, "target_pace_min_km")?.filter(|p| *p != 0.0);
    if workout_type == "long"
        && let (Some(distance), Some(pace)) = (distance, pace)
    {
        let profile = sqlx::query("SELECT * FROM athlete_profiles WHERE user_id = ? LIMIT 1")
            .bind(user_id)
            .fetch_optional(db)
            .await?;
        let weight = profile.as_ref().map(|p| real(p, "weight_kg")).transpose()?.flatten();
        let duration_sec = (distance / 1000.0) * pace * 60.0;
        let heat_stress = context::recent_heat_stress(db, day_date, user_id).await?;
        if let Some(guidance) = fuelling_guidance(duration_sec, weight, heat_stress) {
            parts.push(format!("Fuelling target: {}", guidance["note"].as_str().unwrap_or_default()));
        }
    }

    // Last night's daily summary: recovery metrics front and center.
    let summary = sqlx::query("SELECT * FROM daily_summaries WHERE user_id = ? AND date = ? LIMIT 1")
        .bind(user_id)
        .bind(bind_date(day_date))
        .fetch_optional(db)
        .await?;
    if let Some(row) = summary {
        parts.push(String::new());
        parts.push(context::format_daily_context(&DailySummary::from_row(&row)?));
    }
    Ok(parts.join("\n"))
}
