//! `_seed_metric_zones` and `_seed_zone_configs` of `app/database.py`: default rows for two tables, only when the table
//! is empty. Any error (the table is missing, a constraint fails) is swallowed like the original's `except Exception`
//! (it logs at DEBUG, which the app never prints), and nothing of a failed attempt stays (the original's implicit
//! transaction is rolled back when its connection closes without a commit).

use sqlx::SqliteConnection;

/// `(metric_key, zone_name, zone_color, percentile_label, min_value, max_value)`.
type MetricZone = (&'static str, &'static str, &'static str, &'static str, Option<f64>, Option<f64>);
/// The original's rows, in its order.
#[rustfmt::skip]
const METRIC_ZONES: [MetricZone; 20] = [
    // Cadence (higher is better)
    ("cadence", "excellent", "#ff69b4", ">95%", Some(185.0), None),
    ("cadence", "above_avg", "#3498db", "70-95%", Some(174.0), Some(185.0)),
    ("cadence", "average", "#2ecc71", "30-69%", Some(163.0), Some(173.0)),
    ("cadence", "below_avg", "#f39c12", "5-29%", Some(151.0), Some(162.0)),
    ("cadence", "poor", "#e74c3c", "<5%", None, Some(151.0)),
    // Ground Contact Time (lower is better)
    ("gct", "excellent", "#ff69b4", ">95%", None, Some(208.0)),
    ("gct", "above_avg", "#3498db", "70-95%", Some(208.0), Some(240.0)),
    ("gct", "average", "#2ecc71", "30-69%", Some(241.0), Some(272.0)),
    ("gct", "below_avg", "#f39c12", "5-29%", Some(273.0), Some(305.0)),
    ("gct", "poor", "#e74c3c", "<5%", Some(305.0), None),
    // Vertical Oscillation (lower is better)
    ("vert_osc", "excellent", "#ff69b4", ">95%", None, Some(6.4)),
    ("vert_osc", "above_avg", "#3498db", "70-95%", Some(6.4), Some(8.1)),
    ("vert_osc", "average", "#2ecc71", "30-69%", Some(8.1), Some(9.7)),
    ("vert_osc", "below_avg", "#f39c12", "5-29%", Some(9.7), Some(11.5)),
    ("vert_osc", "poor", "#e74c3c", "<5%", Some(11.5), None),
    // Vertical Ratio (lower is better)
    ("vert_ratio", "excellent", "#ff69b4", ">95%", None, Some(6.1)),
    ("vert_ratio", "above_avg", "#3498db", "70-95%", Some(6.1), Some(7.4)),
    ("vert_ratio", "average", "#2ecc71", "30-69%", Some(7.4), Some(8.6)),
    ("vert_ratio", "below_avg", "#f39c12", "5-29%", Some(8.6), Some(10.1)),
    ("vert_ratio", "poor", "#e74c3c", "<5%", Some(10.1), None),
];

