//! The athlete profile, coach memory, daily summary, check-in and heat-stress blocks
//! (context.py:292-518).

use chrono::{Datelike, NaiveDate};
use serde_json::Value;
use sqlx::SqlitePool;

use super::model::{Activity, Checkin, DailySummary, Profile, s, truthy_f};
use super::pyfmt::{R, fixed, int_of, py_str, shift_date, swallow, thousands, title, truthy};
use super::pyval::dt_param;
use super::weather;

/// `calculate_age` (utils.py:42): whole years, `None` when negative.
pub fn calculate_age(dob: NaiveDate, reference: NaiveDate) -> Option<i64> {
    let years = i64::from(reference.year())
        - i64::from(dob.year())
        - i64::from((reference.month(), reference.day()) < (dob.month(), dob.day()));
    (years >= 0).then_some(years)
}

fn hint(table: &[(&str, &str)], key: &str) -> String {
    table
        .iter()
        .find(|(k, _)| *k == key)
        .map_or(String::new(), |(_, v)| format!(" ({v})"))
}

/// `"...".join(days)` of the `available_days` JSON, or `None` when the original's `except` runs.
fn join_days(text: &str) -> Option<String> {
    match serde_json::from_str::<Value>(text).ok()? {
        Value::Array(a) => {
            let items: Option<Vec<&str>> = a.iter().map(Value::as_str).collect();
            Some(items?.join(", "))
        }
        // `", ".join("Mon")` iterates the characters
        Value::String(s) => Some(s.chars().map(String::from).collect::<Vec<_>>().join(", ")),
        // joining a dict iterates its keys
        Value::Object(o) => Some(o.keys().cloned().collect::<Vec<_>>().join(", ")),
        _ => None,
    }
}

