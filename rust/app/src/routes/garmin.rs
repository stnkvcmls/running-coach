//! Garmin routes (`app/routers/settings.py` credentials + health-detail, `plan.py` and `races.py` pushes,
//! `daily.py` sync trigger). The Garmin calls go through the sidecar (`garmin/`); design: `rust/GARMIN.md`.
//!
//! Request bodies are validated like FastAPI/pydantic does it (`routes/pyval.rs`): the 422 / 400 answers are reproduced.
//!
//! `RC_GARMIN_TEST_HOOKS=1` additionally mounts `POST /__rc/garmin/call`, the Rust twin of the original's test hook
//! (`rust/tools/garmin_fake/original_hooks.py`) used by `rust/tools/compare_garmin.py`.

use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use chrono::NaiveDate;
use serde_json::{Value, json};
use sqlx::Row;

use super::activities::pyval::dumps;

use super::pyval::{Fail, PyVal, ReqBody, VErr, field, invalid, json_ok, key, missing, model_body, serve, v_float, v_int, v_literal, v_str};
use super::races::pacing;
use super::races;
use crate::error::ApiError;
use crate::fmt::iso_datetime;
use crate::garmin::account::{self, GUser};
use crate::garmin::push::{self, PushError};
use crate::garmin::translator::SplitIn;
use crate::garmin::{Fault, GarminError, canary, cooldown, sync};
use crate::state::AppState;
use crate::user::CurrentUser;

pub fn routes() -> Router<AppState> {
    let router = Router::new()
        .route("/api/v1/garmin-credentials/status", get(status))
        .route("/api/v1/garmin-credentials", post(connect).delete(disconnect))
        .route("/api/v1/garmin-credentials/mfa", post(connect_mfa))
        .route("/api/v1/health-detail", get(health_detail))
        .route("/api/v1/training-plan/days/{day_id}/push-to-garmin", post(push_to_garmin))
        .route("/api/v1/races/{race_id}/pacing/push", post(push_race_pacing));
    if std::env::var("RC_GARMIN_TEST_HOOKS").is_ok_and(|v| v == "1") {
        return router.route("/__rc/garmin/call", post(test_hook));
    }
    router
}

fn vapid_configured(state: &AppState) -> bool {
    !state.settings.vapid_public_key.is_empty() && !state.settings.vapid_private_key.is_empty()
}

async fn current(state: &AppState, user: &CurrentUser) -> Result<GUser, ApiError> {
    account::load_user(state, user.id).await?.ok_or_else(|| ApiError::Internal("current user vanished".into()))
}

// ---- credentials ------------------------------------------------------------------------------------------------

async fn status(State(state): State<AppState>, user: CurrentUser) -> Result<Response, ApiError> {
    let guser = current(&state, &user).await?;
    Ok(json_ok(&account::connection_status(&state, &guser).await))
}

/// Which required string fields a `{...}` model body carries, or the 422 errors pydantic would report.
fn string_fields(ctx_body: &ReqBody, names: &[&str]) -> Result<Vec<String>, Fail> {
    let items = model_body(ctx_body).map_err(|e| invalid(&e))?;
    let mut errors: Vec<VErr> = Vec::new();
    let mut out = Vec::new();
    for name in names {
        match field(items, name) {
            None => errors.push(missing(&[key("body")], name, items)),
            Some(v) => match v_str(v, &[key("body")], name) {
                Ok(s) => out.push(s),
                Err(e) => errors.push(e),
            },
        }
    }
    if errors.is_empty() { Ok(out) } else { Err(invalid(&errors)) }
}

fn http(status: StatusCode, detail: impl Into<String>) -> Fail {
    Fail::Api(ApiError::Http(status, detail.into()))
}

