//! The front door's router: ported routes first, the Python original for everything else.
//!
//! Hand-written (ADR-011): `rust-anything app wire` would rewrite this file, and route handlers
//! have no function-level recordings for `wire` to gate, so they are proven by `app replay`.

use axum::Router;

use crate::original;
use crate::routes;
use crate::state::AppState;

pub fn router(state: &AppState) -> Router<AppState> {
    // Ported routes answer with `AUTH_ENABLED=true` too: `CurrentUser` verifies the Cloudflare Access JWT
    // itself (`auth.rs`, proven by `rust/tools/compare_auth.py`). The layer wraps the ported routes only (the
    // fallback is added after it).
    routes::router()
        .layer(axum::middleware::from_fn_with_state(state.clone(), crate::auth::json_body_before_auth))
        .fallback(original::proxy)
        // Outermost, fallback included: HEAD is answered like FastAPI answers it (routes/head.rs).
        .layer(axum::middleware::from_fn(routes::head::head_like_fastapi))
}