/// `_format_athlete_profile_context` (context.py:320).
pub fn format_athlete_profile_context(profile: &Profile, reference_date: NaiveDate) -> R<String> {
    let ref_date = reference_date;
    let mut lines: Vec<String> = Vec::new();
    if let Some(n) = profile.name.as_deref().filter(|n| !n.is_empty()) {
        lines.push(format!("- Name: {n}"));
    }
    if let Some(age) = profile.date_of_birth.and_then(|d| calculate_age(d, ref_date)) {
        lines.push(format!("- Age: {age}"));
    }
    if let Some(w) = truthy_f(profile.weight_kg) {
        lines.push(format!("- Weight: {} kg", fixed(w, 1)));
    }
    if let Some(race) = profile.goal_race.as_deref().filter(|r| !r.is_empty()) {
        let mut goal = format!("- Goal Race: {race}");
        if let Some(d) = profile.goal_race_date {
            let days_until = (d - ref_date).num_days();
            goal += &format!(" on {} ({days_until} days away)", d.format("%Y-%m-%d"));
        }
        lines.push(goal);
    } else if let Some(d) = profile.goal_race_date {
        let days_until = (d - ref_date).num_days();
        lines.push(format!(
            "- Goal Race Date: {} ({days_until} days away)",
            d.format("%Y-%m-%d")
        ));
    }
    if let Some(p) = truthy_f(profile.threshold_pace_min_km) {
        let p_min = int_of(p)?;
        let p_sec = int_of((p - p_min as f64) * 60.0)?;
        lines.push(format!("- Threshold Pace: {p_min}:{p_sec:02}/km"));
    }
    if let Some(v) = profile.threshold_hr.filter(|v| *v != 0) {
        lines.push(format!("- Threshold HR: {v} bpm"));
    }
    if let Some(v) = profile.threshold_power.filter(|v| *v != 0) {
        lines.push(format!("- Threshold Power (FTP): {v} W"));
    }
    if let Some(v) = profile.max_hr.filter(|v| *v != 0) {
        lines.push(format!("- Max HR: {v} bpm"));
    }
    if let Some(v) = profile.resting_hr.filter(|v| *v != 0) {
        lines.push(format!("- Resting HR: {v} bpm"));
    }
    // Structured plan preferences
    if let Some(v) = profile.running_ability.as_deref().filter(|v| !v.is_empty()) {
        lines.push(format!("- Running Ability: {v}"));
    }
    if let Some(v) = profile.training_volume.as_deref().filter(|v| !v.is_empty()) {
        let hints = [
            ("gradual", "low volume, gentle progression"),
            ("steady", "medium volume, sustainable progression"),
            ("progressive", "high volume, aggressive progression"),
        ];
        lines.push(format!("- Training Volume: {v}{}", hint(&hints, v)));
    }
    if let Some(v) = profile.difficulty.as_deref().filter(|v| !v.is_empty()) {
        let hints = [
            (
                "comfortable",
                "1 hard session/week, no mandatory pace targets on long runs",
            ),
            ("balanced", "1-2 hard sessions/week, occasional long-run pace targets"),
            (
                "challenging",
                "2 hard sessions/week, regular pace targets on quality days",
            ),
        ];
        lines.push(format!("- Plan Difficulty: {v}{}", hint(&hints, v)));
    }
    if let Some(v) = profile.elevation_profile.as_deref().filter(|v| !v.is_empty()) {
        let hints = [
            ("flat", "no hill workouts"),
            ("rolling", "some hill workouts"),
            ("moderate", "regular hill workouts"),
            ("hilly", "frequent hill workouts"),
        ];
        lines.push(format!("- Elevation Profile: {v}{}", hint(&hints, v)));
    }
    if let Some(v) = truthy_f(profile.target_weekly_km) {
        lines.push(format!("- Target Weekly Mileage: {} km", fixed(v, 1)));
    }
    if let Some(v) = truthy_f(profile.weekly_mileage_km) {
        lines.push(format!("- Current Weekly Mileage: {} km", fixed(v, 1)));
    }
    if let Some(v) = truthy_f(profile.longest_run_km) {
        lines.push(format!("- Current Longest Run: {} km", fixed(v, 1)));
    }
    if let Some(v) = profile.runs_per_week.filter(|v| *v != 0) {
        lines.push(format!("- Runs Per Week: {v}"));
    }
    if let Some(raw) = profile.available_days.as_deref().filter(|v| !v.is_empty()) {
        match join_days(raw) {
            Some(days) => lines.push(format!("- Available Training Days: {days}")),
            None => lines.push(format!("- Available Training Days: {raw}")),
        }
    }
    if let Some(v) = profile.long_run_day.as_deref().filter(|v| !v.is_empty()) {
        lines.push(format!("- Long Run Day: {v}"));
    }
    if let Some(raw) = profile.race_times_json.as_deref().filter(|v| !v.is_empty()) {
        // `except Exception: pass`: anything but a JSON object is silently skipped.
        if let Ok(Value::Object(times)) = serde_json::from_str::<Value>(raw) {
            let parts: Vec<String> = times
                .iter()
                .filter(|(_, t)| truthy(t))
                .map(|(dist, t)| format!("{dist}: {}", py_str(t)))
                .collect();
            if !parts.is_empty() {
                lines.push(format!("- Current Race Times: {}", parts.join(", ")));
            }
        }
    }
    if let Some(v) = profile.weekly_availability.as_deref().filter(|v| !v.is_empty()) {
        lines.push(format!("- Weekly Availability (notes): {v}"));
    }
    if let Some(v) = profile.training_preferences.as_deref().filter(|v| !v.is_empty()) {
        lines.push(format!("- Training Preferences (notes): {v}"));
    }
    if let Some(v) = profile.injury_history.as_deref().filter(|v| !v.is_empty()) {
        lines.push(format!("- Injury History: {v}"));
    }
    if lines.is_empty() {
        return Ok(String::new());
    }
    Ok(format!("## Athlete Profile\n{}", lines.join("\n")))
}

/// Cap on how many memory entries are injected per turn (context.py:419).
const COACH_MEMORY_CONTEXT_LIMIT: i64 = 10;

/// `_format_coach_memory_context` (context.py:422): the active memories, newest first.
pub async fn format_coach_memory_context(db: &SqlitePool, user_id: i64) -> Result<String, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT * FROM coach_memories WHERE user_id = ? AND active IS 1 \
         ORDER BY created_at DESC, id DESC LIMIT ?",
    )
    .bind(user_id)
    .bind(COACH_MEMORY_CONTEXT_LIMIT)
    .fetch_all(db)
    .await?;
    if rows.is_empty() {
        return Ok(String::new());
    }
    let show = |v: Option<String>| v.unwrap_or_else(|| "None".to_string());
    let mut lines = Vec::with_capacity(rows.len());
    for r in &rows {
        lines.push(format!(
            "- [{}] {}: {}",
            show(s(r, "category")?),
            show(s(r, "tag")?),
            show(s(r, "note")?)
        ));
    }
    Ok(format!("## What The Coach Remembers\n{}", lines.join("\n")))
}

