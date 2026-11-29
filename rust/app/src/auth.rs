//! Cloudflare Access JWT authentication: `app/auth.py::get_current_user` with `AUTH_ENABLED=true`.
//!
//! PyJWT 2.15.1 + `cryptography` 50 are the spec. Only the RS256 signature check is delegated
//! (`jsonwebtoken::crypto::verify`); everything else is PyJWT's own sequence and message texts, ported
//! by hand because `jsonwebtoken`'s `Validation` differs in ways that change the answers (60 s default
//! leeway, `exp` required, `aud` not required, no `iat` check, other error texts, the real clock instead
//! of `RC_FAKE_NOW`). The order of checks is the order of the 401 texts a client can see:
//!
//! 1. no/empty `Cf-Access-Jwt-Assertion` -> 401 `Missing Cf-Access-Jwt-Assertion header` (no JWKS fetch)
//! 2. JWKS fetch (1 h cache; any failure is an uncaught exception -> bare 500, even for garbage tokens)
//! 3. `get_unverified_header`: segments, base64, header JSON, `kid`/`crit` shape -> `Invalid JWT: ...`
//! 4. key lookup by `kid` (a token without `kid` matches a JWK without `kid`) -> `Unknown JWT key ID`;
//!    a malformed matching JWK is an uncaught `InvalidKeyError` -> 500
//! 5. `jwt.decode(algorithms=["RS256"], audience=aud)`: `b64`/`alg` checks, signature, payload JSON, then
//!    claims in PyJWT's order `iat`, `nbf`, `exp`, `aud`, `sub`, `jti` (`exp` is NOT required; leeway 0)
//! 6. `email` claim missing/falsy -> `JWT missing email claim`
//!
//! Test hook: `RC_CF_JWKS_URL` replaces `https://{cf_access_team_domain}/cdn-cgi/access/certs`; the
//! Python side of the harness (`rust/tools/run_original.py`) honours the same variable.
//!
//! Known differences (all need a validly signed token or an exotic key, so only Cloudflare or a
//! compromised key could reach them): a JWK carrying private parameters (`d`) is a 500 here;
//! `int()`-coercion of a string claim understands ASCII digits only; JSON ints beyond 4300 digits and
//! nesting deeper than 150 get approximate messages; UTF-16/32 JSON headers decode but their error
//! texts are approximate.

use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::{Algorithm, DecodingKey, crypto};

use crate::config::Settings;
use crate::error::ApiError;
use crate::pyb64;
use crate::routes::pyval::{self, JsonError, ParseFail, PyVal};

pub const HEADER: &str = "Cf-Access-Jwt-Assertion";
const JWKS_TTL: f64 = 3600.0;

/// How an authentication failure reaches the client.
#[derive(Debug, PartialEq)]
pub enum AuthError {
    /// `HTTPException(401, detail=...)`.
    Unauthorized(String),
    /// An exception `app/auth.py` does not catch: Starlette's bare 500.
    Internal(String),
}

impl From<AuthError> for ApiError {
    fn from(e: AuthError) -> Self {
        match e {
            AuthError::Unauthorized(detail) => ApiError::Http(axum::http::StatusCode::UNAUTHORIZED, detail),
            AuthError::Internal(why) => ApiError::Internal(why),
        }
    }
}

fn unauthorized(detail: &str) -> AuthError {
    AuthError::Unauthorized(detail.to_string())
}

/// `except jwt.InvalidTokenError as exc: detail=f"Invalid JWT: {exc}"`.
fn invalid(msg: impl std::fmt::Display) -> AuthError {
    AuthError::Unauthorized(format!("Invalid JWT: {msg}"))
}

// ---------------------------------------------------------------------------------------------
// `json.loads(bytes)`.

fn is_surrogate_lead(rest: &[u8]) -> bool {
    rest.len() >= 3 && rest[0] == 0xED && (0xA0..=0xBF).contains(&rest[1]) && (0x80..=0xBF).contains(&rest[2])
}

/// `bytes.decode("utf-8", "surrogatepass")`. A Rust `String` cannot hold a lone surrogate, so it
/// becomes U+FFFD (one char either way, so JSON error positions stay right).
fn decode_utf8(bytes: &[u8], base: usize) -> Result<String, String> {
    let mut out = String::new();
    let mut at = 0;
    while at < bytes.len() {
        match std::str::from_utf8(&bytes[at..]) {
            Ok(text) => {
                out.push_str(text);
                break;
            }
            Err(e) => {
                let start = at + e.valid_up_to();
                out.push_str(&String::from_utf8_lossy(&bytes[at..start]));
                if is_surrogate_lead(&bytes[start..]) {
                    out.push('\u{FFFD}');
                    at = start + 3;
                    continue;
                }
                let (end, reason) = match e.error_len() {
                    None => (bytes.len(), "unexpected end of data"),
                    Some(n) if (0xC2..=0xF4).contains(&bytes[start]) => (start + n, "invalid continuation byte"),
                    Some(n) => (start + n, "invalid start byte"),
                };
                return Err(if end == start + 1 {
                    format!("'utf-8' codec can't decode byte 0x{:02x} in position {}: {reason}", bytes[start], base + start)
                } else {
                    format!("'utf-8' codec can't decode bytes in position {}-{}: {reason}", base + start, base + end - 1)
                });
            }
        }
    }
    Ok(out)
}

