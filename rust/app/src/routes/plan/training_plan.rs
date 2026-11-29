//! `GET /training-plan` (`app/routers/plan.py:179`): the latest plan as weeks of days, each day
//! hydrated with its strength routine, long-run fuelling guidance, and the activity that
//! completed it with that activity's adherence score.

use chrono::{Duration, NaiveDate, NaiveDateTime};
use serde_json::{Value, json};

use super::adherence::{self, ActivityLaps};
use super::realign::{bind_date, bind_day_start, stored_date};
use super::{strength, translate, weather};
use crate::error::ApiError;
use crate::fmt::iso_datetime;
use crate::state::AppState;

const RUN_TYPES: [&str; 5] = ["easy", "tempo", "long", "interval", "race"];
/// A run must cover this share of a run day's target distance to count (`_shared.py:20`).
const MATCH_MIN_DISTANCE_RATIO: f64 = 0.5;

/// (id, activity_type, started_at, distance_m, avg_pace_min_km, splits_json).
type ActivityRow = (i64, Option<String>, Option<String>, Option<f64>, Option<f64>, Option<String>);
/// (id, plan_id, day_date, day_of_week, week_number, workout_type, distance, pace, pace text, description, notes, theme, routine).
type FullDayRow = (i64, i64, String, String, i64, String, Option<f64>, Option<f64>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>);
/// (id, generated_at, week_start, plan_weeks, phase, overview).
type PlanRow = (i64, Option<String>, String, Option<i64>, Option<String>, Option<String>);
/// A `training_plan_days` row in the order of the select below.
type DayRow = (i64, String, String, i64, String, Option<f64>, Option<f64>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>);

struct Day {
    id: i64,
    plan_id: i64,
    day_date: NaiveDate,
    day_of_week: String,
    week_number: i64,
    workout_type: String,
    target_distance_m: Option<f64>,
    target_pace_min_km: Option<f64>,
    target_pace_display: Option<String>,
    description: Option<String>,
    notes: Option<String>,
    week_theme: Option<String>,
    routine_id: Option<String>,
}

struct Profile {
    weight_kg: Option<f64>,
    threshold_pace_min_km: Option<f64>,
}

struct DayActivity {
    id: i64,
    activity_type: Option<String>,
    started_at: Option<NaiveDateTime>,
    started_text: Option<String>,
    distance_m: Option<f64>,
    avg_pace_min_km: Option<f64>,
    splits_json: Option<String>,
}

/// `_categorize_activity_type` (`_shared.py:32`).
fn category(activity_type: Option<&str>) -> &'static str {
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

/// `_fulfils_workout_type`.
fn fulfils(workout_type: &str, category: &str) -> bool {
    if RUN_TYPES.contains(&workout_type) {
        category == "run"
    } else if workout_type == "strength" {
        category == "strength"
    } else if workout_type == "cross" {
        matches!(category, "bike" | "swim" | "walk")
    } else {
        false
    }
}

/// `_plan_day_matchable`: rest days and days after today can never have been completed.
fn matchable(day: &Day, today: NaiveDate) -> bool {
    day.workout_type != "rest" && day.day_date <= today
}

/// `_select_plan_day_activity` (`_shared.py:69`): among same-day candidates, the qualifying
/// activity closest to the target distance (ties: the earliest start; then query order).
fn select_activity<'a>(day: &Day, candidates: &'a [DayActivity]) -> Option<&'a DayActivity> {
    let target = if RUN_TYPES.contains(&day.workout_type.as_str()) { day.target_distance_m.filter(|t| *t > 0.0) } else { None };
    let mut best: Option<(&DayActivity, f64, NaiveDateTime)> = None;
    for a in candidates {
        if !fulfils(&day.workout_type, category(a.activity_type.as_deref())) {
            continue;
        }
        if let Some(t) = target
            && a.distance_m.unwrap_or(0.0) < t * MATCH_MIN_DISTANCE_RATIO
        {
            continue;
        }
        let gap = target.map_or(0.0, |t| (a.distance_m.unwrap_or(0.0) - t).abs());
        let started = a.started_at.unwrap_or(NaiveDateTime::MAX);
        let better = best.as_ref().is_none_or(|(_, g, s)| gap < *g || (gap == *g && started < *s));
        if better {
            best = Some((a, gap, started));
        }
    }
    best.map(|(a, _, _)| a)
}

