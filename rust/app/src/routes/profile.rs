//! AI config writes, athlete profile and zone configs (`app/routers/settings.py`).
//!
//! Threshold estimates live in `threshold.rs`. Not ported here: `GET /health-detail` and the Garmin
//! credential routes (see `routes/garmin.rs`).
//!
//! Request bodies follow FastAPI/pydantic exactly (see `pybody`); a body this module cannot
//! judge byte for byte (a NaN, an odd numeric string, a non-JSON content type, ...) is handed
//! to the original untouched, before anything is written, so its answer stands.

mod pybody;
mod threshold;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use chrono::{Datelike, NaiveDate, TimeZone};
use sqlx::sqlite::SqliteArguments;
use sqlx::{Row, SqlitePool};

use self::pybody::{Delegate, Kind, Loaded, Loc, PyError, Spec, Val, V};
use super::pyval::PyVal;
use super::account::ai_config_body;
use super::or_original;
use crate::config::Settings;
use crate::error::ApiError;
use crate::fmt::{iso_date, iso_datetime};
use crate::state::AppState;
use crate::user::CurrentUser;
use crate::{clock, original};

use axum::Router;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/ai-config", ai_config_post())
        .route("/api/v1/athlete-profile", or_original(get(get_profile).post(set_profile)))
        .route("/api/v1/zones", or_original(get(get_zones).put(put_zones)))
        .route("/api/v1/threshold-estimate", or_original(get(threshold::get_estimate)))
        .route("/api/v1/threshold-estimate/apply", or_original(post(threshold::apply_estimate)))
}

/// `GET /ai-config` lives in `account`, whose route already carries the proxy fallback, and axum
/// refuses to merge two method routers that both have one. So this route has none while the
/// account group is mounted; with the account group sent back to the original
/// (`RC_ORIGINAL_ACCOUNT`) it needs its own so GET is not answered 405.
fn ai_config_post() -> axum::routing::MethodRouter<AppState> {
    let route = post(set_ai_config);
    if super::killed("account") { or_original(route) } else { route }
}

// ---------------------------------------------------------------- request bodies

fn reply(status: StatusCode, body: String) -> Response {
    (status, [(header::CONTENT_TYPE, "application/json")], body).into_response()
}

fn unprocessable(errors: &[PyError]) -> Response {
    reply(StatusCode::UNPROCESSABLE_ENTITY, pybody::detail(errors))
}

/// A body FastAPI would hand to pydantic as JSON, with the request kept in case it must go to
/// the original after all.
struct Incoming {
    json: PyVal,
    parts: Parts,
    bytes: Bytes,
}

async fn hand_over(state: &AppState, parts: Parts, bytes: Bytes) -> Response {
    original::proxy(State(state.original.clone()), Request::from_parts(parts, Body::from(bytes))).await
}

impl Incoming {
    async fn delegate(self, state: &AppState) -> Response {
        hand_over(state, self.parts, self.bytes).await
    }
}

/// Read the body the way FastAPI does. `Err` is the final response: a 422 for an empty or
/// unparseable body, or the original's answer for what this port does not judge.
async fn incoming(state: &AppState, req: Request) -> Result<Incoming, Box<Response>> {
    let (parts, body) = req.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        return Err(Box::new(StatusCode::BAD_REQUEST.into_response()));
    };
    if bytes.is_empty() {
        return Err(Box::new(unprocessable(&[PyError::body_missing()])));
    }
    let content_type = match parts.headers.get(header::CONTENT_TYPE).map(|v| v.to_str()) {
        None => None,
        Some(Ok(text)) => Some(text),
        Some(Err(_)) => return Err(Box::new(hand_over(state, parts, bytes).await)),
    };
    if !pybody::is_json_content_type(content_type) {
        return Err(Box::new(hand_over(state, parts, bytes).await));
    }
    match pybody::loads(&bytes) {
        Err(Delegate) => Err(Box::new(hand_over(state, parts, bytes).await)),
        Ok(Loaded::Invalid { pos, msg }) => Err(Box::new(reply(StatusCode::UNPROCESSABLE_ENTITY, PyError::json_invalid(pos, msg)))),
        Ok(Loaded::BadBody) => Err(Box::new(ApiError::bad_request("There was an error parsing the body").into_response())),
        Ok(Loaded::Json(PyVal::Null)) => Err(Box::new(unprocessable(&[PyError::body_missing()]))),
        Ok(Loaded::Json(json)) => Ok(Incoming { json, parts, bytes }),
    }
}

