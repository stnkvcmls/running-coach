//! Today, check-ins, daily summaries, insights and job reads (`app/routers/daily.py`).
//!
//! Ported: GET /today, POST /daily-checkin, GET /daily-summaries, GET /daily-summaries/{id},
//! GET /insights, GET /jobs/{id}, POST /jobs/{id}/retry, and the 400 of POST /sync/{type}.
//! Left to the original: POST /sync/{activities,daily,calendar} (they start Garmin syncs).

use axum::Json;
use axum::extract::{Request, State};
use axum::http::Uri;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use chrono::{Datelike, Duration, NaiveDate};
use serde_json::{Value, json};

use super::or_original;
use crate::clock;
use crate::error::ApiError;
use crate::state::AppState;
use crate::user::CurrentUser;

pub(super) mod data;
pub(crate) mod load;
pub(crate) mod plan;
pub(super) mod pyval;
pub(crate) mod validate;

use data::{Act, categorize, checkin_value, date_str, event_value, f, i, insight_value, km1, midnight, parse_date_col, py_sum, s, summary_value};
use load::{Taps, Wellness};
use validate::{
    BodyOutcome, Int, Reject, add_days, int_param, local_today, parse_checkin_body, parse_query,
    percent_decode, py_strip, query_last, strptime_ymd, unprocessable,
};


pub fn routes() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/api/v1/today", or_original(get(today)))
        .route("/api/v1/daily-checkin", or_original(post(post_checkin)))
        .route("/api/v1/daily-summaries", or_original(get(daily_summaries)))
        .route("/api/v1/daily-summaries/{summary_id}", or_original(get(daily_detail)))
        .route("/api/v1/insights", or_original(get(insights)))
        .route("/api/v1/jobs/{job_id}", or_original(get(get_job)))
        .route("/api/v1/jobs/{job_id}/retry", or_original(post(retry_job)))
        .route("/api/v1/sync/{sync_type}", or_original(post(trigger_sync)))
}

/// `_parse_date` (`app/routers/_shared.py:27`): an unparseable value means today.
fn parse_date_param(raw: Option<&str>, today: NaiveDate) -> NaiveDate {
    match raw.filter(|r| !r.is_empty()) {
        None => today,
        Some(r) => strptime_ymd(r).unwrap_or(today),
    }
}

/// The last path segment, decoded the way Starlette matches it; `None` when it would contain `/`.
fn path_segment(uri: &Uri) -> Option<String> {
    let seg = percent_decode(uri.path().rsplit('/').next().unwrap_or(""), false);
    (!seg.contains('/')).then_some(seg)
}

/// The segment before a trailing action (`/jobs/{id}/retry`).
fn path_segment_before_last(uri: &Uri) -> Option<String> {
    let mut parts = uri.path().rsplit('/');
    parts.next();
    let seg = percent_decode(parts.next().unwrap_or(""), false);
    (!seg.contains('/')).then_some(seg)
}

fn weekday0(d: NaiveDate) -> i64 {
    i64::from(d.weekday().num_days_from_monday())
}

// ---- GET /today --------------------------------------------------------------------------------

