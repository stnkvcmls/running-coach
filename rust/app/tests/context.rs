//! Differential test of the `app/coach/context.py` port: replays every fixture in
//! `tests/fixtures/context/*.jsonl` (ground truth, produced by running the ORIGINAL with
//! `rust/tools/gen_context_fixtures.py`) against a throwaway copy of the seed database and asserts
//! the Rust output equals the original's, byte for byte.
//!
//! The database: `RC_TEST_DB` must point at the migrated seed database. Build it with
//!   `.venv2/Scripts/python.exe rust/tools/gen_context_fixtures.py --make-base-db PATH`
//! If `RC_TEST_DB` is unset the test builds one itself into `target/` using the project Python
//! (`RC_PYTHON`, else `$RC_VENV/Scripts/python.exe` or `.venv2` of the repo root) and fails loudly
//! when that is impossible. Each scenario copies the database, applies `setup/<scenario>.sql` and
//! replays its operations in order (the original's reads write: the load series, the threshold
//! cache, mean-max curves), then compares the rows those writes left behind.
//!
//! The clock is pinned per scenario (`RC_FAKE_NOW` + `RC_FAKE_NOW_FROZEN`, see `src/clock.rs`).
//! `RC_CONTEXT_ONLY=name1,name2` replays a subset; `RC_CONTEXT_MAX_DIFFS=n` limits the report.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use chrono::NaiveDate;
use rc_app::context::{self, Zones};
use serde_json::{Value, json};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Row, SqlitePool, TypeInfo, ValueRef};

/// Scenarios whose output is KNOWN to differ from the original, with the reason. They are still
/// replayed: the test fails if one starts to match (then delete it from this list).
///
/// - `json_edge`: Python's `json.loads` accepts `NaN`/`Infinity` tokens and integers of any size,
///   which `serde_json` cannot hold; a stored document using them is "invalid JSON" to the port, so a
///   section the original prints (the other zones of a list, say) is dropped. Garmin does not send them.
/// - `typed_columns`: SQLite holds a non-integral REAL (`150.5`) in an INTEGER column and SQLAlchemy
///   hands it back as a float, so Python prints `Avg HR: 150.5 bpm`; the port reads INTEGER columns
///   as integers (`150`). The Garmin sync only ever writes integers there, so it is left as is.
const KNOWN_DIVERGENT: &[&str] = &["typed_columns", "json_edge"];

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fixtures_dir() -> PathBuf {
    manifest_dir().join("tests").join("fixtures").join("context")
}

/// The migrated seed database: `RC_TEST_DB`, or one built with the project Python.
fn base_db() -> PathBuf {
    if let Ok(p) = std::env::var("RC_TEST_DB") {
        return PathBuf::from(p);
    }
    let target = manifest_dir().join("target").join("context-test-base.db");
    if target.exists() {
        return target;
    }
    let repo = manifest_dir().join("..").join("..");
    let venv = std::env::var("RC_VENV")
        .map(PathBuf::from)
        .unwrap_or_else(|_| repo.join(".venv2"));
    let python = std::env::var("RC_PYTHON").map(PathBuf::from).unwrap_or_else(|_| {
        let win = venv.join("Scripts").join("python.exe");
        if win.exists() {
            win
        } else {
            venv.join("bin").join("python")
        }
    });
    let script = repo.join("rust").join("tools").join("gen_context_fixtures.py");
    let status = Command::new(&python)
        .arg(&script)
        .arg("--make-base-db")
        .arg(&target)
        .status()
        .unwrap_or_else(|e| {
            panic!(
                "set RC_TEST_DB (see the header of tests/context.rs): cannot run {}: {e}",
                python.display()
            )
        });
    assert!(status.success(), "building the base database failed");
    target
}

async fn open(path: &Path) -> SqlitePool {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .busy_timeout(Duration::from_secs(30));
    SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .expect("opening the scenario database")
}

