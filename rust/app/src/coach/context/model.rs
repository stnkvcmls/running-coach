//! The rows `context.py` reads, as the ORM models (`app/models.py`) present them.
//!
//! Columns are read with `try_get_unchecked` (SQLite is dynamically typed: an INTEGER can sit in
//! a REAL column, ROUTES.md trap 13) and DATE/DATETIME columns are decoded from their text form.
//! `Float` columns are floats, `Integer` columns ints, like SQLAlchemy returns them.

use chrono::{NaiveDate, NaiveDateTime};
use sqlx::Row;
use sqlx::sqlite::SqliteRow;

use super::pyval::parse_dt;

type E = sqlx::Error;

pub fn f(r: &SqliteRow, col: &str) -> Result<Option<f64>, E> {
    r.try_get_unchecked::<Option<f64>, _>(col)
}

pub fn i(r: &SqliteRow, col: &str) -> Result<Option<i64>, E> {
    r.try_get_unchecked::<Option<i64>, _>(col)
}

pub fn s(r: &SqliteRow, col: &str) -> Result<Option<String>, E> {
    r.try_get_unchecked::<Option<String>, _>(col)
}

pub fn dt(r: &SqliteRow, col: &str) -> Result<Option<NaiveDateTime>, E> {
    Ok(s(r, col)?.and_then(|t| parse_dt(&t)))
}

pub fn date(r: &SqliteRow, col: &str) -> Result<Option<NaiveDate>, E> {
    Ok(s(r, col)?.and_then(|t| t.get(..10).and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())))
}

/// `bool(x)` of an optional float column (`if activity.distance_m:`).
pub fn truthy_f(v: Option<f64>) -> Option<f64> {
    v.filter(|x| *x != 0.0)
}

/// `Activity` (models.py:61).
#[derive(Clone, Debug, Default)]
pub struct Activity {
    pub id: i64,
    pub user_id: Option<i64>,
    pub activity_type: Option<String>,
    pub name: Option<String>,
    pub started_at: Option<NaiveDateTime>,
    pub synced_at: Option<NaiveDateTime>,
    pub duration_sec: Option<f64>,
    pub distance_m: Option<f64>,
    pub avg_hr: Option<i64>,
    pub max_hr: Option<i64>,
    pub min_hr: Option<i64>,
    pub avg_pace_min_km: Option<f64>,
    pub calories: Option<f64>,
    pub elevation_gain: Option<f64>,
    pub elevation_loss: Option<f64>,
    pub avg_cadence: Option<f64>,
    pub avg_stride: Option<f64>,
    pub training_effect_aerobic: Option<f64>,
    pub training_effect_anaerobic: Option<f64>,
    pub vo2max: Option<f64>,
    pub laps_json: Option<String>,
    pub splits_json: Option<String>,
    pub hr_zones_json: Option<String>,
    pub weather_json: Option<String>,
    pub raw_json: Option<String>,
    pub power_zones_json: Option<String>,
    pub mean_max_json: Option<String>,
    pub avg_ground_contact_time: Option<f64>,
    pub avg_vertical_oscillation: Option<f64>,
    pub avg_vertical_ratio: Option<f64>,
    pub normalized_power: Option<f64>,
    pub training_stress_score: Option<f64>,
    pub intensity_factor: Option<f64>,
    pub avg_respiration_rate: Option<f64>,
    pub max_respiration_rate: Option<f64>,
    pub avg_speed: Option<f64>,
    pub max_speed: Option<f64>,
    pub max_elevation: Option<f64>,
    pub min_elevation: Option<f64>,
    pub max_cadence: Option<f64>,
    pub run_time_sec: Option<f64>,
    pub walk_time_sec: Option<f64>,
    pub decoupling_pct: Option<f64>,
    pub efficiency_factor: Option<f64>,
    pub rpe: Option<i64>,
}

