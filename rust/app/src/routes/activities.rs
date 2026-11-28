//! Activity list, detail, RPE update and the analyze trigger (`app/routers/activities.py`). `POST
//! /activities/{id}/analyze` only ENQUEUES an `analyze_activity` job (`coach/jobs.rs` runs it).

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, patch, post};
use serde_json::{Value, json};
use sqlx::Row;
use sqlx::sqlite::SqliteRow;

use super::or_original;
use crate::clock;
use crate::error::ApiError;
use crate::fmt;
use crate::state::AppState;
use crate::user::CurrentUser;

pub mod adherence;
pub mod detail;
pub mod pyval;
pub mod records;
pub mod streams;
pub mod utils;

use pyval::{Echo, IntField, LoadsError, Py, PyInt, int_from_json, int_param, json_response, query_params, unprocessable};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/activities", or_original(get(list)))
        .route("/api/v1/activities/{activity_id}", or_original(get(detail::detail)))
        .route("/api/v1/activities/{activity_id}/rpe", or_original(patch(set_rpe)))
        .route("/api/v1/activities/{activity_id}/analyze", or_original(post(analyze)))
}

/// `POST /activities/{id}/analyze` (activities.py:231): queue an AI analysis of one of the user's activities.
async fn analyze(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(raw_id): Path<String>,
) -> Result<Response, ApiError> {
    let id = match int_param("path", "activity_id", &raw_id, None, None) {
        Ok(id) => id,
        Err(e) => return Ok(unprocessable(vec![e])),
    };
    let Some(id) = id.to_i64() else {
        return Err(ApiError::Internal("id out of range".into()));
    };
    let found: Option<i64> = sqlx::query_scalar("SELECT id FROM activities WHERE id = ? AND user_id = ? LIMIT 1")
        .bind(id)
        .bind(user.id)
        .fetch_optional(&state.db)
        .await?;
    if found.is_none() {
        return Err(ApiError::not_found("Activity not found"));
    }
    let job_id = crate::coach::jobs::enqueue_job(&state.db, "analyze_activity", &json!({ "activity_id": id }), user.id).await?;
    Ok(json_response(StatusCode::OK, &json!({ "status": "queued", "job_id": job_id })))
}

// ---- row access --------------------------------------------------------------------------------
// Columns are read unchecked: SQLite may hold an INTEGER in a REAL column (and the reverse), and
// SQLAlchemy/pydantic coerce by the declared type, not by the stored one.

pub fn get_f(row: &SqliteRow, col: &str) -> Result<Option<f64>, ApiError> {
    Ok(row.try_get_unchecked::<Option<f64>, _>(col)?)
}

pub fn get_i(row: &SqliteRow, col: &str) -> Result<Option<i64>, ApiError> {
    Ok(row.try_get_unchecked::<Option<i64>, _>(col)?)
}

pub fn get_s(row: &SqliteRow, col: &str) -> Result<Option<String>, ApiError> {
    Ok(row.try_get_unchecked::<Option<String>, _>(col)?)
}

pub fn opt_f(x: Option<f64>) -> Value {
    x.filter(|v| v.is_finite()).map_or(Value::Null, |v| json!(v))
}

pub fn opt_i(x: Option<i64>) -> Value {
    x.map_or(Value::Null, |v| json!(v))
}

pub fn opt_s(x: Option<String>) -> Value {
    x.map_or(Value::Null, Value::String)
}

/// A stored datetime as pydantic serialises it.
pub fn dt_json(stored: Option<String>) -> Result<Value, ApiError> {
    match stored {
        None => Ok(Value::Null),
        Some(s) => fmt::iso_datetime(&s)
            .map(Value::String)
            .ok_or_else(|| ApiError::Internal(format!("bad datetime {s:?}"))),
    }
}

/// Python's `str(datetime)` of a stored datetime (used by the exports).
pub fn dt_str(stored: &str) -> Option<String> {
    fmt::iso_datetime(stored).map(|s| s.replace('T', " "))
}

// ---- the summary row (ActivitySummary) -----------------------------------------------------------

pub const SUMMARY_COLUMNS: &str = "id, garmin_id, activity_type, name, started_at, duration_sec, distance_m, \
    avg_hr, max_hr, avg_pace_min_km, calories, elevation_gain";

