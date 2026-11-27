//! The front door's router: ported routes first, the Python original for everything else.
//!
//! Hand-written (ADR-011): `rust-anything app wire` would rewrite this file, and route handlers
//! have no function-level recordings for `wire` to gate, so they are proven by `app replay`.

use axum::Router;

use crate::original;
use crate::routes;
use crate::state::AppState;

pub fn router(state: &AppState) -> Router<AppState> {
    // Until the Cloudflare Access JWT check is ported, a deployment with auth enabled is
    // answered entirely by the original.
    let ported = if state.settings.auth_enabled { Router::new() } else { routes::router() };
    ported.fallback(original::proxy)
}
