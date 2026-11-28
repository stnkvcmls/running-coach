//! The Garmin connection of a user: credentials, the client handle, the interactive connect flow, re-auth
//! flagging (`app/garmin_sync.py:43-336`, `app/main.py:163-194`). The `garminconnect` objects live in the sidecar.

use std::path::Path;

use serde_json::{Value, json};
use sqlx::Row;
use sqlx::sqlite::SqliteRow;

use super::sidecar::GarminClient;
use super::{Fault, GarminError, Res, cooldown};
use crate::clock;
use crate::crypto::{self, CryptoError};
use crate::state::AppState;

/// The Garmin-relevant columns of a `users` row.
#[derive(Clone, Debug)]
pub struct GUser {
    pub id: i64,
    pub email: String,
    pub garmin_email: Option<String>,
    pub garmin_password_encrypted: Option<String>,
    pub garmin_needs_reauth: bool,
}

fn guser(r: &SqliteRow) -> Result<GUser, sqlx::Error> {
    Ok(GUser {
        id: r.try_get("id")?,
        email: r.try_get("email")?,
        garmin_email: r.try_get("garmin_email")?,
        garmin_password_encrypted: r.try_get("garmin_password_encrypted")?,
        garmin_needs_reauth: r.try_get::<Option<i64>, _>("garmin_needs_reauth")?.unwrap_or(0) != 0,
    })
}

const USER_COLUMNS: &str = "id, email, garmin_email, garmin_password_encrypted, garmin_needs_reauth";

pub async fn load_user(state: &AppState, user_id: i64) -> Result<Option<GUser>, sqlx::Error> {
    let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE id = ? LIMIT 1");
    sqlx::query(&sql).bind(user_id).fetch_optional(&state.db).await?.as_ref().map(guser).transpose()
}

/// `_bootstrap_identity_email`.
pub fn bootstrap_identity_email(state: &AppState) -> String {
    let s = &state.settings;
    [&s.dev_user_email, &s.garmin_email].into_iter().find(|e| !e.is_empty()).cloned().unwrap_or_else(|| "dev@localhost".to_string())
}

/// `_find_bootstrap_user`.
pub async fn find_bootstrap_user(state: &AppState) -> Result<Option<GUser>, sqlx::Error> {
    let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE email = ? LIMIT 1");
    sqlx::query(&sql).bind(bootstrap_identity_email(state)).fetch_optional(&state.db).await?.as_ref().map(guser).transpose()
}

/// `_scope_uid`: the user's id, else the bootstrap user's, else `DEFAULT_USER_ID`.
pub async fn scope_uid(state: &AppState, user: Option<&GUser>) -> Res<i64> {
    if let Some(u) = user {
        return Ok(u.id);
    }
    Ok(find_bootstrap_user(state).await?.map_or(1, |u| u.id))
}

/// `_user_token_dir`.
pub fn user_token_dir(state: &AppState, user_id: i64) -> String {
    Path::new(&state.settings.garmin_token_dir).join(user_id.to_string()).to_string_lossy().into_owned()
}

/// `_user_credentials`: `(email, password)`, the env values standing in for what a user lacks.
pub fn user_credentials(state: &AppState, user: &GUser) -> Result<(String, String), CryptoError> {
    let s = &state.settings;
    let email = user.garmin_email.clone().filter(|e| !e.is_empty()).unwrap_or_else(|| s.garmin_email.clone());
    let password = match user.garmin_password_encrypted.as_deref().filter(|p| !p.is_empty()) {
        Some(token) => crypto::decrypt(&s.encryption_key, token)?,
        None => s.garmin_password.clone(),
    };
    Ok((email, password))
}

/// `get_garmin_client`: a live client for the user (or the bootstrap account); the sidecar caches it.
pub async fn get_garmin_client<'a>(state: &'a AppState, user: Option<&GUser>) -> Res<GarminClient<'a>> {
    let (uid, email, password, dir) = match user {
        Some(u) => {
            let (email, password) = user_credentials(state, u)?;
            (u.id, email, password, user_token_dir(state, u.id))
        }
        None => match find_bootstrap_user(state).await? {
            Some(u) => {
                let (email, password) = user_credentials(state, &u)?;
                (u.id, email, password, user_token_dir(state, u.id))
            }
            // No User row yet (pre-seed / no creds): env creds + the flat token dir.
            None => (0, state.settings.garmin_email.clone(), state.settings.garmin_password.clone(), state.settings.garmin_token_dir.clone()),
        },
    };
    state.garmin.ensure_client(uid, &email, &password, &dir).await?;
    Ok(GarminClient { sidecar: &state.garmin, user_id: uid })
}

