//! Starlette 0.41.3's `FileResponse` and `StaticFiles`, on the Linux semantics of the Docker target.
//!
//! `serve_file` is `FileResponse`: `content-length`, `last-modified` (`formatdate(st_mtime, usegmt=True)`), `etag`
//! (quoted md5 of `f"{st_mtime}-{st_size}"`), `accept-ranges: bytes`, a `content-type` from `mimetypes` (`mime.rs`),
//! and single and multiple `Range` (with `If-Range`, 416 and 400). With `conditional` it is `StaticFiles.file_response`:
//! `If-None-Match` / `If-Modified-Since` answer a bare 304 before any range is looked at.
//! `lookup` is `StaticFiles.get_path` + `lookup_path` (`follow_symlink=False`): the request path is normalised
//! (`..` and `.` lexically), joined to the directory, symlinks resolved, and anything that ends up outside the
//! directory is a 404.
//!
//! Reproduced bug, on purpose: a multipart (several ranges) answer declares a `content-length` one byte short of the
//! body Starlette writes, and uvicorn refuses the last chunk ("Response content longer than Content-Length"): the
//! client gets the headers, every part but the closing boundary, and a closed connection. `multipart_length` and
//! `multipart_body` do the same, so the two servers cannot be told apart.
//!
//! Not reproduced: the Windows file system (case-insensitive names, `\` as a separator, drive letters) is made to look
//! like Linux (`windows_name_is_foreign`), but Windows junctions/symlinks are not followed.

use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;

use super::pyhttp::{self, RangeError};
use super::mime;
use crate::error::ApiError;

/// A regular file and what `os.stat` says about it.
pub struct FileInfo {
    pub path: PathBuf,
    pub size: u64,
    /// `st_mtime`: `sec + 1e-9 * nsec` (posixmodule.c `fill_time`).
    pub mtime: f64,
}

impl FileInfo {
    pub fn new(path: PathBuf, meta: &Metadata) -> Self {
        let nanos: i128 = match meta.modified().map(|t| t.duration_since(UNIX_EPOCH)) {
            Ok(Ok(after)) => after.as_nanos() as i128,
            Ok(Err(before)) => -(before.duration().as_nanos() as i128),
            Err(_) => 0,
        };
        // As `os.stat` splits it: whole seconds rounded down, the rest (0..1e9 ns) added back as `1e-9 * nsec`.
        let (sec, nsec) = (nanos.div_euclid(1_000_000_000), nanos.rem_euclid(1_000_000_000));
        FileInfo { path, size: meta.len(), mtime: sec as f64 + 1e-9 * nsec as f64 }
    }
}

/// What `StaticFiles.lookup_path` and the checks around it make of a request path.
pub enum Lookup {
    File(FileInfo),
    /// 404.
    NotFound,
    /// `PermissionError`: 401.
    Unauthorized,
    /// An exception Starlette does not catch (a NUL byte, a symlink loop, ...): the server's bare 500.
    Internal,
}

/// `os.path.normpath` (POSIX) of a string.
fn normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let initial_slashes = if path.starts_with("//") && !path.starts_with("///") {
        2
    } else {
        usize::from(path.starts_with('/'))
    };
    let mut comps: Vec<&str> = Vec::new();
    for comp in path.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp != ".." || (initial_slashes == 0 && comps.is_empty()) || comps.last() == Some(&"..") {
            comps.push(comp);
        } else if !comps.is_empty() {
            comps.pop();
        }
    }
    let joined = format!("{}{}", "/".repeat(initial_slashes), comps.join("/"));
    if joined.is_empty() { ".".to_string() } else { joined }
}

/// `StaticFiles.get_path`: `os.path.normpath(os.path.join(*route_path.split("/")))`.
pub fn static_relative(route_path: &str) -> String {
    let mut segments = route_path.split('/');
    let mut path = segments.next().unwrap_or_default().to_string();
    for segment in segments {
        if segment.starts_with('/') {
            path = segment.to_string();
        } else if path.is_empty() || path.ends_with('/') {
            path.push_str(segment);
        } else {
            path.push('/');
            path.push_str(segment);
        }
    }
    normpath(&path)
}

