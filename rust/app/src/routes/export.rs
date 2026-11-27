//! CSV/JSON export of activities and insights (`app/routers/export.py`).

use axum::Router;
use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde_json::{Value, json};
use sqlx::Row;

use super::activities::pyval::{self, repr_float, unprocessable};
use super::activities::{SUMMARY_COLUMNS, Summary, dt_str, get_i, get_s, opt_f, opt_i, opt_s};
use super::or_original;
use crate::error::ApiError;
use crate::state::AppState;
use crate::user::CurrentUser;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/export/activities", or_original(get(export_activities)))
        .route("/api/v1/export/insights", or_original(get(export_insights)))
}

enum Format {
    Csv,
    Json,
}

/// `format: str = Query("csv", pattern="^(csv|json)$")`.
fn format_param(raw: Option<&str>) -> Result<Format, Vec<Value>> {
    let params = pyval::query_params(raw);
    match params.iter().find(|(k, _)| k == "format").map_or("csv", |(_, v)| v.as_str()) {
        "csv" => Ok(Format::Csv),
        "json" => Ok(Format::Json),
        other => Err(vec![json!({
            "type": "string_pattern_mismatch",
            "loc": ["query", "format"],
            "msg": "String should match pattern '^(csv|json)$'",
            "input": other,
            "ctx": { "pattern": "^(csv|json)$" },
        })]),
    }
}

/// `csv.writer` (excel dialect): quote a field holding a comma, a quote or a line break.
fn csv_row(fields: &[String]) -> String {
    let cells: Vec<String> = fields
        .iter()
        .map(|f| {
            if f.contains([',', '"', '\r', '\n']) { format!("\"{}\"", f.replace('"', "\"\"")) } else { f.clone() }
        })
        .collect();
    format!("{}\r\n", cells.join(","))
}

fn attachment(content_type: &str, filename: &str, body: String) -> Response {
    (
        StatusCode::OK,
        [
            ("content-type", content_type.to_string()),
            ("content-disposition", format!("attachment; filename={filename}")),
        ],
        body,
    )
        .into_response()
}

fn text_f(x: Option<f64>) -> String {
    x.map_or_else(String::new, repr_float)
}

fn text_i(x: Option<i64>) -> String {
    x.map_or_else(String::new, |v| v.to_string())
}

fn dt_text(stored: Option<&str>) -> Result<Option<String>, ApiError> {
    stored.map(|s| dt_str(s).ok_or_else(|| ApiError::Internal(format!("bad datetime {s:?}")))).transpose()
}

async fn export_activities(
    State(state): State<AppState>,
    user: CurrentUser,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let format = match format_param(raw.as_deref()) {
        Ok(f) => f,
        Err(errors) => return Ok(unprocessable(errors)),
    };
    let sql = format!("SELECT {SUMMARY_COLUMNS} FROM activities WHERE user_id = ? ORDER BY started_at DESC");
    let rows = sqlx::query(&sql).bind(user.id).fetch_all(&state.db).await?;
    let items = rows.iter().map(Summary::from_row).collect::<Result<Vec<_>, _>>()?;
    match format {
        Format::Json => {
            let data = items
                .iter()
                .map(|a| {
                    Ok(json!({
                        "id": a.id,
                        "garmin_id": opt_i(a.garmin_id),
                        "activity_type": opt_s(a.activity_type.clone()),
                        "name": opt_s(a.name.clone()),
                        "started_at": dt_text(a.started_at.as_deref())?,
                        "duration_sec": opt_f(a.duration_sec),
                        "distance_m": opt_f(a.distance_m),
                        "avg_hr": opt_i(a.avg_hr),
                        "max_hr": opt_i(a.max_hr),
                        "avg_pace_min_km": opt_f(a.avg_pace_min_km),
                        "calories": opt_f(a.calories),
                        "elevation_gain": opt_f(a.elevation_gain),
                        "workout_tag": null,
                        "matched_plan_day_id": null,
                        "personal_records": null,
                    }))
                })
                .collect::<Result<Vec<Value>, ApiError>>()?;
            Ok(attachment("application/json", "activities.json", pyval::dumps_indent2(&Value::Array(data))))
        }
        Format::Csv => {
            let header = [
                "id", "garmin_id", "activity_type", "name", "started_at", "duration_sec", "distance_m", "avg_hr",
                "max_hr", "avg_pace_min_km", "calories", "elevation_gain",
            ];
            let mut out = csv_row(&header.map(String::from));
            for a in &items {
                out.push_str(&csv_row(&[
                    a.id.to_string(),
                    text_i(a.garmin_id),
                    a.activity_type.clone().unwrap_or_default(),
                    a.name.clone().unwrap_or_default(),
                    dt_text(a.started_at.as_deref())?.unwrap_or_default(),
                    text_f(a.duration_sec),
                    text_f(a.distance_m),
                    text_i(a.avg_hr),
                    text_i(a.max_hr),
                    text_f(a.avg_pace_min_km),
                    text_f(a.calories),
                    text_f(a.elevation_gain),
                ]));
            }
            Ok(attachment("text/csv; charset=utf-8", "activities.csv", out))
        }
    }
}

