//! Plan-day lookup, the plan-day/activity match and the readiness-driven adaptation suggestion
//! Today shows (`app/plan_days.py`, `app/routers/_shared.py:60`, `app/plan_adaptation.py`).

use chrono::NaiveDate;
use serde_json::{Value, json};
use sqlx::SqlitePool;

use super::data::{Act, date_str, f, i, parse_date_col, s};
use super::load::{Readiness, Taps};
use super::validate::{Reject, internal};

pub struct PlanDay {
    pub id: i64,
    pub day_date: NaiveDate,
    pub workout_type: String,
    pub target_distance_m: Option<f64>,
}

/// `get_active_plan_day`: the day from the most recently generated plan covering `day`.
pub async fn active_plan_day(db: &SqlitePool, user_id: i64, day: NaiveDate) -> Result<Option<PlanDay>, Reject> {
    let row = sqlx::query(
        "SELECT d.* FROM training_plan_days d JOIN training_plans p ON p.id = d.plan_id \
         WHERE p.user_id = ? AND d.user_id = ? AND d.day_date = ? \
         ORDER BY p.generated_at DESC, p.id DESC, d.id DESC LIMIT 1",
    )
    .bind(user_id)
    .bind(user_id)
    .bind(date_str(day))
    .fetch_optional(db)
    .await?;
    row.map(|r| {
        Ok(PlanDay {
            id: i(&r, "id").unwrap_or(0),
            day_date: s(&r, "day_date").as_deref().and_then(parse_date_col).ok_or_else(|| internal("bad day_date"))?,
            workout_type: s(&r, "workout_type").unwrap_or_default(),
            target_distance_m: f(&r, "target_distance_m"),
        })
    })
    .transpose()
}

const RUN_TYPES: [&str; 5] = ["easy", "tempo", "long", "interval", "race"];
const MIN_DISTANCE_RATIO: f64 = 0.5;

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

/// `_select_plan_day_activity`: the activity (among the day's) that completed the plan day.
pub fn select_plan_day_activity<'a>(plan_day: &PlanDay, candidates: &'a [Act], today: NaiveDate) -> Option<&'a Act> {
    if plan_day.workout_type == "rest" || plan_day.day_date > today {
        return None;
    }
    let mut eligible: Vec<&Act> = candidates
        .iter()
        .filter(|a| fulfils(&plan_day.workout_type, super::data::categorize(a.activity_type.as_deref())))
        .collect();
    let target = if RUN_TYPES.contains(&plan_day.workout_type.as_str()) {
        plan_day.target_distance_m.filter(|t| *t > 0.0)
    } else {
        None
    };
    if let Some(t) = target {
        let min_distance = t * MIN_DISTANCE_RATIO;
        eligible.retain(|a| a.distance_m.unwrap_or(0.0) >= min_distance);
    }
    // min(eligible, key=(gap, started_at or datetime.max)): the first of equal keys wins.
    let rank = |a: &Act| -> (f64, bool, String) {
        let gap = target.map_or(0.0, |t| (a.distance_m.unwrap_or(0.0) - t).abs());
        (gap, a.started_at.is_none(), a.started_at.clone().unwrap_or_default())
    };
    let mut best: Option<&Act> = None;
    for a in eligible {
        if best.is_none_or(|b| rank(a).partial_cmp(&rank(b)) == Some(std::cmp::Ordering::Less)) {
            best = Some(a);
        }
    }
    best
}

