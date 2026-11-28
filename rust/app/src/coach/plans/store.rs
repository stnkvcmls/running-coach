//! `_parse_plan_json`, `_parse_pace_display` and `_store_training_plan` (plans.py:592-659): turning whatever the
//! model answered into `training_plans` / `training_plan_days` rows, with the original's behaviour on malformed
//! answers (the exception, its text, and nothing written).

use chrono::NaiveDate;
use sqlx::SqlitePool;

use super::py::{self, Bind, PyErr};
use crate::clock;
use crate::coach::pytext::strip;
use crate::routes::plan::strength;
use crate::routes::pyval::{JsonError, ParseFail, PyVal, parse};

/// `_parse_plan_json(raw)` (plans.py:592): strip, unwrap a markdown fence, `json.loads`. `Err` is `str(exception)`.
pub fn parse_plan_json(raw: Option<&str>) -> Result<PyVal, PyErr> {
    let Some(raw) = raw else { return Err("'NoneType' object has no attribute 'strip'".to_string()) };
    let mut text = strip(raw).to_string();
    if text.starts_with("```") {
        let lines = py::splitlines(&text);
        let start = lines.iter().position(|l| matches!(strip(l), "```" | "```json")).unwrap_or(0);
        let end = ((start + 1)..lines.len()).rev().find(|&i| strip(lines[i]) == "```").unwrap_or(lines.len());
        let body: &[&str] = if start + 1 <= end { &lines[start + 1..end] } else { &[] };
        text = body.join("\n");
    }
    loads(&text)
}

/// `json.loads(text)`: the value, or the text of the exception Python raises.
fn loads(text: &str) -> Result<PyVal, PyErr> {
    if text.starts_with('\u{feff}') {
        return Err("Unexpected UTF-8 BOM (decode using utf-8-sig): line 1 column 1 (char 0)".to_string());
    }
    match parse(text) {
        Ok((_, true)) => Err("the reply holds a lone surrogate escape, which this port cannot represent".to_string()),
        Ok((value, false)) => Ok(value),
        Err(ParseFail::Json(JsonError { msg, pos })) => Err(json_error_text(text, msg, pos)),
        Err(ParseFail::IntTooLong) => Err("Exceeds the limit (4300 digits) for integer string conversion".to_string()),
        Err(ParseFail::TooDeep) => Err("maximum recursion depth exceeded while decoding a JSON array from a unicode string".to_string()),
    }
}

/// `str(JSONDecodeError)`: `{msg}: line {lineno} column {colno} (char {pos})`.
fn json_error_text(text: &str, msg: &str, pos: usize) -> String {
    let before: Vec<char> = text.chars().take(pos).collect();
    let line = before.iter().filter(|c| **c == '\n').count() + 1;
    let col = match before.iter().rposition(|c| *c == '\n') {
        Some(newline) => pos - newline,
        None => pos + 1,
    };
    format!("{msg}: line {line} column {col} (char {pos})")
}

/// `_parse_pace_display(pace_str)` (plans.py:653): `'5:15/km'` or `'5:15'` as minutes per km; `None` where the
/// original's `except Exception` answers `None`.
pub fn parse_pace_display(value: &PyVal) -> Option<f64> {
    let PyVal::Str(text) = value else { return None }; // AttributeError: no .replace
    let cleaned = text.replace("/km", "");
    let mut parts = strip(&cleaned).split(':');
    let minutes = py::int_of_text(parts.next()?)?;
    let seconds = py::int_of_text(parts.next()?)?;
    Some(minutes + seconds / 60.0)
}

/// One `TrainingPlanDay` to insert, every field as the model gave it (already multiplied/validated like the
/// original does before the flush).
#[derive(Debug)]
struct DayRow {
    day_date: NaiveDate,
    day_of_week: PyVal,
    week_number: PyVal,
    workout_type: PyVal,
    target_distance_m: PyVal,
    target_pace_min_km: Option<f64>,
    target_pace_display: PyVal,
    description: PyVal,
    notes: PyVal,
    week_theme: PyVal,
    routine_id: Option<String>,
}

fn int(n: i64) -> PyVal {
    PyVal::Int(n.to_string())
}

/// `dist_km * 1000` for a value of any type.
fn thousand_times(v: &PyVal) -> Result<PyVal, PyErr> {
    match v {
        PyVal::Int(digits) => Ok(PyVal::Int(if digits == "0" { "0".to_string() } else { format!("{digits}000") })),
        PyVal::Bool(b) => Ok(int(if *b { 1000 } else { 0 })),
        PyVal::Float(f) => Ok(PyVal::Float(f * 1000.0)),
        PyVal::Str(s) => Ok(PyVal::Str(s.repeat(1000))),
        // a list repeats fine and then cannot be bound (reported where the row is inserted)
        PyVal::List(items) => Ok(PyVal::List(vec![PyVal::Null; items.len().min(1) * 1000])),
        other => Err(format!("unsupported operand type(s) for *: '{}' and 'int'", py::type_name(other))),
    }
}