/// `(zone_type, zone_number, zone_name, zone_color, min_pct, max_pct)`.
type ZoneConfig = (&'static str, i64, &'static str, &'static str, Option<f64>, Option<f64>);
/// The original's rows, in its order.
#[rustfmt::skip]
const ZONE_CONFIGS: [ZoneConfig; 15] = [
    // HR zones (% of threshold HR; higher % = higher HR = harder)
    ("hr", 1, "Recovery", "#2ecc71", None, Some(81.0)),
    ("hr", 2, "Aerobic", "#3498db", Some(81.0), Some(90.0)),
    ("hr", 3, "Tempo", "#f39c12", Some(90.0), Some(96.0)),
    ("hr", 4, "Threshold", "#e67e22", Some(96.0), Some(103.0)),
    ("hr", 5, "VO2max", "#e74c3c", Some(103.0), None),
    // Pace zones (% of threshold pace in min/km; higher % = slower pace = easier)
    ("pace", 1, "Easy", "#2ecc71", Some(115.0), None),
    ("pace", 2, "Aerobic", "#3498db", Some(106.0), Some(115.0)),
    ("pace", 3, "Tempo", "#f39c12", Some(100.0), Some(106.0)),
    ("pace", 4, "Threshold", "#e67e22", Some(94.0), Some(100.0)),
    ("pace", 5, "Speed", "#e74c3c", None, Some(94.0)),
    // Power zones (% of FTP; higher % = higher power = harder)
    ("power", 1, "Recovery", "#2ecc71", None, Some(55.0)),
    ("power", 2, "Endurance", "#3498db", Some(55.0), Some(75.0)),
    ("power", 3, "Tempo", "#f39c12", Some(75.0), Some(90.0)),
    ("power", 4, "Threshold", "#e67e22", Some(90.0), Some(105.0)),
    ("power", 5, "VO2max", "#e74c3c", Some(105.0), None),
];

async fn seed_metric_zones_inner(conn: &mut SqliteConnection) -> Result<(), sqlx::Error> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM metric_zones").fetch_one(&mut *conn).await?;
    if count > 0 {
        return Ok(());
    }
    sqlx::query("BEGIN").execute(&mut *conn).await?;
    for (key, name, color, label, min, max) in METRIC_ZONES {
        let inserted = sqlx::query(
            "INSERT INTO metric_zones (metric_key, zone_name, zone_color, percentile_label, min_value, max_value) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(key)
        .bind(name)
        .bind(color)
        .bind(label)
        .bind(min)
        .bind(max)
        .execute(&mut *conn)
        .await;
        if let Err(e) = inserted {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            return Err(e);
        }
    }
    sqlx::query("COMMIT").execute(&mut *conn).await?;
    Ok(())
}

async fn seed_zone_configs_inner(conn: &mut SqliteConnection) -> Result<(), sqlx::Error> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM zone_configs").fetch_one(&mut *conn).await?;
    if count > 0 {
        return Ok(());
    }
    sqlx::query("BEGIN").execute(&mut *conn).await?;
    for (kind, number, name, color, min, max) in ZONE_CONFIGS {
        let inserted = sqlx::query(
            "INSERT INTO zone_configs (zone_type, zone_number, zone_name, zone_color, min_pct, max_pct) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(kind)
        .bind(number)
        .bind(name)
        .bind(color)
        .bind(min)
        .bind(max)
        .execute(&mut *conn)
        .await;
        if let Err(e) = inserted {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            return Err(e);
        }
    }
    sqlx::query("COMMIT").execute(&mut *conn).await?;
    Ok(())
}

/// `_seed_metric_zones()`: errors are swallowed.
pub async fn seed_metric_zones(conn: &mut SqliteConnection) {
    let _ = seed_metric_zones_inner(conn).await;
}

/// `_seed_zone_configs()`: errors are swallowed.
pub async fn seed_zone_configs(conn: &mut SqliteConnection) {
    let _ = seed_zone_configs_inner(conn).await;
}

#[cfg(test)]
mod tests {
    use sqlx::Connection;

    use super::*;

    #[tokio::test]
    async fn seeds_once_and_only_into_empty_tables() {
        let mut conn = SqliteConnection::connect("sqlite::memory:").await.expect("memory db");
        super::super::migrate::init_schema(&mut conn, &|_: &str| {}).await.expect("migrate");
        seed_metric_zones(&mut conn).await;
        seed_zone_configs(&mut conn).await;
        let (zones, configs): (i64, i64) = sqlx::query_as("SELECT (SELECT COUNT(*) FROM metric_zones), (SELECT COUNT(*) FROM zone_configs)")
            .fetch_one(&mut conn)
            .await
            .expect("counts");
        assert_eq!((zones, configs), (20, 15));
        seed_metric_zones(&mut conn).await;
        seed_zone_configs(&mut conn).await;
        let (zones, configs): (i64, i64) = sqlx::query_as("SELECT (SELECT COUNT(*) FROM metric_zones), (SELECT COUNT(*) FROM zone_configs)")
            .fetch_one(&mut conn)
            .await
            .expect("counts");
        assert_eq!((zones, configs), (20, 15));
        // Defaults filled by the schema: the user the rows belong to.
        let user: i64 = sqlx::query_scalar("SELECT DISTINCT user_id FROM zone_configs").fetch_one(&mut conn).await.expect("user");
        assert_eq!(user, 1);
    }

    #[tokio::test]
    async fn a_missing_table_is_swallowed() {
        let mut conn = SqliteConnection::connect("sqlite::memory:").await.expect("memory db");
        seed_metric_zones(&mut conn).await;
        seed_zone_configs(&mut conn).await;
    }
}