/// The latest active soreness niggle's tag (`get_active_niggle`).
pub async fn active_niggle_tag(db: &SqlitePool, user_id: i64) -> Result<Option<String>, Reject> {
    let row = sqlx::query(
        "SELECT * FROM coach_memories WHERE user_id = ? AND category = 'niggle' AND active IS 1 \
         ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|r| s(&r, "tag").unwrap_or_default()))
}

fn checkin_feels_bad(c: Option<&Taps>) -> bool {
    c.is_some_and(|c| c.soreness.is_some_and(|v| v <= 2) || c.energy.is_some_and(|v| v <= 2) || c.mood.is_some_and(|v| v <= 2))
}

/// `PlanAdaptationSuggestion`, in the schema's field order.
#[allow(clippy::too_many_arguments)]
fn suggestion(
    plan: &PlanDay,
    direction: &str,
    suggested_type: &str,
    suggested_distance: Option<i64>,
    reason: String,
    score: i64,
    trigger: &str,
) -> Value {
    json!({
        "plan_day_id": plan.id,
        "direction": direction,
        "current_workout_type": plan.workout_type,
        "suggested_workout_type": suggested_type,
        "current_target_distance_m": plan.target_distance_m,
        "suggested_target_distance_m": suggested_distance.map(|d| d as f64),
        "reason": reason,
        "readiness_score": score,
        "trigger": trigger,
    })
}

/// `suggest_adaptation` (`app/plan_adaptation.py:73`).
pub fn suggest_adaptation(
    plan: Option<&PlanDay>,
    readiness: Option<&Readiness>,
    checkin: Option<&Taps>,
    injury_risk: Option<&str>,
    niggle_tag: Option<&str>,
) -> Option<Value> {
    let (plan, ready) = (plan?, readiness?);
    let risk_high = injury_risk == Some("high");
    let wtype = plan.workout_type.as_str();
    let target = plan.target_distance_m.filter(|t| *t != 0.0);
    let cut = || target.map(|t| (t * 0.6).round_ties_even() as i64);

    if matches!(wtype, "tempo" | "interval" | "long") {
        if ready.score <= 30 {
            return Some(suggestion(
                plan,
                "downgrade",
                "rest",
                None,
                format!(
                    "Readiness is Low today ({}/100) \u{2014} consider resting instead of today's {wtype} session.",
                    ready.score
                ),
                ready.score,
                "readiness",
            ));
        }
        if risk_high || niggle_tag.is_some() {
            let mut causes = Vec::new();
            if risk_high {
                causes.push("your training-load risk is elevated (ACWR/ramp-rate)".to_string());
            }
            if let Some(tag) = niggle_tag {
                causes.push(format!("you've been noting soreness ({tag})"));
            }
            return Some(suggestion(
                plan,
                "downgrade",
                "easy",
                cut(),
                format!(
                    "Load caution: {} \u{2014} consider swapping today's {wtype} for an easy effort to protect against injury, even though readiness looks {}.",
                    causes.join(" and "),
                    ready.label.to_lowercase()
                ),
                ready.score,
                "risk",
            ));
        }
        if ready.score > 50 && checkin_feels_bad(checkin) {
            return Some(suggestion(
                plan,
                "downgrade",
                "easy",
                cut(),
                format!(
                    "Your check-in says you're not feeling it today \u{2014} consider swapping today's {wtype} for an easy effort."
                ),
                ready.score,
                "checkin",
            ));
        }
        if ready.score <= 50 {
            return Some(suggestion(
                plan,
                "downgrade",
                "easy",
                cut(),
                format!(
                    "Readiness is Fair today ({}/100) \u{2014} consider swapping today's {wtype} for an easy effort.",
                    ready.score
                ),
                ready.score,
                "readiness",
            ));
        }
        return None;
    }

    if wtype == "easy" && ready.score >= 86 && !risk_high {
        let suggested = target.map(|t| (t * 1.15).min(t + 2000.0).round_ties_even() as i64);
        return Some(suggestion(
            plan,
            "upgrade",
            "easy",
            suggested,
            format!(
                "Readiness is Excellent today ({}/100) \u{2014} you're primed. Feel free to add a few strides or extend today's easy run.",
                ready.score
            ),
            ready.score,
            "readiness",
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(wtype: &str, target: Option<f64>) -> PlanDay {
        PlanDay {
            id: 2,
            day_date: NaiveDate::from_ymd_opt(2026, 6, 23).unwrap_or_default(),
            workout_type: wtype.to_string(),
            target_distance_m: target,
        }
    }

    fn act(id: i64, kind: &str, dist: f64, started: &str) -> Act {
        let mut a = Act::from_row_default(id);
        a.activity_type = Some(kind.to_string());
        a.distance_m = Some(dist);
        a.started_at = Some(started.to_string());
        a
    }

    #[test]
    fn closest_run_to_target_wins_and_short_runs_do_not_count() {
        let p = plan("interval", Some(9000.0));
        let acts = [
            act(1, "running", 2000.0, "2026-06-23 07:00:00.000000"),
            act(2, "running", 9500.0, "2026-06-23 18:00:00.000000"),
            act(3, "running", 9100.0, "2026-06-23 12:00:00.000000"),
            act(4, "cycling", 9000.0, "2026-06-23 08:00:00.000000"),
        ];
        let today = NaiveDate::from_ymd_opt(2026, 6, 23).unwrap_or_default();
        assert_eq!(select_plan_day_activity(&p, &acts, today).map(|a| a.id), Some(3));
        let future = NaiveDate::from_ymd_opt(2026, 6, 22).unwrap_or_default();
        assert!(select_plan_day_activity(&p, &acts, future).is_none());
        assert!(select_plan_day_activity(&plan("rest", None), &acts, today).is_none());
    }
}