/// `ValueError` (the sidecar's or the crypto's) versus any other exception, for `except ValueError`.
fn is_value_error(f: &Fault) -> bool {
    use crate::crypto::CryptoError;
    matches!(f, Fault::Garmin(GarminError::Other { ty, .. }) if matches!(ty.as_str(), "ValueError" | "UnicodeDecodeError" | "JSONDecodeError"))
        || matches!(f, Fault::Crypto(CryptoError::BadKey | CryptoError::NotUtf8))
        || matches!(f, Fault::Py { ty: "ValueError", .. })
}

async fn connect(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, |ctx| async move {
        let [email, password] = <[String; 2]>::try_from(string_fields(&ctx.body()?, &["email", "password"])?).map_err(|_| Fail::Api(ApiError::Internal("a field went missing".into())))?;
        if !crate::crypto::is_configured(&ctx.state.settings.encryption_key) {
            return Err(http(StatusCode::BAD_REQUEST, "Server is missing ENCRYPTION_KEY; set it before connecting Garmin."));
        }
        let guser = current(&ctx.state, &ctx.user).await?;
        match account::connect_start(&ctx.state, &guser, &email, &password).await {
            Ok(status) => Ok(json_ok(&json!({"status": status}))),
            Err(e) => Err(http(StatusCode::BAD_REQUEST, format!("Garmin login failed: {}", e.text()))),
        }
    })
    .await
}

async fn connect_mfa(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, |ctx| async move {
        let [code] = <[String; 1]>::try_from(string_fields(&ctx.body()?, &["code"])?).map_err(|_| Fail::Api(ApiError::Internal("a field went missing".into())))?;
        let guser = current(&ctx.state, &ctx.user).await?;
        match account::connect_mfa(&ctx.state, &guser, &code).await {
            Ok(status) => Ok(json_ok(&json!({"status": status}))),
            Err(e) if is_value_error(&e) => Err(http(StatusCode::BAD_REQUEST, e.text())),
            Err(e) => Err(http(StatusCode::BAD_REQUEST, format!("Garmin MFA failed: {}", e.text()))),
        }
    })
    .await
}

async fn disconnect(State(state): State<AppState>, user: CurrentUser) -> Result<Response, ApiError> {
    let guser = current(&state, &user).await?;
    account::disconnect(&state, &guser).await.map_err(|e| ApiError::Internal(e.text()))?;
    let after = current(&state, &user).await?;
    Ok(json_ok(&account::connection_status(&state, &after).await))
}

// ---- health-detail ----------------------------------------------------------------------------------------------

const LAST_SYNC_KEYS: [(&str, &str); 4] =
    [("activities", "last_activity_sync"), ("daily", "last_daily_sync"), ("profile", "last_profile_sync"), ("calendar", "last_calendar_sync")];
const MAX_FAILED_JOBS: i64 = 10;
const STUCK_JOB_MINUTES: i64 = 30;

fn iso_or_null(text: Option<String>) -> Value {
    text.as_deref().and_then(iso_datetime).map_or(Value::Null, Value::String)
}