/// `compute_fuelling_guidance` for a long run (`app/nutrition.py:193`), as a response body.
pub fn fuelling_guidance(duration_sec: f64, weight_kg: Option<f64>, heat_stress: bool) -> Option<Value> {
    if duration_sec < 3600.0 {
        return None;
    }
    let hours = duration_sec / 3600.0;
    let carbs_per_hour: i64 = if hours < 1.5 {
        30
    } else if hours < 2.5 {
        60
    } else {
        90
    };
    let weight = weight_kg.filter(|w| *w > 0.0).unwrap_or(70.0);
    let mut fluid = 6.5 * weight;
    if heat_stress {
        fluid *= 1.15;
    }
    let fluid_per_hour = ((fluid / 25.0).round_ties_even() * 25.0) as i64;
    let total_carbs = (carbs_per_hour as f64 * hours).round_ties_even() as i64;
    let total_fluid = ((fluid_per_hour as f64 * hours / 25.0).round_ties_even() * 25.0) as i64;
    let total_min = (duration_sec / 60.0).round_ties_even() as i64;
    let (h, m) = (total_min.div_euclid(60), total_min.rem_euclid(60));
    let shown = if h != 0 && m != 0 {
        format!("{h}h{m:02}m")
    } else if h != 0 {
        format!("{h}h")
    } else {
        format!("{m}m")
    };
    let mut note = format!("~{carbs_per_hour} g carbs/hr and ~{fluid_per_hour} ml fluid/hr over this {shown} effort");
    if heat_stress {
        note.push_str(" — recent heat means extra fluid");
    }
    Some(json!({
        "duration_sec": duration_sec, "carbs_g_per_hour": carbs_per_hour, "fluid_ml_per_hour": fluid_per_hour,
        "total_carbs_g": total_carbs, "total_fluid_ml": total_fluid, "note": note,
    }))
}

async fn day_activities(state: &AppState, user_id: i64, day: NaiveDate) -> Result<Vec<DayActivity>, ApiError> {
    let rows: Vec<ActivityRow> = sqlx::query_as(
        "SELECT id, activity_type, CAST(started_at AS TEXT), distance_m, avg_pace_min_km, splits_json FROM activities \
         WHERE user_id = ? AND started_at >= ? AND started_at < ?",
    )
    .bind(user_id)
    .bind(bind_day_start(day))
    .bind(bind_day_start(day + Duration::days(1)))
    .fetch_all(&state.db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, activity_type, started_text, distance_m, avg_pace_min_km, splits_json)| DayActivity {
            id,
            activity_type,
            started_at: started_text.as_deref().and_then(|t| NaiveDateTime::parse_from_str(t, "%Y-%m-%d %H:%M:%S%.f").ok()),
            started_text,
            distance_m,
            avg_pace_min_km,
            splits_json,
        })
        .collect())
}

/// `adherence_for_activity` (adherence.py:735), as the score only: the Garmin calendar workout of
/// the activity's date when it parses to steps, else the plan day's own translated workout.
async fn adherence_score(
    state: &AppState,
    user_id: i64,
    day: &Day,
    activity: &DayActivity,
    profile: Option<&Profile>,
) -> Result<Option<f64>, ApiError> {
    let laps = ActivityLaps {
        splits_json: activity.splits_json.as_deref(),
        distance_m: activity.distance_m,
        avg_pace_min_km: activity.avg_pace_min_km,
    };
    let fail = || ApiError::Internal("workout steps could not be parsed".into());
    if let Some(date_text) = activity.started_text.as_deref().and_then(|t| t.get(..10)) {
        let events: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT raw_json FROM garmin_calendar_events WHERE user_id = ? AND date = ? AND event_type = 'workout'",
        )
        .bind(user_id)
        .bind(bind_date(stored_date(date_text)?))
        .fetch_all(&state.db)
        .await?;
        for raw in events.into_iter().flatten().filter(|r| !r.is_empty()) {
            let steps = match serde_json::from_str::<Value>(&raw) {
                Ok(doc) => adherence::parse_workout_steps(&doc).map_err(|()| fail())?,
                Err(_) => vec![],
            };
            if !steps.is_empty() {
                return adherence::adherence_score(&laps, &steps).map_err(|()| fail());
            }
        }
    }
    let translated = translate::translate_plan_day(
        &day.workout_type,
        day.target_distance_m,
        day.target_pace_min_km,
        profile.and_then(|p| p.threshold_pace_min_km),
    );
    if let Some(doc) = translated {
        let steps = adherence::parse_workout_steps(&doc).map_err(|()| fail())?;
        if !steps.is_empty() {
            return adherence::adherence_score(&laps, &steps).map_err(|()| fail());
        }
    }
    Ok(None)
}