impl Activity {
    pub fn from_row(r: &SqliteRow) -> Result<Self, E> {
        Ok(Self {
            id: i(r, "id")?.unwrap_or(0),
            user_id: i(r, "user_id")?,
            activity_type: s(r, "activity_type")?,
            name: s(r, "name")?,
            started_at: dt(r, "started_at")?,
            synced_at: dt(r, "synced_at")?,
            duration_sec: f(r, "duration_sec")?,
            distance_m: f(r, "distance_m")?,
            avg_hr: i(r, "avg_hr")?,
            max_hr: i(r, "max_hr")?,
            min_hr: i(r, "min_hr")?,
            avg_pace_min_km: f(r, "avg_pace_min_km")?,
            calories: f(r, "calories")?,
            elevation_gain: f(r, "elevation_gain")?,
            elevation_loss: f(r, "elevation_loss")?,
            avg_cadence: f(r, "avg_cadence")?,
            avg_stride: f(r, "avg_stride")?,
            training_effect_aerobic: f(r, "training_effect_aerobic")?,
            training_effect_anaerobic: f(r, "training_effect_anaerobic")?,
            vo2max: f(r, "vo2max")?,
            laps_json: s(r, "laps_json")?,
            splits_json: s(r, "splits_json")?,
            hr_zones_json: s(r, "hr_zones_json")?,
            weather_json: s(r, "weather_json")?,
            raw_json: s(r, "raw_json")?,
            power_zones_json: s(r, "power_zones_json")?,
            mean_max_json: s(r, "mean_max_json")?,
            avg_ground_contact_time: f(r, "avg_ground_contact_time")?,
            avg_vertical_oscillation: f(r, "avg_vertical_oscillation")?,
            avg_vertical_ratio: f(r, "avg_vertical_ratio")?,
            normalized_power: f(r, "normalized_power")?,
            training_stress_score: f(r, "training_stress_score")?,
            intensity_factor: f(r, "intensity_factor")?,
            avg_respiration_rate: f(r, "avg_respiration_rate")?,
            max_respiration_rate: f(r, "max_respiration_rate")?,
            avg_speed: f(r, "avg_speed")?,
            max_speed: f(r, "max_speed")?,
            max_elevation: f(r, "max_elevation")?,
            min_elevation: f(r, "min_elevation")?,
            max_cadence: f(r, "max_cadence")?,
            run_time_sec: f(r, "run_time_sec")?,
            walk_time_sec: f(r, "walk_time_sec")?,
            decoupling_pct: f(r, "decoupling_pct")?,
            efficiency_factor: f(r, "efficiency_factor")?,
            rpe: i(r, "rpe")?,
        })
    }
}

/// `AthleteProfile` (models.py:267).
#[derive(Clone, Debug, Default)]
pub struct Profile {
    pub name: Option<String>,
    pub date_of_birth: Option<NaiveDate>,
    pub weight_kg: Option<f64>,
    pub goal_race: Option<String>,
    pub goal_race_date: Option<NaiveDate>,
    pub threshold_pace_min_km: Option<f64>,
    pub threshold_hr: Option<i64>,
    pub threshold_power: Option<i64>,
    pub max_hr: Option<i64>,
    pub resting_hr: Option<i64>,
    pub injury_history: Option<String>,
    pub weekly_availability: Option<String>,
    pub training_preferences: Option<String>,
    pub training_volume: Option<String>,
    pub difficulty: Option<String>,
    pub running_ability: Option<String>,
    pub elevation_profile: Option<String>,
    pub weekly_mileage_km: Option<f64>,
    pub longest_run_km: Option<f64>,
    pub runs_per_week: Option<i64>,
    pub available_days: Option<String>,
    pub long_run_day: Option<String>,
    pub race_times_json: Option<String>,
    pub target_weekly_km: Option<f64>,
}

impl Profile {
    pub fn from_row(r: &SqliteRow) -> Result<Self, E> {
        Ok(Self {
            name: s(r, "name")?,
            date_of_birth: date(r, "date_of_birth")?,
            weight_kg: f(r, "weight_kg")?,
            goal_race: s(r, "goal_race")?,
            goal_race_date: date(r, "goal_race_date")?,
            threshold_pace_min_km: f(r, "threshold_pace_min_km")?,
            threshold_hr: i(r, "threshold_hr")?,
            threshold_power: i(r, "threshold_power")?,
            max_hr: i(r, "max_hr")?,
            resting_hr: i(r, "resting_hr")?,
            injury_history: s(r, "injury_history")?,
            weekly_availability: s(r, "weekly_availability")?,
            training_preferences: s(r, "training_preferences")?,
            training_volume: s(r, "training_volume")?,
            difficulty: s(r, "difficulty")?,
            running_ability: s(r, "running_ability")?,
            elevation_profile: s(r, "elevation_profile")?,
            weekly_mileage_km: f(r, "weekly_mileage_km")?,
            longest_run_km: f(r, "longest_run_km")?,
            runs_per_week: i(r, "runs_per_week")?,
            available_days: s(r, "available_days")?,
            long_run_day: s(r, "long_run_day")?,
            race_times_json: s(r, "race_times_json")?,
            target_weekly_km: f(r, "target_weekly_km")?,
        })
    }
}

