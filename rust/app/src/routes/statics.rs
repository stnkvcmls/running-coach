//! Everything the Python app serves from disk or generates for the browser, answered by Rust:
//!
//! - the mounts `app.mount("/static", StaticFiles(static_dir))` and (when `frontend/dist/assets` exists)
//!   `app.mount("/assets", ...)` (`files.rs`);
//! - `GET /sw.js` (`FileResponse` of `static/sw.js`, `application/javascript`, `Cache-Control: no-cache`,
//!   `Service-Worker-Allowed: /`);
//! - the SPA catch-all `GET /{full_path:path}` (`app/main.py`): 404 `{"detail":"Not found"}` below `api/`, `static/`
//!   and `assets/`, else `frontend/dist/index.html` as `text/html`, 404 when it is missing;
//! - FastAPI's documentation routes (`docs.rs`);
//! - the 405 / 404 answers of the original's router for what none of these takes.
//!
//! This is the router's FALLBACK: a request reaches it only when no ported API route took it. `head::walk` replays
//! the original's route table over the decoded path; a request that table gives to an API route which Rust has not
//! ported (or whose group is switched back with `RC_ORIGINAL_<GROUP>=1`) is proxied to the Python original, as before.
//! Mount order and precedence are the table's (documentation routes, mounts, API routes, `sw.js`, catch-all).
//! Kill switch: `RC_ORIGINAL_STATICS=1` hands all of it back to the original.

use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};

use super::files::{self, Served};
use super::head::{self, Entry, Hit};
use super::head_table::TABLE;
use super::docs;
use crate::error::ApiError;
use crate::state::AppState;

const NOT_FOUND_API: &str = "Not found";

/// Kill switch: `RC_ORIGINAL_STATICS=1` sends everything this module answers back to the Python original.
fn original_serves_statics() -> bool {
    static KILLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *KILLED.get_or_init(|| super::killed("statics"))
}

/// The router's fallback (`units::router`).
pub async fn fallback(State(state): State<AppState>, req: Request) -> Response {
    if original_serves_statics() {
        return crate::original::proxy(State(state.original.clone()), req).await;
    }
    let path = head::decode_path(req.uri().path());
    let method = req.method().clone();
    let settings = &state.settings;
    let Some(hit) = head::walk(TABLE, settings.assets_mounted, &method, &path) else {
        // Not even the catch-all matched (a newline inside the path): Router.default.
        return ApiError::not_found("Not Found").into_response();
    };
    let entry = match hit {
        Hit::Partial(entry) => return head::not_allowed(head::allowed(entry)),
        Hit::Full(entry) => entry,
    };
    let head_request = method == Method::HEAD;
    match entry {
        Entry::Open(_) => docs::response(&path).unwrap_or_else(|| ApiError::not_found("Not Found").into_response()),
        Entry::Mount(prefix) => {
            let directory = if *prefix == "/static" { settings.static_dir.clone() } else { settings.frontend_dist.join("assets") };
            let rest = path.strip_prefix(prefix).unwrap_or_default().to_string();
            let get_or_head = method == Method::GET || head_request;
            files::serve_mount(directory, get_or_head, head_request, rest, req.headers()).await
        }
        Entry::Api(_, "/sw.js") => service_worker(&state, head_request, req.headers()).await,
        Entry::Api(_, "/{full_path:path}") => spa(&state, &path, head_request, req.headers()).await,
        // An API route of the original that is not served by Rust (yet, or by choice): the original answers.
        Entry::Api(..) => crate::original::proxy(State(state.original.clone()), req).await,
    }
}

/// `service_worker()` in `app/main.py`.
async fn service_worker(state: &AppState, head_request: bool, headers: &HeaderMap) -> Response {
    let path = state.settings.static_dir.join("sw.js");
    let Some(info) = tokio::task::spawn_blocking(move || files::stat_file(path)).await.ok().flatten() else {
        return ApiError::Internal("static/sw.js is not a file".into()).into_response();
    };
    let served = Served {
        info: &info,
        media_type: Some("application/javascript"),
        extra: &[("cache-control", "no-cache"), ("service-worker-allowed", "/")],
        conditional: false,
        head: head_request,
    };
    files::serve_file(served, headers).await
}

/// `spa_catch_all()` in `app/main.py`.
async fn spa(state: &AppState, path: &str, head_request: bool, headers: &HeaderMap) -> Response {
    // `full_path` is what `.*` captured: the path without its leading slash (and without one trailing newline).
    let rest = path.strip_prefix('/').unwrap_or(path);
    let full_path = head::dotstar(rest).unwrap_or(rest);
    if full_path.starts_with("api/") || full_path.starts_with("static/") || full_path.starts_with("assets/") {
        return ApiError::not_found(NOT_FOUND_API).into_response();
    }
    let index = state.settings.frontend_dist.join("index.html");
    match tokio::task::spawn_blocking(move || files::stat_file(index)).await.ok().flatten() {
        Some(info) => {
            let served = Served { info: &info, media_type: Some("text/html"), extra: &[], conditional: false, head: head_request };
            files::serve_file(served, headers).await
        }
        None => ApiError::Http(StatusCode::NOT_FOUND, NOT_FOUND_API.into()).into_response(),
    }
}