/// `_match_activity_and_adherence` (plan.py:53): matched activity id, its distance, the score.
async fn matched(
    state: &AppState,
    user_id: i64,
    day: &Day,
    today: NaiveDate,
    profile: Option<&Profile>,
) -> Result<(Option<i64>, Option<f64>, Option<f64>), ApiError> {
    if !matchable(day, today) {
        return Ok((None, None, None));
    }
    let candidates = day_activities(state, user_id, day.day_date).await?;
    let Some(found) = select_activity(day, &candidates) else { return Ok((None, None, None)) };
    let score = if RUN_TYPES.contains(&day.workout_type.as_str()) {
        adherence_score(state, user_id, day, found, profile).await?
    } else {
        None
    };
    Ok((Some(found.id), found.distance_m, score))
}

/// `_day_to_response` (plan.py:98).
async fn day_json(
    state: &AppState,
    user_id: i64,
    day: &Day,
    today: NaiveDate,
    profile: Option<&Profile>,
    heat_stress: bool,
) -> Result<Value, ApiError> {
    let routine = day
        .routine_id
        .as_deref()
        .filter(|r| !r.is_empty())
        .and_then(|r| strength::routine_for_week(r, day.week_number))
        .unwrap_or(Value::Null);
    let mut guidance = Value::Null;
    if day.workout_type == "long"
        && let (Some(dist), Some(pace)) = (day.target_distance_m.filter(|d| *d != 0.0), day.target_pace_min_km.filter(|p| *p != 0.0))
    {
        let duration_sec = (dist / 1000.0) * pace * 60.0;
        guidance = fuelling_guidance(duration_sec, profile.and_then(|p| p.weight_kg), heat_stress).unwrap_or(Value::Null);
    }
    let (activity_id, activity_distance, score) = matched(state, user_id, day, today, profile).await?;
    Ok(json!({
        "id": day.id,
        "plan_id": day.plan_id,
        "day_date": bind_date(day.day_date),
        "day_of_week": day.day_of_week,
        "week_number": day.week_number,
        "workout_type": day.workout_type,
        "target_distance_m": day.target_distance_m,
        "target_pace_min_km": day.target_pace_min_km,
        "target_pace_display": day.target_pace_display,
        "description": day.description,
        "notes": day.notes,
        "week_theme": day.week_theme,
        "routine": routine,
        "fuelling_guidance": guidance,
        "matched_activity_id": activity_id,
        "matched_distance_m": activity_distance,
        "adherence_score": score,
    }))
}

/// `_day_to_response(plan_day, db, profile, recent_heat_stress(db, local_today(), uid))` for one plan day, as the
/// answer of `POST /training-plan/adapt-day` builds it after the update (plan.py:338).
pub async fn day_response(state: &AppState, user_id: i64, day_id: i64, today: NaiveDate) -> Result<Value, ApiError> {
    let row: Option<FullDayRow> =
        sqlx::query_as(
            "SELECT id, plan_id, CAST(day_date AS TEXT), day_of_week, week_number, workout_type, target_distance_m, \
             target_pace_min_km, target_pace_display, description, notes, week_theme, routine_id \
             FROM training_plan_days WHERE id = ?",
        )
        .bind(day_id)
        .fetch_optional(&state.db)
        .await?;
    let Some((id, plan_id, day_date, day_of_week, week_number, workout_type, dist, pace, pace_display, description, notes, week_theme, routine_id)) = row
    else {
        return Err(ApiError::Internal("plan day vanished".into()));
    };
    let day = Day {
        id,
        plan_id,
        day_date: stored_date(&day_date)?,
        day_of_week,
        week_number,
        workout_type,
        target_distance_m: dist,
        target_pace_min_km: pace,
        target_pace_display: pace_display,
        description,
        notes,
        week_theme,
        routine_id,
    };
    let profile: Option<(Option<f64>, Option<f64>)> =
        sqlx::query_as("SELECT weight_kg, threshold_pace_min_km FROM athlete_profiles WHERE user_id = ? LIMIT 1")
            .bind(user_id)
            .fetch_optional(&state.db)
            .await?;
    let profile = profile.map(|(weight_kg, threshold_pace_min_km)| Profile { weight_kg, threshold_pace_min_km });
    let heat_stress = weather::recent_heat_stress(state, today, user_id).await?;
    day_json(state, user_id, &day, today, profile.as_ref(), heat_stress).await
}

