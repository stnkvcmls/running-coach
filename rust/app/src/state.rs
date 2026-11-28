//! Shared application state.

use std::sync::Arc;

use axum::extract::FromRef;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

use crate::config::Settings;
use crate::original::Original;

#[derive(Clone)]
pub struct AppState {
    pub original: Original,
    pub db: SqlitePool,
    pub settings: Arc<Settings>,
    /// The Garmin sidecar (started on first use, see `garmin/sidecar.rs`).
    pub garmin: Arc<crate::garmin::sidecar::Sidecar>,
}

impl FromRef<AppState> for Original {
    fn from_ref(state: &AppState) -> Self {
        state.original.clone()
    }
}

impl AppState {
    /// The pool connects lazily: the Python original creates and migrates the schema at its own
    /// startup, so nothing may touch the database before the first request.
    pub fn new(original: Original, settings: Settings) -> Self {
        let options = SqliteConnectOptions::new()
            .filename(&settings.db_path)
            .create_if_missing(false)
            .busy_timeout(std::time::Duration::from_secs(30));
        let db = SqlitePoolOptions::new().max_connections(8).connect_lazy_with(options);
        Self { original, db, settings: Arc::new(settings), garmin: Arc::new(crate::garmin::sidecar::Sidecar::new()) }
    }
}