/// A name the Linux image cannot hold but Windows would resolve (separators, drive letters, reserved characters).
#[cfg(windows)]
fn windows_name_is_foreign(name: &str) -> bool {
    name.contains(['\\', ':', '*', '?', '"', '<', '>', '|']) || name.ends_with(['.', ' '])
}

#[cfg(windows)]
fn exact_name_exists(dir: &Path, name: &str) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| entries.flatten().any(|e| e.file_name().to_string_lossy() == name))
}

/// `os.path.realpath(base + "/" + rel)` for a `base` that is already resolved: symlinks are followed (up to 40 hops
/// like the kernel), `..` pops the resolved path, components that do not exist are kept as they are.
fn realpath_under(base: &Path, rel: &str) -> Result<PathBuf, Lookup> {
    let mut cur = base.to_path_buf();
    let mut pending: Vec<String> = rel.split('/').rev().map(String::from).collect();
    #[cfg_attr(not(unix), allow(unused_mut, unused_variables))]
    let mut hops = 0;
    while let Some(name) = pending.pop() {
        if name.is_empty() || name == "." {
            continue;
        }
        if name == ".." {
            cur.pop();
            continue;
        }
        #[cfg(windows)]
        if windows_name_is_foreign(&name) || !exact_name_exists(&cur, &name) {
            return Err(Lookup::NotFound);
        }
        let next = cur.join(&name);
        #[cfg(unix)]
        if std::fs::symlink_metadata(&next).is_ok_and(|m| m.file_type().is_symlink()) {
            hops += 1;
            if hops > 40 {
                return Err(Lookup::Internal); // a symlink loop: `os.stat` raises ELOOP, which Starlette does not catch
            }
            let Ok(target) = std::fs::read_link(&next) else { return Err(Lookup::Internal) };
            let target = target.to_string_lossy().into_owned();
            if target.starts_with('/') {
                cur = PathBuf::from("/");
            }
            pending.extend(target.split('/').rev().map(String::from));
            continue;
        }
        cur = next;
    }
    Ok(cur)
}

fn name_too_long(e: &std::io::Error) -> bool {
    // ENAMETOOLONG (Linux 36) / ERROR_FILENAME_EXCED_RANGE (Windows 206): Starlette answers 404 for it.
    matches!(e.raw_os_error(), Some(36 | 206))
}

/// `StaticFiles.get_response` up to the file: where does `rest` (the path below the mount, starting with `/`) lead.
pub fn lookup(directory: &Path, rest: &str) -> Lookup {
    let Ok(base) = std::fs::canonicalize(directory) else {
        // `check_config`: the directory is gone (or never was): Starlette raises RuntimeError.
        return Lookup::Internal;
    };
    if !base.is_dir() {
        return Lookup::Internal;
    }
    let rel = static_relative(rest);
    if rel.contains('\0') {
        return Lookup::Internal; // `os.lstat` raises ValueError("embedded null byte")
    }
    let full = match realpath_under(&base, &rel) {
        Ok(full) => full,
        Err(outcome) => return outcome,
    };
    if !full.starts_with(&base) {
        return Lookup::NotFound; // `os.path.commonpath` says it left the directory
    }
    match std::fs::metadata(&full) {
        Ok(meta) if meta.is_file() => Lookup::File(FileInfo::new(full, &meta)),
        Ok(_) => Lookup::NotFound,
        Err(e) => match e.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => Lookup::NotFound,
            std::io::ErrorKind::PermissionDenied => Lookup::Unauthorized,
            _ if name_too_long(&e) => Lookup::NotFound,
            _ => Lookup::Internal,
        },
    }
}

/// `os.stat(path)` of a file Starlette serves by its own path (`sw.js`, `index.html`): a missing file or a directory
/// is a RuntimeError there (the bare 500).
pub fn stat_file(path: PathBuf) -> Option<FileInfo> {
    let meta = std::fs::metadata(&path).ok()?;
    meta.is_file().then(|| FileInfo::new(path, &meta))
}

/// What a caller says about the file it serves.
pub struct Served<'a> {
    pub info: &'a FileInfo,
    /// `media_type=`; `None` guesses from the file name (`text/plain` when unknown).
    pub media_type: Option<&'a str>,
    /// `headers=`: sent first, the way `FileResponse.init_headers` does.
    pub extra: &'a [(&'static str, &'static str)],
    /// `StaticFiles`: answer 304 when the validators match.
    pub conditional: bool,
    /// HEAD: headers only.
    pub head: bool,
}

