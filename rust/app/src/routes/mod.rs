//! The API routes, grouped. Nothing here falls back to the Python app any more (ADR-016): a method a route does not
//! handle is answered 405 like FastAPI does (`units::router` sends it through `statics::fallback`, which walks
//! Starlette's route table).

use axum::Router;

use crate::state::AppState;

pub mod account;
pub mod activities;
pub mod calendar;
pub mod coach;
pub mod daily;
mod docs;
pub mod export;
mod files;
pub mod garmin;
pub mod head;
mod head_table;
mod mime;
mod mime_table;
pub mod notifications;
pub mod plan;
pub mod profile;
mod pyhttp;
pub mod pyval;
pub mod races;
pub mod statics;
pub mod trends;

/// Test helper: run a script of `rust/tools` with the project's Python (`RC_PYTHON`, else `$RC_VENV` or `.venv2` of the
/// repo root, like tests/context.rs) from the repo root.
#[cfg(test)]
pub(crate) fn run_project_python(script: &str, args: &[&str]) -> std::process::Output {
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let venv = std::env::var("RC_VENV").map(std::path::PathBuf::from).unwrap_or_else(|_| repo.join(".venv2"));
    let python = std::env::var("RC_PYTHON").map(std::path::PathBuf::from).unwrap_or_else(|_| {
        let win = venv.join("Scripts").join("python.exe");
        if win.exists() { win } else { venv.join("bin").join("python") }
    });
    std::process::Command::new(&python)
        .arg(repo.join("rust").join("tools").join(script))
        .args(args)
        .current_dir(&repo)
        .output()
        .unwrap_or_else(|e| panic!("set RC_PYTHON to the project Python: cannot run {}: {e}", python.display()))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .merge(account::routes())
        .merge(daily::routes())
        .merge(calendar::routes())
        .merge(coach::routes())
        .merge(notifications::routes())
        .merge(trends::routes())
        .merge(profile::routes())
        .merge(activities::routes())
        .merge(export::routes())
        .merge(garmin::routes())
        .merge(plan::routes())
        .merge(races::routes())
}