async fn health_detail(State(state): State<AppState>, user: CurrentUser) -> Result<Response, ApiError> {
    let uid = user.id;
    let guser = current(&state, &user).await?;
    let mut last_sync = serde_json::Map::new();
    for (label, key) in LAST_SYNC_KEYS {
        last_sync.insert(label.to_string(), sync::get_sync_status(&state, key, uid).await?.map_or(Value::Null, Value::String));
    }
    let mut canary_doc = serde_json::Map::new();
    let mut canary_ok = true;
    for e in canary::get_canary_status() {
        canary_ok &= e.ok;
        canary_doc.insert(e.source, json!({"ok": e.ok, "missing": e.missing, "checked_at": e.checked_at}));
    }
    let failed = sqlx::query(
        "SELECT id, task_type, status, attempts, max_attempts, error_message, CAST(created_at AS TEXT) AS created_at, \
         CAST(started_at AS TEXT) AS started_at, CAST(completed_at AS TEXT) AS completed_at FROM ai_jobs \
         WHERE user_id = ? AND status = 'failed' ORDER BY completed_at DESC LIMIT ?",
    )
    .bind(uid)
    .bind(MAX_FAILED_JOBS)
    .fetch_all(&state.db)
    .await?;
    let mut jobs = Vec::new();
    for r in &failed {
        jobs.push(json!({
            "id": r.try_get::<i64, _>("id")?,
            "task_type": r.try_get::<String, _>("task_type")?,
            "status": r.try_get::<String, _>("status")?,
            "attempts": r.try_get::<i64, _>("attempts")?,
            "max_attempts": r.try_get::<i64, _>("max_attempts")?,
            "error_message": r.try_get::<Option<String>, _>("error_message")?,
            "created_at": iso_or_null(r.try_get("created_at")?),
            "started_at": iso_or_null(r.try_get("started_at")?),
            "completed_at": iso_or_null(r.try_get("completed_at")?),
        }));
    }
    let cutoff = crate::clock::utc_now() - chrono::Duration::minutes(STUCK_JOB_MINUTES);
    let running: Vec<Option<String>> = sqlx::query_scalar("SELECT CAST(started_at AS TEXT) FROM ai_jobs WHERE user_id = ? AND status = 'running'")
        .bind(uid)
        .fetch_all(&state.db)
        .await?;
    let stuck = running
        .iter()
        .flatten()
        .filter_map(|s| chrono::NaiveDateTime::parse_from_str(s.trim(), "%Y-%m-%d %H:%M:%S%.f").ok())
        .filter(|started| *started < cutoff)
        .count();
    let subscriptions: i64 = sqlx::query_scalar("SELECT COUNT(id) FROM push_subscriptions WHERE user_id = ?").bind(uid).fetch_one(&state.db).await?;
    Ok(json_ok(&json!({
        "last_sync": last_sync,
        "canary_ok": canary_ok,
        "canary": canary_doc,
        "recent_failed_jobs": jobs,
        "garmin_connected": guser.garmin_email.is_some(),
        "garmin_needs_reauth": guser.garmin_needs_reauth,
        "push_configured": vapid_configured(&state),
        "push_subscriptions": subscriptions,
        "stuck_jobs": stuck,
    })))
}

// ---- pushes -----------------------------------------------------------------------------------------------------

fn path_segment(ctx: &super::pyval::Ctx, index_from_end: usize) -> String {
    let mut parts: Vec<&str> = ctx.uri.path().rsplit('/').collect();
    parts.drain(..index_from_end);
    super::pyval::decode_path_segment(parts.first().copied().unwrap_or(""))
}

const NOT_CONNECTED: &str = "Garmin account not connected. Connect in Settings first.";

/// An `int` path parameter the way pydantic reads it: the pydantic error for a bad one, `Ok(None)` for a valid Python int
/// beyond SQLite's range (an `OverflowError` where it reaches the database: a bare 500, see `overflow`).
fn path_int(ctx: &super::pyval::Ctx, index_from_end: usize, name: &str) -> Result<Option<i64>, VErr> {
    let raw = path_segment(ctx, index_from_end);
    super::pyval::parse_int_str(&raw).map(|n| n.to_i64()).map_err(|f| super::pyval::int_error(&f, &[key("path"), key(name)], &raw))
}

fn overflow() -> Fail {
    Fail::Api(ApiError::Internal("OverflowError: Python int too large to convert to SQLite INTEGER".into()))
}