/// Starlette's `NotModifiedResponse.NOT_MODIFIED_HEADERS`.
const NOT_MODIFIED_HEADERS: [&str; 6] = ["cache-control", "content-location", "date", "etag", "expires", "vary"];

/// `PlainTextResponse` (the 400 and 416 answers of a bad `Range`).
fn plain_text(status: StatusCode, text: &str, extra: &[(&str, String)]) -> Response {
    let mut response = Response::new(Body::from(text.to_string()));
    *response.status_mut() = status;
    for (name, value) in extra {
        set(&mut response, name, value);
    }
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(text.len()));
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    response
}

fn set(response: &mut Response, name: &str, value: &str) {
    if let (Ok(name), Ok(value)) = (HeaderName::try_from(name), HeaderValue::from_str(value)) {
        response.headers_mut().insert(name, value);
    }
}

/// `request_headers["name"]`: the first such header, decoded as latin-1.
fn request_header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name).map(|v| pyhttp::latin1(v.as_bytes()))
}

async fn read_all(path: PathBuf) -> Option<Vec<u8>> {
    tokio::task::spawn_blocking(move || std::fs::read(path).ok()).await.ok().flatten()
}

/// Starlette's multipart boundary: `secrets.token_hex(13)`.
fn boundary() -> String {
    let mut bytes = [0u8; 13];
    if getrandom::fill(&mut bytes).is_err() {
        bytes = [7; 13];
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `FileResponse.generate_multipart`'s `content_length` (it is one byte less than the body written: see the module doc).
fn multipart_length(ranges: &[(u64, u64)], boundary_len: usize, content_type_len: usize, size: u64) -> u64 {
    let static_part = 44 + boundary_len + content_type_len + size.to_string().len();
    let parts: usize = ranges
        .iter()
        .map(|&(start, end)| start.to_string().len() + (end.saturating_sub(1)).to_string().len() + static_part + (end - start) as usize)
        .sum();
    (parts + 5 + boundary_len) as u64
}

/// Everything Starlette sends before the closing `\n--boundary--\n`, which uvicorn rejects (see the module doc).
fn multipart_body(data: &[u8], ranges: &[(u64, u64)], boundary: &str, content_type: &str, size: u64) -> Vec<u8> {
    let mut body = Vec::new();
    for &(start, end) in ranges {
        body.extend_from_slice(
            format!("--{boundary}\nContent-Type: {content_type}\nContent-Range: bytes {start}-{}/{size}\n\n", end.saturating_sub(1)).as_bytes(),
        );
        let (from, to) = (start as usize, (end as usize).min(data.len()));
        body.extend_from_slice(data.get(from..to).unwrap_or_default());
        body.push(b'\n');
    }
    body
}

/// `FileResponse.__call__` (+ `StaticFiles.file_response` when `conditional`).
pub async fn serve_file(file: Served<'_>, request_headers: &HeaderMap) -> Response {
    let info = file.info;
    let last_modified = pyhttp::formatdate_gmt(info.mtime);
    let etag = pyhttp::etag(info.mtime, info.size);
    let mut content_type = match file.media_type {
        Some(media_type) => media_type.to_string(),
        None => {
            let name = info.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            mime::guess_type(&name).unwrap_or("text/plain").to_string()
        }
    };
    if content_type.starts_with("text/") && !content_type.to_lowercase().contains("charset=") {
        content_type.push_str("; charset=utf-8");
    }

    if file.conditional {
        let by_etag = request_header(request_headers, "if-none-match").is_some_and(|v| pyhttp::if_none_match_hit(&v, &etag));
        let by_date = || {
            request_header(request_headers, "if-modified-since").is_some_and(|v| pyhttp::not_modified_since(&v, &last_modified))
        };
        if by_etag || by_date() {
            // A body of unknown length: hyper adds `content-length: 0` to the answer to a HEAD with `Body::empty()`.
            let mut response = Response::new(Body::from_stream(futures_util::stream::empty::<Result<Bytes, std::io::Error>>()));
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            for (name, value) in file.extra {
                if NOT_MODIFIED_HEADERS.contains(name) {
                    set(&mut response, name, value);
                }
            }
            set(&mut response, "etag", &etag);
            return response;
        }
    }

    let base = |status: StatusCode, length: u64, body: Body| {
        let mut response = Response::new(body);
        *response.status_mut() = status;
        for (name, value) in file.extra {
            set(&mut response, name, value);
        }
        set(&mut response, "content-type", &content_type);
        set(&mut response, "accept-ranges", "bytes");
        set(&mut response, "content-length", &length.to_string());
        set(&mut response, "last-modified", &last_modified);
        set(&mut response, "etag", &etag);
        response
    };

    let http_range = request_header(request_headers, "range");
    let http_if_range = request_header(request_headers, "if-range");
    let use_range = http_range.is_some()
        && http_if_range.as_ref().is_none_or(|v| *v == last_modified || *v == etag);

    let Some(http_range) = http_range.filter(|_| use_range) else {
        if file.head {
            return base(StatusCode::OK, info.size, Body::empty());
        }
        return match read_all(info.path.clone()).await {
            Some(data) => base(StatusCode::OK, info.size, Body::from(data)),
            None => ApiError::Internal("reading a file".into()).into_response(),
        };
    };

    let ranges = match pyhttp::parse_range(&http_range, info.size) {
        Ok(ranges) => ranges,
        Err(RangeError::Malformed(text)) => return plain_text(StatusCode::BAD_REQUEST, text, &[]),
        Err(RangeError::NotSatisfiable) => {
            return plain_text(StatusCode::RANGE_NOT_SATISFIABLE, "", &[("content-range", format!("*/{}", info.size))]);
        }
    };

    if let [(start, end)] = ranges[..] {
        let mut response = if file.head {
            base(StatusCode::PARTIAL_CONTENT, end - start, Body::empty())
        } else {
            let Some(data) = read_all(info.path.clone()).await else {
                return ApiError::Internal("reading a file".into()).into_response();
            };
            let slice = data.get(start as usize..(end as usize).min(data.len())).unwrap_or_default().to_vec();
            base(StatusCode::PARTIAL_CONTENT, end - start, Body::from(slice))
        };
        set(&mut response, "content-range", &format!("bytes {start}-{}/{}", end.saturating_sub(1), info.size));
        return response;
    }

    let boundary = boundary();
    let length = multipart_length(&ranges, boundary.len(), content_type.len(), info.size);
    let body = if file.head {
        Body::empty()
    } else {
        let Some(data) = read_all(info.path.clone()).await else {
            return ApiError::Internal("reading a file".into()).into_response();
        };
        let written = multipart_body(&data, &ranges, &boundary, &content_type, info.size);
        // The body stops where Starlette's does; the error then makes the server drop the connection like uvicorn does.
        let stop = async {
            // Let the server flush the headers and the parts before the connection is cut, as uvicorn does.
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            Err(std::io::Error::other("Response content longer than Content-Length"))
        };
        Body::from_stream(
            futures_util::stream::once(async move { Ok::<Bytes, std::io::Error>(Bytes::from(written)) })
                .chain(futures_util::stream::once(stop)),
        )
    };
    let mut response = base(StatusCode::PARTIAL_CONTENT, length, body);
    set(&mut response, "content-range", &format!("multipart/byteranges; boundary={boundary}"));
    response
}

/// `StaticFiles.__call__` for the mount at `prefix`: the path after the prefix, decoded, starts with `/`.
pub async fn serve_mount(directory: PathBuf, method_is_get_or_head: bool, head: bool, rest: String, headers: &HeaderMap) -> Response {
    if !method_is_get_or_head {
        // `HTTPException(405)` out of `StaticFiles`: no `allow` header.
        return ApiError::Http(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed".into()).into_response();
    }
    if rest.ends_with('\n') {
        // `$` matched before the newline, so Starlette's `root_path` no longer lines up with the path and it looks the
        // whole path up below the directory (`static/static/...`): never a file.
        return ApiError::Http(StatusCode::NOT_FOUND, "Not Found".into()).into_response();
    }
    let outcome = tokio::task::spawn_blocking(move || lookup(&directory, &rest)).await;
    match outcome {
        Ok(Lookup::File(info)) => {
            serve_file(Served { info: &info, media_type: None, extra: &[], conditional: true, head }, headers).await
        }
        Ok(Lookup::NotFound) => ApiError::Http(StatusCode::NOT_FOUND, "Not Found".into()).into_response(),
        Ok(Lookup::Unauthorized) => ApiError::Http(StatusCode::UNAUTHORIZED, "Unauthorized".into()).into_response(),
        Ok(Lookup::Internal) | Err(_) => ApiError::Internal("static lookup".into()).into_response(),
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_normalise_like_python() {
        let mut n = 0;
        for line in include_str!("static_fixtures.jsonl").lines() {
            let f: serde_json::Value = serde_json::from_str(line).expect("a fixture line");
            if f["kind"] != "path" {
                continue;
            }
            let rest = f["in"].as_str().unwrap_or_default();
            assert_eq!(static_relative(rest), f["out"].as_str().unwrap_or_default(), "path {rest:?}");
            n += 1;
        }
        assert!(n > 20, "{n} path fixtures");
    }

    #[test]
    fn multipart_length_is_one_short_of_the_body() {
        let data = vec![b'x'; 100];
        let ranges = [(0, 1), (2, 5)];
        let b = "0123456789abcdef0123456789";
        let written = multipart_body(&data, &ranges, b, "application/json", 100);
        let declared = multipart_length(&ranges, b.len(), "application/json".len(), 100);
        // declared = written + the closing `--b--` (5 + len) ... Starlette's closing chunk is `\n--b--\n` (6 + len)
        assert_eq!(declared as usize, written.len() + 5 + b.len());
    }

    #[cfg(unix)]
    #[test]
    fn lookup_stays_inside_the_directory_and_follows_inner_symlinks_only() {
        let tmp = std::env::temp_dir().join(format!("rc_static_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("static/sub")).expect("mkdir");
        std::fs::write(tmp.join("static/a.txt"), "hello").expect("write");
        std::fs::write(tmp.join("static/sub/b.txt"), "b").expect("write");
        std::fs::write(tmp.join("secret.txt"), "secret").expect("write");
        std::os::unix::fs::symlink(tmp.join("static/a.txt"), tmp.join("static/inner")).expect("symlink");
        std::os::unix::fs::symlink(tmp.join("secret.txt"), tmp.join("static/outer")).expect("symlink");
        std::os::unix::fs::symlink("a.txt", tmp.join("static/relative")).expect("symlink");
        std::os::unix::fs::symlink("../a.txt", tmp.join("static/sub/up")).expect("symlink");
        std::os::unix::fs::symlink("/", tmp.join("static/root")).expect("symlink");
        std::os::unix::fs::symlink("loop", tmp.join("static/loop")).expect("symlink");
        let dir = tmp.join("static");
        let found = |rest: &str| match lookup(&dir, rest) {
            Lookup::File(f) => Some(f.size),
            _ => None,
        };
        assert_eq!(found("/a.txt"), Some(5));
        assert_eq!(found("//a.txt"), Some(5));
        assert_eq!(found("/sub/../a.txt"), Some(5));
        assert_eq!(found("/../static/a.txt"), Some(5));
        assert_eq!(found("/../secret.txt"), None);
        assert_eq!(found("/inner"), Some(5));
        assert_eq!(found("/relative"), Some(5));
        assert_eq!(found("/sub/up"), Some(5));
        assert_eq!(found("/outer"), None, "a symlink out of the directory is a 404");
        assert_eq!(found("/root/etc/hostname"), None);
        assert!(matches!(lookup(&dir, "/loop"), Lookup::Internal));
        assert!(matches!(lookup(&dir, "/sub"), Lookup::NotFound), "a directory");
        assert!(matches!(lookup(&dir, "/"), Lookup::NotFound));
        assert!(matches!(lookup(&dir, "/a.txt/x"), Lookup::NotFound));
        assert!(matches!(lookup(&dir, "/a\0b"), Lookup::Internal));
        assert!(matches!(lookup(&dir, &format!("/{}", "x".repeat(300))), Lookup::NotFound), "a name over NAME_MAX");
        assert!(matches!(lookup(&tmp.join("gone"), "/a.txt"), Lookup::Internal));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_mount_answers_like_static_files() {
        let tmp = std::env::temp_dir().join(format!("rc_mount_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).expect("mkdir");
        std::fs::write(tmp.join("a.txt"), "hello").expect("write");
        let rt = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
        let ask = |ok_method: bool, head: bool, rest: &str| {
            rt.block_on(async {
                let r = serve_mount(tmp.clone(), ok_method, head, rest.to_string(), &HeaderMap::new()).await;
                let (status, content_type) = (r.status(), r.headers().get("content-type").cloned());
                let length = r.headers().get("content-length").cloned();
                let body = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap_or_default();
                (status, content_type, length, String::from_utf8_lossy(&body).into_owned())
            })
        };
        let (status, kind, length, body) = ask(true, false, "/a.txt");
        assert_eq!((status, body.as_str()), (StatusCode::OK, "hello"));
        assert_eq!(kind.as_ref().map(|v| v.as_bytes()), Some(&b"text/plain; charset=utf-8"[..]));
        assert_eq!(length.as_ref().map(|v| v.as_bytes()), Some(&b"5"[..]));
        let (status, _, length, body) = ask(true, true, "/a.txt");
        assert_eq!((status, body.len(), length.as_ref().map(|v| v.as_bytes())), (StatusCode::OK, 0, Some(&b"5"[..])));
        for rest in ["/nope", "/", "/a.txt\n", "/a.txt/x", "/../x"] {
            let (status, _, _, body) = ask(true, false, rest);
            assert_eq!((status, body.as_str()), (StatusCode::NOT_FOUND, "{\"detail\":\"Not Found\"}"), "{rest:?}");
        }
        let (status, _, _, body) = ask(false, false, "/a.txt");
        assert_eq!((status, body.as_str()), (StatusCode::METHOD_NOT_ALLOWED, "{\"detail\":\"Method Not Allowed\"}"));
        let (status, _, _, body) = ask(true, false, "/a\0");
        assert_eq!((status, body.as_str()), (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_range_of_a_file_is_a_slice() {
        // The 206 body is the slice of the file, the headers say so, and `If-Range` with another validator ignores it.
        let tmp = std::env::temp_dir().join(format!("rc_range_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).expect("mkdir");
        let path = tmp.join("f.json");
        std::fs::write(&path, "0123456789").expect("write");
        let meta = std::fs::metadata(&path).expect("stat");
        let info = FileInfo::new(path, &meta);
        let run = |headers: &[(&str, &str)]| {
            let mut map = HeaderMap::new();
            for (k, v) in headers {
                map.insert(HeaderName::try_from(*k).expect("name"), HeaderValue::from_str(v).expect("value"));
            }
            let rt = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
            rt.block_on(async {
                let r = serve_file(Served { info: &info, media_type: None, extra: &[], conditional: true, head: false }, &map).await;
                let status = r.status();
                let h = r.headers().clone();
                let body = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap_or_default();
                (status, h, body)
            })
        };
        let (status, headers, body) = run(&[("range", "bytes=2-4")]);
        assert_eq!(status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(&body[..], b"234");
        assert_eq!(headers["content-range"], "bytes 2-4/10");
        assert_eq!(headers["content-length"], "3");
        assert_eq!(headers["content-type"], "application/json");
        let (status, _, body) = run(&[("range", "bytes=2-4"), ("if-range", "\"other\"")]);
        assert_eq!((status, body.len()), (StatusCode::OK, 10));
        let (status, _, body) = run(&[("range", "bytes=20-")]);
        assert_eq!((status, body.len()), (StatusCode::RANGE_NOT_SATISFIABLE, 0));
        let (status, _, body) = run(&[("range", "bytes=a")]);
        assert_eq!((status, &body[..]), (StatusCode::BAD_REQUEST, &b"Range header: range must be requested"[..]));
        let (status, headers, body) = run(&[]);
        assert_eq!((status, &body[..]), (StatusCode::OK, &b"0123456789"[..]));
        let etag = headers["etag"].to_str().expect("etag").to_string();
        let (status, headers, body) = run(&[("if-none-match", &etag)]);
        assert_eq!((status, body.len(), headers.len()), (StatusCode::NOT_MODIFIED, 0, 1));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