fn dict_get<'a>(v: &'a PyVal, key: &str, default: &'a PyVal) -> Result<&'a PyVal, PyErr> {
    Ok(py::get(v, key)?.unwrap_or(default))
}

/// The routine id the day keeps: `raw if get_routine(raw or "") else None`.
fn routine_id(raw: &PyVal) -> Result<Option<String>, PyErr> {
    match raw {
        PyVal::Str(s) if !s.is_empty() => Ok(strength::has_routine(s).then(|| s.clone())),
        PyVal::List(_) | PyVal::Dict(_) if raw.truthy() => Err(format!("unhashable type: '{}'", py::type_name(raw))),
        _ => Ok(None),
    }
}

/// Everything the original does with the plan dict before the first day row reaches the database.
fn day_rows(plan_data: &PyVal) -> Result<Vec<DayRow>, PyErr> {
    let none = PyVal::Null;
    let empty = PyVal::List(vec![]);
    let one = int(1);
    let mut rows = Vec::new();
    for week in py::iterate(dict_get(plan_data, "weeks", &empty)?)? {
        let week_num = dict_get(&week, "week_number", &one)?;
        let theme = dict_get(&week, "theme", &none)?;
        for day_data in py::iterate(dict_get(&week, "days", &empty)?)? {
            let Some(date_value) = py::subscript(&day_data, "date")? else { continue }; // KeyError
            let PyVal::Str(date_text) = date_value else { return Err("fromisoformat: argument must be str".to_string()) };
            let Some(day_date) = py::date_from_iso(date_text) else { continue }; // ValueError
            let dist_km = dict_get(&day_data, "target_distance_km", &none)?;
            let target_distance_m = if matches!(dist_km, PyVal::Null) { PyVal::Null } else { thousand_times(dist_km)? };
            let pace_display = dict_get(&day_data, "target_pace_display", &none)?;
            let pace_num = if pace_display.truthy() { parse_pace_display(pace_display) } else { None };
            let routine = routine_id(dict_get(&day_data, "routine_id", &none)?)?;
            let weekday_name = PyVal::Str(day_date.format("%A").to_string());
            let easy = PyVal::Str("easy".to_string());
            rows.push(DayRow {
                day_date,
                day_of_week: dict_get(&day_data, "day_of_week", &weekday_name)?.clone(),
                week_number: week_num.clone(),
                workout_type: dict_get(&day_data, "workout_type", &easy)?.clone(),
                target_distance_m,
                target_pace_min_km: pace_num,
                target_pace_display: pace_display.clone(),
                description: dict_get(&day_data, "description", &none)?.clone(),
                notes: dict_get(&day_data, "notes", &none)?.clone(),
                week_theme: theme.clone(),
                routine_id: routine,
            });
        }
    }
    Ok(rows)
}

/// `float(text)` as Python reads a string: surrounding whitespace, single underscores between digits, `inf`/`nan`.
fn py_float_text(text: &str) -> Option<f64> {
    let t = strip(text);
    let bytes = t.as_bytes();
    let mut plain = String::with_capacity(t.len());
    for (i, c) in t.char_indices() {
        if c == '_' {
            let digit_at = |j: Option<usize>| j.and_then(|j| bytes.get(j)).is_some_and(u8::is_ascii_digit);
            if !(digit_at(i.checked_sub(1)) && digit_at(Some(i + 1))) {
                return None;
            }
        } else {
            plain.push(c);
        }
    }
    plain.parse::<f64>().ok()
}

/// A value bound to a `Float` column (`float(value)`; `None` stays NULL). The `Err` texts are SQLAlchemy's first line.
fn float_column(v: &PyVal) -> Result<Option<f64>, PyErr> {
    match v {
        PyVal::Null => Ok(None),
        PyVal::Bool(b) => Ok(Some(f64::from(u8::from(*b)))),
        PyVal::Float(f) => Ok(Some(*f)),
        PyVal::Int(digits) => match digits.parse::<f64>() {
            Ok(f) if f.is_finite() => Ok(Some(f)),
            _ => Err("(builtins.OverflowError) int too large to convert to float".to_string()),
        },
        PyVal::Str(s) => py_float_text(s).map(Some).ok_or_else(|| {
            format!("(builtins.ValueError) could not convert string to float: {}", crate::coach::pytext::repr_str(s))
        }),
        other => Err(format!(
            "(builtins.TypeError) float() argument must be a string or a real number, not '{}'",
            py::type_name(other)
        )),
    }
}

