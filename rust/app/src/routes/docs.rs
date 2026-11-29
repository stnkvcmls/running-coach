//! FastAPI's generated documentation routes: `/openapi.json`, `/docs`, `/docs/oauth2-redirect`, `/redoc`.
//!
//! Served from snapshots of what the original answers (`docs/*`, written by `rust/tools/gen_openapi.py` through the
//! app's own routes, so byte for byte). They are plain Starlette `Route`s: GET and HEAD, `Content-Length`, no cache
//! headers. The OpenAPI document changes with every endpoint or model of the Python app, so the snapshot can go
//! stale: `cargo test` (below) and `tests/test_rust_docs_snapshot.py` fail then, until the generator is run again.

use axum::body::Body;
use axum::http::{HeaderValue, header};
use axum::response::Response;

const OPENAPI: &[u8] = include_bytes!("docs/openapi.json");
const SWAGGER: &[u8] = include_bytes!("docs/docs.html");
const OAUTH2_REDIRECT: &[u8] = include_bytes!("docs/oauth2-redirect.html");
const REDOC: &[u8] = include_bytes!("docs/redoc.html");

/// The answer for one of the four documentation paths (`None` for any other path).
pub fn response(path: &str) -> Option<Response> {
    let path = path.strip_suffix('\n').unwrap_or(path);
    let (body, content_type) = match path {
        "/openapi.json" => (OPENAPI, "application/json"),
        "/docs" => (SWAGGER, "text/html; charset=utf-8"),
        "/docs/oauth2-redirect" => (OAUTH2_REDIRECT, "text/html; charset=utf-8"),
        "/redoc" => (REDOC, "text/html; charset=utf-8"),
        _ => return None,
    };
    let mut response = Response::new(Body::from(body));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    Some(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_four_documentation_paths_are_served() {
        for (path, kind) in [("/openapi.json", "application/json"), ("/docs", "text/html; charset=utf-8")] {
            let r = response(path).expect("a docs route");
            assert_eq!(r.headers()[header::CONTENT_TYPE], kind);
        }
        assert!(response("/redoc").is_some() && response("/docs/oauth2-redirect").is_some());
        assert!(response("/docs/").is_none());
        let openapi: serde_json::Value = serde_json::from_slice(OPENAPI).expect("the snapshot is JSON");
        assert_eq!(openapi["info"]["title"], "Running Coach");
        assert!(openapi["paths"].as_object().is_some_and(|p| p.len() > 50));
        assert!(String::from_utf8_lossy(SWAGGER).contains("/openapi.json"));
    }

    /// The snapshots equal what the original app generates NOW. Needs the project Python (`RC_PYTHON`, see
    /// `routes::run_project_python`).
    #[test]
    fn the_snapshots_are_not_stale() {
        let output = crate::routes::run_project_python("gen_openapi.py", &["--check"]);
        assert!(
            output.status.success(),
            "the documentation snapshots are stale: {}",
            String::from_utf8_lossy(&output.stderr).lines().last().unwrap_or_default()
        );
    }
}
