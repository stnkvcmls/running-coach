//! Shared application state.

use std::sync::Arc;

use sqlx::SqlitePool;
use sqlx::sqlite::SqlitePoolOptions;

use crate::config::Settings;

#[derive(Clone)]
pub struct AppState {
    pub db: SqlitePool,
    pub settings: Arc<Settings>,
    /// The Garmin sidecar (started on first use, see `garmin/sidecar.rs`).
    pub garmin: Arc<crate::garmin::sidecar::Sidecar>,
}

impl AppState {
    /// The pool connects lazily: the schema is created and migrated by `startup::run` before anything is served, so
    /// nothing touches the database before the first request. The connection options are the Python engine's
    /// (`startup::connect_options`: WAL, foreign keys on, file created when missing).
    pub fn new(settings: Settings) -> Self {
        let options = crate::startup::connect_options(&settings.db_path);
        let db = SqlitePoolOptions::new().max_connections(8).connect_lazy_with(options);
        let garmin = Arc::new(crate::garmin::sidecar::Sidecar::new(&settings));
        Self { db, settings: Arc::new(settings), garmin }
    }
}