/// How a failed statement reads: SQLAlchemy prints `(sqlite3.IntegrityError) <sqlite message>` and then the SQL and
/// the parameters (not reproduced: only the first line is).
fn db_error(e: sqlx::Error) -> PyErr {
    match e.as_database_error() {
        Some(db) if db.message().contains("constraint failed") => format!("(sqlite3.IntegrityError) {}", db.message()),
        Some(db) => format!("(sqlite3.OperationalError) {}", db.message()),
        None => e.to_string(),
    }
}

/// `_store_training_plan(db, plan_data, week_start, raw_json, user_id)` (plans.py:604): the plan row and its days in
/// ONE transaction (the original flushes the plan, adds the days, and commits at the end; any exception leaves
/// nothing behind). Returns `(plan id, plan_weeks, phase)`.
pub async fn store_training_plan(
    db: &SqlitePool,
    plan_data: &PyVal,
    week_start: NaiveDate,
    raw_json: Option<&str>,
    user_id: i64,
) -> Result<(i64, i64), PyErr> {
    let empty = PyVal::List(vec![]);
    let weeks = dict_get(plan_data, "weeks", &empty)?;
    let count = py::len(weeks)?;
    let plan_weeks = if count == 0 { 4 } else { count as i64 };
    let none = PyVal::Null;
    let phase = py::bind_value(dict_get(plan_data, "phase", &none)?, 5)?;
    let overview = py::bind_value(dict_get(plan_data, "overview", &none)?, 6)?;

    let mut tx = db.begin().await.map_err(db_error)?;
    let insert = sqlx::query(
        "INSERT INTO training_plans (user_id, generated_at, week_start, plan_weeks, phase, overview, raw_json) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(user_id)
    .bind(clock::db_timestamp(clock::utc_now()))
    .bind(week_start.format("%Y-%m-%d").to_string())
    .bind(plan_weeks);
    let plan_id = py::bind(py::bind(insert, &phase), &overview)
        .bind(raw_json.map(str::to_string))
        .execute(&mut *tx)
        .await
        .map_err(db_error)?
        .last_insert_rowid();

    let rows = day_rows(plan_data)?;
    for row in &rows {
        // SQLAlchemy's Float bind processor runs `float(value)` before the driver sees anything.
        let dist = float_column(&row.target_distance_m)?;
        // The ORM leaves a None attribute out of the INSERT, so `week_number=None` gets the column default 1.
        let week_number = match &row.week_number {
            PyVal::Null => Bind::Int(1),
            other => py::bind_value(other, 5)?,
        };
        let q = sqlx::query(
            "INSERT INTO training_plan_days (user_id, plan_id, day_date, day_of_week, week_number, workout_type, \
             target_distance_m, target_pace_min_km, target_pace_display, description, notes, week_theme, routine_id) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(plan_id)
        .bind(row.day_date.format("%Y-%m-%d").to_string());
        let q = py::bind(q, &py::bind_value(&row.day_of_week, 4)?);
        let q = py::bind(q, &week_number);
        let q = py::bind(q, &py::bind_value(&row.workout_type, 6)?);
        let q = q.bind(dist);
        let q = q.bind(row.target_pace_min_km);
        let q = py::bind(q, &py::bind_value(&row.target_pace_display, 9)?);
        let q = py::bind(q, &py::bind_value(&row.description, 10)?);
        let q = py::bind(q, &py::bind_value(&row.notes, 11)?);
        let q = py::bind(q, &py::bind_value(&row.week_theme, 12)?);
        q.bind(row.routine_id.clone()).execute(&mut *tx).await.map_err(db_error)?;
    }
    tx.commit().await.map_err(db_error)?;
    Ok((plan_id, plan_weeks))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(raw: &str) -> Result<PyVal, PyErr> {
        parse_plan_json(Some(raw))
    }

    #[test]
    fn plain_and_fenced_json() {
        let want = PyVal::Dict(vec![("a".into(), PyVal::Int("1".into()))]);
        assert_eq!(parsed(" {\"a\": 1}\n"), Ok(want.clone()));
        assert_eq!(parsed("```json\n{\"a\": 1}\n```"), Ok(want.clone()));
        assert_eq!(parsed("```\n{\"a\": 1}\n```\n"), Ok(want.clone()));
        // an unterminated fence keeps everything after the opener
        assert_eq!(parsed("```json\n{\"a\": 1}"), Ok(want.clone()));
        // text before the fence: the text does not START with a fence, so it is parsed as is
        assert_eq!(parsed("Here:\n```json\n{}\n```").unwrap_err(), "Expecting value: line 1 column 1 (char 0)");
        // an opener that is not a bare fence: the first bare fence found is the CLOSING one, so nothing is left
        assert_eq!(parsed("```python\n{\"a\": 1}\n```").unwrap_err(), "Expecting value: line 1 column 1 (char 0)");
    }

    #[test]
    fn errors_read_like_python() {
        assert_eq!(parsed("").unwrap_err(), "Expecting value: line 1 column 1 (char 0)");
        assert_eq!(parsed("{\"a\": 1,\n \"b\" 2}").unwrap_err(), "Expecting ':' delimiter: line 2 column 6 (char 14)");
        assert_eq!(parsed("{} x").unwrap_err(), "Extra data: line 1 column 4 (char 3)");
        assert_eq!(parse_plan_json(None).unwrap_err(), "'NoneType' object has no attribute 'strip'");
        assert_eq!(parsed("\u{feff}{}").unwrap_err(), "Unexpected UTF-8 BOM (decode using utf-8-sig): line 1 column 1 (char 0)");
    }

    #[test]
    fn paces() {
        let pace = |s: &str| parse_pace_display(&PyVal::Str(s.into()));
        assert_eq!(pace("5:15/km"), Some(5.25));
        assert_eq!(pace("5:15"), Some(5.25));
        assert_eq!(pace(" 4:30 /km"), Some(4.5));
        assert_eq!(pace("5:15:30"), Some(5.25));
        for bad in ["fast", "5", "5:xx", "", "5:15.5", "~5:00"] {
            assert_eq!(pace(bad), None, "{bad:?}");
        }
        assert_eq!(parse_pace_display(&PyVal::Float(5.5)), None);
    }

    #[test]
    fn distance_times_a_thousand() {
        assert_eq!(thousand_times(&PyVal::Int("12".into())), Ok(PyVal::Int("12000".into())));
        assert_eq!(thousand_times(&PyVal::Int("0".into())), Ok(PyVal::Int("0".into())));
        assert_eq!(thousand_times(&PyVal::Float(10.5)), Ok(PyVal::Float(10500.0)));
        assert_eq!(thousand_times(&PyVal::Bool(true)), Ok(PyVal::Int("1000".into())));
        assert!(matches!(thousand_times(&PyVal::Str("ab".into())), Ok(PyVal::Str(s)) if s.len() == 2000));
        assert_eq!(thousand_times(&PyVal::Dict(vec![])).unwrap_err(), "unsupported operand type(s) for *: 'dict' and 'int'");
    }

    #[test]
    fn day_rows_follow_the_original() {
        let plan = parsed(
            r#"{"weeks":[{"week_number":2,"theme":"T","days":[
                {"date":"2026-06-29","workout_type":"tempo","target_distance_km":10,"target_pace_display":"4:30/km","routine_id":"running-base"},
                {"date":"nope"}, {"description":"no date"}, {"date":"2026-06-30","routine_id":"not-a-routine"}]}]}"#,
        )
        .unwrap();
        let rows = day_rows(&plan).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].day_of_week, PyVal::Str("Monday".into()));
        assert_eq!(rows[0].target_pace_min_km, Some(4.5));
        assert_eq!(rows[0].routine_id.as_deref(), Some("running-base"));
        assert_eq!(rows[1].workout_type, PyVal::Str("easy".into()));
        assert_eq!(rows[1].routine_id, None);
        assert_eq!(day_rows(&parsed("[]").unwrap()).unwrap_err(), "'list' object has no attribute 'get'");
        assert_eq!(day_rows(&parsed(r#"{"weeks":[{"days":["x"]}]}"#).unwrap()).unwrap_err(), "string indices must be integers, not 'str'");
        assert_eq!(day_rows(&parsed(r#"{"weeks":[{"days":[{"date":5}]}]}"#).unwrap()).unwrap_err(), "fromisoformat: argument must be str");
        assert_eq!(day_rows(&parsed(r#"{"weeks":[{"days":null}]}"#).unwrap()).unwrap_err(), "'NoneType' object is not iterable");
        assert_eq!(day_rows(&parsed(r#"{"weeks":["a"]}"#).unwrap()).unwrap_err(), "'str' object has no attribute 'get'");
        assert_eq!(day_rows(&parsed(r#"{"weeks":[{"days":[{"date":"2026-06-29","routine_id":["x"]}]}]}"#).unwrap()).unwrap_err(), "unhashable type: 'list'");
    }
}