fn date_of(v: &Value) -> Option<NaiveDate> {
    v.as_str()
        .map(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").expect("fixture date"))
}

fn zone_config_rows(zs: &[context::ZoneConfig]) -> Value {
    Value::Array(
        zs.iter()
            .map(|z| json!([z.zone_type, z.zone_number, z.zone_name, z.min_pct, z.max_pct]))
            .collect(),
    )
}

/// The Rust counterpart of `Runner.run` in gen_context_fixtures.py: `{"text": ...}` or `{"error": ...}`.
async fn run_op(pool: &SqlitePool, op: &Value) -> Value {
    let user_id = op["user_id"].as_i64().unwrap_or(1);
    let kind = op["op"].as_str().unwrap_or_default();
    let result: Result<Value, sqlx::Error> = async {
        Ok(match kind {
            "build" => {
                let text = context::build_context(
                    pool,
                    op["trigger_type"].as_str().unwrap_or_default(),
                    op["trigger_data"].as_str().unwrap_or_default(),
                    date_of(&op["reference_date"]),
                    user_id,
                )
                .await?;
                json!(text)
            }
            "activity_for" => json!(
                context::format_activity_context_for(pool, user_id, op["activity_id"].as_i64().unwrap_or(0)).await?
            ),
            "activity_nodb" | "activity_bare" => {
                let Some(a) = context::load_activity(pool, user_id, op["activity_id"].as_i64().unwrap_or(0)).await?
                else {
                    return Ok(Value::Null);
                };
                let text = if kind == "activity_bare" {
                    let zones = Zones {
                        by_metric: None,
                        hr: &[],
                        pace: &[],
                        threshold_hr: None,
                        threshold_pace: None,
                    };
                    context::format_activity_context(&a, &zones, None).await?
                } else {
                    let by_metric = context::load_zones(pool).await?;
                    let zc = context::load_zone_configs(pool, user_id).await?;
                    let zones = Zones {
                        by_metric: Some(&by_metric),
                        hr: &zc.hr,
                        pace: &zc.pace,
                        threshold_hr: zc.threshold_hr,
                        threshold_pace: zc.threshold_pace,
                    };
                    context::format_activity_context(&a, &zones, None).await?
                };
                json!(text)
            }
            "daily" => match context::load_daily_summary(pool, op["summary_id"].as_i64().unwrap_or(0)).await? {
                Some(s) => json!(context::format_daily_context(&s)),
                None => Value::Null,
            },
            "profile" => match context::load_profile(pool, user_id).await? {
                Some(p) => json!(context::format_athlete_profile_context(
                    &p,
                    date_of(&op["reference_date"])
                )?),
                None => Value::Null,
            },
            "memory" => json!(context::format_coach_memory_context(pool, user_id).await?),
            "heat" => {
                json!(context::recent_heat_stress(pool, date_of(&op["reference_date"]).expect("date"), user_id).await?)
            }
            "heat_note" => {
                json!(
                    context::recent_heat_stress_note(pool, date_of(&op["reference_date"]).expect("date"), user_id)
                        .await?
                )
            }
            "zone_configs" => {
                let zc = context::load_zone_configs(pool, user_id).await?;
                json!({
                    "hr": zone_config_rows(&zc.hr),
                    "pace": zone_config_rows(&zc.pace),
                    "threshold_hr": zc.threshold_hr,
                    "threshold_pace": zc.threshold_pace,
                })
            }
            "zones" => Value::Array(
                context::load_zones(pool)
                    .await?
                    .iter()
                    .map(|(k, zs)| {
                        json!([
                            k,
                            zs.iter()
                                .map(|z| json!([z.zone_name, z.percentile_label, z.min_value, z.max_value]))
                                .collect::<Vec<_>>()
                        ])
                    })
                    .collect(),
            ),
            "classify" => {
                let zs = context::load_zones(pool).await?;
                let metric = op["metric"].as_str().unwrap_or_default();
                let list = zs
                    .iter()
                    .find(|(k, _)| k == metric)
                    .map_or(&[][..], |(_, v)| v.as_slice());
                json!(context::classify_metric(op["value"].as_f64().unwrap_or(0.0), list))
            }
            other => panic!("unknown fixture op {other}"),
        })
    }
    .await;
    match result {
        Ok(v) => json!({ "text": v }),
        Err(e) => json!({ "error": e.to_string() }),
    }
}

/// FNV-1a 64 over the bytes, as `fnv1a64` in gen_context_fixtures.py.
fn fnv1a64(text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// A cell as the generator's `canon`: `None`, Python `repr` of a float, `str` of an int, the text.
fn canon(row: &sqlx::sqlite::SqliteRow, i: usize) -> String {
    let raw = row.try_get_raw(i).expect("cell");
    if raw.is_null() {
        return "None".to_string();
    }
    match raw.type_info().name() {
        "INTEGER" => row
            .try_get_unchecked::<i64, _>(i)
            .map(|v| v.to_string())
            .unwrap_or_default(),
        "REAL" => row
            .try_get_unchecked::<f64, _>(i)
            .map(context::float_repr)
            .unwrap_or_default(),
        _ => row.try_get_unchecked::<String, _>(i).unwrap_or_default(),
    }
}

async fn fingerprint(pool: &SqlitePool, sql: &str) -> Value {
    let rows = sqlx::query(sql).fetch_all(pool).await.expect("state query");
    let lines: Vec<String> = rows
        .iter()
        .map(|r| (0..r.len()).map(|i| canon(r, i)).collect::<Vec<_>>().join("|"))
        .collect();
    json!({ "rows": rows.len(), "fnv": fnv1a64(&lines.join("\n")) })
}

/// The `STATE_QUERIES` of the generator (same SQL, same order).
async fn state(pool: &SqlitePool) -> Value {
    json!({
        "daily_load_series": fingerprint(pool, "SELECT user_id, date, tss, ctl, atl, tsb, acwr, ramp_rate_7d, ramp_rate_28d, injury_risk, sport_breakdown_json FROM daily_load_series ORDER BY user_id, date").await,
        "activity_curves": fingerprint(pool, "SELECT id, mean_max_json FROM activities ORDER BY id").await,
        "sync_status": fingerprint(pool, "SELECT user_id, key, value FROM sync_status WHERE key IN ('threshold_estimate', 'training_load_watermark') ORDER BY user_id, key").await,
    })
}

/// A short, readable description of how two prompt texts differ.
fn describe(expected: &Value, actual: &Value) -> String {
    match (expected["text"].as_str(), actual["text"].as_str()) {
        (Some(e), Some(a)) => {
            let (el, al): (Vec<&str>, Vec<&str>) = (e.split('\n').collect(), a.split('\n').collect());
            for k in 0..el.len().max(al.len()) {
                if el.get(k) != al.get(k) {
                    return format!(
                        "line {}:\n    expected: {:?}\n    actual:   {:?}",
                        k + 1,
                        el.get(k).unwrap_or(&"<end>"),
                        al.get(k).unwrap_or(&"<end>")
                    );
                }
            }
            "texts differ in line endings only".to_string()
        }
        _ => format!("expected {expected}\n    actual   {actual}"),
    }
}

#[test]
fn system_prompt_is_the_originals() {
    let expected = fs::read_to_string(fixtures_dir().join("system_prompt.txt")).expect("system_prompt.txt");
    assert_eq!(context::SYSTEM_PROMPT, expected);
}

#[tokio::test]
async fn every_fixture_matches_the_original() {
    let dir = fixtures_dir();
    let only: Option<Vec<String>> = std::env::var("RC_CONTEXT_ONLY")
        .ok()
        .map(|v| v.split(',').map(|s| s.trim().to_string()).collect());
    let max_diffs: usize = std::env::var("RC_CONTEXT_MAX_DIFFS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(12);
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("fixture directory")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no fixtures in {}", dir.display());
    let base = base_db();
    // SAFETY: this is the only test that touches the process environment, and it runs the
    // scenarios one after the other on this thread.
    unsafe { std::env::set_var("RC_FAKE_NOW_FROZEN", "1") };

    let (mut checked, mut failures, mut reported) = (0usize, 0usize, 0usize);
    for file in files {
        let name = file
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        if only.as_ref().is_some_and(|o| !o.contains(&name)) {
            continue;
        }
        let text = fs::read_to_string(&file).expect("fixture file");
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).expect("fixture line"))
            .collect();
        let header = &lines[0];
        // SAFETY: see above.
        unsafe {
            std::env::set_var("RC_FAKE_NOW", header["now"].as_str().unwrap_or_default());
            std::env::set_var("TIMEZONE", header["timezone"].as_str().unwrap_or("UTC"));
        }

        let db_path = std::env::temp_dir().join(format!("rc-context-{}-{name}.db", std::process::id()));
        fs::copy(&base, &db_path).expect("copying the base database");
        let pool = open(&db_path).await;
        let setup = fs::read_to_string(dir.join("setup").join(format!("{name}.sql"))).expect("setup sql");
        sqlx::raw_sql(&setup)
            .execute(&pool)
            .await
            .expect("applying the scenario SQL");

        let known = KNOWN_DIVERGENT.contains(&name.as_str());
        let mut scenario_failures = 0usize;
        for (k, line) in lines.iter().enumerate().skip(1) {
            let actual = if line["op"] == "state" {
                state(&pool).await
            } else {
                run_op(&pool, line).await
            };
            let expected = &line["expect"];
            checked += 1;
            let same = if line["op"] == "state" {
                actual == *expected
            } else if expected.get("error").is_some() {
                actual.get("error").is_some() // the exception's name is Python's: only "it fails" is compared
            } else {
                actual == *expected
            };
            if !same {
                scenario_failures += 1;
                if !known {
                    failures += 1;
                }
                if !known && reported < max_diffs {
                    reported += 1;
                    let what = if line["op"] == "state" {
                        format!("expected {expected}\n    actual   {actual}")
                    } else {
                        describe(expected, &actual)
                    };
                    let mut shown = line.clone();
                    if let Some(o) = shown.as_object_mut() {
                        o.remove("expect");
                        if let Some(t) = o
                            .get("trigger_data")
                            .and_then(Value::as_str)
                            .map(|t| t.chars().take(30).collect::<String>())
                        {
                            o.insert("trigger_data".into(), json!(t));
                        }
                    }
                    eprintln!("MISMATCH {name}:{} {shown}\n    {what}", k + 1);
                }
            }
        }
        eprintln!(
            "{name}: {} operations, {scenario_failures} differ{}",
            lines.len() - 1,
            if known {
                " (known divergence, see KNOWN_DIVERGENT)"
            } else {
                ""
            }
        );
        if known {
            assert!(
                scenario_failures > 0,
                "{name} now matches the original: remove it from KNOWN_DIVERGENT"
            );
        }
        pool.close().await;
        let _ = fs::remove_file(&db_path);
    }
    assert_eq!(
        failures, 0,
        "{failures} of {checked} fixture operations differ from the original"
    );
    eprintln!("{checked} fixture operations equal the original");
}
