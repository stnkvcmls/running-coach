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
pub mod export;
pub mod garmin;
pub mod head;
mod head_table;
pub mod notifications;
pub mod plan;
pub mod profile;
pub mod pyval;
pub mod races;
pub mod trends;

/// Methods this route does not handle yet go to the original instead of answering 405.
pub fn or_original(route: MethodRouter<AppState>) -> MethodRouter<AppState> {
    route.fallback(original::proxy)
}

fn killed(group: &str) -> bool {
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