/// `_format_daily_context` (context.py:292).
pub fn format_daily_context(summary: &DailySummary) -> String {
    let date = summary
        .date
        .map_or_else(|| "None".to_string(), |d| d.format("%Y-%m-%d").to_string());
    let mut parts = vec![format!("**Daily Summary for {date}**")];
    if let Some(v) = summary.steps.filter(|v| *v != 0) {
        parts.push(format!("Steps: {}", thousands(v)));
    }
    if let Some(v) = summary.resting_hr.filter(|v| *v != 0) {
        parts.push(format!("Resting HR: {v} bpm"));
    }
    if let Some(secs) = summary.sleep_seconds.filter(|v| *v != 0) {
        parts.push(format!(
            "Sleep: {}h {}m",
            secs.div_euclid(3600),
            secs.rem_euclid(3600).div_euclid(60)
        ));
    }
    if let Some(v) = truthy_f(summary.sleep_score) {
        parts.push(format!("Sleep Score: {}", fixed(v, 0)));
    }
    if let Some(v) = summary.stress_avg.filter(|v| *v != 0) {
        parts.push(format!("Avg Stress: {v}"));
    }
    if let Some(high) = summary.body_battery_high {
        let low = summary
            .body_battery_low
            .map_or_else(|| "None".to_string(), |v| v.to_string());
        parts.push(format!("Body Battery: {low}-{high}"));
    }
    if let Some(avg) = summary.hrv_avg {
        let mut hrv = format!("HRV (overnight): {} ms", fixed(avg, 0));
        if let Some(status) = summary.hrv_status.as_deref().filter(|v| !v.is_empty()) {
            hrv += &format!(" ({})", title(status));
        }
        parts.push(hrv);
    }
    if let Some(v) = summary.total_calories.filter(|v| *v != 0) {
        parts.push(format!("Calories: {}", thousands(v)));
    }
    if let Some(v) = summary.intensity_minutes.filter(|v| *v != 0) {
        parts.push(format!("Intensity Minutes: {v}"));
    }
    parts.join("\n")
}

/// `_recent_hot_runs` (context.py:437): the last 3 weathered activities of the past 7 days with a
/// heat penalty of at least 5 s/km.
async fn recent_hot_runs(db: &SqlitePool, reference_date: NaiveDate, user_id: i64) -> R<Vec<String>> {
    let cutoff = shift_date(reference_date, -7)?.and_hms_opt(0, 0, 0).unwrap_or_default();
    let rows = sqlx::query(
        "SELECT * FROM activities WHERE user_id = ? AND started_at >= ? AND weather_json IS NOT NULL \
         ORDER BY started_at DESC LIMIT 3",
    )
    .bind(user_id)
    .bind(dt_param(cutoff))
    .fetch_all(db)
    .await?;
    let mut hot_runs = Vec::new();
    for row in &rows {
        let act = Activity::from_row(row)?;
        let weather = act.weather_json.as_deref().and_then(weather::parse_weather);
        // `except Exception: continue`
        let Some(info) = swallow(weather::weather_pace_info(weather.as_ref(), act.avg_pace_min_km))?.flatten() else {
            continue;
        };
        if info.penalty_sec >= 5.0 {
            let date_str = act
                .started_at
                .map_or_else(|| "recent".to_string(), |d| d.format("%m/%d").to_string());
            hot_runs.push(format!("{date_str} (~{} s/km heat penalty)", info.penalty_sec as i64));
        }
    }
    Ok(hot_runs)
}

/// `recent_heat_stress` (context.py:508): whether any of the last 3 weathered runs of the past
/// 7 days had a notable heat penalty.
pub async fn recent_heat_stress(db: &SqlitePool, reference_date: NaiveDate, user_id: i64) -> R<bool> {
    Ok(!recent_hot_runs(db, reference_date, user_id).await?.is_empty())
}

/// `_recent_heat_stress_note` (context.py:490).
pub async fn recent_heat_stress_note(db: &SqlitePool, reference_date: NaiveDate, user_id: i64) -> R<String> {
    let hot_runs = recent_hot_runs(db, reference_date, user_id).await?;
    if hot_runs.is_empty() {
        return Ok(String::new());
    }
    Ok(format!(
        "- Recent heat stress: {} \u{2014} environmental load may be elevating fatigue",
        hot_runs.join(", ")
    ))
}