/// `MetricZone` (models.py:242).
#[derive(Clone, Debug)]
pub struct MetricZone {
    pub metric_key: String,
    pub zone_name: String,
    pub percentile_label: String,
    pub min_value: Option<f64>,
    pub max_value: Option<f64>,
}

impl MetricZone {
    pub fn from_row(r: &SqliteRow) -> Result<Self, E> {
        Ok(Self {
            metric_key: s(r, "metric_key")?.unwrap_or_default(),
            zone_name: s(r, "zone_name")?.unwrap_or_default(),
            percentile_label: s(r, "percentile_label")?.unwrap_or_default(),
            min_value: f(r, "min_value")?,
            max_value: f(r, "max_value")?,
        })
    }
}

/// `ZoneConfig` (models.py:309).
#[derive(Clone, Debug)]
pub struct ZoneConfig {
    pub zone_type: String,
    pub zone_number: i64,
    pub zone_name: String,
    pub min_pct: Option<f64>,
    pub max_pct: Option<f64>,
}

impl ZoneConfig {
    pub fn from_row(r: &SqliteRow) -> Result<Self, E> {
        Ok(Self {
            zone_type: s(r, "zone_type")?.unwrap_or_default(),
            zone_number: i(r, "zone_number")?.unwrap_or(0),
            zone_name: s(r, "zone_name")?.unwrap_or_default(),
            min_pct: f(r, "min_pct")?,
            max_pct: f(r, "max_pct")?,
        })
    }
}

/// `DailySummary` (models.py:146), the columns `context.py` and readiness read.
#[derive(Clone, Debug, Default)]
pub struct DailySummary {
    pub date: Option<NaiveDate>,
    pub steps: Option<i64>,
    pub total_calories: Option<i64>,
    pub resting_hr: Option<i64>,
    pub stress_avg: Option<i64>,
    pub sleep_seconds: Option<i64>,
    pub sleep_score: Option<f64>,
    pub body_battery_high: Option<i64>,
    pub body_battery_low: Option<i64>,
    pub intensity_minutes: Option<i64>,
    pub hrv_avg: Option<f64>,
    pub hrv_weekly_avg: Option<f64>,
    pub hrv_status: Option<String>,
}

impl DailySummary {
    pub fn from_row(r: &SqliteRow) -> Result<Self, E> {
        Ok(Self {
            date: date(r, "date")?,
            steps: i(r, "steps")?,
            total_calories: i(r, "total_calories")?,
            resting_hr: i(r, "resting_hr")?,
            stress_avg: i(r, "stress_avg")?,
            sleep_seconds: i(r, "sleep_seconds")?,
            sleep_score: f(r, "sleep_score")?,
            body_battery_high: i(r, "body_battery_high")?,
            body_battery_low: i(r, "body_battery_low")?,
            intensity_minutes: i(r, "intensity_minutes")?,
            hrv_avg: f(r, "hrv_avg")?,
            hrv_weekly_avg: f(r, "hrv_weekly_avg")?,
            hrv_status: s(r, "hrv_status")?,
        })
    }
}

/// `DailyCheckin` (models.py:179).
#[derive(Clone, Debug, Default)]
pub struct Checkin {
    pub soreness: Option<i64>,
    pub energy: Option<i64>,
    pub mood: Option<i64>,
    pub soreness_note: Option<String>,
}

impl Checkin {
    pub fn from_row(r: &SqliteRow) -> Result<Self, E> {
        Ok(Self {
            soreness: i(r, "soreness")?,
            energy: i(r, "energy")?,
            mood: i(r, "mood")?,
            soreness_note: s(r, "soreness_note")?,
        })
    }
}