pub struct Summary {
    pub id: i64,
    pub garmin_id: Option<i64>,
    pub activity_type: Option<String>,
    pub name: Option<String>,
    pub started_at: Option<String>,
    pub duration_sec: Option<f64>,
    pub distance_m: Option<f64>,
    pub avg_hr: Option<i64>,
    pub max_hr: Option<i64>,
    pub avg_pace_min_km: Option<f64>,
    pub calories: Option<f64>,
    pub elevation_gain: Option<f64>,
}

impl Summary {
    pub fn from_row(row: &SqliteRow) -> Result<Self, ApiError> {
        Ok(Self {
            id: row.try_get_unchecked("id")?,
            garmin_id: get_i(row, "garmin_id")?,
            activity_type: get_s(row, "activity_type")?,
            name: get_s(row, "name")?,
            started_at: get_s(row, "started_at")?,
            duration_sec: get_f(row, "duration_sec")?,
            distance_m: get_f(row, "distance_m")?,
            avg_hr: get_i(row, "avg_hr")?,
            max_hr: get_i(row, "max_hr")?,
            avg_pace_min_km: get_f(row, "avg_pace_min_km")?,
            calories: get_f(row, "calories")?,
            elevation_gain: get_f(row, "elevation_gain")?,
        })
    }

    /// `ActivitySummary` as the API serialises it.
    pub fn to_json(&self, personal_records: Option<Vec<Value>>) -> Result<Value, ApiError> {
        Ok(json!({
            "id": self.id,
            "garmin_id": opt_i(self.garmin_id),
            "activity_type": opt_s(self.activity_type.clone()),
            "name": opt_s(self.name.clone()),
            "started_at": dt_json(self.started_at.clone())?,
            "duration_sec": opt_f(self.duration_sec),
            "distance_m": opt_f(self.distance_m),
            "avg_hr": opt_i(self.avg_hr),
            "max_hr": opt_i(self.max_hr),
            "avg_pace_min_km": opt_f(self.avg_pace_min_km),
            "calories": opt_f(self.calories),
            "elevation_gain": opt_f(self.elevation_gain),
            "workout_tag": null,
            "matched_plan_day_id": null,
            "personal_records": personal_records.map_or(Value::Null, Value::Array),
        }))
    }
}

fn offset_error() -> ApiError {
    // SQLite cannot bind the offset: sqlite3/SQLAlchemy raise OverflowError, FastAPI answers 500.
    ApiError::Internal("offset out of range".into())
}

// ---- GET /activities -----------------------------------------------------------------------------

async fn list(State(state): State<AppState>, user: CurrentUser, RawQuery(raw): RawQuery) -> Result<Response, ApiError> {
    let params = query_params(raw.as_deref());
    let param = |name: &str| params.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
    let page = param("page").map_or(Ok(PyInt::Small(1)), |v| int_param("query", "page", v, Some(1), None));
    let limit = param("limit").map_or(Ok(PyInt::Small(20)), |v| int_param("query", "limit", v, Some(1), Some(100)));
    let (PyInt::Small(page), PyInt::Small(limit)) = (match (page, limit) {
        (Ok(p), Ok(l)) => (p, l),
        (p, l) => return Ok(unprocessable(p.err().into_iter().chain(l.err()).collect())),
    }) else {
        return Err(offset_error());
    };
    let kind = param("type").filter(|t| !t.is_empty());
    let offset = i64::try_from((page - 1) * limit).map_err(|_| offset_error())?;
    let limit = i64::try_from(limit).map_err(|_| offset_error())?;

    let mut sql = format!("SELECT {SUMMARY_COLUMNS} FROM activities WHERE user_id = ?");
    if kind.is_some() {
        sql.push_str(" AND activity_type = ?");
    }
    sql.push_str(" ORDER BY started_at DESC LIMIT ? OFFSET ?");
    let mut q = sqlx::query(&sql).bind(user.id);
    if let Some(k) = kind {
        q = q.bind(k.to_string());
    }
    let rows = q.bind(limit).bind(offset).fetch_all(&state.db).await?;
    let summaries = rows.iter().map(Summary::from_row).collect::<Result<Vec<_>, _>>()?;
    let ids: Vec<i64> = summaries.iter().map(|s| s.id).collect();
    let mut by_activity = records::by_activity(&state, user.id, &ids).await?;
    let out = summaries
        .iter()
        .map(|s| s.to_json(by_activity.remove(&s.id).filter(|v| !v.is_empty())))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json_response(StatusCode::OK, &Value::Array(out)))
}