async fn push_to_garmin(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, |ctx| async move {
        // `.../days/{day_id}/push-to-garmin`
        let day_id = path_int(&ctx, 1, "day_id").map_err(|e| invalid(&[e]))?;
        let guser = current(&ctx.state, &ctx.user).await?;
        if guser.garmin_email.as_deref().is_none_or(str::is_empty) {
            return Err(http(StatusCode::UNPROCESSABLE_ENTITY, NOT_CONNECTED));
        }
        let day_id = day_id.ok_or_else(overflow)?; // the original fails only when the id reaches SQLite
        match push::push_workout_to_garmin(&ctx.state, &guser, day_id).await {
            Ok(done) => Ok(json_ok(&done.to_json())),
            Err(PushError::Value(m)) => Err(http(StatusCode::UNPROCESSABLE_ENTITY, m)),
            Err(PushError::Runtime(m)) => Err(http(StatusCode::BAD_GATEWAY, m)),
            Err(PushError::Other(m)) => Err(http(StatusCode::BAD_GATEWAY, format!("Garmin error: {m}"))),
        }
    })
    .await
}

/// `PacingPushRequest` (`app/schemas.py`): `strategy: Literal["even", "negative_split"] = "even"`, `split_unit: str = "km"`,
/// `target_time_sec: int | None`, `expected_temp_c` / `expected_dew_point_c: float | None`.
struct PacingBody {
    negative_split: bool,
    mile: bool,
    target_time_sec: Option<i64>,
    temp: Option<f64>,
    dew: Option<f64>,
}

/// Why `pacing_body` has no body: pydantic's errors, or a value that is valid in Python but has no faithful answer here
/// (an int beyond i64, a NaN or an infinity: the original goes on to compute with them; a bare 500 here).
enum PacingFail {
    Invalid(Vec<VErr>),
    Unfit,
}

fn pacing_body(body: &ReqBody) -> Result<PacingBody, PacingFail> {
    let items = model_body(body).map_err(PacingFail::Invalid)?;
    let mut errors: Vec<VErr> = Vec::new();
    let mut unfit = false;
    let at = |name: &str| [key("body"), key(name)];
    let negative_split = match field(items, "strategy") {
        None => false,
        Some(v) => match v_literal(v, &at("strategy"), &["even", "negative_split"], "Input should be 'even' or 'negative_split'", "'even' or 'negative_split'") {
            Ok(s) => s == "negative_split",
            Err(e) => {
                errors.push(e);
                false
            }
        },
    };
    let mile = match field(items, "split_unit") {
        None => false,
        Some(v) => match v_str(v, &[key("body")], "split_unit") {
            Ok(s) => s == "mile",
            Err(e) => {
                errors.push(e);
                false
            }
        },
    };
    let optional = |name: &str| field(items, name).filter(|v| **v != PyVal::Null);
    let target_time_sec = match optional("target_time_sec").map(|v| v_int(v, &at("target_time_sec"))) {
        None => None,
        Some(Ok(Some(n))) => Some(n),
        Some(Ok(None)) => {
            unfit = true;
            None
        }
        Some(Err(e)) => {
            errors.push(e);
            None
        }
    };
    let mut float = |name: &str| match optional(name).map(|v| v_float(v, &at(name))) {
        None => None,
        Some(Ok(f)) if f.is_finite() => Some(f),
        Some(Ok(_)) => {
            unfit = true;
            None
        }
        Some(Err(e)) => {
            errors.push(e);
            None
        }
    };
    let (temp, dew) = (float("expected_temp_c"), float("expected_dew_point_c"));
    if !errors.is_empty() {
        return Err(PacingFail::Invalid(errors));
    }
    if unfit {
        return Err(PacingFail::Unfit);
    }
    Ok(PacingBody { negative_split, mile, target_time_sec, temp, dew })
}

