//! Ported routes, grouped. Every group can be sent back to the Python original at run time with
//! `RC_ORIGINAL_<GROUP>=1` (the kill switch). A route that is ported for one method keeps
//! proxying its other methods to the original, so a group can move one method at a time.

use axum::Router;
use axum::routing::MethodRouter;

use crate::original;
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

/// Methods this route does not handle yet go to the original instead of answering 405.
pub fn or_original(route: MethodRouter<AppState>) -> MethodRouter<AppState> {
    route.fallback(original::proxy)
}

pub(crate) fn killed(group: &str) -> bool {
    std::env::var(format!("RC_ORIGINAL_{}", group.to_uppercase()))
        .is_ok_and(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

fn group(router: Router<AppState>, name: &str, routes: Router<AppState>) -> Router<AppState> {
    if killed(name) { router } else { router.merge(routes) }
}

pub fn router() -> Router<AppState> {
    let router = Router::new();
    let router = group(router, "account", account::routes());
    let router = group(router, "daily", daily::routes());
    let router = group(router, "calendar", calendar::routes());
    let router = group(router, "coach", coach::routes());
    let router = group(router, "notifications", notifications::routes());
    let router = group(router, "trends", trends::routes());
    let router = group(router, "profile", profile::routes());
    let router = group(router, "activities", activities::routes());
    let router = group(router, "export", export::routes());
    let router = group(router, "garmin", garmin::routes());
    let router = group(router, "plan", plan::routes());
    group(router, "races", races::routes())
}