fn decode_wide(bytes: &[u8], name: &str, width: usize, little: bool) -> Result<String, String> {
    if !bytes.len().is_multiple_of(width) {
        let at = bytes.len() / width * width;
        return Err(format!("'{name}' codec can't decode byte 0x{:02x} in position {at}: truncated data", bytes[at]));
    }
    let unit = |c: &[u8]| -> u32 {
        let mut v = 0u32;
        for &b in if little { c.iter().rev().copied().collect::<Vec<_>>() } else { c.to_vec() }.iter() {
            v = (v << 8) | u32::from(b);
        }
        v
    };
    if width == 2 {
        let units: Vec<u16> = bytes.chunks(2).map(|c| unit(c) as u16).collect();
        return Ok(String::from_utf16_lossy(&units));
    }
    let mut out = String::new();
    for (i, c) in bytes.chunks(4).enumerate() {
        let cp = unit(c);
        if cp > 0x10FFFF {
            return Err(format!("'{name}' codec can't decode bytes in position {}-{}: code point not in range(0x110000)", i * 4, i * 4 + 3));
        }
        out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
    }
    Ok(out)
}

/// `json.detect_encoding` + `decode(..., "surrogatepass")`.
fn decode_json_bytes(b: &[u8]) -> Result<String, String> {
    if b.starts_with(&[0xFF, 0xFE, 0, 0]) || b.starts_with(&[0, 0, 0xFE, 0xFF]) {
        let little = b[0] == 0xFF;
        return decode_wide(&b[4..], "utf-32", 4, little);
    }
    if b.starts_with(&[0xFF, 0xFE]) || b.starts_with(&[0xFE, 0xFF]) {
        return decode_wide(&b[2..], "utf-16", 2, b[0] == 0xFF);
    }
    if let Some(rest) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return decode_utf8(rest, 0);
    }
    if b.len() >= 4 {
        if b[0] == 0 {
            return if b[1] != 0 { decode_wide(b, "utf-16-be", 2, false) } else { decode_wide(b, "utf-32-be", 4, false) };
        }
        if b[1] == 0 {
            return if b[2] != 0 || b[3] != 0 { decode_wide(b, "utf-16-le", 2, true) } else { decode_wide(b, "utf-32-le", 4, true) };
        }
    } else if b.len() == 2 {
        if b[0] == 0 {
            return decode_wide(b, "utf-16-be", 2, false);
        }
        if b[1] == 0 {
            return decode_wide(b, "utf-16-le", 2, true);
        }
    }
    decode_utf8(b, 0)
}

/// `str(json.JSONDecodeError(msg, doc, pos))`.
fn json_error_text(msg: &str, text: &str, pos: usize) -> String {
    let before: Vec<char> = text.chars().take(pos).collect();
    let line = before.iter().filter(|&&c| c == '\n').count() + 1;
    let col = match before.iter().rposition(|&c| c == '\n') {
        Some(nl) => pos - nl,
        None => pos + 1,
    };
    format!("{msg}: line {line} column {col} (char {pos})")
}

/// `json.loads(data)`; the error is `str(exc)` of the `ValueError`/`RecursionError` PyJWT catches.
fn json_loads(data: &[u8]) -> Result<PyVal, String> {
    let text = decode_json_bytes(data)?;
    // (`json.loads(str)` rejects a leading U+FEFF with its own text; the bytes path does not.)
    match pyval::parse(&text) {
        Ok((value, _)) => Ok(value),
        Err(ParseFail::Json(JsonError { msg, pos })) => Err(json_error_text(msg, &text, pos)),
        Err(ParseFail::IntTooLong) => {
            let digits = text.split(|c: char| !c.is_ascii_digit()).map(str::len).find(|&n| n > 4300).unwrap_or(4301);
            Err(format!("Exceeds the limit (4300 digits) for integer string conversion: value has {digits} digits; use sys.set_int_max_str_digits() to increase the limit"))
        }
        Err(ParseFail::TooDeep) => Err("maximum recursion depth exceeded while decoding a JSON array from a unicode string".to_string()),
    }
}

// ---------------------------------------------------------------------------------------------
// `PyJWS._load` and header checks.

/// `_decode_base64url_segment`.
fn segment(seg: &[u8], name: &str) -> Result<Vec<u8>, String> {
    let bad = || format!("Invalid {name} padding");
    let mut stripped = seg;
    let mut padding = 0;
    while let Some(rest) = stripped.strip_suffix(b"=") {
        stripped = rest;
        padding += 1;
        if padding > 2 {
            return Err(bad());
        }
    }
    if padding > 0 && !seg.len().is_multiple_of(4) {
        return Err(bad());
    }
    if stripped.len() % 4 == 1 || !stripped.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')) {
        return Err(bad());
    }
    let decoded = pyb64::jwt_b64url_decode(stripped).map_err(|_| bad())?;
    if URL_SAFE_NO_PAD.encode(&decoded).as_bytes() != stripped {
        return Err(bad());
    }
    Ok(decoded)
}