// ---- PATCH /activities/{id}/rpe -----------------------------------------------------------------

/// How FastAPI reads the body of a route with one pydantic-model parameter.
enum Body {
    Missing,
    Json(Py),
    /// A body sent with a non-JSON content type: validated as the raw text.
    Raw(String),
}

fn is_json_content_type(headers: &HeaderMap) -> bool {
    let Some(ct) = headers.get("content-type").and_then(|v| v.to_str().ok()) else {
        return true; // no content type: FastAPI tries JSON
    };
    let main = ct.split(';').next().unwrap_or("").trim().to_lowercase();
    match main.split_once('/') {
        Some(("application", sub)) => sub == "json" || sub.ends_with("+json"),
        _ => false,
    }
}

fn unencodable() -> ApiError {
    // Python cannot JSON-encode the echoed input (NaN, a lone surrogate): a bare 500.
    ApiError::Internal("response cannot be encoded".into())
}

async fn set_rpe(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(raw_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let mut lone_surrogate = false;
    let parsed = if body.is_empty() {
        Body::Missing
    } else if is_json_content_type(&headers) {
        let Ok(text) = std::str::from_utf8(body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&body)) else {
            return Err(ApiError::bad_request("There was an error parsing the body"));
        };
        match pyval::loads(text) {
            Ok(d) => {
                lone_surrogate = d.lone_surrogate;
                Body::Json(d.value)
            }
            Err(LoadsError::Json(e)) => return Ok(unprocessable(vec![pyval::json_invalid(&e)])),
            Err(LoadsError::BadBody) => return Err(ApiError::bad_request("There was an error parsing the body")),
        }
    } else {
        Body::Raw(String::from_utf8_lossy(&body).into_owned())
    };

    let mut errors = Vec::new();
    let id = int_param("path", "activity_id", &raw_id, None, None)
        .map_err(|e| errors.push(e))
        .ok();
    let mut rpe = None;
    match &parsed {
        Body::Missing | Body::Json(Py::Null) => errors.push(pyval::missing(json!(["body"]), Value::Null)),
        Body::Raw(text) => errors.push(pyval::not_an_object(json!(text))),
        Body::Json(whole @ Py::Dict(d)) => match d.iter().find(|(k, _)| k == "rpe") {
            None => errors.push(pyval::missing(json!(["body", "rpe"]), whole.echo().ok_or_else(unencodable)?)),
            Some((_, v)) => match int_from_json(v, json!(["body", "rpe"]), 1, 10) {
                IntField::Ok(n) => rpe = Some(n),
                IntField::Invalid(e) => errors.push(e),
                IntField::Unencodable => return Err(unencodable()),
            },
        },
        Body::Json(other) => errors.push(pyval::not_an_object(other.echo().ok_or_else(unencodable)?)),
    }
    if !errors.is_empty() {
        if lone_surrogate {
            return Err(unencodable());
        }
        return Ok(unprocessable(errors));
    }
    let (Some(id), Some(rpe)) = (id.and_then(PyInt::to_i64), rpe.and_then(|n| i64::try_from(n).ok())) else {
        return Err(ApiError::Internal("id out of range".into()));
    };

    let found: Option<i64> = sqlx::query_scalar("SELECT id FROM activities WHERE id = ? AND user_id = ? LIMIT 1")
        .bind(id)
        .bind(user.id)
        .fetch_optional(&state.db)
        .await?;
    if found.is_none() {
        return Err(ApiError::not_found("Activity not found"));
    }
    // training_load.mark_activity_load_dirty: bump synced_at so the load series recomputes.
    let now = clock::db_timestamp(clock::utc_now());
    sqlx::query("UPDATE activities SET rpe = ?, synced_at = ? WHERE id = ?")
        .bind(rpe)
        .bind(now)
        .bind(id)
        .execute(&state.db)
        .await?;
    Ok(json_response(StatusCode::OK, &json!({ "status": "ok", "rpe": rpe })))
}
