//! The server's router: the API routes first, then the original's other answers (static files, the SPA, the docs, 404 and
//! 405) from the route table (`routes/statics.rs`).
//!
//! Hand-written (ADR-011): `rust-anything app wire` would rewrite this file, and route handlers have no function-level
//! recordings for `wire` to gate, so they are proven by `app replay` and the compare harnesses. Since ADR-016 nothing
//! here is proxied: the Python app is not part of the running system.

use axum::Router;

use crate::routes;
use crate::state::AppState;

/// The whole server.
pub fn app(state: &AppState) -> Router {
    // Ported routes answer with `AUTH_ENABLED=true` too: `CurrentUser` verifies the Cloudflare Access JWT
    // itself (`auth.rs`, proven by `rust/tools/compare_auth.py`). The layer wraps the ported routes only (the
    // fallback is added after it).
    let routes = routes::router()
        // A route that exists for another method answers 405 with the table's `allow`, like FastAPI.
        .method_not_allowed_fallback(routes::statics::fallback)
        .layer(axum::middleware::from_fn_with_state(state.clone(), crate::auth::json_body_before_auth))
        // What no API route took: the static mounts, `/sw.js`, the SPA catch-all, the generated docs and the original's
        // 404 / 405 answers (routes/statics.rs).
        .fallback(routes::statics::fallback)
        // Outermost, fallback included: HEAD is answered like FastAPI answers it (routes/head.rs).
        .layer(axum::middleware::from_fn_with_state(state.clone(), routes::head::head_like_fastapi))
        .with_state(state.clone());
    // Paths with escapes are routed on their decoded form, like Starlette does (routes/head.rs). A `Router::layer` runs
    // AFTER routing, so this one wraps the whole router as the fallback service of an outer one: it sees every request
    // first and may rewrite its path.
    Router::new()
        .fallback_service(routes)
        .layer(axum::middleware::from_fn_with_state(state.clone(), routes::head::route_like_starlette))
}