struct Loaded<'a> {
    header: PyVal,
    payload: Vec<u8>,
    signing_input: &'a [u8],
    signature: Vec<u8>,
    b64_false: bool,
}

/// `PyJWS._load` followed by `_validate_headers` (what `get_unverified_header` does).
fn load(token: &[u8]) -> Result<Loaded<'_>, String> {
    let not_enough = || "Not enough segments".to_string();
    let last = token.iter().rposition(|&c| c == b'.').ok_or_else(not_enough)?;
    let (signing_input, crypto_segment) = (&token[..last], &token[last + 1..]);
    let first = signing_input.iter().position(|&c| c == b'.').ok_or_else(not_enough)?;
    let (header_segment, payload_segment) = (&signing_input[..first], &signing_input[first + 1..]);

    let header_data = segment(header_segment, "header")?;
    let header = json_loads(&header_data).map_err(|e| format!("Invalid header string: {e}"))?;
    if !matches!(header, PyVal::Dict(_)) {
        return Err("Invalid header string: must be a json object".to_string());
    }
    let b64_false = matches!(header.get("b64"), Some(PyVal::Bool(false)));
    let payload = if b64_false {
        if !payload_segment.is_empty() {
            return Err("Payload segment must be empty when 'b64' is false.".to_string());
        }
        Vec::new()
    } else {
        segment(payload_segment, "payload")?
    };
    let signature = segment(crypto_segment, "crypto")?;

    if let Some(kid) = header.get("kid")
        && !matches!(kid, PyVal::Str(_))
    {
        return Err("Key ID header parameter must be a string".to_string());
    }
    if let Some(crit) = header.get("crit") {
        let PyVal::List(items) = crit else { return Err("Invalid 'crit' header: must be a non-empty list".to_string()) };
        if items.is_empty() {
            return Err("Invalid 'crit' header: must be a non-empty list".to_string());
        }
        for ext in items {
            let PyVal::Str(ext) = ext else { return Err("Invalid 'crit' header: values must be strings".to_string()) };
            if ext != "b64" {
                return Err(format!("Unsupported critical extension: {ext}"));
            }
            if header.get(ext).is_none() {
                return Err(format!("Critical extension '{ext}' is missing from headers"));
            }
        }
    }
    Ok(Loaded { header, payload, signing_input, signature, b64_false })
}

// ---------------------------------------------------------------------------------------------
// JWKS lookup.

/// `RSAAlgorithm.from_jwk`: the (n, e) of a usable public key, or why it is an uncaught exception.
fn rsa_components(jwk: &PyVal) -> Result<(Vec<u8>, Vec<u8>), AuthError> {
    let internal = |why: &str| AuthError::Internal(format!("InvalidKeyError: {why}"));
    if !matches!(jwk.get("kty"), Some(PyVal::Str(kty)) if kty == "RSA") {
        return Err(internal("Not an RSA key"));
    }
    let (Some(n), Some(e)) = (jwk.get("n"), jwk.get("e")) else { return Err(internal("Not a public or private key")) };
    if jwk.get("d").is_some() {
        return Err(internal("private RSA keys are not supported by this port"));
    }
    let uint = |v: &PyVal| -> Result<Vec<u8>, AuthError> {
        let PyVal::Str(s) = v else { return Err(internal("TypeError: Expected a string or bytes value")) };
        pyb64::jwt_b64url_decode(s.as_bytes()).map_err(|e| internal(&e))
    };
    let (n, e) = (uint(n)?, uint(e)?);
    // `RSAPublicNumbers(e, n).public_key()`: n >= 3, e odd, 3 <= e < n.
    let trim = |v: &[u8]| v.iter().position(|&b| b != 0).map_or(Vec::new(), |i| v[i..].to_vec());
    let (nt, et) = (trim(&n), trim(&e));
    let at_least_3 = |v: &[u8]| v.len() > 1 || v.first().is_some_and(|&b| b >= 3);
    let smaller = nt.len() > et.len() || (nt.len() == et.len() && nt > et);
    if !at_least_3(&nt) || !at_least_3(&et) || !smaller || et.last().is_none_or(|b| b & 1 == 0) {
        return Err(internal("ValueError: invalid public numbers"));
    }
    Ok((nt, et))
}

/// The `jwks.get("keys", [])` scan: the first JWK whose `kid` equals the token's (`None == None` matches).
fn find_key<'a>(jwks: &'a PyVal, kid: Option<&str>) -> Result<Option<&'a PyVal>, AuthError> {
    let attribute_error = |what: &str| AuthError::Internal(format!("AttributeError/TypeError: {what}"));
    if !matches!(jwks, PyVal::Dict(_)) {
        return Err(attribute_error("the JWKS is not an object"));
    }
    let keys = match jwks.get("keys") {
        None => return Ok(None),
        Some(PyVal::List(keys)) => keys,
        // Iterating an empty dict/str yields nothing; a non-empty one yields str keys without `.get`.
        Some(PyVal::Dict(d)) if d.is_empty() => return Ok(None),
        Some(PyVal::Str(s)) if s.is_empty() => return Ok(None),
        Some(_) => return Err(attribute_error("'keys' is not a list of objects")),
    };
    for key in keys {
        if !matches!(key, PyVal::Dict(_)) {
            return Err(attribute_error("a JWK is not an object"));
        }
        let matches = match (key.get("kid"), kid) {
            (None | Some(PyVal::Null), None) => true,
            (Some(PyVal::Str(a)), Some(b)) => a == b,
            _ => false,
        };
        if matches {
            return Ok(Some(key));
        }
    }
    Ok(None)
}