/// `_format_checkin_note` (context.py:471).
pub fn format_checkin_note(checkin: Option<&Checkin>) -> String {
    let Some(c) = checkin else { return String::new() };
    let mut taps = Vec::new();
    if let Some(v) = c.soreness {
        taps.push(format!("Soreness {v}/5 (5=none)"));
    }
    if let Some(v) = c.energy {
        taps.push(format!("Energy {v}/5"));
    }
    if let Some(v) = c.mood {
        taps.push(format!("Mood {v}/5"));
    }
    if taps.is_empty() {
        return String::new();
    }
    let mut note = format!("- How the athlete says they feel today: {}", taps.join(", "));
    if let Some(n) = c.soreness_note.as_deref().filter(|n| !n.is_empty()) {
        note += &format!(" (sore area noted: {n})");
    }
    note
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap_or_default()
    }

    #[test]
    fn age_is_whole_years_and_none_when_negative() {
        assert_eq!(calculate_age(d(1990, 6, 24), d(2026, 6, 23)), Some(35));
        assert_eq!(calculate_age(d(1990, 6, 23), d(2026, 6, 23)), Some(36));
        assert_eq!(calculate_age(d(2030, 1, 1), d(2026, 6, 23)), None);
    }

    #[test]
    fn profile_block_lists_only_set_fields() {
        let empty = Profile::default();
        assert_eq!(
            format_athlete_profile_context(&empty, d(2026, 6, 23)).ok().as_deref(),
            Some("")
        );
        let p = Profile {
            name: Some("Ana".into()),
            date_of_birth: Some(d(1990, 1, 1)),
            weight_kg: Some(61.25),
            goal_race: Some("Marathon".into()),
            goal_race_date: Some(d(2026, 10, 4)),
            threshold_pace_min_km: Some(4.5),
            training_volume: Some("steady".into()),
            difficulty: Some("odd".into()),
            available_days: Some(r#"["Mon","Wed"]"#.into()),
            race_times_json: Some(r#"{"5K":"22:10","10K":"","hm":0,"m":4}"#.into()),
            ..Profile::default()
        };
        let text = format_athlete_profile_context(&p, d(2026, 6, 23)).unwrap_or_default();
        assert_eq!(
            text,
            "## Athlete Profile\n- Name: Ana\n- Age: 36\n- Weight: 61.2 kg\n- Goal Race: Marathon on 2026-10-04 (103 days away)\n\
             - Threshold Pace: 4:30/km\n- Training Volume: steady (medium volume, sustainable progression)\n\
             - Plan Difficulty: odd\n- Available Training Days: Mon, Wed\n- Current Race Times: 5K: 22:10, m: 4"
        );
    }

    #[test]
    fn available_days_follow_str_join() {
        assert_eq!(join_days(r#"["a","b"]"#).as_deref(), Some("a, b"));
        assert_eq!(join_days(r#""Mon""#).as_deref(), Some("M, o, n"));
        assert_eq!(join_days(r#"{"x":1,"y":2}"#).as_deref(), Some("x, y"));
        assert_eq!(join_days("[1, 2]"), None);
        assert_eq!(join_days("null"), None);
        assert_eq!(join_days("not json"), None);
    }

    #[test]
    fn daily_block_formats_counts_and_sleep() {
        let s = DailySummary {
            date: Some(d(2026, 6, 23)),
            steps: Some(12345),
            sleep_seconds: Some(23962),
            sleep_score: Some(81.5),
            body_battery_high: Some(90),
            body_battery_low: None,
            hrv_avg: Some(55.5),
            hrv_status: Some("BALANCED".into()),
            total_calories: Some(2500),
            ..DailySummary::default()
        };
        assert_eq!(
            format_daily_context(&s),
            "**Daily Summary for 2026-06-23**\nSteps: 12,345\nSleep: 6h 39m\nSleep Score: 82\nBody Battery: None-90\n\
             HRV (overnight): 56 ms (Balanced)\nCalories: 2,500"
        );
    }

    #[test]
    fn checkin_note_lists_the_taps() {
        assert_eq!(format_checkin_note(None), "");
        let c = Checkin {
            soreness: Some(2),
            energy: None,
            mood: Some(4),
            soreness_note: Some("left knee".into()),
        };
        assert_eq!(
            format_checkin_note(Some(&c)),
            "- How the athlete says they feel today: Soreness 2/5 (5=none), Mood 4/5 (sore area noted: left knee)"
        );
        assert_eq!(format_checkin_note(Some(&Checkin::default())), "");
    }
}