fn body_loc() -> Vec<Loc> {
    vec![Loc::Key("body".to_string())]
}

/// The body as one pydantic model's fields; `Err` is the final response.
async fn model_body(state: &AppState, req: Request, specs: &[Spec]) -> Result<Vec<Option<Val>>, Box<Response>> {
    let inc = incoming(state, req).await?;
    let mut errors = Vec::new();
    let vals = match pybody::validate_model(&inc.json, &body_loc(), specs, &mut errors) {
        Ok(vals) => vals,
        Err(Delegate) => return Err(Box::new(inc.delegate(state).await)),
    };
    if errors.is_empty() { Ok(vals) } else { Err(Box::new(unprocessable(&errors))) }
}

// ---------------------------------------------------------------- shared helpers

fn bind_val<'q>(
    query: sqlx::query::Query<'q, sqlx::Sqlite, SqliteArguments<'q>>,
    val: &Val,
) -> sqlx::query::Query<'q, sqlx::Sqlite, SqliteArguments<'q>> {
    match val {
        Val::Null => query.bind(None::<String>),
        Val::Str(s) => query.bind(s.clone()),
        Val::Int(n) => query.bind(*n),
        Val::Float(f) => query.bind(*f),
    }
}

/// `round(x, 1)`: correctly rounded decimal, ties to even (RULES.md).
fn round1(x: f64) -> f64 {
    format!("{x:.1}").parse().unwrap_or(x)
}

/// `app/utils.py::local_today`: today in the configured TIMEZONE; an unknown name falls back to
/// the system date.
fn local_today(settings: &Settings) -> NaiveDate {
    let now = clock::utc_now();
    match settings.timezone.parse::<chrono_tz::Tz>() {
        Ok(tz) => chrono::Utc.from_utc_datetime(&now).with_timezone(&tz).date_naive(),
        Err(_) => chrono::Local.from_utc_datetime(&now).date_naive(),
    }
}

/// `app/utils.py::calculate_age`.
fn calculate_age(dob: NaiveDate, today: NaiveDate) -> Option<i32> {
    let before_birthday = (today.month(), today.day()) < (dob.month(), dob.day());
    let years = today.year() - dob.year() - i32::from(before_birthday);
    (years >= 0).then_some(years)
}

// ---------------------------------------------------------------- POST /ai-config

const AI_CONFIG: [Spec; 2] = [
    Spec { name: "provider", kind: Kind::Str, nullable: false, required: true },
    Spec { name: "model", kind: Kind::Str, nullable: false, required: true },
];