// ---------------------------------------------------------------------------------------------
// Claims (`PyJWT._validate_claims`).

fn py_whitespace(c: char) -> bool {
    matches!(c, '\t'..='\r' | '\u{1c}'..='\u{1f}' | ' ' | '\u{85}' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}')
}

/// `int(value)` as a float for comparing with the clock: `None` where Python raises.
fn py_int(v: &PyVal) -> Option<f64> {
    match v {
        PyVal::Bool(b) => Some(f64::from(u8::from(*b))),
        PyVal::Int(digits) => digits.parse().ok(),
        PyVal::Float(f) if f.is_finite() => Some(f.trunc()),
        PyVal::Str(s) => {
            let s = s.trim_matches(py_whitespace);
            let (neg, digits) = match s.strip_prefix('-') {
                Some(rest) => (true, rest),
                None => (false, s.strip_prefix('+').unwrap_or(s)),
            };
            let groups: Vec<&str> = digits.split('_').collect();
            if groups.iter().any(|g| g.is_empty() || !g.bytes().all(|b| b.is_ascii_digit())) || digits.len() > 4300 {
                return None;
            }
            let n: f64 = groups.concat().parse().ok()?;
            Some(if neg { -n } else { n })
        }
        _ => None,
    }
}

fn validate_claims(payload: &PyVal, audience: &str, now: f64) -> Result<(), AuthError> {
    if let Some(iat) = payload.get("iat") {
        let iat = py_int(iat).ok_or_else(|| invalid("Issued At claim (iat) must be an integer."))?;
        if iat > now {
            return Err(invalid("The token is not yet valid (iat)"));
        }
    }
    if let Some(nbf) = payload.get("nbf") {
        let nbf = py_int(nbf).ok_or_else(|| invalid("Not Before claim (nbf) must be an integer."))?;
        if nbf > now {
            return Err(invalid("The token is not yet valid (nbf)"));
        }
    }
    if let Some(exp) = payload.get("exp") {
        let exp = py_int(exp).ok_or_else(|| invalid("Expiration Time claim (exp) must be an integer."))?;
        if exp <= now {
            return Err(unauthorized("JWT expired"));
        }
    }
    // `audience` is the configured AUD (a str, possibly empty), never None.
    let claim = payload.get("aud").filter(|a| a.truthy());
    let Some(claim) = claim else { return Err(invalid("Token is missing the \"aud\" claim")) };
    let claims: Vec<&PyVal> = match claim {
        PyVal::Str(_) => vec![claim],
        PyVal::List(items) => items.iter().collect(),
        _ => return Err(invalid("Invalid claim format in token")),
    };
    if claims.iter().any(|c| !matches!(c, PyVal::Str(_))) {
        return Err(invalid("Invalid claim format in token"));
    }
    if !claims.iter().any(|c| matches!(c, PyVal::Str(s) if s == audience)) {
        return Err(invalid("Audience doesn't match"));
    }
    if payload.get("sub").is_some_and(|s| !matches!(s, PyVal::Str(_))) {
        return Err(invalid("Subject must be a string"));
    }
    if payload.get("jti").is_some_and(|s| !matches!(s, PyVal::Str(_))) {
        return Err(invalid("JWT ID must be a string"));
    }
    Ok(())
}

/// `verify_cf_access_jwt` after the JWKS is in hand: the verified `email` claim (truthy, any JSON type).
pub fn verify_cf_access_jwt(token: &[u8], jwks: &PyVal, audience: &str, now: f64) -> Result<PyVal, AuthError> {
    let loaded = load(token).map_err(invalid)?;
    let kid = match loaded.header.get("kid") {
        Some(PyVal::Str(kid)) => Some(kid.as_str()),
        _ => None,
    };
    let Some(jwk) = find_key(jwks, kid)? else { return Err(unauthorized("Unknown JWT key ID")) };
    let (n, e) = rsa_components(jwk)?;

    if loaded.b64_false {
        let listed = matches!(loaded.header.get("crit"), Some(PyVal::List(items)) if items.contains(&PyVal::Str("b64".to_string())));
        if !listed {
            return Err(invalid("The 'b64' header parameter requires 'b64' to be listed in 'crit'."));
        }
        return Err(invalid("It is required that you pass in a value for the \"detached_payload\" argument to decode a message having the b64 header set to false."));
    }
    match loaded.header.get("alg") {
        None => return Err(invalid("Algorithm not specified")),
        Some(PyVal::Str(alg)) if alg == "RS256" => {}
        Some(_) => return Err(invalid("The specified alg value is not allowed")),
    }
    let signature = URL_SAFE_NO_PAD.encode(&loaded.signature);
    let key = DecodingKey::from_rsa_raw_components(&n, &e);
    if !crypto::verify(&signature, loaded.signing_input, &key, Algorithm::RS256).unwrap_or(false) {
        return Err(invalid("Signature verification failed"));
    }

    let payload = json_loads(&loaded.payload).map_err(|e| invalid(format!("Invalid payload string: {e}")))?;
    if !matches!(payload, PyVal::Dict(_)) {
        return Err(invalid("Invalid payload string: must be a json object"));
    }
    validate_claims(&payload, audience, now)?;
    match payload.get("email") {
        Some(email) if email.truthy() => Ok(email.clone()),
        _ => Err(unauthorized("JWT missing email claim")),
    }
}

