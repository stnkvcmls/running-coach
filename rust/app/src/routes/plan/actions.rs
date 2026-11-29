//! The state-changing plan routes of `app/routers/plan.py` that call into `app/coach/plans.py`:
//! `POST /training-plan/generate` (:196), `POST /training-plan/days/{day_id}/briefing` (:208),
//! `POST /training-plan/adapt-day` (:266) and `POST /training-plan/realign` (:368). The two generating routes only
//! enqueue an `ai_jobs` row; the job worker runs `generate_training_plan` / `generate_briefing`.

use axum::response::Response;
use chrono::Duration;
use serde_json::json;
use sqlx::Row;

use super::realign::bind_date;
use super::training_plan;
use crate::clock;
use crate::coach::jobs::enqueue_job;
use crate::error::ApiError;
use crate::routes::daily;
use crate::routes::pyval::{
    Ctx, Fail, PyVal, VErr, field, int_error, invalid, json_ok, key, missing, model_body, parse_int_str, v_int, v_literal,
};

/// `AIJobEnqueuedResponse(status="queued", job_id=job_id)`.
fn queued(job_id: i64) -> Response {
    json_ok(&json!({"status": "queued", "job_id": job_id}))
}

/// `POST /training-plan/generate`: no parameters (a body, if any, is ignored).
pub async fn generate_plan(ctx: Ctx) -> Result<Response, Fail> {
    let job_id = enqueue_job(&ctx.state.db, "generate_plan", &json!({}), ctx.user.id).await?;
    Ok(queued(job_id))
}

/// The `day_id` path parameter (second to last segment): `Err` is the pydantic error, `Ok(None)` an int beyond
/// SQLite's range (an `OverflowError` in the original: a bare 500).
fn day_id(ctx: &Ctx) -> Result<Result<Option<i64>, VErr>, Fail> {
    let raw = crate::routes::pyval::decode_path_segment(ctx.uri.path().rsplit('/').nth(1).unwrap_or(""));
    if raw.contains('/') || raw.is_empty() {
        // An encoded slash or an empty segment: `route_like_starlette` (routes/head.rs) has already answered such paths
        // from the original's route table, so this is only a safety net.
        return Err(ApiError::not_found("Not Found").into());
    }
    let at = [key("path"), key("day_id")];
    Ok(parse_int_str(&raw).map(|b| b.to_i64()).map_err(|f| int_error(&f, &at, &raw)))
}

/// `POST /training-plan/days/{day_id}/briefing`.
pub async fn day_briefing(ctx: Ctx) -> Result<Response, Fail> {
    let id = day_id(&ctx)?.map_err(|e| invalid(&[e]))?;
    let id = id.ok_or_else(|| ApiError::Internal("plan day id out of range".into()))?;
    let found: Option<i64> = sqlx::query_scalar("SELECT id FROM training_plan_days WHERE id = ? AND user_id = ? LIMIT 1")
        .bind(id)
        .bind(ctx.user.id)
        .fetch_optional(&ctx.state.db)
        .await?;
    let Some(plan_day_id) = found else { return Err(ApiError::not_found("Plan day not found").into()) };
    let job_id = enqueue_job(&ctx.state.db, "generate_briefing", &json!({"plan_day_id": plan_day_id}), ctx.user.id).await?;
    Ok(queued(job_id))
}

/// `PlanAdaptationRequest`: `plan_day_id: int`, `action: Literal["accept", "dismiss"]`.
fn validate_adaptation(items: &[(String, PyVal)]) -> Result<(Option<i64>, String), Vec<VErr>> {
    let at = [key("body")];
    let mut errors = Vec::new();
    let id = match field(items, "plan_day_id") {
        Some(v) => v_int(v, &[key("body"), key("plan_day_id")]).map_err(|e| errors.push(e)).ok(),
        None => {
            errors.push(missing(&at, "plan_day_id", items));
            None
        }
    };
    let action = match field(items, "action") {
        Some(v) => v_literal(v, &[key("body"), key("action")], &["accept", "dismiss"], "Input should be 'accept' or 'dismiss'", "'accept' or 'dismiss'")
            .map_err(|e| errors.push(e))
            .ok(),
        None => {
            errors.push(missing(&at, "action", items));
            None
        }
    };
    match (id, action) {
        (Some(id), Some(action)) if errors.is_empty() => Ok((id, action)),
        _ => Err(errors),
    }
}