async fn set_ai_config(State(state): State<AppState>, user: CurrentUser, req: Request) -> Result<Response, ApiError> {
    let vals = match model_body(&state, req, &AI_CONFIG).await {
        Ok(vals) => vals,
        Err(response) => return Ok(*response),
    };
    let (Some(Val::Str(provider)), Some(Val::Str(model))) = (&vals[0], &vals[1]) else {
        return Err(ApiError::Internal("validated ai-config body lacks provider/model".into()));
    };
    let Some(allowed) = state.settings.available_models.get(provider) else {
        return Err(ApiError::bad_request(format!("Unknown provider: {provider}")));
    };
    if !allowed.as_array().is_some_and(|list| list.iter().any(|m| m.as_str() == Some(model))) {
        return Err(ApiError::bad_request(format!("Model {model} not valid for {provider}")));
    }

    let mut tx = state.db.begin().await?;
    for (key, value) in [("ai_provider", provider), ("ai_model", model)] {
        let existing: Option<(i64, Option<String>)> =
            sqlx::query_as("SELECT id, value FROM sync_status WHERE user_id = ? AND key = ? LIMIT 1")
                .bind(user.id)
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?;
        let now = clock::db_timestamp(clock::utc_now());
        match existing {
            // The ORM writes nothing (and does not touch updated_at) when the value is unchanged.
            Some((_, old)) if old.as_deref() == Some(value.as_str()) => {}
            Some((id, _)) => {
                sqlx::query("UPDATE sync_status SET value = ?, updated_at = ? WHERE id = ?")
                    .bind(value)
                    .bind(now)
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            None => {
                sqlx::query("INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (?, ?, ?, ?)")
                    .bind(user.id)
                    .bind(key)
                    .bind(value)
                    .bind(now)
                    .execute(&mut *tx)
                    .await?;
            }
        }
    }
    tx.commit().await?;
    Ok(axum::Json(ai_config_body(&state, provider, model)).into_response())
}

// ---------------------------------------------------------------- athlete profile

const fn field(name: &'static str, kind: Kind) -> Spec {
    Spec { name, kind, nullable: true, required: false }
}

/// `AthleteProfileRequest` / the `athlete_profiles` columns, in the model's field order.
const PROFILE: [Spec; 24] = [
    field("name", Kind::Str),
    field("date_of_birth", Kind::Date),
    field("weight_kg", Kind::Float),
    field("goal_race", Kind::Str),
    field("goal_race_date", Kind::Date),
    field("threshold_pace_min_km", Kind::Float),
    field("threshold_hr", Kind::Int),
    field("threshold_power", Kind::Int),
    field("max_hr", Kind::Int),
    field("resting_hr", Kind::Int),
    field("injury_history", Kind::Str),
    field("weekly_availability", Kind::Str),
    field("training_preferences", Kind::Str),
    field("training_volume", Kind::Str),
    field("difficulty", Kind::Str),
    field("running_ability", Kind::Str),
    field("elevation_profile", Kind::Str),
    field("weekly_mileage_km", Kind::Float),
    field("longest_run_km", Kind::Float),
    field("runs_per_week", Kind::Int),
    field("available_days", Kind::Str),
    field("long_run_day", Kind::Str),
    field("race_times_json", Kind::Str),
    field("target_weekly_km", Kind::Float),
];

/// Name, date of birth and weight come from Garmin: client values are validated, then ignored.
const GARMIN_MANAGED: [&str; 3] = ["name", "date_of_birth", "weight_kg"];

struct ProfileRow {
    id: i64,
    vals: Vec<Val>,
    created_at: Option<String>,
    updated_at: Option<String>,
}

async fn load_profile(db: &SqlitePool, user_id: i64) -> Result<Option<ProfileRow>, ApiError> {
    let columns: Vec<String> = PROFILE
        .iter()
        .map(|s| match s.kind {
            Kind::Str | Kind::Date => format!("CAST({} AS TEXT)", s.name),
            Kind::Int => format!("CAST({} AS INTEGER)", s.name),
            Kind::Float => format!("CAST({} AS REAL)", s.name),
        })
        .collect();
    let sql = format!(
        "SELECT id, {}, CAST(created_at AS TEXT), CAST(updated_at AS TEXT) FROM athlete_profiles WHERE user_id = ? LIMIT 1",
        columns.join(", ")
    );
    let Some(row) = sqlx::query(&sql).bind(user_id).fetch_optional(db).await? else {
        return Ok(None);
    };
    let mut vals = Vec::with_capacity(PROFILE.len());
    for (i, spec) in PROFILE.iter().enumerate() {
        let at = i + 1;
        vals.push(match spec.kind {
            Kind::Str | Kind::Date => row.try_get::<Option<String>, _>(at)?.map_or(Val::Null, Val::Str),
            Kind::Int => row.try_get::<Option<i64>, _>(at)?.map_or(Val::Null, Val::Int),
            Kind::Float => row.try_get::<Option<f64>, _>(at)?.map_or(Val::Null, Val::Float),
        });
    }
    Ok(Some(ProfileRow {
        id: row.try_get(0)?,
        vals,
        created_at: row.try_get(PROFILE.len() + 1)?,
        updated_at: row.try_get(PROFILE.len() + 2)?,
    }))
}

fn push_val(out: &mut String, kind: Kind, val: &Val) {
    match val {
        Val::Null => out.push_str("null"),
        Val::Str(s) if kind == Kind::Date => match iso_date(s) {
            Some(date) => out.push_str(&pybody::json_str(&date)),
            None => out.push_str("null"),
        },
        Val::Str(s) => out.push_str(&pybody::json_str(s)),
        Val::Int(n) => out.push_str(&n.to_string()),
        Val::Float(f) => out.push_str(&pybody::py_float(*f)),
    }
}

fn push_datetime(out: &mut String, stored: Option<&str>) {
    match stored.and_then(iso_datetime) {
        Some(text) => out.push_str(&pybody::json_str(&text)),
        None => out.push_str("null"),
    }
}

/// `AthleteProfileResponse`, with `age` derived from the date of birth.
fn profile_json(row: &ProfileRow, today: NaiveDate) -> String {
    let mut out = format!(r#"{{"id":{}"#, row.id);
    for (spec, val) in PROFILE.iter().zip(&row.vals) {
        out.push_str(&format!(",\"{}\":", spec.name));
        push_val(&mut out, spec.kind, val);
        if spec.name == "date_of_birth" {
            let dob = match val {
                Val::Str(s) => s.get(..10).and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()),
                _ => None,
            };
            match dob.and_then(|d| calculate_age(d, today)) {
                Some(age) => out.push_str(&format!(r#","age":{age}"#)),
                None => out.push_str(r#","age":null"#),
            }
        }
    }
    out.push_str(r#","created_at":"#);
    push_datetime(&mut out, row.created_at.as_deref());
    out.push_str(r#","updated_at":"#);
    push_datetime(&mut out, row.updated_at.as_deref());
    out.push('}');
    out
}

async fn get_profile(State(state): State<AppState>, user: CurrentUser) -> Result<Response, ApiError> {
    let body = match load_profile(&state.db, user.id).await? {
        Some(row) => profile_json(&row, local_today(&state.settings)),
        None => "null".to_string(),
    };
    Ok(reply(StatusCode::OK, body))
}

async fn set_profile(State(state): State<AppState>, user: CurrentUser, req: Request) -> Result<Response, ApiError> {
    let vals = match model_body(&state, req, &PROFILE).await {
        Ok(vals) => vals,
        Err(response) => return Ok(*response),
    };
    // `model_dump(exclude_unset=True)` minus the Garmin-managed fields: what the client named.
    let updates: Vec<(&Spec, &Val)> = PROFILE
        .iter()
        .zip(&vals)
        .filter(|(spec, _)| !GARMIN_MANAGED.contains(&spec.name))
        .filter_map(|(spec, val)| val.as_ref().map(|v| (spec, v)))
        .collect();

    let now = || clock::db_timestamp(clock::utc_now());
    match load_profile(&state.db, user.id).await? {
        None => {
            let mut names = vec!["user_id"];
            names.extend(updates.iter().map(|(spec, _)| spec.name));
            names.extend(["created_at", "updated_at"]);
            let marks = vec!["?"; names.len()].join(", ");
            let sql = format!("INSERT INTO athlete_profiles ({}) VALUES ({marks})", names.join(", "));
            let mut query = sqlx::query(&sql).bind(user.id);
            for (_, val) in &updates {
                query = bind_val(query, val);
            }
            query.bind(now()).bind(now()).execute(&state.db).await?;
        }
        Some(stored) => {
            // The ORM writes only columns whose value differs, and bumps updated_at only then.
            let changed: Vec<(&Spec, &Val)> = updates
                .iter()
                .filter(|(spec, val)| {
                    let at = PROFILE.iter().position(|s| s.name == spec.name);
                    at.is_none_or(|i| stored.vals[i] != **val)
                })
                .copied()
                .collect();
            if !changed.is_empty() {
                let sets: Vec<String> = changed.iter().map(|(spec, _)| format!("{} = ?", spec.name)).collect();
                let sql = format!("UPDATE athlete_profiles SET {}, updated_at = ? WHERE id = ?", sets.join(", "));
                let mut query = sqlx::query(&sql);
                for (_, val) in &changed {
                    query = bind_val(query, val);
                }
                query.bind(now()).bind(stored.id).execute(&state.db).await?;
            }
        }
    }
    let Some(row) = load_profile(&state.db, user.id).await? else {
        return Err(ApiError::Internal("athlete profile missing after write".into()));
    };
    Ok(reply(StatusCode::OK, profile_json(&row, local_today(&state.settings))))
}

// ---------------------------------------------------------------- zones

const ZONE_UPDATE: [Spec; 6] = [
    Spec { name: "zone_type", kind: Kind::Str, nullable: false, required: true },
    Spec { name: "zone_number", kind: Kind::Int, nullable: false, required: true },
    field("zone_name", Kind::Str),
    field("zone_color", Kind::Str),
    field("min_pct", Kind::Float),
    field("max_pct", Kind::Float),
];

struct ZoneRow {
    id: i64,
    zone_type: String,
    zone_number: i64,
    zone_name: String,
    zone_color: String,
    min_pct: Option<f64>,
    max_pct: Option<f64>,
}

/// `threshold * pct / 100`, rounded to one decimal, when the threshold is set and positive.
fn zone_bound(threshold: Option<f64>, pct: Option<f64>) -> Option<f64> {
    let threshold = threshold.filter(|t| *t > 0.0)?;
    Some(round1(threshold * pct? / 100.0))
}

fn push_opt_float(out: &mut String, value: Option<f64>) {
    match value {
        Some(f) => out.push_str(&pybody::py_float(f)),
        None => out.push_str("null"),
    }
}

fn push_zones(out: &mut String, zones: &[&ZoneRow], threshold: Option<f64>) {
    out.push('[');
    for (i, z) in zones.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            r#"{{"id":{},"zone_type":{},"zone_number":{},"zone_name":{},"zone_color":{},"min_pct":"#,
            z.id,
            pybody::json_str(&z.zone_type),
            z.zone_number,
            pybody::json_str(&z.zone_name),
            pybody::json_str(&z.zone_color),
        ));
        push_opt_float(out, z.min_pct);
        out.push_str(r#","max_pct":"#);
        push_opt_float(out, z.max_pct);
        out.push_str(r#","computed_min":"#);
        push_opt_float(out, zone_bound(threshold, z.min_pct));
        out.push_str(r#","computed_max":"#);
        push_opt_float(out, zone_bound(threshold, z.max_pct));
        out.push('}');
    }
    out.push(']');
}

type ZoneTuple = (i64, String, i64, String, String, Option<f64>, Option<f64>);

/// `_build_zones_response`.
async fn zones_body(db: &SqlitePool, user_id: i64) -> Result<String, ApiError> {
    let thresholds: Option<(Option<i64>, Option<f64>, Option<i64>)> = sqlx::query_as(
        "SELECT CAST(threshold_hr AS INTEGER), CAST(threshold_pace_min_km AS REAL), CAST(threshold_power AS INTEGER) \
         FROM athlete_profiles WHERE user_id = ? LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(db)
    .await?;
    let (hr, pace, power) = thresholds.unwrap_or((None, None, None));
    let rows: Vec<ZoneTuple> = sqlx::query_as(
        "SELECT id, zone_type, zone_number, zone_name, zone_color, CAST(min_pct AS REAL), CAST(max_pct AS REAL) \
         FROM zone_configs WHERE user_id = ? ORDER BY zone_type, zone_number",
    )
    .bind(user_id)
    .fetch_all(db)
    .await?;
    let zones: Vec<ZoneRow> = rows
        .into_iter()
        .map(|(id, zone_type, zone_number, zone_name, zone_color, min_pct, max_pct)| ZoneRow {
            id,
            zone_type,
            zone_number,
            zone_name,
            zone_color,
            min_pct,
            max_pct,
        })
        .collect();
    let of_type = |kind: &str| zones.iter().filter(|z| z.zone_type == kind).collect::<Vec<_>>();

    let mut out = String::from(r#"{"hr":"#);
    push_zones(&mut out, &of_type("hr"), hr.map(|n| n as f64));
    out.push_str(r#","pace":"#);
    push_zones(&mut out, &of_type("pace"), pace);
    out.push_str(r#","power":"#);
    push_zones(&mut out, &of_type("power"), power.map(|n| n as f64));
    out.push_str(r#","threshold_hr":"#);
    out.push_str(&hr.map_or("null".to_string(), |n| n.to_string()));
    out.push_str(r#","threshold_pace_min_km":"#);
    push_opt_float(&mut out, pace);
    out.push_str(r#","threshold_power":"#);
    out.push_str(&power.map_or("null".to_string(), |n| n.to_string()));
    out.push('}');
    Ok(out)
}

async fn get_zones(State(state): State<AppState>, user: CurrentUser) -> Result<Response, ApiError> {
    Ok(reply(StatusCode::OK, zones_body(&state.db, user.id).await?))
}

/// One `ZoneConfigUpdate`; `min_pct`/`max_pct` are `Some` when the client named them (even as null).
struct ZoneUpdate {
    zone_type: String,
    zone_number: i64,
    zone_name: Option<String>,
    zone_color: Option<String>,
    min_pct: Option<Option<f64>>,
    max_pct: Option<Option<f64>>,
}

fn named_str(val: &Option<Val>) -> Option<String> {
    match val {
        Some(Val::Str(s)) => Some(s.clone()),
        _ => None,
    }
}

fn named_float(val: &Option<Val>) -> Option<Option<f64>> {
    match val {
        Some(Val::Float(f)) => Some(Some(*f)),
        Some(Val::Null) => Some(None),
        _ => None,
    }
}

/// `ZoneConfigBulkUpdate`: the updates, or pydantic's errors.
fn parse_zone_updates(json: &PyVal) -> V<Result<Vec<ZoneUpdate>, Vec<PyError>>> {
    let mut errors = Vec::new();
    let mut updates = Vec::new();
    let loc = body_loc();
    if let Some(items) = pybody::list_field(json, &loc, "zones", &mut errors) {
        for (i, item) in items.iter().enumerate() {
            let item_loc = [loc.clone(), vec![Loc::Key("zones".to_string()), Loc::Idx(i)]].concat();
            let vals = pybody::validate_model(item, &item_loc, &ZONE_UPDATE, &mut errors)?;
            if let (Some(Val::Str(zone_type)), Some(Val::Int(zone_number))) = (&vals[0], &vals[1]) {
                updates.push(ZoneUpdate {
                    zone_type: zone_type.clone(),
                    zone_number: *zone_number,
                    zone_name: named_str(&vals[2]),
                    zone_color: named_str(&vals[3]),
                    min_pct: named_float(&vals[4]),
                    max_pct: named_float(&vals[5]),
                });
            }
        }
    }
    Ok(if errors.is_empty() { Ok(updates) } else { Err(errors) })
}

async fn put_zones(State(state): State<AppState>, user: CurrentUser, req: Request) -> Result<Response, ApiError> {
    let inc = match incoming(&state, req).await {
        Ok(inc) => inc,
        Err(response) => return Ok(*response),
    };
    let updates = match parse_zone_updates(&inc.json) {
        Ok(Ok(updates)) => updates,
        Ok(Err(errors)) => return Ok(unprocessable(&errors)),
        Err(Delegate) => return Ok(inc.delegate(&state).await),
    };

    let mut tx = state.db.begin().await?;
    for zu in &updates {
        let found: Option<i64> =
            sqlx::query_scalar("SELECT id FROM zone_configs WHERE user_id = ? AND zone_type = ? AND zone_number = ? LIMIT 1")
                .bind(user.id)
                .bind(&zu.zone_type)
                .bind(zu.zone_number)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(id) = found else { continue };
        let mut sets: Vec<&str> = Vec::new();
        let mut vals: Vec<Val> = Vec::new();
        let mut put = |column: &'static str, val: Val| {
            sets.push(column);
            vals.push(val);
        };
        if let Some(name) = &zu.zone_name {
            put("zone_name = ?", Val::Str(name.clone()));
        }
        if let Some(color) = &zu.zone_color {
            put("zone_color = ?", Val::Str(color.clone()));
        }
        if let Some(min) = zu.min_pct {
            put("min_pct = ?", min.map_or(Val::Null, Val::Float));
        }
        if let Some(max) = zu.max_pct {
            put("max_pct = ?", max.map_or(Val::Null, Val::Float));
        }
        if sets.is_empty() {
            continue;
        }
        let sql = format!("UPDATE zone_configs SET {} WHERE id = ?", sets.join(", "));
        let mut query = sqlx::query(&sql);
        for val in &vals {
            query = bind_val(query, val);
        }
        query.bind(id).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(reply(StatusCode::OK, zones_body(&state.db, user.id).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap_or_default()
    }

    #[test]
    fn age_counts_whole_years() {
        let dob = date(1990, 4, 12);
        assert_eq!(calculate_age(dob, date(2026, 6, 23)), Some(36));
        assert_eq!(calculate_age(dob, date(2026, 4, 11)), Some(35));
        assert_eq!(calculate_age(dob, date(2026, 4, 12)), Some(36));
        assert_eq!(calculate_age(dob, date(1989, 1, 1)), None);
    }

    #[test]
    fn zone_bounds_round_like_python() {
        assert_eq!(zone_bound(Some(170.0), Some(81.0)), Some(137.7));
        assert_eq!(zone_bound(Some(170.0), Some(103.0)), Some(175.1));
        assert_eq!(zone_bound(Some(4.3), Some(115.0)), Some(4.9));
        assert_eq!(zone_bound(Some(300.0), Some(55.0)), Some(165.0));
        assert_eq!(zone_bound(Some(0.0), Some(50.0)), None);
        assert_eq!(zone_bound(None, Some(50.0)), None);
        assert_eq!(zone_bound(Some(170.0), None), None);
        // Exact ties go to the even digit: 0.25 and 0.75 are exact in binary.
        assert_eq!(round1(0.25), 0.2);
        assert_eq!(round1(0.75), 0.8);
    }

    fn zone(id: i64, min: Option<f64>, max: Option<f64>) -> ZoneRow {
        ZoneRow { id, zone_type: "hr".into(), zone_number: id, zone_name: "Easy".into(), zone_color: "#fff".into(), min_pct: min, max_pct: max }
    }

    #[test]
    fn zones_serialise_in_model_order() {
        let z = zone(2, Some(81.0), None);
        let mut out = String::new();
        push_zones(&mut out, &[&z], Some(170.0));
        assert_eq!(
            out,
            r##"[{"id":2,"zone_type":"hr","zone_number":2,"zone_name":"Easy","zone_color":"#fff","min_pct":81.0,"max_pct":null,"computed_min":137.7,"computed_max":null}]"##
        );
    }

    #[test]
    fn profile_serialises_in_model_order() {
        let mut vals = vec![Val::Null; PROFILE.len()];
        vals[0] = Val::Str("Alex".into());
        vals[1] = Val::Str("1990-04-12".into());
        vals[2] = Val::Float(68.0);
        vals[6] = Val::Int(170);
        let row = ProfileRow {
            id: 1,
            vals,
            created_at: Some("2026-06-23 15:53:03.555181".into()),
            updated_at: Some("2026-06-23 15:53:03".into()),
        };
        let json = profile_json(&row, date(2026, 6, 23));
        assert!(json.starts_with(r#"{"id":1,"name":"Alex","date_of_birth":"1990-04-12","age":36,"weight_kg":68.0,"goal_race":null,"#));
        assert!(json.contains(r#""threshold_hr":170,"#));
        assert!(json.ends_with(r#""created_at":"2026-06-23T15:53:03.555181","updated_at":"2026-06-23T15:53:03"}"#));
    }

    fn updates_of(body: &str) -> V<Result<Vec<ZoneUpdate>, Vec<PyError>>> {
        let Ok(Loaded::Json(json)) = pybody::loads(body.as_bytes()) else { panic!("bad test json") };
        parse_zone_updates(&json)
    }

    #[test]
    fn zone_update_tracks_named_fields() {
        let parsed = updates_of(r#"{"zones":[{"zone_type":"hr","zone_number":2.0,"min_pct":null,"max_pct":90,"zone_name":null}]}"#);
        let Ok(Ok(updates)) = parsed else { panic!("should validate") };
        assert_eq!(updates.len(), 1);
        let zu = &updates[0];
        assert_eq!((zu.zone_type.as_str(), zu.zone_number), ("hr", 2));
        assert_eq!(zu.min_pct, Some(None));
        assert_eq!(zu.max_pct, Some(Some(90.0)));
        assert_eq!(zu.zone_name, None);
    }

    #[test]
    fn zone_update_errors_name_the_item() {
        let Ok(Err(errors)) = updates_of(r#"{"zones":[{"zone_type":"hr"},5]}"#) else { panic!("should fail") };
        assert_eq!(
            pybody::detail(&errors),
            r#"{"detail":[{"type":"missing","loc":["body","zones",0,"zone_number"],"msg":"Field required","input":{"zone_type":"hr"}},{"type":"model_attributes_type","loc":["body","zones",1],"msg":"Input should be a valid dictionary or object to extract fields from","input":5}]}"#
        );
    }
}
