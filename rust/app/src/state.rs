//! Shared application state.

use std::sync::Arc;

use axum::extract::FromRef;
use sqlx::SqlitePool;
use sqlx::sqlite::SqlitePoolOptions;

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
    /// The pool connects lazily: the schema is created and migrated by `startup::run` (or, with
    /// `RC_ORIGINAL_STARTUP=1`, by the Python original at its own startup) before anything is served, so
    /// nothing touches the database before the first request. The connection options are the Python engine's
    /// (`startup::connect_options`: WAL, foreign keys on, file created when missing).
    pub fn new(original: Original, settings: Settings) -> Self {
        let options = crate::startup::connect_options(&settings.db_path);
        let db = SqlitePoolOptions::new().max_connections(8).connect_lazy_with(options);
        Self { original, db, settings: Arc::new(settings), garmin: Arc::new(crate::garmin::sidecar::Sidecar::new()) }
    }
}