// ---------------------------------------------------------------------------------------------
// JWKS fetch and cache (`_get_jwks`).

/// `_jwks_cache` / `_jwks_fetched_at`: the cache serves while it is truthy and younger than an hour.
#[derive(Default)]
pub struct JwksCache {
    slot: Mutex<Option<(f64, PyVal)>>,
}

impl JwksCache {
    pub fn get(&self, now: f64) -> Option<PyVal> {
        let slot = self.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.as_ref().filter(|(at, jwks)| jwks.truthy() && now - at < JWKS_TTL).map(|(_, jwks)| jwks.clone())
    }

    pub fn put(&self, now: f64, jwks: PyVal) {
        *self.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((now, jwks));
    }
}

fn cache() -> &'static JwksCache {
    static CACHE: OnceLock<JwksCache> = OnceLock::new();
    CACHE.get_or_init(JwksCache::default)
}

/// `time.time()`, on the app's (possibly pinned) clock.
fn now_secs() -> f64 {
    crate::clock::utc_now().and_utc().timestamp_micros() as f64 / 1e6
}

fn jwks_url(settings: &Settings) -> String {
    if settings.cf_jwks_url_override.is_empty() {
        format!("https://{}/cdn-cgi/access/certs", settings.cf_access_team_domain)
    } else {
        settings.cf_jwks_url_override.clone()
    }
}

/// `httpx.get(url, timeout=10)` + `raise_for_status()` + `.json()`. Every failure is an uncaught exception.
async fn fetch_jwks(settings: &Settings) -> Result<PyVal, AuthError> {
    let internal = |why: String| AuthError::Internal(format!("JWKS fetch failed: {why}"));
    let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(10)).redirect(reqwest::redirect::Policy::none());
    if !settings.cf_jwks_url_override.is_empty() {
        builder = builder.no_proxy();
    }
    let client = builder.build().map_err(|e| internal(e.to_string()))?;
    let response = client.get(jwks_url(settings)).send().await.map_err(|e| internal(e.to_string()))?;
    if !response.status().is_success() {
        return Err(internal(format!("HTTP {}", response.status())));
    }
    let body = response.bytes().await.map_err(|e| internal(e.to_string()))?;
    json_loads(&body).map_err(internal)
}

async fn get_jwks(settings: &Settings) -> Result<PyVal, AuthError> {
    let now = now_secs();
    if let Some(jwks) = cache().get(now) {
        return Ok(jwks);
    }
    let jwks = fetch_jwks(settings).await?;
    cache().put(now, jwks.clone());
    Ok(jwks)
}

/// The header value as Starlette hands it to `get_current_user` (latin-1 text), re-encoded as PyJWT does (UTF-8).
fn token_bytes(raw: &[u8]) -> Vec<u8> {
    raw.iter().map(|&b| char::from(b)).collect::<String>().into_bytes()
}

/// `get_current_user` up to the verified email claim.
pub async fn authenticate(settings: &Settings, header: Option<&[u8]>) -> Result<PyVal, AuthError> {
    let Some(raw) = header.filter(|h| !h.is_empty()) else {
        return Err(unauthorized("Missing Cf-Access-Jwt-Assertion header"));
    };
    let jwks = get_jwks(settings).await?;
    verify_cf_access_jwt(&token_bytes(raw), &jwks, &settings.cf_access_aud, now_secs())
}

// ---------------------------------------------------------------------------------------------
// FastAPI reads and parses a route's JSON body BEFORE it resolves dependencies, so with auth on a request
// whose body is not valid JSON gets its 422/400 even without a (valid) token. `CurrentUser` runs first in
// the handlers, so this layer reproduces that order for the routes that take a body.