/// `POST /training-plan/adapt-day`: accept or dismiss the readiness-driven suggestion for a plan day.
pub async fn adapt_day(ctx: Ctx) -> Result<Response, Fail> {
    let body = ctx.body()?;
    let items = model_body(&body).map_err(|e| invalid(&e))?;
    let (plan_day_id, action) = validate_adaptation(items).map_err(|e| invalid(&e))?;
    let plan_day_id = plan_day_id.ok_or_else(|| ApiError::Internal("plan day id out of range".into()))?;
    let (db, uid) = (&ctx.state.db, ctx.user.id);

    let row = sqlx::query("SELECT * FROM training_plan_days WHERE id = ? AND user_id = ? LIMIT 1")
        .bind(plan_day_id)
        .bind(uid)
        .fetch_optional(db)
        .await?;
    let Some(row) = row else { return Err(ApiError::not_found("Plan day not found").into()) };
    let day = daily::plan_day_of(&row).map_err(reject)?;

    if action == "dismiss" {
        sqlx::query("INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (?, ?, '1', ?)")
            .bind(uid)
            .bind(format!("plan_adaptation_dismissed:{}", day.id))
            .bind(clock::db_timestamp(clock::utc_now()))
            .execute(db)
            .await?;
        return Ok(json_ok(&json!({"status": "dismissed"})));
    }

    // action == "accept": re-derive the suggestion server-side and apply it
    let tz = ctx.state.settings.timezone.as_str();
    let Some(suggestion) = daily::adaptation_for_day(db, tz, uid, &day).await.map_err(reject)? else {
        return Err(ApiError::Http(axum::http::StatusCode::CONFLICT, "No adaptation suggestion applies to this plan day".into()).into());
    };
    let reason = suggestion["reason"].as_str().unwrap_or_default();
    let old_notes: Option<String> = row.try_get_unchecked("notes")?;
    let notes = match old_notes.filter(|n| !n.is_empty()) {
        Some(n) => format!("{reason}\n{n}"),
        None => reason.to_string(),
    };
    let downgrade = suggestion["direction"] == "downgrade";
    let mut update = String::from("UPDATE training_plan_days SET notes = ?, workout_type = ?, target_distance_m = ?");
    if downgrade {
        update.push_str(", target_pace_min_km = NULL, target_pace_display = NULL");
    }
    update.push_str(" WHERE id = ?");
    sqlx::query(&update)
        .bind(notes)
        .bind(suggestion["suggested_workout_type"].as_str().unwrap_or_default())
        .bind(suggestion["suggested_target_distance_m"].as_f64())
        .bind(day.id)
        .execute(db)
        .await?;
    let today = super::local_today(&ctx.state.settings);
    let answer = training_plan::day_response(&ctx.state, uid, day.id, today).await?;
    Ok(super::pyparse::json_response(&answer))
}

fn reject(r: daily::validate::Reject) -> Fail {
    match r {
        daily::validate::Reject::Api(e) => Fail::Api(e),
        daily::validate::Reject::Resp(resp) => Fail::Reply(resp),
    }
}

/// `PlanRealignmentRequest`: `action: Literal["regenerate", "dismiss"]`.
fn validate_realignment(items: &[(String, PyVal)]) -> Result<String, Vec<VErr>> {
    match field(items, "action") {
        Some(v) => v_literal(
            v,
            &[key("body"), key("action")],
            &["regenerate", "dismiss"],
            "Input should be 'regenerate' or 'dismiss'",
            "'regenerate' or 'dismiss'",
        )
        .map_err(|e| vec![e]),
        None => Err(vec![missing(&[key("body")], "action", items)]),
    }
}