async fn push_race_pacing(State(state): State<AppState>, user: CurrentUser, req: Request) -> Response {
    serve(state, user, req, |ctx| async move {
        // `/races/{race_id}/pacing/push`: FastAPI reports the path and the body errors together (path first)
        let parsed = ctx.body()?;
        let race_id = path_int(&ctx, 2, "race_id");
        let body = pacing_body(&parsed);
        let (race_id, body) = match (race_id, body) {
            (Ok(id), Ok(body)) => (id, Some(body)),
            (Ok(id), Err(PacingFail::Unfit)) => (id, None),
            (id, body) => {
                let mut errors: Vec<VErr> = id.err().into_iter().collect();
                if let Err(PacingFail::Invalid(more)) = body {
                    errors.extend(more);
                }
                return Err(invalid(&errors));
            }
        };
        let guser = current(&ctx.state, &ctx.user).await?;
        if guser.garmin_email.as_deref().is_none_or(str::is_empty) {
            return Err(http(StatusCode::UNPROCESSABLE_ENTITY, NOT_CONNECTED));
        }
        // The original fails only where these reach SQLite or the pacing maths: after the connection check.
        let (race_id, body) = (race_id.ok_or_else(overflow)?, body.ok_or_else(overflow)?);
        let row = sqlx::query(
            "SELECT title, CAST(date AS TEXT) AS date, distance_m, goal_time_sec FROM garmin_calendar_events \
             WHERE id = ? AND user_id = ? AND event_type = 'race' LIMIT 1",
        )
        .bind(race_id)
        .bind(guser.id)
        .fetch_optional(&ctx.state.db)
        .await?
        .ok_or_else(|| Fail::Api(ApiError::not_found("Race not found")))?;
        let title: Option<String> = row.try_get("title")?;
        let date: String = row.try_get("date")?;
        let distance: Option<f64> = row.try_get_unchecked("distance_m")?;
        let goal: Option<i64> = row.try_get_unchecked::<Option<f64>, _>("goal_time_sec")?.map(|g| g as i64);
        let distance_m = match distance {
            Some(d) if d > 0.0 => d,
            _ => return Err(http(StatusCode::UNPROCESSABLE_ENTITY, "Race has no distance set")),
        };
        let mut target = body.target_time_sec;
        if target.is_none() {
            if let Some(g) = goal.filter(|g| *g != 0) {
                target = Some(g);
            } else if let Ok(Some(preds)) = races::curve::race_predictions(&ctx.state, guser.id).await {
                target = preds.iter().find(|p| (p.distance_m - distance_m).abs() < 500.0).map(|p| p.predicted_time_sec as i64);
            }
            if target.is_none() {
                return Err(http(StatusCode::UNPROCESSABLE_ENTITY, "No target time available to build pacing plan."));
            }
        }
        let plan = pacing::generate(distance_m, target.unwrap_or(0) as f64, body.negative_split, body.mile, body.temp, body.dew)
            .map_err(|why| Fail::Api(ApiError::Internal(why.to_string())))?;
        let splits: Vec<SplitIn> = plan
            .splits
            .iter()
            .map(|s| SplitIn { split_distance_m: s.distance_m, split_time_sec: s.split_time_sec, target_pace_min_km: s.target_pace_min_km })
            .collect();
        let race_date = NaiveDate::parse_from_str(date.get(..10).unwrap_or(&date), "%Y-%m-%d").map_err(|e| Fail::Api(ApiError::Internal(e.to_string())))?;
        let name = title.filter(|t| !t.is_empty()).unwrap_or_else(|| "Race".to_string());
        match push::push_race_pacing_to_garmin(&ctx.state, &guser, &name, race_date, &splits).await {
            Ok(done) => Ok(json_ok(&done.to_json())),
            Err(PushError::Runtime(m)) => Err(http(StatusCode::BAD_GATEWAY, m)),
            Err(PushError::Value(m) | PushError::Other(m)) => Err(http(StatusCode::BAD_GATEWAY, format!("Garmin error: {m}"))),
        }
    })
    .await
}

// ---- POST /sync/{type} --------------------------------------------------------------------------------------------

