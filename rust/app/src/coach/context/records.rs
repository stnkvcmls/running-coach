//! `app/records.py:447`: the personal-record block for one activity.

use sqlx::SqlitePool;

use super::model::{f, i, s};
use super::pyfmt::{R, fixed, py_err, round_int};

/// `_format_duration_label` (records.py:373).
fn format_duration_label(duration_sec: i64) -> String {
    if duration_sec < 60 {
        return format!("{duration_sec}-sec");
    }
    let mins = duration_sec as f64 / 60.0;
    if mins == mins.trunc() {
        format!("{}-min", mins as i64)
    } else {
        format!("{}-min", fixed(mins, 1))
    }
}

/// `_format_pace_from_speed` (records.py:379).
fn format_pace_from_speed(speed_ms: Option<f64>) -> R<String> {
    let Some(speed) = speed_ms.filter(|s| *s != 0.0 && *s > 0.0) else {
        return Ok("n/a".to_string());
    };
    let pace_min_km = (1000.0 / speed) / 60.0;
    let mut m = pace_min_km.trunc() as i64;
    let mut sec = round_int((pace_min_km - m as f64) * 60.0)?;
    if sec == 60 {
        m += 1;
        sec = 0;
    }
    Ok(format!("{m}:{sec:02}/km"))
}

/// `_format_race_time` (records.py:389).
fn format_race_time(seconds: Option<f64>) -> R<String> {
    let Some(seconds) = seconds else {
        return Ok("n/a".to_string());
    };
    let seconds = round_int(seconds)?;
    let (h, rem) = (seconds.div_euclid(3600), seconds.rem_euclid(3600));
    let (m, sec) = (rem.div_euclid(60), rem.rem_euclid(60));
    Ok(if h != 0 {
        format!("{h}:{m:02}:{sec:02}")
    } else {
        format!("{m}:{sec:02}")
    })
}

/// `_format_duration_value` (records.py:398).
fn format_duration_value(metric: Option<&str>, value: Option<f64>) -> R<String> {
    let Some(value) = value else {
        return Ok("n/a".to_string());
    };
    if metric == Some("power") {
        Ok(format!("{} W", fixed(value, 0)))
    } else {
        format_pace_from_speed(Some(value))
    }
}

/// One `personal_records` row, the columns `format_record_line` reads.
struct Rec {
    record_type: Option<String>,
    metric: Option<String>,
    duration_sec: Option<i64>,
    distance_label: Option<String>,
    value: Option<f64>,
    previous_value: Option<f64>,
}

/// `format_record_line` (records.py:424).
fn format_record_line(r: &Rec) -> R<String> {
    if r.record_type.as_deref() == Some("duration") {
        let Some(duration) = r.duration_sec else {
            return py_err("TypeError: '<' not supported for NoneType");
        };
        let label = format_duration_label(duration);
        let metric_label = if r.metric.as_deref() == Some("power") {
            "power"
        } else {
            "GAP-pace"
        };
        let mut line = format!(
            "New {label} {metric_label} best: {}",
            format_duration_value(r.metric.as_deref(), r.value)?
        );
        if r.previous_value.is_some() {
            line += &format!(
                " (previous: {})",
                format_duration_value(r.metric.as_deref(), r.previous_value)?
            );
        }
        return Ok(line);
    }
    let label = r.distance_label.clone().unwrap_or_else(|| "None".to_string());
    let mut line = format!("New {label} best: {}", format_race_time(r.value)?);
    if r.previous_value.is_some() {
        line += &format!(" (previous: {})", format_race_time(r.previous_value)?);
    }
    Ok(line)
}

/// `format_record_line` of every record an activity set, in insertion order (also what the personal-record push says).
pub async fn activity_record_lines(db: &SqlitePool, activity_id: i64, user_id: i64) -> R<Vec<String>> {
    let rows = sqlx::query("SELECT * FROM personal_records WHERE user_id = ? AND activity_id = ? ORDER BY id")
        .bind(user_id)
        .bind(activity_id)
        .fetch_all(db)
        .await?;
    let mut lines = Vec::with_capacity(rows.len());
    for r in &rows {
        let rec = Rec {
            record_type: s(r, "record_type")?,
            metric: s(r, "metric")?,
            duration_sec: i(r, "duration_sec")?,
            distance_label: s(r, "distance_label")?,
            value: f(r, "value")?,
            previous_value: f(r, "previous_value")?,
        };
        lines.push(format_record_line(&rec)?);
    }
    Ok(lines)
}

/// `format_activity_pr_context` (records.py:447): `""` when the activity set no record.
pub async fn format_activity_pr_context(db: &SqlitePool, activity_id: i64, user_id: i64) -> R<String> {
    let lines = activity_record_lines(db, activity_id, user_id).await?;
    if lines.is_empty() {
        return Ok(String::new());
    }
    let lines: Vec<String> = lines.iter().map(|l| format!("- {l}")).collect();
    Ok(format!(
        "**Personal Records set in this activity \u{2014} clear fitness signal:**\n{}",
        lines.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_values_format_like_python() {
        assert_eq!(format_duration_label(30), "30-sec");
        assert_eq!(format_duration_label(300), "5-min");
        assert_eq!(format_duration_label(90), "1.5-min");
        assert_eq!(format_pace_from_speed(Some(3.5)).as_deref().ok(), Some("4:46/km"));
        assert_eq!(format_pace_from_speed(Some(0.0)).as_deref().ok(), Some("n/a"));
        assert_eq!(format_race_time(Some(5445.4)).as_deref().ok(), Some("1:30:45"));
        assert_eq!(format_race_time(Some(1200.5)).as_deref().ok(), Some("20:00"));
        assert_eq!(format_race_time(None).as_deref().ok(), Some("n/a"));
    }

    #[test]
    fn record_lines_cover_both_kinds() {
        let power = Rec {
            record_type: Some("duration".into()),
            metric: Some("power".into()),
            duration_sec: Some(1200),
            distance_label: None,
            value: Some(312.4),
            previous_value: Some(300.0),
        };
        assert_eq!(
            format_record_line(&power).ok().as_deref(),
            Some("New 20-min power best: 312 W (previous: 300 W)")
        );
        let dist = Rec {
            record_type: Some("distance".into()),
            metric: None,
            duration_sec: None,
            distance_label: Some("5K".into()),
            value: Some(1250.0),
            previous_value: None,
        };
        assert_eq!(format_record_line(&dist).ok().as_deref(), Some("New 5K best: 20:50"));
        let broken = Rec {
            duration_sec: None,
            ..power
        };
        assert!(format_record_line(&broken).is_err());
    }
}
