//! How the original's router (Starlette's `Router.app` over the route table `head_table.rs`) answers a request,
//! and HEAD in particular.
//!
//! axum serves HEAD from a `get(...)` handler (body dropped). FastAPI does not: its `APIRoute` does not add HEAD to a
//! GET route (Starlette's plain `Route` does), so HEAD on an API route is `405 {"detail":"Method Not Allowed"}` with
//! `allow: <the route's methods>`, and because the SPA catch-all `/{full_path:path}` is an `APIRoute` too, so is HEAD
//! on a path no route knows (`allow: GET`). Only the plain Starlette routes (the generated docs) and the static mounts
//! (`/static`, `/assets`) answer HEAD; `statics.rs` serves those.
//!
//! `walk` replays the router over the generated table (`rust/tools/gen_route_table.py`: regenerate when the original
//! gains a route): the first route matching path AND method serves the request, else the first route matching only
//! the path answers 405 with its methods. `statics.rs` uses it for every request no ported route took.

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::Response;

use super::head_table::TABLE;
use crate::state::AppState;

/// One route of the original's table.
pub enum Entry {
    /// A FastAPI `APIRoute`: its single method and path template (`{name}` is `[^/]+`, `{name:path}` is `.*`).
    Api(&'static str, &'static str),
    /// A plain Starlette `Route` with GET (FastAPI's docs): answers GET and HEAD.
    Open(&'static str),
    /// A mounted app (`StaticFiles`): every method, below `<prefix>/`.
    Mount(&'static str),
}

/// What `walk` found.
pub enum Hit {
    /// The route serves the request.
    Full(&'static Entry),
    /// The path matches but the method does not: Starlette answers 405.
    Partial(&'static Entry),
}

const BODY: &str = r#"{"detail":"Method Not Allowed"}"#;

/// `%XX` decoding of the request path, as ASGI servers hand it to Starlette (`scope["path"]`): uvicorn's
/// `urllib.parse.unquote`, invalid UTF-8 becoming U+FFFD.
pub fn decode_path(raw: &str) -> String {
    crate::pyquery::percent_decode(raw, false)
}

/// Starlette's `.*` (regex, no DOTALL) followed by `$`: no newline anywhere, except that `$` also matches just
/// before ONE newline that ends the string (which `.*` leaves out of the capture).
pub fn dotstar(rest: &str) -> Option<&str> {
    match rest.find('\n') {
        None => Some(rest),
        Some(i) if i + 1 == rest.len() => Some(&rest[..i]),
        Some(_) => None,
    }
}

/// Starlette's compiled path regex, for the templates this app uses (whole-segment parameters only). A literal last
/// segment also matches with one trailing newline (`$`).
fn template_matches(template: &str, path: &str) -> bool {
    let want: Vec<&str> = template.split('/').collect();
    let have: Vec<&str> = path.split('/').collect();
    for (i, w) in want.iter().enumerate() {
        if w.starts_with('{') && w.ends_with(":path}") {
            if have.len() <= i {
                return false;
            }
            let offset = have[..i].iter().map(|h| h.len() + 1).sum::<usize>();
            return dotstar(&path[offset..]).is_some();
        }
        let Some(h) = have.get(i) else { return false };
        let last = i + 1 == want.len() && i + 1 == have.len();
        if w.starts_with('{') {
            if h.is_empty() {
                return false;
            }
        } else if !(h == w || (last && h.strip_suffix('\n') == Some(*w))) {
            return false;
        }
    }
    want.len() == have.len()
}

/// Does the mount at `prefix` take this path (`^<prefix>/(?P<path>.*)$`)?
pub fn mount_rest<'a>(prefix: &str, path: &'a str) -> Option<&'a str> {
    let rest = path.strip_prefix(prefix)?.strip_prefix('/')?;
    dotstar(rest).map(|_| rest)
}

/// Starlette's walk over `table` for `method` and the decoded `path`. `assets` says whether `/assets` is mounted
/// (the original mounts it only when `frontend/dist/assets` exists).
pub fn walk(table: &'static [Entry], assets: bool, method: &Method, path: &str) -> Option<Hit> {
    let mut partial = None;
    for entry in table {
        match entry {
            Entry::Open(p) if *p == path || path.strip_suffix('\n') == Some(*p) => {
                if method == Method::GET || method == Method::HEAD {
                    return Some(Hit::Full(entry));
                }
                partial.get_or_insert(entry);
            }
            Entry::Mount(prefix) if (assets || *prefix != "/assets") && mount_rest(prefix, path).is_some() => {
                return Some(Hit::Full(entry));
            }
            Entry::Api(m, template) if template_matches(template, path) => {
                if method.as_str() == *m {
                    return Some(Hit::Full(entry));
                }
                partial.get_or_insert(entry);
            }
            _ => {}
        }
    }
    partial.map(Hit::Partial)
}

/// The `allow` header of the 405 for a partial match.
pub fn allowed(entry: &Entry) -> &'static str {
    match entry {
        // A plain `Route` joins a set of methods: `GET, HEAD` in either order (hash-seed dependent in Python).
        Entry::Open(_) => "GET, HEAD",
        Entry::Api(method, _) => method,
        Entry::Mount(_) => "",
    }
}

/// Starlette's `405 {"detail":"Method Not Allowed"}` with `allow`.
pub fn not_allowed(allow: &'static str) -> Response {
    Response::builder()
        .status(StatusCode::METHOD_NOT_ALLOWED)
        .header(header::ALLOW, allow)
        .header(header::CONTENT_LENGTH, BODY.len())
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(BODY))
        .unwrap_or_default()
}