async fn export_insights(
    State(state): State<AppState>,
    user: CurrentUser,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let format = match format_param(raw.as_deref()) {
        Ok(f) => f,
        Err(errors) => return Ok(unprocessable(errors)),
    };
    let rows = sqlx::query(
        "SELECT id, created_at, trigger_type, trigger_id, content, summary, category FROM insights \
         WHERE user_id = ? ORDER BY created_at DESC",
    )
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;
    struct Insight {
        id: i64,
        created_at: Option<String>,
        trigger_type: Option<String>,
        trigger_id: Option<i64>,
        content: Option<String>,
        summary: Option<String>,
        category: Option<String>,
    }
    let mut items = Vec::new();
    for r in &rows {
        items.push(Insight {
            id: r.try_get_unchecked("id")?,
            created_at: dt_text(get_s(r, "created_at")?.as_deref())?,
            trigger_type: get_s(r, "trigger_type")?,
            trigger_id: get_i(r, "trigger_id")?,
            content: get_s(r, "content")?,
            summary: get_s(r, "summary")?,
            category: get_s(r, "category")?,
        });
    }
    match format {
        Format::Json => {
            let data: Vec<Value> = items
                .iter()
                .map(|i| {
                    json!({
                        "id": i.id,
                        "created_at": i.created_at,
                        "trigger_type": i.trigger_type,
                        "trigger_id": i.trigger_id,
                        "content": i.content,
                        "summary": i.summary,
                        "category": i.category,
                    })
                })
                .collect();
            Ok(attachment("application/json", "insights.json", pyval::dumps_indent2(&Value::Array(data))))
        }
        Format::Csv => {
            let header = ["id", "created_at", "trigger_type", "trigger_id", "category", "summary", "content"];
            let mut out = csv_row(&header.map(String::from));
            for i in &items {
                out.push_str(&csv_row(&[
                    i.id.to_string(),
                    i.created_at.clone().unwrap_or_default(),
                    i.trigger_type.clone().unwrap_or_default(),
                    text_i(i.trigger_id),
                    i.category.clone().unwrap_or_default(),
                    i.summary.clone().unwrap_or_default(),
                    i.content.clone().unwrap_or_default(),
                ]));
            }
            Ok(attachment("text/csv; charset=utf-8", "insights.csv", out))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_quotes_like_the_excel_dialect() {
        let row = csv_row(&["a".into(), "b,c".into(), "say \"hi\"".into(), "two\nlines".into(), String::new()]);
        assert_eq!(row, "a,\"b,c\",\"say \"\"hi\"\"\",\"two\nlines\",\r\n");
    }

    #[test]
    fn format_defaults_to_csv_and_rejects_others() {
        assert!(matches!(format_param(None), Ok(Format::Csv)));
        assert!(matches!(format_param(Some("format=json&format=csv")), Ok(Format::Csv)));
        assert!(format_param(Some("format=CSV")).is_err());
        assert_eq!(text_f(Some(9219.0)), "9219.0");
        assert_eq!(text_i(None), "");
    }
}
