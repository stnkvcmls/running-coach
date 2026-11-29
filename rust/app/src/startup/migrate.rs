//! `alembic upgrade head` on SQLite, with the migrations of `alembic/versions/` embedded as SQL.
//!
//! `migrations.sql` is GENERATED (`rust/tools/gen_migrations.py` runs the real alembic migrations and records every
//! statement that changes the database, with the guards the migrations apply by introspection). This module only
//! parses it and runs it with alembic's bookkeeping (ADR-014):
//! * the version table `alembic_version` with the DDL alembic creates (`version_num VARCHAR(32)`, constraint
//!   `alembic_version_pkc`) and one row, `INSERT` for the first revision, `UPDATE ... WHERE version_num = <previous>`
//!   after it;
//! * one transaction per migration (alembic's own unit on SQLite, where DDL is not transactional: the version row is
//!   written in the same transaction as the migration's statements; here DDL is transactional too, so a failing
//!   migration leaves nothing behind, which Python's does not guarantee);
//! * `init_db`'s baseline rule: tables present (`activities`) but no recorded revision = stamp head, change nothing.

use sqlx::SqliteConnection;

const MIGRATIONS: &str = include_str!("migrations.sql");

/// `alembic_version`, exactly as alembic's `Table.create` emits it (trailing space after the comma included).
const VERSION_TABLE_DDL: &str = "CREATE TABLE alembic_version (\n\tversion_num VARCHAR(32) NOT NULL, \n\tCONSTRAINT alembic_version_pkc PRIMARY KEY (version_num)\n)";

/// A guard on a step, evaluated against the live schema when the step is reached.
#[derive(Debug, PartialEq)]
enum Cond {
    NoTable(String),
    Table(String),
    NoColumn(String, String),
    NoIndex(String),
    Index(String),
    /// No UNIQUE index or constraint on exactly these columns (in order).
    NoUnique(String, Vec<String>),
    /// A table-level UNIQUE constraint (index origin `u`) on exactly these columns.
    ConstraintUnique(String, Vec<String>),
}

#[derive(Debug, Default)]
struct Step {
    when: Vec<Cond>,
    require: Vec<Cond>,
    sql: Vec<String>,
}

#[derive(Debug)]
struct Migration {
    revision: String,
    down: Option<String>,
    doc: String,
    steps: Vec<Step>,
}

fn columns(raw: &str) -> Vec<String> {
    raw.split(',').map(|c| c.trim().to_string()).collect()
}

fn parse_cond(text: &str) -> Cond {
    let mut words = text.split_whitespace();
    let kind = words.next().unwrap_or_default();
    let a = words.next().unwrap_or_default().to_string();
    let b = words.next().unwrap_or_default();
    match kind {
        "no-table" => Cond::NoTable(a),
        "table" => Cond::Table(a),
        "no-column" => Cond::NoColumn(a, b.to_string()),
        "no-index" => Cond::NoIndex(a),
        "index" => Cond::Index(a),
        "no-unique" => Cond::NoUnique(a, columns(b)),
        "constraint-unique" => Cond::ConstraintUnique(a, columns(b)),
        other => panic!("migrations.sql: unknown condition {other:?}"),
    }
}

