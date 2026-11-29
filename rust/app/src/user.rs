//! The current user, as `app/auth.py::get_current_user` resolves it.
//!
//! With `AUTH_ENABLED=false` it is the dev user (`DEV_USER_EMAIL`, else `GARMIN_EMAIL`, else
//! `dev@localhost`). With `AUTH_ENABLED=true` it is the user named by the verified `email` claim of the
//! `Cf-Access-Jwt-Assertion` header (`auth.rs` holds the whole verification and every 401 text). Either way
//! the row is looked up by email and created on first sight (`_upsert_user`): `INSERT users(email, created_at)`,
//! every other column at its default. Two simultaneous first requests for one new email: the original's loser
//! hits the unique index and answers a bare 500; here it reads the winner's row instead (deliberate, see below).

use axum::extract::FromRequestParts;
use axum::http::request::Parts;

use sqlx::SqlitePool;

use crate::auth::{self, AuthError};
use crate::clock;
use crate::error::ApiError;
use crate::routes::pyval::PyVal;
use crate::state::AppState;

#[derive(Clone, Debug)]
pub struct CurrentUser {
    pub id: i64,
    pub email: String,
    pub full_name: Option<String>,
}

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let s = &state.settings;
        if s.auth_enabled {
            let header = parts.headers.get(auth::HEADER).map(|v| v.as_bytes());
            let email = auth::authenticate(s, header).await?;
            return upsert_user(&state.db, &EmailKey::from_claim(&email)?).await;
        }
        let email = [&s.dev_user_email, &s.garmin_email]
            .into_iter()
            .find(|e| !e.is_empty())
            .map_or("dev@localhost", String::as_str);
        upsert_user(&state.db, &EmailKey::Text(email.to_string())).await
    }
}

/// The value bound for `users.email`. A JWT `email` claim is a string in practice, but PyJWT lets any
/// truthy JSON value through and SQLite then applies the column's TEXT affinity: binding the native
/// type reproduces that (a number is stored as its text).
#[derive(Debug, PartialEq)]
pub enum EmailKey {
    Text(String),
    Int(i64),
    Real(f64),
}

impl EmailKey {
    /// What SQLAlchemy/sqlite3 would do with the claim: bind it, or raise (a bare 500).
    pub fn from_claim(claim: &PyVal) -> Result<Self, AuthError> {
        let unbindable = |what: &str| AuthError::Internal(format!("cannot bind the email claim: {what}"));
        match claim {
            PyVal::Str(s) => Ok(Self::Text(s.clone())),
            PyVal::Bool(b) => Ok(Self::Int(i64::from(*b))),
            PyVal::Int(digits) => digits.parse().map(Self::Int).map_err(|_| unbindable("int too large for SQLite")),
            PyVal::Float(f) if f.is_nan() => Err(unbindable("NaN is NULL in SQLite")),
            PyVal::Float(f) => Ok(Self::Real(*f)),
            PyVal::Null | PyVal::List(_) | PyVal::Dict(_) => Err(unbindable("unsupported type")),
        }
    }
}

type UserRow = (i64, String, Option<String>);

async fn find(db: &SqlitePool, key: &EmailKey) -> Result<Option<UserRow>, sqlx::Error> {
    let sql = "SELECT id, email, full_name FROM users WHERE email = ? LIMIT 1";
    let query = sqlx::query_as(sql);
    match key {
        EmailKey::Text(s) => query.bind(s),
        EmailKey::Int(i) => query.bind(i),
        EmailKey::Real(f) => query.bind(f),
    }
    .fetch_optional(db)
    .await
}