/// `garmin_connection_status`.
pub async fn connection_status(state: &AppState, user: &GUser) -> Value {
    // The sidecar holds the pending MFA logins; if it cannot answer, nothing is pending.
    let mfa_pending = state.garmin.mfa_pending(user.id).await.unwrap_or(false);
    let connected = user.garmin_email.as_deref().is_some_and(|e| !e.is_empty());
    json!({
        "connected": connected,
        "garmin_email": user.garmin_email,
        "mfa_pending": mfa_pending,
        "needs_reauth": user.garmin_needs_reauth,
    })
}

/// `_store_credentials` + the flag reset of `_finalize_connect`.
async fn store_credentials(state: &AppState, user_id: i64, email: &str, password: &str) -> Res<()> {
    let token = crypto::encrypt(&state.settings.encryption_key, password)?;
    sqlx::query("UPDATE users SET garmin_email = ?, garmin_password_encrypted = ? WHERE id = ?")
        .bind(email)
        .bind(token)
        .bind(user_id)
        .execute(&state.db)
        .await?;
    sqlx::query("UPDATE users SET garmin_needs_reauth = 0 WHERE id = ? AND garmin_needs_reauth <> 0").bind(user_id).execute(&state.db).await?;
    Ok(())
}

/// `connect_garmin_start`: `"connected"` or `"mfa_required"`.
pub async fn connect_start(state: &AppState, user: &GUser, email: &str, password: &str) -> Res<String> {
    let status = state.garmin.connect_start(user.id, email, password, &user_token_dir(state, user.id)).await?;
    if status != "mfa_required" {
        store_credentials(state, user.id, email, password).await?;
    }
    Ok(status)
}

/// `connect_garmin_mfa`: the sidecar completes the login and hands back the email/password the first step
/// stashed; the DB half stores them.
pub async fn connect_mfa(state: &AppState, user: &GUser, code: &str) -> Res<String> {
    let (status, email, password) = state.garmin.connect_mfa(user.id, code, &user_token_dir(state, user.id)).await?;
    store_credentials(state, user.id, &email, &password).await?;
    Ok(status)
}

/// `disconnect_garmin`.
pub async fn disconnect(state: &AppState, user: &GUser) -> Res<()> {
    sqlx::query("UPDATE users SET garmin_email = NULL, garmin_password_encrypted = NULL, garmin_needs_reauth = 0 WHERE id = ?")
        .bind(user.id)
        .execute(&state.db)
        .await?;
    let _ = state.garmin.drop_client(user.id).await;
    let _ = std::fs::remove_dir_all(user_token_dir(state, user.id));
    Ok(())
}

/// `notifications.notify(db, user_id, category, title, body, url)` (`push.rs`): an exception the original lets escape
/// (a connection error, a bad VAPID key) is a `Fault`, so each caller handles it where Python's `try/except` does.
pub async fn notify(state: &AppState, user_id: i64, category: &str, title: &str, body: &str, url: Option<&str>) -> Res<usize> {
    crate::push::notify_pool(&state.db, &state.settings, user_id, category, title, body, url).await.map_err(|e| match e {
        crate::push::NotifyError::Db(e) => Fault::from(e),
        other => Fault::py("Exception", other.to_string()),
    })
}

/// `mark_garmin_needs_reauth`.
pub async fn mark_needs_reauth(state: &AppState, user_id: i64, value: bool) -> Res<()> {
    let Some(user) = load_user(state, user_id).await? else { return Ok(()) };
    if user.garmin_needs_reauth != value {
        sqlx::query("UPDATE users SET garmin_needs_reauth = ? WHERE id = ?").bind(i64::from(value)).bind(user_id).execute(&state.db).await?;
        if value {
            notify(
                state,
                user_id,
                "reauth",
                "Garmin connection needs attention",
                "Your Garmin session expired. Reconnect in Settings to resume syncing.",
                Some("/settings"),
            )
            .await?;
        }
    }
    Ok(())
}