/// The `TrainingPlanResponse` for the user's most recent plan, or JSON `null`.
pub async fn latest_plan(state: &AppState, user_id: i64, today: NaiveDate) -> Result<Value, ApiError> {
    let plan: Option<PlanRow> = sqlx::query_as(
        "SELECT id, CAST(generated_at AS TEXT), CAST(week_start AS TEXT), plan_weeks, phase, overview FROM training_plans \
         WHERE user_id = ? ORDER BY generated_at DESC LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(&state.db)
    .await?;
    let Some((plan_id, generated_at, week_start, plan_weeks, phase, overview)) = plan else { return Ok(Value::Null) };

    let profile: Option<(Option<f64>, Option<f64>)> =
        sqlx::query_as("SELECT weight_kg, threshold_pace_min_km FROM athlete_profiles WHERE user_id = ? LIMIT 1")
            .bind(user_id)
            .fetch_optional(&state.db)
            .await?;
    let profile = profile.map(|(weight_kg, threshold_pace_min_km)| Profile { weight_kg, threshold_pace_min_km });
    let heat_stress = weather::recent_heat_stress(state, today, user_id).await?;

    let rows: Vec<DayRow> =
        sqlx::query_as(
            "SELECT id, CAST(day_date AS TEXT), day_of_week, week_number, workout_type, target_distance_m, target_pace_min_km, \
             target_pace_display, description, notes, week_theme, routine_id FROM training_plan_days \
             WHERE plan_id = ? AND user_id = ? ORDER BY day_date ASC",
        )
        .bind(plan_id)
        .bind(user_id)
        .fetch_all(&state.db)
        .await?;
    let mut days = Vec::new();
    for (id, day_date, day_of_week, week_number, workout_type, dist, pace, pace_display, description, notes, week_theme, routine_id) in rows {
        days.push(Day {
            id,
            plan_id,
            day_date: stored_date(&day_date)?,
            day_of_week,
            week_number,
            workout_type,
            target_distance_m: dist,
            target_pace_min_km: pace,
            target_pace_display: pace_display,
            description,
            notes,
            week_theme,
            routine_id,
        });
    }

    let mut week_numbers: Vec<i64> = days.iter().map(|d| d.week_number).collect();
    week_numbers.sort_unstable();
    week_numbers.dedup();
    let mut weeks = Vec::new();
    for week_number in week_numbers {
        let mut in_week: Vec<&Day> = days.iter().filter(|d| d.week_number == week_number).collect();
        in_week.sort_by_key(|d| d.day_date); // stable, like Python's sorted()
        let (first, last) = (in_week[0], in_week[in_week.len() - 1]);
        let mut day_values = Vec::new();
        for day in &in_week {
            day_values.push(day_json(state, user_id, day, today, profile.as_ref(), heat_stress).await?);
        }
        weeks.push(json!({
            "week_number": week_number,
            "week_start": bind_date(first.day_date),
            "week_end": bind_date(last.day_date),
            "theme": first.week_theme,
            "days": day_values,
        }));
    }

    let invalid = |what: &str| ApiError::Internal(format!("training plan has no {what}"));
    Ok(json!({
        "id": plan_id,
        "generated_at": generated_at.as_deref().and_then(iso_datetime).ok_or_else(|| invalid("generated_at"))?,
        "week_start": bind_date(stored_date(&week_start)?),
        "plan_weeks": plan_weeks.ok_or_else(|| invalid("plan_weeks"))?,
        "phase": phase,
        "overview": overview,
        "weeks": weeks,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(workout_type: &str, target: Option<f64>) -> Day {
        Day {
            id: 1,
            plan_id: 1,
            day_date: NaiveDate::from_ymd_opt(2026, 6, 23).unwrap_or_default(),
            day_of_week: "Tuesday".into(),
            week_number: 1,
            workout_type: workout_type.into(),
            target_distance_m: target,
            target_pace_min_km: None,
            target_pace_display: None,
            description: None,
            notes: None,
            week_theme: None,
            routine_id: None,
        }
    }

    fn activity(id: i64, kind: &str, distance: Option<f64>, hour: u32) -> DayActivity {
        let started = NaiveDate::from_ymd_opt(2026, 6, 23).and_then(|d| d.and_hms_opt(hour, 0, 0));
        DayActivity {
            id,
            activity_type: Some(kind.into()),
            started_at: started,
            started_text: None,
            distance_m: distance,
            avg_pace_min_km: None,
            splits_json: None,
        }
    }

    #[test]
    fn categories_follow_the_activity_type() {
        let cats = ["trail_running", "indoor_cycling", "lap_swimming", "hiking", "strength_training", "yoga", ""]
            .map(|t| category(Some(t)));
        assert_eq!(cats, ["run", "bike", "swim", "walk", "strength", "other", "other"]);
        assert_eq!(category(None), "other");
        assert!(fulfils("tempo", "run") && !fulfils("tempo", "bike") && fulfils("cross", "swim") && !fulfils("rest", "run"));
    }

    #[test]
    fn the_run_closest_to_target_wins() {
        let d = day("interval", Some(9000.0));
        let acts = vec![
            activity(1, "running", Some(2000.0), 6),  // below half the target
            activity(2, "running", Some(12000.0), 8), // 3000 off
            activity(3, "running", Some(8000.0), 17), // 1000 off
            activity(4, "cycling", Some(9000.0), 9),  // wrong sport
        ];
        assert_eq!(select_activity(&d, &acts).map(|a| a.id), Some(3));
        let tie = vec![activity(5, "running", Some(8000.0), 17), activity(6, "running", Some(10000.0), 7)];
        assert_eq!(select_activity(&d, &tie).map(|a| a.id), Some(6)); // equal gap: earliest start
        assert!(select_activity(&day("rest", None), &acts).is_none());
        // a cross day ignores distance; no target on a run day takes the earliest run
        assert_eq!(select_activity(&day("cross", Some(1.0)), &acts).map(|a| a.id), Some(4));
        assert_eq!(select_activity(&day("easy", None), &acts).map(|a| a.id), Some(1));
    }

    #[test]
    fn matchable_days_are_past_non_rest() {
        let today = NaiveDate::from_ymd_opt(2026, 6, 23).unwrap_or_default();
        assert!(matchable(&day("easy", None), today));
        assert!(!matchable(&day("rest", None), today));
        assert!(!matchable(&day("easy", None), today - Duration::days(1)));
    }

    #[test]
    fn fuelling_matches_the_nutrition_model() {
        assert!(fuelling_guidance(3599.0, None, false).is_none());
        // 2 h at 70 kg: 60 g/h carbs, 6.5 * 70 = 455 -> 450 ml/h, totals 120 g and 900 ml
        let g = fuelling_guidance(7200.0, None, false).unwrap_or_default();
        assert_eq!((g["carbs_g_per_hour"].as_i64(), g["fluid_ml_per_hour"].as_i64()), (Some(60), Some(450)));
        assert_eq!((g["total_carbs_g"].as_i64(), g["total_fluid_ml"].as_i64()), (Some(120), Some(900)));
        assert_eq!(g["note"], "~60 g carbs/hr and ~450 ml fluid/hr over this 2h effort");
        // heat at 68 kg: 6.5 * 68 * 1.15 = 508.3 -> 500 ml/h; 3 h 7 min -> 90 g/h
        let hot = fuelling_guidance(11220.0, Some(68.0), true).unwrap_or_default();
        assert_eq!(hot["fluid_ml_per_hour"], 500); // 442 * 1.15 = 508.3 -> 500
        assert_eq!(hot["carbs_g_per_hour"], 90);
        assert!(hot["note"].as_str().unwrap_or("").ends_with("3h07m effort — recent heat means extra fluid"));
    }
}
