//! What the Python app does before it serves (ADR-015): `app/database.py` (the engine, `init_db`, the two seeds) and the
//! startup part of `app/main.py` `lifespan` (`_check_security_config`, `init_db()`, `os.makedirs(garmin_token_dir)`).
//!
//! Order, exactly the original's: create the database's directory (`database.py` does it at import, before anything
//! else) -> security guard -> `init_db` (baseline detection, `alembic upgrade head`, the two seeds) -> create the Garmin
//! token directory. The schema comes from `migrations.sql`, generated from the real alembic migrations
//! (`rust/tools/gen_migrations.py`); `rust/tools/compare_schema.py` proves the result byte for byte against Python.
//!
//! Who runs it: this process, before it starts the original child, unless `RC_ORIGINAL_STARTUP=1` (kill switch: the
//! original does all of it, as before and Rust skips it). Either way the
//! child's own `init_db` finds an up-to-date database and changes nothing.

mod migrate;
mod seed;

use std::path::Path;

use chrono::Local;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode};
use sqlx::{ConnectOptions, SqliteConnection};

use crate::config::Settings;

/// Python's `_LOOPBACK_HOSTS`.
const LOOPBACK_HOSTS: [&str; 3] = ["127.0.0.1", "::1", "localhost"];

/// Does THIS process do the startup work? `RC_ORIGINAL_STARTUP=1` gives all of it back to the Python original.
pub fn rust_startup_enabled() -> bool {
    !std::env::var("RC_ORIGINAL_STARTUP").is_ok_and(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

/// The startup failed: print `message` on stderr and exit with `code` (3 = uvicorn's "Application startup failed",
/// 1 = an exception while importing the app).
#[derive(Debug)]
pub struct StartupError {
    pub message: String,
    pub code: i32,
}

/// One line of the original's log format (`logging.basicConfig(format="%(asctime)s [%(levelname)s] %(name)s: %(message)s")`).
fn log(level: &str, name: &str, message: &str) {
    eprintln!("{} [{level}] {name}: {message}", Local::now().format("%Y-%m-%d %H:%M:%S,%3f"));
}

/// Python's `repr()` of a `str` (what `%r` prints): single quotes unless the text holds a `'` and no `"`.
fn py_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') { '"' } else { '\'' };
    let mut out = String::from(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `_check_security_config()`: refuse to start with auth disabled on a non-loopback bind address.
/// With `ALLOW_INSECURE_BIND` it only logs the banner.
pub fn check_security_config(settings: &Settings) -> Result<(), StartupError> {
    if settings.auth_enabled || LOOPBACK_HOSTS.contains(&settings.bind_host.as_str()) {
        return Ok(());
    }
    let host = py_repr(&settings.bind_host);
    log(
        "CRITICAL",
        "app.main",
        &format!(
            "!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!\n  SECURITY WARNING\n  auth_enabled=False  AND  bind_host={host} (non-loopback)\n  Every request is accepted without authentication.\n  All user data is publicly readable and writable.\n  Set AUTH_ENABLED=true (with Cloudflare Access) or restrict\n  BIND_HOST to 127.0.0.1 before exposing this instance.\n  Refusing to start. Set ALLOW_INSECURE_BIND=true to override.\n!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!"
        ),
    );
    if settings.allow_insecure_bind {
        return Ok(());
    }
    Err(StartupError {
        message: format!(
            "RuntimeError: Refusing to start: auth_enabled=False and bind_host={host} (non-loopback). Set AUTH_ENABLED=true or BIND_HOST=127.0.0.1, or set ALLOW_INSECURE_BIND=true to override."
        ),
        code: 3,
    })
}

/// The connection options of the Python engine (`database.py`): the file is created when missing (SQLite does it on the
/// first connect), `PRAGMA journal_mode=WAL` and `PRAGMA foreign_keys=ON` on every connection. The busy timeout is
/// NOT the engine's 5 s (pysqlite's default): ROUTES.md trap 21 depends on the Rust side waiting longer for a writer.
pub fn connect_options(db_path: &str) -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .filename(db_path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .foreign_keys(true)
        .busy_timeout(std::time::Duration::from_secs(30))
}

/// `os.makedirs(os.path.dirname(db_path), exist_ok=True)`; a bare file name has the dirname `''`, which fails there.
fn make_db_dir(db_path: &str) -> Result<(), StartupError> {
    let dir = Path::new(db_path).parent().map(Path::as_os_str).unwrap_or_default();
    if dir.is_empty() {
        return Err(StartupError {
            message: "FileNotFoundError: [Errno 2] No such file or directory: ''".into(),
            code: 1,
        });
    }
    std::fs::create_dir_all(dir).map_err(|e| StartupError { message: format!("OSError: {e}"), code: 1 })
}

fn info(message: &str) {
    log("INFO", "alembic.runtime.migration", message);
}

/// `init_db()`: baseline detection, `alembic upgrade head`, then the two seeds.
pub async fn init_db(conn: &mut SqliteConnection) -> Result<(), String> {
    migrate::init_schema(conn, &info).await.map_err(|e| e.to_string())?;
    seed::seed_metric_zones(conn).await;
    seed::seed_zone_configs(conn).await;
    Ok(())
}

/// Do everything the original does before it serves.
pub async fn run(settings: &Settings) -> Result<(), StartupError> {
    make_db_dir(&settings.db_path)?;
    check_security_config(settings)?;
    let mut conn = connect_options(&settings.db_path)
        .connect()
        .await
        .map_err(|e| StartupError { message: format!("sqlalchemy.exc.OperationalError: {e}"), code: 3 })?;
    let outcome = init_db(&mut conn).await;
    let _ = sqlx::Connection::close(conn).await;
    outcome.map_err(|message| StartupError { message, code: 3 })?;
    std::fs::create_dir_all(&settings.garmin_token_dir)
        .map_err(|e| StartupError { message: format!("OSError: {e}"), code: 3 })?;
    log("INFO", "app.main", "Database initialized");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(auth: bool, host: &str, allow: bool) -> Settings {
        let mut s = Settings::from_env();
        s.auth_enabled = auth;
        s.bind_host = host.into();
        s.allow_insecure_bind = allow;
        s
    }

    #[test]
    fn the_guard_refuses_only_auth_off_on_a_public_host() {
        for host in ["127.0.0.1", "::1", "localhost"] {
            assert!(check_security_config(&settings(false, host, false)).is_ok());
        }
        assert!(check_security_config(&settings(true, "0.0.0.0", false)).is_ok());
        assert!(check_security_config(&settings(false, "0.0.0.0", true)).is_ok());
        let err = check_security_config(&settings(false, "0.0.0.0", false)).expect_err("refused");
        assert_eq!(err.code, 3);
        assert_eq!(
            err.message,
            "RuntimeError: Refusing to start: auth_enabled=False and bind_host='0.0.0.0' (non-loopback). Set AUTH_ENABLED=true or BIND_HOST=127.0.0.1, or set ALLOW_INSECURE_BIND=true to override."
        );
    }

    #[test]
    fn repr_follows_python() {
        assert_eq!(py_repr("0.0.0.0"), "'0.0.0.0'");
        assert_eq!(py_repr("it's"), "\"it's\"");
        assert_eq!(py_repr("a'b\"c"), "'a\\'b\"c'");
        assert_eq!(py_repr("a\\b\n"), "'a\\\\b\\n'");
        assert_eq!(py_repr("\u{1}"), "'\\x01'");
        assert_eq!(py_repr("é"), "'é'");
    }

    #[test]
    fn a_bare_file_name_has_no_directory_to_make() {
        let err = make_db_dir("running_coach.db").expect_err("dirname is empty");
        assert_eq!(err.code, 1);
    }
}