pub async fn upsert_user(db: &SqlitePool, key: &EmailKey) -> Result<CurrentUser, ApiError> {
    if let Some((id, email, full_name)) = find(db, key).await? {
        return Ok(CurrentUser { id, email, full_name });
    }
    let created = clock::db_timestamp(clock::utc_now());
    let insert = sqlx::query("INSERT INTO users (email, created_at) VALUES (?, ?)");
    let inserted = match key {
        EmailKey::Text(s) => insert.bind(s),
        EmailKey::Int(i) => insert.bind(i),
        EmailKey::Real(f) => insert.bind(f),
    }
    .bind(created)
    .execute(db)
    .await;
    match inserted {
        // The stored text (SQLite's TEXT affinity may have rewritten a number), like `db.refresh(user)`.
        Ok(done) => {
            let (id, email, full_name): UserRow = sqlx::query_as("SELECT id, email, full_name FROM users WHERE id = ?")
                .bind(done.last_insert_rowid())
                .fetch_one(db)
                .await?;
            Ok(CurrentUser { id, email, full_name })
        }
        // A parallel first request created the user between our SELECT and INSERT. The original answers a bare 500
        // to the loser (unhandled IntegrityError), and a browser opening the app as a new user fires many requests
        // at once, so this port takes the winner's row instead: the same state, minus the error.
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            let (id, email, full_name) = find(db, key).await?.ok_or_else(|| ApiError::Internal("user vanished after a unique violation".into()))?;
            Ok(CurrentUser { id, email, full_name })
        }
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_claims_bind_like_sqlalchemy() {
        let key = |json: &str| EmailKey::from_claim(&crate::routes::pyval::parse(json).unwrap().0);
        assert_eq!(key(r#""a@b.c""#), Ok(EmailKey::Text("a@b.c".into())));
        assert_eq!(key("123"), Ok(EmailKey::Int(123)));
        assert_eq!(key("true"), Ok(EmailKey::Int(1)));
        assert_eq!(key("1.5"), Ok(EmailKey::Real(1.5)));
        assert!(key("99999999999999999999").is_err());
        assert!(key("NaN").is_err());
        assert!(key(r#"["a"]"#).is_err());
        assert!(key(r#"{"a":1}"#).is_err());
    }

    /// A throwaway SQLite file with the `users` columns `_upsert_user` touches (the schema belongs to alembic).
    async fn users_db(name: &str) -> SqlitePool {
        let path = std::env::temp_dir().join(format!("rc_user_test_{name}_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let options = sqlx::sqlite::SqliteConnectOptions::new().filename(&path).create_if_missing(true).busy_timeout(std::time::Duration::from_secs(30));
        let db = sqlx::sqlite::SqlitePoolOptions::new().max_connections(8).connect_with(options).await.unwrap();
        sqlx::query("CREATE TABLE users (id INTEGER PRIMARY KEY AUTOINCREMENT, email VARCHAR(255) NOT NULL, full_name TEXT, created_at DATETIME, garmin_needs_reauth BOOLEAN NOT NULL DEFAULT 0)")
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("CREATE UNIQUE INDEX ix_users_email ON users (email)").execute(&db).await.unwrap();
        db
    }

    #[tokio::test]
    async fn first_sight_creates_then_finds_and_numbers_become_text() {
        let db = users_db("find").await;
        let a = upsert_user(&db, &EmailKey::Text("a@example.com".into())).await.unwrap();
        assert_eq!(upsert_user(&db, &EmailKey::Text("a@example.com".into())).await.unwrap().id, a.id);
        assert_ne!(upsert_user(&db, &EmailKey::Text("A@example.com".into())).await.unwrap().id, a.id, "email match is case sensitive");
        let n = upsert_user(&db, &EmailKey::Int(123)).await.unwrap();
        assert_eq!(n.email, "123", "TEXT affinity stores the number as text");
        assert_eq!(upsert_user(&db, &EmailKey::Int(123)).await.unwrap().id, n.id);
        assert_eq!(upsert_user(&db, &EmailKey::Text("123".into())).await.unwrap().id, n.id);
        assert_eq!(upsert_user(&db, &EmailKey::Real(1.5)).await.unwrap().email, "1.5");
        let created: String = sqlx::query_scalar("SELECT CAST(created_at AS TEXT) FROM users WHERE id = ?").bind(a.id).fetch_one(&db).await.unwrap();
        assert_eq!(created.len(), "2026-06-23 18:30:00.000000".len());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn simultaneous_first_requests_end_with_one_row_and_no_error() {
        let db = users_db("race").await;
        let tasks: Vec<_> = (0..16)
            .map(|_| {
                let db = db.clone();
                tokio::spawn(async move { upsert_user(&db, &EmailKey::Text("race@example.com".into())).await.map(|u| u.id) })
            })
            .collect();
        let mut ids = Vec::new();
        for task in tasks {
            ids.push(task.await.unwrap().unwrap());
        }
        assert!(ids.windows(2).all(|w| w[0] == w[1]), "every request got the winner's row: {ids:?}");
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users").fetch_one(&db).await.unwrap();
        assert_eq!(rows, 1);
    }
}