/// Parse `migrations.sql` (format: see `rust/tools/gen_migrations.py`). CRLF is normalised: the SQL text is stored
/// in `sqlite_master` and must be the same bytes on every platform.
fn parse(text: &str) -> Vec<Migration> {
    let mut migrations: Vec<Migration> = Vec::new();
    let mut sql: Option<String> = None;
    fn flush(sql: &mut Option<String>, migrations: &mut [Migration]) {
        if let Some(text) = sql.take()
            && let Some(step) = migrations.last_mut().and_then(|m| m.steps.last_mut())
        {
            step.sql.push(text.trim().to_string());
        }
    }
    for line in text.lines() {
        let Some(directive) = line.strip_prefix("-- @") else {
            if let Some(buf) = sql.as_mut() {
                buf.push_str(line);
                buf.push('\n');
            }
            continue;
        };
        flush(&mut sql, &mut migrations);
        let (name, rest) = directive.split_once(' ').unwrap_or((directive, ""));
        match name {
            "revision" => {
                let mut parts = rest.split_whitespace();
                let revision = parts.next().unwrap_or_default().to_string();
                let down = parts.next().and_then(|d| d.strip_prefix("down=")).filter(|d| *d != "-").map(str::to_string);
                migrations.push(Migration { revision, down, doc: String::new(), steps: Vec::new() });
            }
            "doc" => {
                if let Some(m) = migrations.last_mut() {
                    m.doc = rest.to_string();
                }
            }
            "step" => {
                if let Some(m) = migrations.last_mut() {
                    m.steps.push(Step::default());
                }
            }
            "when" | "require" => {
                if let Some(step) = migrations.last_mut().and_then(|m| m.steps.last_mut()) {
                    let cond = parse_cond(rest);
                    if name == "when" { step.when.push(cond) } else { step.require.push(cond) }
                }
            }
            "sql" => sql = Some(String::new()),
            other => panic!("migrations.sql: unknown directive {other:?}"),
        }
    }
    flush(&mut sql, &mut migrations);
    migrations
}

fn chain() -> Vec<Migration> {
    let migrations = parse(MIGRATIONS);
    for (i, m) in migrations.iter().enumerate() {
        let expected = i.checked_sub(1).map(|p| migrations[p].revision.as_str());
        assert_eq!(m.down.as_deref(), expected, "migrations.sql: broken chain at {}", m.revision);
    }
    migrations
}

/// The revision `alembic upgrade head` ends at.
pub fn head() -> String {
    chain().last().map(|m| m.revision.clone()).unwrap_or_default()
}

async fn count(conn: &mut SqliteConnection, sql: &str, binds: &[&str]) -> Result<i64, sqlx::Error> {
    let mut query = sqlx::query_scalar::<_, i64>(sql);
    for b in binds {
        query = query.bind(*b);
    }
    query.fetch_one(conn).await
}

pub async fn table_exists(conn: &mut SqliteConnection, table: &str) -> Result<bool, sqlx::Error> {
    Ok(count(conn, "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1", &[table]).await? > 0)
}

/// Unique indexes of `table` as `(origin, columns)`; origin is `c` (CREATE INDEX), `u` (UNIQUE constraint), `pk`.
async fn unique_indexes(conn: &mut SqliteConnection, table: &str) -> Result<Vec<(String, Vec<String>)>, sqlx::Error> {
    let indexes: Vec<(String, String)> =
        sqlx::query_as("SELECT name, origin FROM pragma_index_list(?1) WHERE \"unique\" = 1").bind(table).fetch_all(&mut *conn).await?;
    let mut out = Vec::new();
    for (name, origin) in indexes {
        let cols: Vec<Option<String>> =
            sqlx::query_scalar("SELECT name FROM pragma_index_info(?1) ORDER BY seqno").bind(&name).fetch_all(&mut *conn).await?;
        out.push((origin, cols.into_iter().map(Option::unwrap_or_default).collect()));
    }
    Ok(out)
}

async fn holds(conn: &mut SqliteConnection, cond: &Cond) -> Result<bool, sqlx::Error> {
    Ok(match cond {
        Cond::NoTable(t) => !table_exists(conn, t).await?,
        Cond::Table(t) => table_exists(conn, t).await?,
        Cond::NoColumn(t, c) => count(conn, "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2", &[t, c]).await? == 0,
        Cond::NoIndex(i) => count(conn, "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1", &[i]).await? == 0,
        Cond::Index(i) => count(conn, "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1", &[i]).await? > 0,
        Cond::NoUnique(t, cols) => !unique_indexes(conn, t).await?.iter().any(|(_, c)| c == cols),
        Cond::ConstraintUnique(t, cols) => unique_indexes(conn, t).await?.iter().any(|(o, c)| o == "u" && c == cols),
    })
}

/// A migration step failed, or the database is in a state the recorded migrations cannot handle.
#[derive(Debug)]
pub struct MigrateError(pub String);

impl std::fmt::Display for MigrateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<sqlx::Error> for MigrateError {
    fn from(e: sqlx::Error) -> Self {
        MigrateError(e.to_string())
    }
}