/// The outermost layer of the front door: HEAD requests no route of the original serves are answered here (axum would
/// otherwise serve them from the GET handlers).
pub async fn head_like_fastapi(State(state): State<AppState>, req: Request, next: Next) -> Response {
    if req.method() == Method::HEAD {
        let path = decode_path(req.uri().path());
        if let Some(Hit::Partial(entry)) = walk(TABLE, state.settings.assets_mounted, req.method(), &path) {
            return not_allowed(allowed(entry));
        }
    }
    next.run(req).await
}

/// `decoded` re-encoded so that axum's matching and the handlers' own percent-decoding see exactly the segments
/// Starlette routes on: everything but unreserved characters and `/` is `%XX` (so a decoded `%2F` is a real slash).
fn canonical_path(decoded: &str) -> String {
    let mut out = String::with_capacity(decoded.len());
    for b in decoded.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Starlette routes on the percent-DECODED path (`scope["path"]`); axum matches the raw one. For a path with an escape in
/// it, this layer asks the route table (`walk`, the original's own router) what the original would do:
/// * an API route takes it (`/api/v1/%6Ce`, `/api/v1/jobs/1%2Fretry`, `/api/v1/me%0A`: the table says which): the request
///   goes on with the canonical spelling of the decoded path (a literal last segment loses a trailing newline, which `$`
///   lets the regex skip), so axum picks the same handler and the handler's own decoding gives the same value;
/// * anything else (an encoded slash makes an axum `{id}` capture what Starlette splits in two, an empty segment is no
///   `[^/]+`): the fallback answers it from the table (405, the catch-all's 404 / SPA page, a mount, the docs).
///
/// Every request whose path has neither an escape nor an empty segment is not touched.
pub async fn route_like_starlette(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let raw = req.uri().path();
    if raw.contains('%') || raw.contains("//") {
        let path = decode_path(raw);
        match walk(TABLE, state.settings.assets_mounted, req.method(), &path) {
            Some(Hit::Full(Entry::Api(_, template))) if !matches!(*template, "/sw.js" | "/{full_path:path}") => {
                let literal_last = template.rsplit('/').next().is_some_and(|last| !last.starts_with('{'));
                let path = path.strip_suffix('\n').filter(|_| literal_last).unwrap_or(&path);
                let mut parts = req.uri().clone().into_parts();
                let target = match req.uri().query() {
                    Some(query) => format!("{}?{query}", canonical_path(path)),
                    None => canonical_path(path),
                };
                parts.path_and_query = target.parse().ok();
                if let Ok(uri) = Uri::from_parts(parts) {
                    *req.uri_mut() = uri;
                }
            }
            _ => return super::statics::fallback(State(state), req).await,
        }
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_paths_keep_only_unreserved_characters_and_slashes() {
        assert_eq!(canonical_path("/api/v1/me"), "/api/v1/me");
        assert_eq!(canonical_path("/a b/%/é\n"), "/a%20b/%25/%C3%A9%0A");
        assert_eq!(decode_path(&canonical_path("/x/\u{fffd}/1/2")), "/x/\u{fffd}/1/2");
    }

    const T: &[Entry] = &[
        Entry::Open("/docs"),
        Entry::Mount("/static"),
        Entry::Mount("/assets"),
        Entry::Api("GET", "/api/v1/me"),
        Entry::Api("POST", "/api/v1/me"),
        Entry::Api("GET", "/api/v1/items/{id}"),
        Entry::Api("POST", "/api/v1/items/{id}/retry"),
        Entry::Api("GET", "/sw.js"),
        Entry::Api("GET", "/{full_path:path}"),
    ];

    /// The `allow` of a 405, or `None` when some route serves the method.
    fn outcome(method: &Method, path: &str) -> Option<&'static str> {
        match walk(T, true, method, &decode_path(path)) {
            Some(Hit::Partial(entry)) => Some(allowed(entry)),
            _ => None,
        }
    }

    fn head_outcome(path: &str) -> Option<&'static str> {
        outcome(&Method::HEAD, path)
    }

    fn served_by(method: &Method, path: &str) -> Option<&'static str> {
        match walk(T, true, method, path)? {
            Hit::Full(Entry::Api(_, template)) => Some(template),
            Hit::Full(Entry::Open(p) | Entry::Mount(p)) => Some(p),
            Hit::Partial(_) => None,
        }
    }

    #[test]
    fn first_route_matching_the_path_names_the_allowed_methods() {
        assert_eq!(head_outcome("/api/v1/me"), Some("GET"));
        assert_eq!(head_outcome("/api/v1/items/7"), Some("GET"));
        assert_eq!(head_outcome("/api/v1/items/7/retry"), Some("POST"));
        assert_eq!(head_outcome("/sw.js"), Some("GET"));
    }

    #[test]
    fn unknown_paths_fall_to_the_catch_all() {
        assert_eq!(head_outcome("/"), Some("GET"));
        assert_eq!(head_outcome("/api/v1/nope"), Some("GET"));
        assert_eq!(head_outcome("/api/v1/me/"), Some("GET"));
        assert_eq!(head_outcome("/api/v1/items/"), Some("GET"));
        assert_eq!(served_by(&Method::GET, "/api/v1/me/"), Some("/{full_path:path}"));
        assert_eq!(outcome(&Method::POST, "/anything"), Some("GET"));
    }

    #[test]
    fn plain_routes_and_mounts_serve_head() {
        assert_eq!(head_outcome("/docs"), None);
        assert_eq!(head_outcome("/static/sw.js"), None);
        assert_eq!(head_outcome("/static/"), None);
        assert_eq!(head_outcome("/static"), Some("GET"));
        assert_eq!(head_outcome("/docs/"), Some("GET"));
        assert_eq!(outcome(&Method::POST, "/docs"), Some("GET, HEAD"));
        assert_eq!(outcome(&Method::POST, "/static/x"), None);
    }

    #[test]
    fn the_path_is_percent_decoded_first() {
        assert_eq!(head_outcome("/api/v1/me%2Fx"), Some("GET"));
        assert_eq!(head_outcome("/%73tatic/x"), None);
        assert_eq!(decode_path("/a%zz%2"), "/a%zz%2");
    }

    #[test]
    fn newlines_follow_the_regexes() {
        // `.*` does not cross a newline, `$` accepts one at the very end.
        assert_eq!(dotstar("a\nb"), None);
        assert_eq!(dotstar("a\n"), Some("a"));
        assert_eq!(dotstar("a\n\n"), None);
        assert_eq!(served_by(&Method::GET, "/a\nb"), None);
        assert_eq!(served_by(&Method::GET, "/a\n"), Some("/{full_path:path}"));
        assert_eq!(served_by(&Method::GET, "/static/a\n"), Some("/static"));
        assert_eq!(served_by(&Method::GET, "/static/a\nb"), None);
        assert_eq!(served_by(&Method::GET, "/docs\n"), Some("/docs"));
        assert_eq!(served_by(&Method::GET, "/sw.js\n"), Some("/sw.js"));
        assert_eq!(served_by(&Method::GET, "/api/v1/items/a\nb"), Some("/api/v1/items/{id}"));
    }

    #[test]
    fn assets_mount_only_when_the_directory_exists() {
        assert_eq!(walk(T, true, &Method::GET, "/assets/x").map(|h| matches!(h, Hit::Full(Entry::Mount(_)))), Some(true));
        assert_eq!(served_by(&Method::GET, "/assets/x"), Some("/assets"));
        let hit = walk(T, false, &Method::GET, "/assets/x");
        assert!(matches!(hit, Some(Hit::Full(Entry::Api(_, "/{full_path:path}")))));
    }

    #[test]
    fn the_generated_table_ends_with_the_catch_all() {
        assert!(matches!(TABLE.last(), Some(Entry::Api("GET", "/{full_path:path}"))));
    }
}
