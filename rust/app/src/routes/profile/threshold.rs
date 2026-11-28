//! `GET /threshold-estimate` and `POST /threshold-estimate/apply` (`app/routers/settings.py:404-462`).
//!
//! The estimation itself is `coach::context::estimate_thresholds` (the port of `app/threshold.py` the prompt
//! context already uses: SyncStatus cache, incremental frontier merge and curve self-heal included, writes
//! reproduced). The apply route writes the estimate onto the athlete profile like `apply_estimate_to_profile`
//! (`app/threshold.py:1176`) and answers with the profile exactly as `POST /athlete-profile` does.

use std::fmt::Write;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::Response;

use super::pybody::{self, Val};
use super::{Incoming, PROFILE, bind_val, incoming, load_profile, local_today, profile_json, reply, unprocessable};
use crate::clock;
use crate::coach::context::{self, DEFAULT_LOOKBACK_DAYS, FieldEstimate, Num};
use crate::error::ApiError;
use crate::state::AppState;
use crate::user::CurrentUser;

/// `ThresholdEstimateField` (schemas.py:568): `value` is a pydantic `float`, so an int estimate prints as `250.0`.
fn push_field(out: &mut String, f: &FieldEstimate) {
    out.push_str(r#"{"value":"#);
    push_float(out, f.value.map(Num::as_f64));
    let _ = write!(
        out,
        r#","method":{},"confidence":{},"sample_size":{},"note":{}}}"#,
        opt_str(f.method.as_deref()),
        opt_str(f.confidence.as_deref()),
        f.sample_size,
        opt_str(f.note.as_deref()),
    );
}

fn opt_str(s: Option<&str>) -> String {
    s.map_or("null".to_string(), pybody::json_str)
}

fn push_float(out: &mut String, x: Option<f64>) {
    match x {
        Some(x) => out.push_str(&pybody::py_float(x)),
        None => out.push_str("null"),
    }
}

fn stored(row: Option<&super::ProfileRow>, name: &str) -> Val {
    let at = PROFILE.iter().position(|s| s.name == name);
    match (row, at) {
        (Some(row), Some(at)) => row.vals[at].clone(),
        _ => Val::Null,
    }
}

fn push_val(out: &mut String, val: &Val) {
    match val {
        Val::Int(n) => {
            let _ = write!(out, "{n}");
        }
        Val::Float(f) => out.push_str(&pybody::py_float(*f)),
        Val::Null | Val::Str(_) => out.push_str("null"),
    }
}

/// `ThresholdEstimateResponse` (schemas.py:576), `_build_threshold_response` (settings.py:414).
fn estimate_body(e: &context::ThresholdEstimate, profile: Option<&super::ProfileRow>) -> String {
    let mut out = String::from(r#"{"critical_power":"#);
    push_field(&mut out, &e.critical_power);
    out.push_str(r#","w_prime":"#);
    push_float(&mut out, e.w_prime.map(Num::as_f64));
    out.push_str(r#","threshold_pace_min_km":"#);
    push_field(&mut out, &e.threshold_pace_min_km);
    out.push_str(r#","threshold_hr":"#);
    push_field(&mut out, &e.threshold_hr);
    out.push_str(r#","max_hr":"#);
    push_field(&mut out, &e.max_hr);
    let _ = write!(out, r#","lookback_days":{},"activities_analyzed":{}"#, e.lookback_days, e.activities_analyzed);
    for (key, name) in [
        ("current_threshold_power", "threshold_power"),
        ("current_threshold_pace_min_km", "threshold_pace_min_km"),
        ("current_threshold_hr", "threshold_hr"),
        ("current_max_hr", "max_hr"),
    ] {
        let _ = write!(out, r#","{key}":"#);
        push_val(&mut out, &stored(profile, name));
    }
    out.push('}');
    out
}

pub(super) async fn get_estimate(State(state): State<AppState>, user: CurrentUser) -> Result<Response, ApiError> {
    let estimate = context::estimate_thresholds(&state.db, DEFAULT_LOOKBACK_DAYS, user.id).await?;
    let profile = load_profile(&state.db, user.id).await?;
    Ok(reply(StatusCode::OK, estimate_body(&estimate, profile.as_ref())))
}

/// The fields `apply_estimate_to_profile` can write, in its order, each with its caster (`int` truncates).
#[derive(Clone, Copy)]
enum Cast {
    Int,
    Float,
}

const CANDIDATES: [(&str, Cast); 4] = [
    ("threshold_power", Cast::Int),
    ("threshold_pace_min_km", Cast::Float),
    ("threshold_hr", Cast::Int),
    ("max_hr", Cast::Int),
];

fn candidate_value(e: &context::ThresholdEstimate, name: &str) -> Option<Num> {
    match name {
        "threshold_power" => e.critical_power.value,
        "threshold_pace_min_km" => e.threshold_pace_min_km.value,
        "threshold_hr" => e.threshold_hr.value,
        _ => e.max_hr.value,
    }
}

/// `apply_estimate_to_profile`: the (field, cast value) pairs it would set. `Err` is `int(nan)` / `int(inf)`.
fn applicable(e: &context::ThresholdEstimate, fields: Option<&[String]>) -> Result<Vec<(&'static str, Val)>, ApiError> {
    let mut applied = Vec::new();
    for (name, cast) in CANDIDATES {
        let Some(value) = candidate_value(e, name) else { continue };
        if fields.is_some_and(|f| !f.iter().any(|n| n == name)) {
            continue;
        }
        let val = match (cast, value) {
            (Cast::Int, Num::Int(n)) => Val::Int(n),
            (Cast::Int, Num::Float(f)) if f.is_finite() && f.abs() < 9.0e18 => Val::Int(f.trunc() as i64),
            (Cast::Int, Num::Float(f)) => return Err(ApiError::Internal(format!("int({f})"))),
            (Cast::Float, v) => Val::Float(v.as_f64()),
        };
        applied.push((name, val));
    }
    Ok(applied)
}

pub(super) async fn apply_estimate(
    State(state): State<AppState>,
    user: CurrentUser,
    req: Request,
) -> Result<Response, ApiError> {
    let inc: Incoming = match incoming(&state, req).await {
        Ok(inc) => inc,
        Err(response) => return Ok(*response),
    };
    let mut errors = Vec::new();
    let loc = vec![super::pybody::Loc::Key("body".to_string())];
    let fields = pybody::optional_str_list(&inc.json, &loc, "fields", &mut errors);
    if !errors.is_empty() {
        return Ok(unprocessable(&errors));
    }
    // `fields = req.fields if req.fields else None`: an empty list applies everything.
    let fields = fields.filter(|f| !f.is_empty());

    let estimate = context::estimate_thresholds(&state.db, DEFAULT_LOOKBACK_DAYS, user.id).await?;
    let applied = applicable(&estimate, fields.as_deref())?;
    if applied.is_empty() {
        return Err(ApiError::bad_request("No estimated thresholds available to apply"));
    }

    let now = || clock::db_timestamp(clock::utc_now());
    match load_profile(&state.db, user.id).await? {
        None => {
            let mut names = vec!["user_id"];
            names.extend(applied.iter().map(|(name, _)| *name));
            names.extend(["created_at", "updated_at"]);
            let marks = vec!["?"; names.len()].join(", ");
            let sql = format!("INSERT INTO athlete_profiles ({}) VALUES ({marks})", names.join(", "));
            let mut query = sqlx::query(&sql).bind(user.id);
            for (_, val) in &applied {
                query = bind_val(query, val);
            }
            query.bind(now()).bind(now()).execute(&state.db).await?;
        }
        Some(row) => {
            // SQLAlchemy writes (and bumps updated_at) only for a value that differs from the stored one.
            let changed: Vec<&(&str, Val)> = applied
                .iter()
                .filter(|(name, val)| stored(Some(&row), name) != *val)
                .collect();
            if !changed.is_empty() {
                let sets: Vec<String> = changed.iter().map(|(name, _)| format!("{name} = ?")).collect();
                let sql = format!("UPDATE athlete_profiles SET {}, updated_at = ? WHERE id = ?", sets.join(", "));
                let mut query = sqlx::query(&sql);
                for (_, val) in changed {
                    query = bind_val(query, val);
                }
                query.bind(now()).bind(row.id).execute(&state.db).await?;
            }
        }
    }
    let Some(row) = load_profile(&state.db, user.id).await? else {
        return Err(ApiError::Internal("athlete profile missing after write".into()));
    };
    Ok(reply(StatusCode::OK, profile_json(&row, local_today(&state.settings))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coach::context::ThresholdEstimate;

    fn field(value: Option<Num>) -> FieldEstimate {
        FieldEstimate { value, method: None, confidence: None, sample_size: 0, note: None }
    }

    fn estimate() -> ThresholdEstimate {
        ThresholdEstimate {
            critical_power: field(Some(Num::Float(250.7))),
            w_prime: Some(Num::Int(18000)),
            threshold_pace_min_km: field(Some(Num::Float(4.25))),
            threshold_hr: field(None),
            max_hr: field(Some(Num::Int(190))),
            lookback_days: 90,
            activities_analyzed: 12,
        }
    }

    #[test]
    fn apply_casts_like_python_int_and_float() {
        let all = applicable(&estimate(), None).unwrap_or_default();
        assert_eq!(
            all,
            vec![
                ("threshold_power", Val::Int(250)),
                ("threshold_pace_min_km", Val::Float(4.25)),
                ("max_hr", Val::Int(190)),
            ]
        );
        let only = applicable(&estimate(), Some(&["max_hr".to_string(), "bogus".to_string()])).unwrap_or_default();
        assert_eq!(only, vec![("max_hr", Val::Int(190))]);
    }

    #[test]
    fn response_prints_ints_as_floats_in_model_order() {
        let body = estimate_body(&estimate(), None);
        assert!(body.starts_with(r#"{"critical_power":{"value":250.7,"method":null,"confidence":null,"sample_size":0,"note":null},"w_prime":18000.0,"#));
        assert!(body.contains(r#""max_hr":{"value":190.0,"#));
        assert!(body.ends_with(r#""lookback_days":90,"activities_analyzed":12,"current_threshold_power":null,"current_threshold_pace_min_km":null,"current_threshold_hr":null,"current_max_hr":null}"#));
    }

    #[test]
    fn fields_validation_names_the_item() {
        let Ok(pybody::Loaded::Json(json)) = pybody::loads(br#"{"fields":["max_hr",3]}"#) else { panic!("json") };
        let mut errors = Vec::new();
        let loc = vec![pybody::Loc::Key("body".to_string())];
        let _ = pybody::optional_str_list(&json, &loc, "fields", &mut errors);
        assert_eq!(
            pybody::detail(&errors),
            r#"{"detail":[{"type":"string_type","loc":["body","fields",1],"msg":"Input should be a valid string","input":3}]}"#
        );
    }
}