/// `MigrationContext.get_current_revision()`: `None` without the version table or with no row in it.
pub async fn current_revision(conn: &mut SqliteConnection) -> Result<Option<String>, MigrateError> {
    if !table_exists(conn, "alembic_version").await? {
        return Ok(None);
    }
    let mut rows: Vec<String> = sqlx::query_scalar("SELECT version_num FROM alembic_version").fetch_all(&mut *conn).await?;
    match rows.len() {
        0 => Ok(None),
        1 => Ok(rows.pop()),
        _ => Err(MigrateError("Version table 'alembic_version' has more than one head present in the database".into())),
    }
}

async fn ensure_version_table(conn: &mut SqliteConnection) -> Result<(), MigrateError> {
    if !table_exists(conn, "alembic_version").await? {
        sqlx::query(VERSION_TABLE_DDL).execute(&mut *conn).await?;
    }
    Ok(())
}

/// `alembic stamp head`: record the head revision without running anything.
pub async fn stamp_head(conn: &mut SqliteConnection, log: &dyn Fn(&str)) -> Result<(), MigrateError> {
    ensure_version_table(conn).await?;
    let head = head();
    log(&format!("Running stamp_revision  -> {head}"));
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
    let result = sqlx::query("INSERT INTO alembic_version (version_num) VALUES (?1)").bind(&head).execute(&mut *conn).await;
    finish(conn, result.map(|_| ())).await
}

/// COMMIT on success, ROLLBACK (and the original error) on failure.
async fn finish(conn: &mut SqliteConnection, result: Result<(), sqlx::Error>) -> Result<(), MigrateError> {
    match result {
        Ok(()) => {
            sqlx::query("COMMIT").execute(&mut *conn).await?;
            Ok(())
        }
        Err(e) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(e.into())
        }
    }
}

async fn run_migration(
    conn: &mut SqliteConnection,
    m: &Migration,
    previous: Option<&str>,
) -> Result<(), MigrateError> {
    sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
    let result: Result<(), MigrateError> = async {
        for step in &m.steps {
            let mut run = true;
            for cond in &step.when {
                if !holds(conn, cond).await? {
                    run = false;
                    break;
                }
            }
            if !run {
                continue;
            }
            for cond in &step.require {
                if !holds(conn, cond).await? {
                    return Err(MigrateError(format!(
                        "migration {}: the schema is not the one alembic's own chain builds ({cond:?} does not hold);                          start with RC_ORIGINAL_STARTUP=1 so the Python original migrates this database",
                        m.revision
                    )));
                }
            }
            for sql in &step.sql {
                sqlx::query(sql).execute(&mut *conn).await?;
            }
        }
        match previous {
            None => sqlx::query("INSERT INTO alembic_version (version_num) VALUES (?1)").bind(&m.revision).execute(&mut *conn).await?,
            Some(prev) => sqlx::query("UPDATE alembic_version SET version_num = ?1 WHERE version_num = ?2")
                .bind(&m.revision)
                .bind(prev)
                .execute(&mut *conn)
                .await?,
        };
        Ok(())
    }
    .await;
    match result {
        Ok(()) => sqlx::query("COMMIT").execute(&mut *conn).await.map(|_| ()).map_err(Into::into),
        Err(e) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(e)
        }
    }
}

/// `alembic upgrade head` from `current` (what `current_revision` returned).
pub async fn upgrade_head(
    conn: &mut SqliteConnection,
    current: Option<String>,
    log: &dyn Fn(&str),
) -> Result<(), MigrateError> {
    let migrations = chain();
    let first = match &current {
        None => 0,
        Some(rev) => match migrations.iter().position(|m| &m.revision == rev) {
            Some(i) => i + 1,
            None => return Err(MigrateError(format!("Can't locate revision identified by '{rev}'"))),
        },
    };
    if current.is_none() {
        ensure_version_table(conn).await?;
    }
    let mut previous = current;
    for m in &migrations[first..] {
        log(&format!("Running upgrade {} -> {}, {}", m.down.as_deref().unwrap_or(""), m.revision, m.doc));
        run_migration(conn, m, previous.as_deref()).await?;
        previous = Some(m.revision.clone());
    }
    Ok(())
}