/// `_authenticate_or_flag`: true when the client authenticates. Auth errors and undecryptable credentials flag
/// the user for re-auth; a 429 starts the cooldown; anything else is transient. An exception while flagging (the
/// push of `mark_garmin_needs_reauth` raising) propagates, as in the original.
pub async fn authenticate_or_flag(state: &AppState, user: &GUser) -> Res<bool> {
    match get_garmin_client(state, Some(user)).await {
        Ok(_) => Ok(true),
        Err(Fault::Garmin(GarminError::Authentication(msg))) => {
            eprintln!("Garmin auth failed for user {}; flagging needs_reauth: {msg}", user.id);
            mark_needs_reauth(state, user.id, true).await?;
            Ok(false)
        }
        Err(Fault::Crypto(CryptoError::InvalidToken)) => {
            eprintln!("Garmin credentials of user {} cannot be decrypted; flagging needs_reauth", user.id);
            mark_needs_reauth(state, user.id, true).await?;
            Ok(false)
        }
        Err(e) if e.is_rate_limited() => {
            cooldown::start(user.id);
            Ok(false)
        }
        Err(e) => {
            eprintln!("Transient Garmin error during auth for user {} (not flagging needs_reauth): {}", user.id, e.text());
            Ok(false)
        }
    }
}

/// `_iter_garmin_users`: users with a Garmin connection that are not waiting for a re-auth.
pub async fn iter_garmin_users(state: &AppState) -> Result<Vec<GUser>, sqlx::Error> {
    let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE garmin_email IS NOT NULL AND garmin_needs_reauth = 0 ORDER BY id");
    sqlx::query(&sql).fetch_all(&state.db).await?.iter().map(guser).collect()
}

const TOKEN_FILENAMES: [&str; 3] = ["oauth1_token.json", "oauth2_token.json", "garmin_tokens.json"];

/// `_migrate_flat_token_dir`: legacy flat-dir token files into the per-user dir, once.
pub fn migrate_flat_token_dir(state: &AppState, user_id: i64) {
    let base = Path::new(&state.settings.garmin_token_dir);
    let user_dir = base.join(user_id.to_string());
    if user_dir.is_dir() && std::fs::read_dir(&user_dir).is_ok_and(|mut d| d.next().is_some()) {
        return;
    }
    if !base.is_dir() {
        return;
    }
    let files: Vec<&str> = TOKEN_FILENAMES.iter().copied().filter(|f| base.join(f).is_file()).collect();
    if files.is_empty() || std::fs::create_dir_all(&user_dir).is_err() {
        return;
    }
    for f in &files {
        let _ = std::fs::rename(base.join(f), user_dir.join(f));
    }
}

/// `seed_bootstrap_user`: user #1 from env `GARMIN_EMAIL`/`GARMIN_PASSWORD`, then the token-dir migration.
pub async fn seed_bootstrap_user(state: &AppState) -> Res<()> {
    let s = &state.settings;
    if s.garmin_email.is_empty() {
        return Ok(());
    }
    let identity = bootstrap_identity_email(state);
    let user_id = match find_bootstrap_user(state).await? {
        Some(u) => {
            if u.garmin_email.as_deref().is_none_or(str::is_empty) {
                sqlx::query("UPDATE users SET garmin_email = ? WHERE id = ?").bind(&s.garmin_email).bind(u.id).execute(&state.db).await?;
            }
            if u.garmin_password_encrypted.as_deref().is_none_or(str::is_empty) && !s.garmin_password.is_empty() && crypto::is_configured(&s.encryption_key) {
                match crypto::encrypt(&s.encryption_key, &s.garmin_password) {
                    Ok(token) => {
                        sqlx::query("UPDATE users SET garmin_password_encrypted = ? WHERE id = ?").bind(token).bind(u.id).execute(&state.db).await?;
                    }
                    Err(e) => eprintln!("Failed to encrypt bootstrap Garmin password: {}", e.message()),
                }
            }
            u.id
        }
        None => {
            let created = clock::db_timestamp(clock::utc_now());
            let id = sqlx::query("INSERT INTO users (email, created_at, garmin_needs_reauth, garmin_email) VALUES (?, ?, 0, ?)")
                .bind(&identity)
                .bind(created)
                .bind(&s.garmin_email)
                .execute(&state.db)
                .await?
                .last_insert_rowid();
            if !s.garmin_password.is_empty()
                && crypto::is_configured(&s.encryption_key)
                && let Ok(token) = crypto::encrypt(&s.encryption_key, &s.garmin_password)
            {
                sqlx::query("UPDATE users SET garmin_password_encrypted = ? WHERE id = ?").bind(token).bind(id).execute(&state.db).await?;
            }
            id
        }
    };
    migrate_flat_token_dir(state, user_id);
    Ok(())
}