/// Ported routes whose Python endpoint declares a body parameter (`route.body_field` in FastAPI). Add a
/// line here when you port another one, or an invalid body with a bad token answers 401 instead of 422.
fn takes_json_body(method: &axum::http::Method, path: &str) -> bool {
    use axum::http::Method;
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    matches!(
        (method, segments.as_slice()),
        (&Method::POST, ["api", "v1", "daily-checkin" | "ai-config" | "athlete-profile" | "coach-memory" | "push-subscriptions" | "garmin-credentials"])
            | (&Method::POST, ["api", "v1", "garmin-credentials", "mfa"])
            | (&Method::POST, ["api", "v1", "threshold-estimate", "apply"])
            | (&Method::POST, ["api", "v1", "races", _, "pacing", "push"])
            | (&Method::POST, ["api", "v1", "training-plan", "adapt-day" | "realign"])
            | (&Method::PUT, ["api", "v1", "zones" | "notification-preferences"])
            | (&Method::DELETE, ["api", "v1", "push-subscriptions"])
            | (&Method::PUT, ["api", "v1", "coach-memory", _])
            | (&Method::PATCH, ["api", "v1", "activities", _, "rpe"])
    )
}

/// Middleware for the ported router (only when `AUTH_ENABLED`): answer an unparsable JSON body first.
pub async fn json_body_before_auth(
    axum::extract::State(state): axum::extract::State<crate::state::AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if !state.settings.auth_enabled || !takes_json_body(req.method(), req.uri().path()) {
        return next.run(req).await;
    }
    let (parts, body) = req.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        return (axum::http::StatusCode::BAD_REQUEST, "unreadable request body").into_response();
    };
    match pyval::read_body(&parts.headers, &bytes) {
        Err(pyval::Fail::Reply(response)) => return *response,
        Err(pyval::Fail::Api(e)) => return e.into_response(),
        // Fine, or a lone surrogate (parsed without complaint by Python: the failure comes later): the handler decides.
        Ok(_) | Err(pyval::Fail::LoneSurrogate) => {}
    }
    next.run(axum::extract::Request::from_parts(parts, axum::body::Body::from(bytes))).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 1_800_000_000.0;

    #[test]
    fn body_routes_are_the_ported_ones_with_a_body_parameter() {
        use axum::http::Method;
        assert!(takes_json_body(&Method::POST, "/api/v1/coach-memory"));
        assert!(takes_json_body(&Method::POST, "/api/v1/training-plan/adapt-day"));
        assert!(takes_json_body(&Method::POST, "/api/v1/training-plan/realign"));
        assert!(!takes_json_body(&Method::POST, "/api/v1/training-plan/generate"));
        assert!(!takes_json_body(&Method::POST, "/api/v1/training-plan/days/1/briefing"));
        assert!(takes_json_body(&Method::PUT, "/api/v1/coach-memory/7"));
        assert!(takes_json_body(&Method::PATCH, "/api/v1/activities/1/rpe"));
        assert!(takes_json_body(&Method::DELETE, "/api/v1/push-subscriptions"));
        assert!(!takes_json_body(&Method::GET, "/api/v1/coach-memory"));
        assert!(!takes_json_body(&Method::DELETE, "/api/v1/coach-memory/7"));
        assert!(!takes_json_body(&Method::DELETE, "/api/v1/chat"));
    }

    fn payload(json: &str) -> PyVal {
        json_loads(json.as_bytes()).unwrap()
    }

    fn claims(json: &str) -> Result<(), AuthError> {
        validate_claims(&payload(json), "the-aud", NOW)
    }

    fn detail(r: Result<(), AuthError>) -> String {
        match r {
            Err(AuthError::Unauthorized(d)) => d,
            other => format!("{other:?}"),
        }
    }

    #[test]
    fn exp_is_optional_and_boundary_is_expired() {
        assert_eq!(claims(r#"{"aud":"the-aud"}"#), Ok(()));
        assert_eq!(claims(r#"{"aud":"the-aud","exp":1800000001}"#), Ok(()));
        assert_eq!(detail(claims(r#"{"aud":"the-aud","exp":1800000000}"#)), "JWT expired");
        assert_eq!(claims(r#"{"aud":"the-aud","exp":"1800000100"}"#), Ok(()));
        assert_eq!(claims(r#"{"aud":"the-aud","exp":1800000100.9}"#), Ok(()));
        assert_eq!(detail(claims(r#"{"aud":"the-aud","exp":null}"#)), "Invalid JWT: Expiration Time claim (exp) must be an integer.");
        assert_eq!(detail(claims(r#"{"aud":"the-aud","exp":NaN}"#)), "Invalid JWT: Expiration Time claim (exp) must be an integer.");
    }

    #[test]
    fn claim_order_is_iat_nbf_exp_aud() {
        let all = r#"{"iat":1800000500,"nbf":1800000500,"exp":1,"aud":"x"}"#;
        assert_eq!(detail(claims(all)), "Invalid JWT: The token is not yet valid (iat)");
        assert_eq!(detail(claims(r#"{"nbf":1800000500,"exp":1,"aud":"x"}"#)), "Invalid JWT: The token is not yet valid (nbf)");
        assert_eq!(detail(claims(r#"{"exp":1,"aud":"x"}"#)), "JWT expired");
        assert_eq!(detail(claims(r#"{"aud":"x"}"#)), "Invalid JWT: Audience doesn't match");
    }

    #[test]
    fn audience_forms() {
        assert_eq!(claims(r#"{"aud":["a","the-aud"]}"#), Ok(()));
        for missing in [r#"{}"#, r#"{"aud":""}"#, r#"{"aud":[]}"#, r#"{"aud":null}"#, r#"{"aud":0}"#] {
            assert_eq!(detail(claims(missing)), "Invalid JWT: Token is missing the \"aud\" claim", "{missing}");
        }
        for odd in [r#"{"aud":5}"#, r#"{"aud":["a",5]}"#, r#"{"aud":{"a":1}}"#, r#"{"aud":true}"#] {
            assert_eq!(detail(claims(odd)), "Invalid JWT: Invalid claim format in token", "{odd}");
        }
        assert_eq!(detail(claims(r#"{"aud":"other"}"#)), "Invalid JWT: Audience doesn't match");
        assert_eq!(detail(claims(r#"{"aud":"the-aud","sub":5}"#)), "Invalid JWT: Subject must be a string");
        assert_eq!(detail(claims(r#"{"aud":"the-aud","jti":[]}"#)), "Invalid JWT: JWT ID must be a string");
        assert_eq!(validate_claims(&payload(r#"{"aud":[""]}"#), "", NOW), Ok(()));
    }

    #[test]
    fn python_int_coercion() {
        assert_eq!(py_int(&payload(r#"" 1_0 ""#)), Some(10.0));
        assert_eq!(py_int(&payload(r#""1e3""#)), None);
        assert_eq!(py_int(&payload("true")), Some(1.0));
        assert_eq!(py_int(&payload("-2.9")), Some(-2.0));
        assert_eq!(py_int(&payload("[1]")), None);
    }

    #[test]
    fn segments_follow_pyjwt_padding_rules() {
        assert_eq!(segment(b"YQ", "header").unwrap(), b"a");
        assert_eq!(segment(b"YQ==", "header").unwrap(), b"a");
        for bad in [&b"YQ="[..], b"YQ===", b"Y", b"YR", b"Y!Q", b"=", b"YQ+/"] {
            assert_eq!(segment(bad, "payload").unwrap_err(), "Invalid payload padding", "{bad:?}");
        }
        assert_eq!(segment(b"", "crypto").unwrap(), b"");
    }

    #[test]
    fn load_reports_pyjwt_texts() {
        let err = |t: &str| load(t.as_bytes()).err().unwrap();
        assert_eq!(err("abc"), "Not enough segments");
        assert_eq!(err("a.b"), "Not enough segments");
        assert_eq!(err("a.b.c"), "Invalid header padding");
        assert_eq!(err("bm90IGpzb24.e30.e30"), "Invalid header string: Expecting value: line 1 column 1 (char 0)");
        assert_eq!(err("W10.e30.e30"), "Invalid header string: must be a json object");
        assert_eq!(err("e30.!.e30"), "Invalid payload padding");
        assert_eq!(err("e30.e30.!"), "Invalid crypto padding");
        assert_eq!(err("eyJraWQiOjV9.e30.e30"), "Key ID header parameter must be a string");
        assert_eq!(err("eyJjcml0IjpbXX0.e30.e30"), "Invalid 'crit' header: must be a non-empty list");
        assert_eq!(err("eyJjcml0IjpbImV4cCJdfQ.e30.e30"), "Unsupported critical extension: exp");
        assert!(load(b"e30.e30.e30").is_ok());
    }

    #[test]
    fn json_error_positions_are_python_chars() {
        assert_eq!(json_loads(b"").unwrap_err(), "Expecting value: line 1 column 1 (char 0)");
        assert_eq!(json_loads(b"{\n  \"a\" 1}").unwrap_err(), "Expecting ':' delimiter: line 2 column 7 (char 8)");
        assert_eq!(json_loads(b"\xef\xbb\xbf\xef\xbb\xbf{}").unwrap_err(), "Expecting value: line 1 column 1 (char 0)");
        assert_eq!(json_loads(b"\xef\xbb\xbf{}").unwrap(), PyVal::Dict(vec![]));
        assert_eq!(json_loads(b"{\"a\":\xff}").unwrap_err(), "'utf-8' codec can't decode byte 0xff in position 5: invalid start byte");
        assert_eq!(json_loads(b"\xe2\x82x").unwrap_err(), "'utf-8' codec can't decode bytes in position 0-1: invalid continuation byte");
        assert_eq!(json_loads(b"{\"a\":\xe2\x82").unwrap_err(), "'utf-8' codec can't decode bytes in position 5-6: unexpected end of data");
    }

    #[test]
    fn cache_serves_for_an_hour_unless_falsy() {
        let cache = JwksCache::default();
        assert!(cache.get(0.0).is_none());
        cache.put(100.0, payload(r#"{"keys":[]}"#));
        assert!(cache.get(100.0 + 3599.9).is_some());
        assert!(cache.get(100.0 + 3600.0).is_none());
        cache.put(100.0, payload("{}"));
        assert!(cache.get(101.0).is_none(), "an empty JWKS is refetched every time");
    }

    #[test]
    fn jwk_lookup_matches_kidless_keys_and_stops_at_first_match() {
        let jwks = payload(r#"{"keys":[{"kid":"a","kty":"RSA"},{"kty":"RSA"},{"kid":null},5]}"#);
        assert!(find_key(&jwks, Some("a")).unwrap().is_some());
        assert!(find_key(&jwks, None).unwrap().is_some(), "None == None matches the kid-less JWK");
        assert!(matches!(find_key(&jwks, Some("zzz")), Err(AuthError::Internal(_))), "scanning reaches the non-object entry");
        assert!(find_key(&payload(r#"{"keys":[]}"#), Some("a")).unwrap().is_none());
        assert!(find_key(&payload(r#"{}"#), Some("a")).unwrap().is_none());
        assert!(matches!(find_key(&payload("[]"), None), Err(AuthError::Internal(_))));
        assert!(matches!(find_key(&payload(r#"{"keys":null}"#), None), Err(AuthError::Internal(_))));
    }

    #[test]
    fn jwk_validity_matches_cryptography() {
        let ok = |n: &str, e: &str| rsa_components(&payload(&format!(r#"{{"kty":"RSA","n":"{n}","e":"{e}"}}"#))).is_ok();
        assert!(ok("AQAB", "Aw")); // n = 65537, e = 3
        assert!(!ok("Aw", "Aw"), "e must be < n");
        assert!(!ok("AQAB", "BA"), "e must be odd");
        assert!(!ok("AQAB", "AQ"), "e must be >= 3");
        assert!(!ok("AA", "Aw"), "n must be >= 3");
        assert!(!rsa_components(&payload(r#"{"kty":"EC","n":"AQAB","e":"Aw"}"#)).is_ok());
    }

    #[test]
    fn missing_header_is_401_without_a_fetch() {
        let settings = Settings::from_env();
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        for header in [None, Some(&b""[..])] {
            let got = rt.block_on(authenticate(&settings, header));
            assert_eq!(got, Err(unauthorized("Missing Cf-Access-Jwt-Assertion header")));
        }
    }

    /// The real fetch goes to `https://{team}.cloudflareaccess.com`: reqwest needs a TLS stack and roots for that
    /// (feature `rustls-tls`, bundled webpki roots, so a slim container image works). `cargo test -- --ignored`.
    #[tokio::test]
    #[ignore = "needs the internet"]
    async fn https_fetch_works() {
        let answer = reqwest::Client::builder().timeout(Duration::from_secs(10)).build().unwrap().get("https://example.com").send().await;
        // Behind a TLS-intercepting corporate proxy the handshake still runs but its CA is unknown: that proves the stack too.
        match answer {
            Ok(response) => assert!(response.status().is_success()),
            Err(e) => assert!(format!("{e:?}").contains("InvalidCertificate"), "{e:?}"),
        }
    }

    #[test]
    fn header_bytes_are_latin1_then_utf8() {
        assert_eq!(token_bytes(b"ab\xe9"), "abé".as_bytes());
    }

    /// Every case was answered by the real `app.auth.verify_cf_access_jwt` (PyJWT 2.15.1) under a frozen
    /// clock (`rust/tools/gen_auth_fixtures.py`); the answer must be identical.
    #[test]
    fn matches_pyjwt_on_generated_tokens() {
        let mut seen = 0;
        for line in include_str!("../tests/auth_fixtures.jsonl").lines() {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            if v["kind"] != "jwt" {
                continue;
            }
            let jwks = json_loads(v["jwks"].to_string().as_bytes()).unwrap();
            let got = verify_cf_access_jwt(v["token"].as_str().unwrap().as_bytes(), &jwks, v["aud"].as_str().unwrap(), v["now"].as_f64().unwrap());
            let name = v["name"].as_str().unwrap();
            match v["status"].as_u64().unwrap() {
                200 => assert!(got.unwrap().truthy(), "{name}"),
                401 => assert_eq!(got, Err(AuthError::Unauthorized(v["detail"].as_str().unwrap().to_string())), "{name}"),
                _ => assert!(matches!(got, Err(AuthError::Internal(_))), "{name}: {got:?}"),
            }
            seen += 1;
        }
        assert!(seen > 40, "fixtures missing");
    }

    #[test]
    fn matches_python_b64_and_json_decoders() {
        let hex = |s: &str| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect::<Vec<u8>>();
        let mut seen = 0;
        for line in include_str!("../tests/auth_fixtures.jsonl").lines() {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            let input = hex(v["input"].as_str().unwrap_or(""));
            match v["kind"].as_str() {
                Some("b64") => {
                    let got = pyb64::urlsafe_b64decode(&input);
                    match v["error"].as_str() {
                        Some(e) => assert_eq!(got, Err(e.to_string()), "{line}"),
                        None => assert_eq!(got.unwrap(), hex(v["output"].as_str().unwrap()), "{line}"),
                    }
                    seen += 1;
                }
                Some("json") => {
                    let got = json_loads(&input);
                    match v["error"].as_str() {
                        Some(e) => assert_eq!(got.unwrap_err(), e, "{line}"),
                        None => assert!(got.is_ok(), "{line}"),
                    }
                    seen += 1;
                }
                _ => {}
            }
        }
        assert!(seen > 50, "fixtures missing");
    }
}