/// `init_db()` minus the seeding: baseline detection, then `upgrade head`.
pub async fn init_schema(conn: &mut SqliteConnection, log: &dyn Fn(&str)) -> Result<(), MigrateError> {
    let mut current = current_revision(conn).await?;
    if current.is_none() && table_exists(conn, "activities").await? {
        stamp_head(conn, log).await?;
        current = current_revision(conn).await?;
    }
    upgrade_head(conn, current, log).await
}

#[cfg(test)]
mod tests {
    use sqlx::Connection;

    use super::*;

    #[test]
    fn the_chain_is_linear_and_complete() {
        let migrations = chain();
        assert_eq!(migrations.len(), 21);
        assert_eq!(migrations[0].revision, "e3a9b1c2d4f5");
        assert_eq!(head(), "s2t3u4v5w6x7");
        assert!(migrations.iter().all(|m| !m.steps.is_empty()));
    }

    #[test]
    fn guards_are_parsed() {
        let migrations = chain();
        let chat = migrations.iter().find(|m| m.revision == "f6a7b8c9d0e1").map(|m| &m.steps[0]);
        assert_eq!(chat.map(|s| &s.when[..]), Some(&[Cond::NoTable("chat_messages".into())][..]));
        let c3 = migrations.iter().find(|m| m.revision == "c3d4e5f6a7b8").expect("c3d4");
        assert!(c3.steps.iter().any(|s| s.require == [Cond::ConstraintUnique("sync_status".into(), vec!["key".into()])]));
    }

    #[test]
    fn statements_keep_their_bytes() {
        let migrations = chain();
        let users = &migrations[0].steps[0].sql[0];
        assert_eq!(
            users,
            "CREATE TABLE users (\n\tid INTEGER NOT NULL, \n\temail VARCHAR(255) NOT NULL, \n\tfull_name TEXT, \n\tcreated_at DATETIME, \n\tPRIMARY KEY (id), \n\tUNIQUE (email)\n)"
        );
    }

    #[tokio::test]
    async fn an_empty_database_reaches_head_and_a_second_run_changes_nothing() {
        let mut conn = SqliteConnection::connect("sqlite::memory:").await.expect("memory db");
        let quiet = |_: &str| {};
        init_schema(&mut conn, &quiet).await.expect("migrate");
        assert_eq!(current_revision(&mut conn).await.expect("rev"), Some(head()));
        let before: Vec<(String, String)> =
            sqlx::query_as("SELECT name, sql FROM sqlite_master ORDER BY name").fetch_all(&mut conn).await.expect("schema");
        init_schema(&mut conn, &quiet).await.expect("migrate again");
        let after: Vec<(String, String)> =
            sqlx::query_as("SELECT name, sql FROM sqlite_master ORDER BY name").fetch_all(&mut conn).await.expect("schema");
        assert_eq!(before, after);
        assert!(!table_exists(&mut conn, "races").await.expect("races"));
        assert!(table_exists(&mut conn, "daily_checkins").await.expect("checkins"));
    }

    #[tokio::test]
    async fn tables_without_a_version_are_stamped_not_migrated() {
        let mut conn = SqliteConnection::connect("sqlite::memory:").await.expect("memory db");
        sqlx::query("CREATE TABLE activities (id INTEGER PRIMARY KEY)").execute(&mut conn).await.expect("table");
        init_schema(&mut conn, &|_: &str| {}).await.expect("stamp");
        assert_eq!(current_revision(&mut conn).await.expect("rev"), Some(head()));
        assert!(!table_exists(&mut conn, "users").await.expect("users"), "no migration may run on a baseline database");
    }

    #[tokio::test]
    async fn an_unknown_revision_is_refused_like_alembic() {
        let mut conn = SqliteConnection::connect("sqlite::memory:").await.expect("memory db");
        sqlx::query(VERSION_TABLE_DDL).execute(&mut conn).await.expect("table");
        sqlx::query("INSERT INTO alembic_version VALUES ('zzz')").execute(&mut conn).await.expect("row");
        let err = init_schema(&mut conn, &|_: &str| {}).await.expect_err("unknown revision");
        assert_eq!(err.0, "Can't locate revision identified by 'zzz'");
    }
}