async fn today(State(state): State<AppState>, user: CurrentUser, uri: Uri) -> Result<Json<Value>, Reject> {
    let db = &state.db;
    let tz = state.settings.timezone.as_str();
    let uid = user.id;
    let today = local_today(tz);
    let pairs = parse_query(uri.query());
    let selected = parse_date_param(query_last(&pairs, "date"), today);

    let day_end = add_days(selected, 1)?;
    let activity_rows = sqlx::query(
        "SELECT * FROM activities WHERE user_id = ? AND started_at >= ? AND started_at < ? ORDER BY started_at DESC",
    )
    .bind(uid)
    .bind(midnight(selected))
    .bind(midnight(day_end))
    .fetch_all(db)
    .await?;
    let mut activities: Vec<Act> = activity_rows.iter().map(Act::from_row).collect();

    let summary_row = sqlx::query("SELECT * FROM daily_summaries WHERE user_id = ? AND date = ? LIMIT 1")
        .bind(uid)
        .bind(date_str(selected))
        .fetch_optional(db)
        .await?;

    // Weekly mileage: the last 8 weeks, by activity category.
    let week_start_base = today - Duration::days(weekday0(today));
    let eight_weeks_ago = week_start_base - Duration::weeks(7);
    let mileage_rows = sqlx::query(
        "SELECT started_at, distance_m, activity_type FROM activities \
         WHERE user_id = ? AND started_at >= ? AND distance_m IS NOT NULL",
    )
    .bind(uid)
    .bind(midnight(eight_weeks_ago))
    .fetch_all(db)
    .await?;
    let mut buckets: Vec<(NaiveDate, Vec<(&'static str, f64)>)> =
        (0..8).rev().map(|w| (week_start_base - Duration::weeks(w), Vec::new())).collect();
    for r in &mileage_rows {
        let (Some(started), Some(dist)) = (s(r, "started_at"), f(r, "distance_m")) else { continue };
        if dist == 0.0 {
            continue;
        }
        let Some(a_date) = started.get(..10).and_then(parse_date_col) else { continue };
        let week = a_date - Duration::days(weekday0(a_date));
        let Some(bucket) = buckets.iter_mut().find(|(ws, _)| *ws == week) else { continue };
        let cat = categorize(s(r, "activity_type").as_deref());
        match bucket.1.iter_mut().find(|(k, _)| *k == cat) {
            Some(slot) => slot.1 += dist / 1000.0,
            None => bucket.1.push((cat, 0.0 + dist / 1000.0)),
        }
    }
    let weekly_data: Vec<Value> = buckets
        .iter()
        .map(|(ws, by_type)| {
            let values: Vec<f64> = by_type.iter().map(|(_, v)| *v).collect();
            let by: serde_json::Map<String, Value> =
                by_type.iter().map(|(k, v)| ((*k).to_string(), json!(km1(*v)))).collect();
            json!({ "label": ws.format("%b %d").to_string(), "km": km1(py_sum(&values)), "by_type": by })
        })
        .collect();

    let insight_rows = sqlx::query("SELECT * FROM insights WHERE user_id = ? ORDER BY created_at DESC LIMIT 5")
        .bind(uid)
        .fetch_all(db)
        .await?;
    let latest_insights = insight_rows.iter().map(insight_value).collect::<Result<Vec<_>, _>>()?;

    // Next two races: Garmin calendar first, the profile's goal race as the fallback.
    let race_rows = sqlx::query(
        "SELECT * FROM garmin_calendar_events WHERE user_id = ? AND event_type = 'race' AND date >= ? \
         ORDER BY date ASC LIMIT 2",
    )
    .bind(uid)
    .bind(date_str(today))
    .fetch_all(db)
    .await?;
    let mut next_races = Vec::new();
    for row in &race_rows {
        let date = s(row, "date").as_deref().and_then(parse_date_col).ok_or_else(|| validate::internal("bad date"))?;
        next_races.push(json!({
            "id": i(row, "id"),
            "title": s(row, "title"),
            "date": date_str(date),
            "distance_label": s(row, "distance_label"),
            "days_away": (date - today).num_days(),
            "goal_time_sec": i(row, "goal_time_sec"),
            "priority": s(row, "priority"),
        }));
    }
    if next_races.is_empty() {
        let profile = sqlx::query("SELECT * FROM athlete_profiles WHERE user_id = ? LIMIT 1")
            .bind(uid)
            .fetch_optional(db)
            .await?;
        if let Some(p) = profile
            && let Some(goal) = s(&p, "goal_race_date").as_deref().and_then(parse_date_col)
            && goal >= today
        {
            next_races.push(json!({
                "id": 0,
                "title": s(&p, "goal_race").filter(|t| !t.is_empty()).unwrap_or_else(|| "Goal Race".to_string()),
                "date": date_str(goal),
                "distance_label": Value::Null,
                "days_away": (goal - today).num_days(),
                "goal_time_sec": Value::Null,
                "priority": Value::Null,
            }));
        }
    }

    let event_rows = sqlx::query(
        "SELECT * FROM garmin_calendar_events WHERE user_id = ? AND date = ? AND event_type = 'workout' \
         ORDER BY id ASC",
    )
    .bind(uid)
    .bind(date_str(selected))
    .fetch_all(db)
    .await?;

    // Personal records, then the match of completed activities to scheduled workouts.
    let ids: Vec<i64> = activities.iter().map(|a| a.id).collect();
    let mut records = data::records_by_activity(db, uid, &ids).await?;
    for a in &mut activities {
        a.personal_records = records.remove(&a.id).filter(|r| !r.is_empty());
    }
    let mut claimed: Vec<i64> = Vec::new();
    let mut remaining = Vec::new();
    for event in &event_rows {
        let category = match s(event, "workout_type").filter(|t| !t.is_empty()) {
            Some(t) => categorize(Some(&t)),
            None => "run",
        };
        let matched = activities
            .iter_mut()
            .find(|a| !claimed.contains(&a.id) && categorize(a.activity_type.as_deref()) == category);
        match matched {
            Some(a) => {
                claimed.push(a.id);
                a.workout_tag = Some(
                    s(event, "title")
                        .filter(|t| !t.is_empty())
                        .or_else(|| s(event, "workout_type").filter(|t| !t.is_empty()))
                        .unwrap_or_else(|| "Workout".to_string()),
                );
            }
            None => remaining.push(event),
        }
    }
    let scheduled_events = remaining.into_iter().map(|e| event_value(e, None)).collect::<Result<Vec<_>, _>>()?;

    let current_load = load::current_load(db, tz, selected, uid).await?;

    let rhr_cutoff = add_days(selected, -7)?;
    let rhr_rows = sqlx::query(
        "SELECT resting_hr FROM daily_summaries WHERE user_id = ? AND date >= ? AND date < ? \
         AND resting_hr IS NOT NULL",
    )
    .bind(uid)
    .bind(date_str(rhr_cutoff))
    .bind(date_str(selected))
    .fetch_all(db)
    .await?;
    let recent_rhr: Vec<i64> = rhr_rows.iter().filter_map(|r| i(r, "resting_hr")).collect();

    let checkin_row = sqlx::query("SELECT * FROM daily_checkins WHERE user_id = ? AND date = ? LIMIT 1")
        .bind(uid)
        .bind(date_str(selected))
        .fetch_optional(db)
        .await?;
    let wellness = summary_row.as_ref().map(Wellness::from_row);
    let taps = checkin_row.as_ref().map(Taps::from_row);
    let readiness = load::compute_readiness(wellness.as_ref(), current_load.as_ref(), &recent_rhr, taps.as_ref());

    let plan_day = plan::active_plan_day(db, uid, selected).await?;
    if let Some(pd) = &plan_day {
        let chosen = plan::select_plan_day_activity(pd, &activities, local_today(tz)).map(|a| a.id);
        if let Some(id) = chosen
            && let Some(a) = activities.iter_mut().find(|a| a.id == id)
        {
            a.matched_plan_day_id = Some(pd.id);
            if a.workout_tag.is_none() {
                a.workout_tag = Some(plan_workout_label(&pd.workout_type));
            }
        }
    }

    let niggle = plan::active_niggle_tag(db, uid).await?;
    let mut adaptation = plan::suggest_adaptation(
        plan_day.as_ref(),
        readiness.as_ref(),
        taps.as_ref(),
        current_load.as_ref().map(|p| p.injury_risk.as_str()),
        niggle.as_deref(),
    );
    if adaptation.is_some()
        && let Some(pd) = &plan_day
    {
        let dismissed: Option<i64> =
            sqlx::query_scalar("SELECT id FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1")
                .bind(uid)
                .bind(format!("plan_adaptation_dismissed:{}", pd.id))
                .fetch_optional(db)
                .await?;
        if dismissed.is_some() {
            adaptation = None;
        }
    }

    let briefing = match &plan_day {
        Some(pd) => {
            sqlx::query(
                "SELECT * FROM insights WHERE user_id = ? AND trigger_type = 'briefing' AND trigger_id = ? \
                 ORDER BY created_at DESC LIMIT 1",
            )
            .bind(uid)
            .bind(pd.id)
            .fetch_optional(db)
            .await?
        }
        None => None,
    };

    Ok(Json(json!({
        "selected_date": date_str(selected),
        "activities": activities.iter().map(Act::to_value).collect::<Result<Vec<_>, _>>()?,
        "daily_summary": summary_row.as_ref().map(summary_value).transpose()?,
        "weekly_data": weekly_data,
        "insights": latest_insights,
        "next_races": next_races,
        "scheduled_events": scheduled_events,
        "training_load": current_load.as_ref().map(load::LoadPoint::to_value),
        "readiness": readiness.as_ref().map(load::Readiness::to_value),
        "plan_adaptation": adaptation,
        "daily_checkin": checkin_row.as_ref().map(checkin_value).transpose()?,
        "plan_day_id": plan_day.as_ref().map(|p| p.id),
        "briefing": briefing.as_ref().map(insight_value).transpose()?,
    })))
}

/// `plan_workout_label` (`app/workout_translator.py:203`).
fn plan_workout_label(workout_type: &str) -> String {
    let w = workout_type.to_lowercase();
    match w.as_str() {
        "easy" => "Easy Run".to_string(),
        "long" => "Long Run".to_string(),
        "tempo" => "Tempo Run".to_string(),
        "interval" => "Intervals".to_string(),
        "strength" => "Strength".to_string(),
        "cross" => "Cross-training".to_string(),
        "" => "Workout".to_string(),
        other => title_case(other),
    }
}

/// `str.title()` for the ASCII-ish workout types the plan stores.
fn title_case(s: &str) -> String {
    let mut out = String::new();
    let mut prev_alpha = false;
    for c in s.chars() {
        if c.is_alphabetic() {
            if prev_alpha { out.extend(c.to_lowercase()) } else { out.extend(c.to_uppercase()) }
            prev_alpha = true;
        } else {
            out.push(c);
            prev_alpha = false;
        }
    }
    out
}

// ---- POST /daily-checkin -----------------------------------------------------------------------

async fn post_checkin(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        return ApiError::bad_request("There was an error parsing the body").into_response();
    };
    match submit_checkin(&state, &user, &parts, &bytes).await {
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => {
            let req = Request::from_parts(parts, axum::body::Body::from(bytes));
            crate::original::proxy(State(state.original.clone()), req).await
        }
        Err(r) => r.into_response(),
    }
}

async fn submit_checkin(
    state: &AppState,
    user: &CurrentUser,
    parts: &axum::http::request::Parts,
    bytes: &[u8],
) -> Result<Option<Value>, Reject> {
    let content_type = parts.headers.get("content-type").and_then(|v| v.to_str().ok());
    let body = match parse_checkin_body(bytes, content_type) {
        BodyOutcome::Ok(b) => b,
        BodyOutcome::Reject(r) => return Err(r),
        BodyOutcome::Proxy => return Ok(None),
    };
    let db = &state.db;
    let uid = user.id;
    let today = local_today(&state.settings.timezone);
    let pairs = parse_query(parts.uri.query());
    let selected = date_str(parse_date_param(query_last(&pairs, "date"), today));

    let existing = sqlx::query("SELECT * FROM daily_checkins WHERE user_id = ? AND date = ? LIMIT 1")
        .bind(uid)
        .bind(&selected)
        .fetch_optional(db)
        .await?;
    let now = clock::db_timestamp(clock::utc_now());
    match existing {
        None => {
            sqlx::query(
                "INSERT INTO daily_checkins (user_id, date, soreness, energy, mood, soreness_note, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(uid)
            .bind(&selected)
            .bind(body.soreness)
            .bind(body.energy)
            .bind(body.mood)
            .bind(&body.soreness_note)
            .bind(&now)
            .bind(&now)
            .execute(db)
            .await?;
        }
        Some(row) => {
            // SQLAlchemy only issues an UPDATE (and `onupdate` for updated_at) on a net change.
            let unchanged = i(&row, "soreness") == body.soreness
                && i(&row, "energy") == body.energy
                && i(&row, "mood") == body.mood
                && s(&row, "soreness_note") == body.soreness_note;
            if !unchanged {
                sqlx::query(
                    "UPDATE daily_checkins SET soreness = ?, energy = ?, mood = ?, soreness_note = ?, updated_at = ? \
                     WHERE id = ?",
                )
                .bind(body.soreness)
                .bind(body.energy)
                .bind(body.mood)
                .bind(&body.soreness_note)
                .bind(&now)
                .bind(i(&row, "id"))
                .execute(db)
                .await?;
            }
        }
    }
    let row = sqlx::query("SELECT * FROM daily_checkins WHERE user_id = ? AND date = ? LIMIT 1")
        .bind(uid)
        .bind(&selected)
        .fetch_one(db)
        .await?;
    maybe_record_soreness_niggle(db, uid, &row).await?;
    Ok(Some(checkin_value(&row)?))
}

const SORENESS_NIGGLE_THRESHOLD: i64 = 2;
const SORENESS_NIGGLE_STREAK: i64 = 3;

/// `_maybe_record_soreness_niggle` (`app/routers/daily.py:310`).
async fn maybe_record_soreness_niggle(
    db: &sqlx::SqlitePool,
    uid: i64,
    checkin: &sqlx::sqlite::SqliteRow,
) -> Result<(), Reject> {
    let raw_note = s(checkin, "soreness_note").unwrap_or_default();
    let note = py_strip(&raw_note);
    let soreness = i(checkin, "soreness");
    if note.is_empty() || soreness.is_none_or(|v| v > SORENESS_NIGGLE_THRESHOLD) {
        return Ok(());
    }
    let recent = sqlx::query("SELECT * FROM daily_checkins WHERE user_id = ? AND date <= ? ORDER BY date DESC LIMIT ?")
        .bind(uid)
        .bind(s(checkin, "date"))
        .bind(SORENESS_NIGGLE_STREAK)
        .fetch_all(db)
        .await?;
    if (recent.len() as i64) < SORENESS_NIGGLE_STREAK {
        return Ok(());
    }
    let lowered = note.to_lowercase();
    let all_match = recent.iter().all(|r| {
        i(r, "soreness").is_some_and(|v| v <= SORENESS_NIGGLE_THRESHOLD)
            && py_strip(&s(r, "soreness_note").unwrap_or_default()).to_lowercase() == lowered
    });
    if !all_match {
        return Ok(());
    }
    let remembered: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM coach_memories WHERE user_id = ? AND category = 'niggle' AND active IS 1 \
         AND lower(tag) = ? LIMIT 1",
    )
    .bind(uid)
    .bind(&lowered)
    .fetch_optional(db)
    .await?;
    if remembered.is_some() {
        return Ok(());
    }
    let now = clock::db_timestamp(clock::utc_now());
    sqlx::query(
        "INSERT INTO coach_memories (user_id, category, tag, note, active, created_at, updated_at) \
         VALUES (?, 'niggle', ?, ?, 1, ?, ?)",
    )
    .bind(uid)
    .bind(note)
    .bind(format!("Reported sore ({note}) on {SORENESS_NIGGLE_STREAK} consecutive daily check-ins."))
    .bind(&now)
    .bind(&now)
    .execute(db)
    .await?;
    Ok(())
}

// ---- daily summaries ---------------------------------------------------------------------------

async fn daily_summaries(State(state): State<AppState>, user: CurrentUser, uri: Uri) -> Result<Json<Value>, Reject> {
    let pairs = parse_query(uri.query());
    let page = int_param("query", "page", query_last(&pairs, "page").unwrap_or("1"), Some(1), None);
    let limit = int_param("query", "limit", query_last(&pairs, "limit").unwrap_or("30"), Some(1), Some(100));
    let (page, limit) = match (page, limit) {
        (Ok(p), Ok(l)) => (p, l),
        (p, l) => return Err(unprocessable(&[p.err(), l.err()].into_iter().flatten().collect::<Vec<_>>())),
    };
    let (Int::Small(page), Int::Small(limit)) = (page, limit) else {
        return Err(validate::internal("OverflowError: Python int too large to convert to SQLite INTEGER"));
    };
    let offset = i64::try_from((page - 1) * limit)
        .map_err(|_| validate::internal("OverflowError: Python int too large to convert to SQLite INTEGER"))?;
    let rows = sqlx::query("SELECT * FROM daily_summaries WHERE user_id = ? ORDER BY date DESC LIMIT ? OFFSET ?")
        .bind(user.id)
        .bind(i64::try_from(limit).unwrap_or(30))
        .bind(offset)
        .fetch_all(&state.db)
        .await?;
    Ok(Json(Value::Array(rows.iter().map(summary_value).collect::<Result<Vec<_>, _>>()?)))
}

/// Validate a path id as FastAPI does; `Ok(None)` means hand the request to the original.
fn path_id(name: &'static str, segment: Option<String>) -> Result<Option<i64>, Reject> {
    let Some(seg) = segment else { return Ok(None) };
    match int_param("path", name, &seg, None, None) {
        Err(e) => Err(unprocessable(&[e])),
        Ok(v) => v
            .as_i64()
            .map(Some)
            .ok_or_else(|| validate::internal("OverflowError: Python int too large to convert to SQLite INTEGER")),
    }
}

async fn proxy(state: &AppState, req: Request) -> Response {
    crate::original::proxy(State(state.original.clone()), req).await
}

async fn daily_detail(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    let Some(id) = (match path_id("summary_id", path_segment(req.uri())) {
        Ok(v) => v,
        Err(r) => return r.into_response(),
    }) else {
        // Starlette decodes %2F before routing: no route matches, the API catch-all answers.
        return ApiError::not_found("Not found").into_response();
    };
    match detail_body(&state, user.id, id).await {
        Ok(v) => Json(v).into_response(),
        Err(r) => r.into_response(),
    }
}

async fn detail_body(state: &AppState, uid: i64, id: i64) -> Result<Value, Reject> {
    let db = &state.db;
    let Some(summary) = sqlx::query("SELECT * FROM daily_summaries WHERE id = ? AND user_id = ? LIMIT 1")
        .bind(id)
        .bind(uid)
        .fetch_optional(db)
        .await?
    else {
        return Err(ApiError::not_found("Daily summary not found").into());
    };
    let insight = sqlx::query(
        "SELECT * FROM insights WHERE user_id = ? AND trigger_type = 'daily_summary' AND trigger_id = ? LIMIT 1",
    )
    .bind(uid)
    .bind(id)
    .fetch_optional(db)
    .await?;
    let date = s(&summary, "date").as_deref().and_then(parse_date_col).ok_or_else(|| validate::internal("bad date"))?;
    let next = add_days(date, 1)?;
    let acts = sqlx::query(
        "SELECT * FROM activities WHERE user_id = ? AND started_at >= ? AND started_at < ? ORDER BY started_at ASC",
    )
    .bind(uid)
    .bind(midnight(date))
    .bind(midnight(next))
    .fetch_all(db)
    .await?;
    Ok(json!({
        "summary": summary_value(&summary)?,
        "activities": acts.iter().map(|r| Act::from_row(r).to_value()).collect::<Result<Vec<_>, _>>()?,
        "insight": insight.as_ref().map(insight_value).transpose()?,
    }))
}

// ---- insights and jobs -------------------------------------------------------------------------

async fn insights(State(state): State<AppState>, user: CurrentUser, uri: Uri) -> Result<Json<Value>, Reject> {
    let pairs = parse_query(uri.query());
    let limit = match int_param("query", "limit", query_last(&pairs, "limit").unwrap_or("50"), Some(1), Some(200)) {
        Ok(Int::Small(l)) => i64::try_from(l).unwrap_or(50),
        Ok(Int::Huge { .. }) => return Err(validate::internal("unreachable: limit is bounded")),
        Err(e) => return Err(unprocessable(&[e])),
    };
    let category = query_last(&pairs, "category").filter(|c| !c.is_empty());
    let rows = match category {
        Some(c) => {
            sqlx::query("SELECT * FROM insights WHERE user_id = ? AND category = ? ORDER BY created_at DESC LIMIT ?")
                .bind(user.id)
                .bind(c)
                .bind(limit)
                .fetch_all(&state.db)
                .await?
        }
        None => {
            sqlx::query("SELECT * FROM insights WHERE user_id = ? ORDER BY created_at DESC LIMIT ?")
                .bind(user.id)
                .bind(limit)
                .fetch_all(&state.db)
                .await?
        }
    };
    Ok(Json(Value::Array(rows.iter().map(insight_value).collect::<Result<Vec<_>, _>>()?)))
}

fn job_value(r: &sqlx::sqlite::SqliteRow) -> Result<Value, Reject> {
    let dt = |c: &str| -> Result<Value, Reject> {
        match s(r, c) {
            None => Ok(Value::Null),
            Some(t) => crate::fmt::iso_datetime(&t).map(Value::String).ok_or_else(|| validate::internal("bad datetime")),
        }
    };
    Ok(json!({
        "id": i(r, "id"),
        "task_type": s(r, "task_type"),
        "status": s(r, "status"),
        "attempts": i(r, "attempts"),
        "max_attempts": i(r, "max_attempts"),
        "error_message": s(r, "error_message"),
        "created_at": dt("created_at")?,
        "started_at": dt("started_at")?,
        "completed_at": dt("completed_at")?,
    }))
}

async fn get_job(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    let id = match path_id("job_id", path_segment(req.uri())) {
        Ok(Some(id)) => id,
        Ok(None) => return ApiError::not_found("Not found").into_response(),
        Err(r) => return r.into_response(),
    };
    let result: Result<Value, Reject> = async {
        let row = sqlx::query("SELECT * FROM ai_jobs WHERE id = ? AND user_id = ? LIMIT 1")
            .bind(id)
            .bind(user.id)
            .fetch_optional(&state.db)
            .await?;
        match row {
            None => Err(ApiError::not_found("Job not found").into()),
            Some(r) => job_value(&r),
        }
    }
    .await;
    result.map_or_else(IntoResponse::into_response, |v| Json(v).into_response())
}

async fn retry_job(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    let id = match path_id("job_id", path_segment_before_last(req.uri())) {
        Ok(Some(id)) => id,
        Ok(None) => return proxy(&state, req).await,
        Err(r) => return r.into_response(),
    };
    let result: Result<Value, Reject> = async {
        let db = &state.db;
        let Some(row) = sqlx::query("SELECT * FROM ai_jobs WHERE id = ? AND user_id = ? LIMIT 1")
            .bind(id)
            .bind(user.id)
            .fetch_optional(db)
            .await?
        else {
            return Err(ApiError::not_found("Job not found").into());
        };
        let status = s(&row, "status").unwrap_or_default();
        if status != "failed" {
            return Err(ApiError::bad_request(format!("Job is {status}, not failed")).into());
        }
        sqlx::query(
            "UPDATE ai_jobs SET status = 'pending', attempts = 0, error_message = NULL, started_at = NULL, \
             completed_at = NULL, updated_at = ? WHERE id = ?",
        )
        .bind(clock::db_timestamp(clock::utc_now()))
        .bind(id)
        .execute(db)
        .await?;
        let fresh = sqlx::query("SELECT * FROM ai_jobs WHERE id = ?").bind(id).fetch_one(db).await?;
        job_value(&fresh)
    }
    .await;
    result.map_or_else(IntoResponse::into_response, |v| Json(v).into_response())
}

/// `POST /sync/{type}`: the 400 for an unknown type here, the three real syncs in `routes/garmin.rs`.
async fn trigger_sync(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    match path_segment(req.uri()) {
        Some(t) if !matches!(t.as_str(), "activities" | "daily" | "calendar") => {
            ApiError::bad_request(format!("Unknown sync type: {t}")).into_response()
        }
        Some(t) => super::garmin::trigger_sync(&state, user, &t),
        None => proxy(&state, req).await,
    }
}

/// The id of the plan day covering `day` (`get_active_plan_day`), for the Garmin sync tail.
pub(crate) async fn active_plan_day_id(state: &AppState, uid: i64, day: NaiveDate) -> Result<Option<i64>, String> {
    plan::active_plan_day(&state.db, uid, day).await.map(|p| p.map(|d| d.id)).map_err(|_| "plan day lookup failed".to_string())
}

/// `_push_plan_adaptation_if_needed` (app/main.py:349), called after the morning Garmin sync: once per plan day a
/// readiness-driven suggestion is pushed (a no-op without Web Push) and remembered in `sync_status`.
pub(crate) async fn push_plan_adaptation_if_needed(state: &AppState, uid: i64, have_today_summary: bool) -> Result<(), String> {
    let (db, tz) = (&state.db, state.settings.timezone.as_str());
    fn fail(what: &'static str) -> impl FnOnce(Reject) -> String {
        move |_| what.to_string()
    }
    if !have_today_summary {
        return Ok(());
    }
    let today = local_today(tz);
    let Some(pd) = plan::active_plan_day(db, uid, today).await.map_err(fail("plan day lookup"))? else { return Ok(()) };
    let key = format!("push_sent:plan_adaptation:{}", pd.id);
    let sent: Option<i64> =
        sqlx::query_scalar("SELECT id FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1").bind(uid).bind(&key).fetch_optional(db).await.map_err(|e| e.to_string())?;
    if sent.is_some() {
        return Ok(());
    }
    let current_load = load::current_load(db, tz, today, uid).await.map_err(fail("current load"))?;
    let rhr_cutoff = add_days(today, -7).map_err(fail("date"))?;
    let rhr_rows = sqlx::query("SELECT resting_hr FROM daily_summaries WHERE user_id = ? AND date >= ? AND date < ? AND resting_hr IS NOT NULL")
        .bind(uid)
        .bind(date_str(rhr_cutoff))
        .bind(date_str(today))
        .fetch_all(db)
        .await
        .map_err(|e| e.to_string())?;
    let recent_rhr: Vec<i64> = rhr_rows.iter().filter_map(|r| i(r, "resting_hr")).collect();
    let summary_row = sqlx::query("SELECT * FROM daily_summaries WHERE user_id = ? AND date = ? LIMIT 1")
        .bind(uid)
        .bind(date_str(today))
        .fetch_optional(db)
        .await
        .map_err(|e| e.to_string())?;
    let wellness = summary_row.as_ref().map(Wellness::from_row);
    let readiness = load::compute_readiness(wellness.as_ref(), current_load.as_ref(), &recent_rhr, None);
    let niggle = plan::active_niggle_tag(db, uid).await.map_err(fail("niggle"))?;
    let suggestion =
        plan::suggest_adaptation(Some(&pd), readiness.as_ref(), None, current_load.as_ref().map(|p| p.injury_risk.as_str()), niggle.as_deref());
    let Some(suggestion) = suggestion else { return Ok(()) };
    let title = if suggestion["trigger"] == "risk" {
        "Load caution: consider easing off"
    } else if suggestion["direction"] == "downgrade" {
        "Consider easing off today"
    } else {
        "You're primed for more today"
    };
    let reason = suggestion["reason"].as_str().unwrap_or_default();
    crate::garmin::account::notify(state, uid, "plan_adaptation", title, reason, Some("/")).await.map_err(|e| e.text())?;
    sqlx::query("INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (?, ?, ?, ?)")
        .bind(uid)
        .bind(&key)
        .bind(date_str(today))
        .bind(clock::db_timestamp(clock::utc_now()))
        .execute(db)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// The suggestion `POST /training-plan/adapt-day` re-derives for an `accept` (`app/routers/plan.py:291`): the readiness
/// of the plan day's own date (its summary, load, resting-HR trend and check-in), the active niggle, then
/// `suggest_adaptation`. The same steps `GET /today` takes for the selected date.
pub(crate) async fn adaptation_for_day(
    db: &sqlx::SqlitePool,
    tz: &str,
    uid: i64,
    day: &plan::PlanDay,
) -> Result<Option<Value>, Reject> {
    let date = day.day_date;
    let summary_row = sqlx::query("SELECT * FROM daily_summaries WHERE user_id = ? AND date = ? LIMIT 1")
        .bind(uid)
        .bind(date_str(date))
        .fetch_optional(db)
        .await?;
    let current_load = load::current_load(db, tz, date, uid).await?;
    let rhr_rows = sqlx::query(
        "SELECT resting_hr FROM daily_summaries WHERE user_id = ? AND date >= ? AND date < ? \
         AND resting_hr IS NOT NULL",
    )
    .bind(uid)
    .bind(date_str(add_days(date, -7)?))
    .bind(date_str(date))
    .fetch_all(db)
    .await?;
    let recent_rhr: Vec<i64> = rhr_rows.iter().filter_map(|r| i(r, "resting_hr")).collect();
    let checkin_row = sqlx::query("SELECT * FROM daily_checkins WHERE user_id = ? AND date = ? LIMIT 1")
        .bind(uid)
        .bind(date_str(date))
        .fetch_optional(db)
        .await?;
    let wellness = summary_row.as_ref().map(Wellness::from_row);
    let taps = checkin_row.as_ref().map(Taps::from_row);
    let readiness = load::compute_readiness(wellness.as_ref(), current_load.as_ref(), &recent_rhr, taps.as_ref());
    let niggle = plan::active_niggle_tag(db, uid).await?;
    Ok(plan::suggest_adaptation(
        Some(day),
        readiness.as_ref(),
        taps.as_ref(),
        current_load.as_ref().map(|p| p.injury_risk.as_str()),
        niggle.as_deref(),
    ))
}

/// Read a plan day the way `today` does, for `adapt-day`.
pub(crate) fn plan_day_of(row: &sqlx::sqlite::SqliteRow) -> Result<plan::PlanDay, Reject> {

    Ok(plan::PlanDay {
        id: i(row, "id").unwrap_or(0),
        day_date: s(row, "day_date")
            .as_deref()
            .and_then(parse_date_col)
            .ok_or_else(|| validate::internal("bad day_date"))?,
        workout_type: s(row, "workout_type").unwrap_or_default(),
        target_distance_m: f(row, "target_distance_m"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_labels_follow_the_translator() {
        assert_eq!(plan_workout_label("interval"), "Intervals");
        assert_eq!(plan_workout_label("Easy"), "Easy Run");
        assert_eq!(plan_workout_label("rest"), "Rest");
        assert_eq!(plan_workout_label(""), "Workout");
        assert_eq!(plan_workout_label("hill sprints"), "Hill Sprints");
    }

    #[test]
    fn path_segments_decode_like_starlette() {
        let uri: Uri = "/api/v1/daily-summaries/%2012".parse().unwrap_or_default();
        assert_eq!(path_segment(&uri).as_deref(), Some(" 12"));
        let slash: Uri = "/api/v1/daily-summaries/1%2F2".parse().unwrap_or_default();
        assert_eq!(path_segment(&slash), None);
        let retry: Uri = "/api/v1/jobs/7/retry".parse().unwrap_or_default();
        assert_eq!(path_segment_before_last(&retry).as_deref(), Some("7"));
    }

    #[test]
    fn bad_dates_mean_today() {
        let today = NaiveDate::from_ymd_opt(2026, 6, 23).unwrap_or_default();
        assert_eq!(parse_date_param(Some("garbage"), today), today);
        assert_eq!(parse_date_param(Some(""), today), today);
        assert_eq!(parse_date_param(None, today), today);
        assert_eq!(parse_date_param(Some("2026-06-10"), today), NaiveDate::from_ymd_opt(2026, 6, 10).unwrap_or_default());
    }
}