/// Starts the sync on a background task and answers at once, like the original's daemon thread.
pub fn trigger_sync(state: &AppState, user: CurrentUser, sync_type: &str) -> Response {
    let (state, uid) = (state.clone(), user.id);
    let kind = sync_type.to_string();
    tokio::spawn(async move {
        let result = match kind.as_str() {
            "activities" => sync::run_activity_sync_for_user(&state, uid, true).await,
            "daily" => sync::run_daily_sync_for_user(&state, uid).await,
            _ => sync::sync_calendar_for_user(&state, uid).await,
        };
        if let Err(e) = result {
            eprintln!("garmin: {kind} sync for user {uid} failed: {}: {}", e.type_name(), e.text());
        }
    });
    axum::Json(json!({"status": "accepted"})).into_response()
}

// ---- test hook ----------------------------------------------------------------------------------------------------

fn canary_json() -> Value {
    let mut doc = serde_json::Map::new();
    for e in canary::get_canary_status() {
        doc.insert(e.source, json!({"ok": e.ok, "present": e.present, "missing": e.missing, "checked_at": e.checked_at}));
    }
    Value::Object(doc)
}

async fn hook_call(state: &AppState, name: &str, kw: &Value) -> Result<Value, Fault> {
    let uid = kw.get("user_id").and_then(Value::as_i64);
    let user = match uid {
        Some(id) => account::load_user(state, id).await?,
        None => None,
    };
    let day = kw.get("date").and_then(Value::as_str).and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
    Ok(match name {
        "sync_activities" => {
            let new = sync::sync_activities(state, user.as_ref()).await?;
            json!({"count": new.len()})
        }
        "sync_daily_summary" => {
            let s = sync::sync_daily_summary(state, day, user.as_ref()).await?;
            json!({"date": s.map(|d| d.date.format("%Y-%m-%d").to_string())})
        }
        "sync_athlete_profile" => json!({"synced": sync::sync_athlete_profile(state, user.as_ref()).await?}),
        "sync_calendar" => json!({"count": sync::sync_calendar(state, user.as_ref()).await?}),
        "backfill_activities" => {
            sync::backfill_activities(state).await?;
            Value::Null
        }
        "backfill_daily_summaries" => {
            sync::backfill_daily_summaries(state).await?;
            Value::Null
        }
        "run_activity_sync_for_user" => {
            sync::run_activity_sync_for_user(state, uid.unwrap_or(0), kw.get("include_calendar").and_then(Value::as_bool).unwrap_or(true)).await?;
            Value::Null
        }
        "run_daily_sync_for_user" => {
            sync::run_daily_sync_for_user(state, uid.unwrap_or(0)).await?;
            Value::Null
        }
        "authenticate_or_flag" => {
            let u = user.ok_or_else(|| Fault::py("AttributeError", "'NoneType' object has no attribute 'id'"))?;
            json!({"authenticated": account::authenticate_or_flag(state, &u).await?})
        }
        "canary" => canary_json(),
        "cooldown" => json!({"in_cooldown": cooldown::in_cooldown(uid.unwrap_or(0)), "step": cooldown::step(uid.unwrap_or(0))}),
        "start_cooldown" => json!({"delay": cooldown::start(uid.unwrap_or(0))}),
        "clear_cooldown" => {
            cooldown::clear(uid.unwrap_or(0));
            Value::Null
        }
        "iter_garmin_users" => json!({"ids": account::iter_garmin_users(state).await?.iter().map(|u| u.id).collect::<Vec<_>>()}),
        other => return Err(Fault::py("ValueError", format!("unknown hook function '{other}'"))),
    })
}

async fn test_hook(State(state): State<AppState>, axum::Json(body): axum::Json<Value>) -> Response {
    let name = body.get("fn").and_then(Value::as_str).unwrap_or_default().to_string();
    let kw = body.get("kwargs").cloned().unwrap_or(Value::Null);
    let doc = match hook_call(&state, &name, &kw).await {
        Ok(result) => json!({"ok": true, "result": result}),
        Err(e) => json!({"ok": false, "error": {"type": e.type_name(), "message": e.text()}}),
    };
    super::pyval::json_response(StatusCode::OK, dumps(&doc))
}