/// `POST /training-plan/realign`: snooze the banner for a week, or clear the snooze and enqueue a regeneration.
pub async fn realign(ctx: Ctx) -> Result<Response, Fail> {
    let body = ctx.body()?;
    let items = model_body(&body).map_err(|e| invalid(&e))?;
    let action = validate_realignment(items).map_err(|e| invalid(&e))?;
    let (db, uid) = (&ctx.state.db, ctx.user.id);

    let existing: Option<(i64, Option<String>)> = sqlx::query_as(
        "SELECT id, value FROM sync_status WHERE user_id = ? AND key = 'plan_realignment_dismissed_until' LIMIT 1",
    )
    .bind(uid)
    .fetch_optional(db)
    .await?;
    if action == "dismiss" {
        let until = bind_date(super::local_today(&ctx.state.settings) + Duration::days(7));
        let now = clock::db_timestamp(clock::utc_now());
        match existing {
            // SQLAlchemy only writes (and bumps `updated_at`) when the value really changed.
            Some((id, value)) => {
                if value.as_deref() != Some(until.as_str()) {
                    sqlx::query("UPDATE sync_status SET value = ?, updated_at = ? WHERE id = ?")
                        .bind(&until)
                        .bind(&now)
                        .bind(id)
                        .execute(db)
                        .await?;
                }
            }
            None => {
                sqlx::query(
                    "INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (?, 'plan_realignment_dismissed_until', ?, ?)",
                )
                .bind(uid)
                .bind(&until)
                .bind(&now)
                .execute(db)
                .await?;
            }
        }
        return Ok(json_ok(&json!({"status": "dismissed", "until": until})));
    }

    // regenerate: clear any snooze, enqueue and hand back the job id for polling
    if let Some((id, _)) = existing {
        sqlx::query("DELETE FROM sync_status WHERE id = ?").bind(id).execute(db).await?;
    }
    let job_id = enqueue_job(db, "generate_plan", &json!({}), uid).await?;
    Ok(queued(job_id))
}


#[cfg(test)]
mod tests {
    use super::*;

    fn body(text: &str) -> Vec<(String, PyVal)> {
        match crate::routes::pyval::parse(text) {
            Ok((PyVal::Dict(items), _)) => items,
            other => panic!("{other:?}"),
        }
    }

    fn kinds(errors: Result<impl std::fmt::Debug, Vec<VErr>>) -> Vec<&'static str> {
        errors.err().unwrap_or_default().iter().map(|e| e.typ).collect()
    }

    #[test]
    fn adaptation_body_follows_pydantic() {
        assert_eq!(validate_adaptation(&body(r#"{"plan_day_id": 3, "action": "accept"}"#)).ok(), Some((Some(3), "accept".to_string())));
        assert_eq!(validate_adaptation(&body(r#"{"plan_day_id": "3", "action": "dismiss"}"#)).ok(), Some((Some(3), "dismiss".to_string())));
        assert_eq!(kinds(validate_adaptation(&body("{}"))), ["missing", "missing"]);
        assert_eq!(kinds(validate_adaptation(&body(r#"{"plan_day_id": "x", "action": "go"}"#))), ["int_parsing", "literal_error"]);
        assert_eq!(kinds(validate_adaptation(&body(r#"{"plan_day_id": 1.5, "action": 3}"#))), ["int_from_float", "literal_error"]);
        assert_eq!(validate_adaptation(&body(r#"{"plan_day_id": 99999999999999999999, "action": "accept"}"#)).ok(), Some((None, "accept".to_string())));
    }

    #[test]
    fn realignment_body_follows_pydantic() {
        assert_eq!(validate_realignment(&body(r#"{"action": "regenerate"}"#)).ok().as_deref(), Some("regenerate"));
        assert_eq!(kinds(validate_realignment(&body(r#"{"action": "accept"}"#))), ["literal_error"]);
        assert_eq!(kinds(validate_realignment(&body(r#"{}"#))), ["missing"]);
    }
}
