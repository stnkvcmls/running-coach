//! Outbound Web Push: `app/notifications.py` (`notify`, preferences) plus what `pywebpush` 2.0.3, `py_vapid` 1.9.6 and
//! `http_ece` 1.2.1 do under it (read from `.venv2/Lib/site-packages`; ADR-013). Written by hand on RustCrypto
//! (`p256`, `hkdf`, `aes-gcm`) instead of the `web-push` crate: that crate drags in an HTTP stack of its own, cannot
//! reproduce pywebpush's header set and error classes, and the whole protocol is ~150 lines (RFC 8291 + RFC 8292).
//!
//! What the original does, and so does this:
//! * `notify` is a no-op unless BOTH `VAPID_PUBLIC_KEY` and `VAPID_PRIVATE_KEY` are set (only the private key signs;
//!   the public one is the browser-facing half), an unknown category is a `ValueError` even then;
//! * preferences: `sync_status` row `notification_preferences`, a JSON object of category -> bool, default enabled;
//! * one POST per subscription of the user (row order), payload `json.dumps({"category","title","body","url"})`
//!   (ASCII escapes, `", "` separators, `url` null when absent), `aes128gcm` (RFC 8188) with `rs=4096`, a random salt,
//!   an ephemeral key whose public half is the record `keyid`, no padding;
//! * headers: `authorization: vapid t=<ES256 JWT>,k=<VAPID public key>`, `content-encoding: aes128gcm`, `ttl: 0`.
//!   NO `Urgency`/`Topic` header (pywebpush sets none and `notify` passes none). JWT claims `aud` (scheme://netloc
//!   of the endpoint), `exp` (now + 12 h), `sub` (`VAPID_SUBJECT`), sorted keys, compact JSON;
//! * HTTP status `<= 202` counts as sent; anything above raises `WebPushException`: 404/410 delete the subscription
//!   (and commit), every other status (also 204, 3xx after redirects, 429, 5xx) is only logged, NO retry;
//! * exceptions that are not `WebPushException` (connection errors, a bad VAPID key or `sub`, an undecodable or
//!   off-curve subscription key) are NOT caught by `notify`: they propagate to the caller as `NotifyError::Raised`,
//!   and the subscriptions after the failing one are skipped. Each call site then behaves like the original
//!   (a failing job, a logged "analysis failed", ...). `requests` is called with `timeout=None`: no timeout here either.
//!
//! Not reproduced: `requests`' own `User-Agent`/`Accept` headers (the push service has no use for them), proxy
//! settings other than reqwest's environment defaults, and the exact text of Python exception messages (only logged).

use std::sync::OnceLock;

use aes_gcm::aead::{AeadInPlace, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hkdf::Hkdf;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::pkcs8::DecodePrivateKey;
use p256::{PublicKey, SecretKey};
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::{Row, SqliteConnection, SqlitePool};

use crate::clock;
use crate::config::Settings;
use crate::pyb64;
use crate::routes::activities::pyval::dumps_py;

/// `CATEGORIES` (notifications.py:30), in the order the Settings UI lists them.
pub const CATEGORIES: [(&str, &str); 8] = [
    ("insight", "New coaching insights"),
    ("weekly_review", "Weekly reviews"),
    ("plan_adaptation", "Plan adaptation suggestions"),
    ("personal_record", "Personal records"),
    ("reauth", "Garmin connection issues"),
    ("race_reminder", "Race-week reminders"),
    ("briefing", "Pre-workout briefings"),
    ("system_health", "System health alerts"),
];

/// The record size pywebpush/http_ece use (`rs=4096`): 4079 plaintext bytes per record.
const RECORD_SIZE: usize = 4096;

/// `is_configured()`.
pub fn is_configured(settings: &Settings) -> bool {
    !settings.vapid_public_key.is_empty() && !settings.vapid_private_key.is_empty()
}

/// An exception `notify` lets escape (everything except `WebPushException`, which it handles) or a database error.
#[derive(Debug)]
pub enum NotifyError {
    Db(sqlx::Error),
    /// `type: message` of the Python exception (`ValueError`, `VapidException`, `ConnectionError`, ...).
    Raised(String),
}

impl std::fmt::Display for NotifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Db(e) => write!(f, "OperationalError: {e}"),
            Self::Raised(m) => f.write_str(m),
        }
    }
}

impl From<sqlx::Error> for NotifyError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

/// What can go wrong building or sending one push.
#[derive(Debug)]
enum SendError {
    /// `WebPushException`: logged by `notify`; with a 404/410 `status` the subscription is pruned.
    WebPush { message: String, status: Option<u16> },
    /// Any other exception.
    Raised(String),
}

fn web_push(message: impl Into<String>) -> SendError {
    SendError::WebPush { message: message.into(), status: None }
}

// ---- preferences -----------------------------------------------------------------------------------------------

/// `bool(value)` of a decoded JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `get_notification_preferences(db, user_id)`: every category, default enabled. Invalid JSON counts as no preference
/// (`except (JSONDecodeError, TypeError)`); a valid JSON value that is not an object fails like `.get` on it would.
pub async fn get_notification_preferences(db: &mut SqliteConnection, user_id: i64) -> Result<Vec<(&'static str, bool)>, NotifyError> {
    let row: Option<Option<String>> =
        sqlx::query_scalar("SELECT value FROM sync_status WHERE user_id = ? AND key = 'notification_preferences' LIMIT 1")
            .bind(user_id)
            .fetch_optional(&mut *db)
            .await?;
    let stored = match row.flatten().filter(|v| !v.is_empty()) {
        Some(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => Some(map),
            Ok(other) => return Err(NotifyError::Raised(format!("AttributeError: '{}' object has no attribute 'get'", py_type(&other)))),
            Err(_) => None,
        },
        None => None,
    };
    Ok(CATEGORIES
        .iter()
        .map(|(c, _)| (*c, stored.as_ref().and_then(|m| m.get(*c)).is_none_or(truthy)))
        .collect())
}

fn py_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

// ---- notify ----------------------------------------------------------------------------------------------------

static LOGGED_NOT_CONFIGURED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `notify(db, user_id, category, title, body, url)` for callers that hold no session of their own.
pub async fn notify_pool(
    db: &SqlitePool,
    settings: &Settings,
    user_id: i64,
    category: &str,
    title: &str,
    body: &str,
    url: Option<&str>,
) -> Result<usize, NotifyError> {
    let mut conn = db.acquire().await?;
    notify(&mut conn, settings, user_id, category, title, body, url).await
}

/// `notify(db, user_id, category, title, body, url)` (notifications.py:104): the number of subscriptions pushed to.
/// `db` is the caller's own connection: the original passes its open session, so a write transaction the caller holds
/// (job outcome, reaper) stays open across the HTTP calls and a pruned subscription is deleted inside it.
pub async fn notify(
    db: &mut SqliteConnection,
    settings: &Settings,
    user_id: i64,
    category: &str,
    title: &str,
    body: &str,
    url: Option<&str>,
) -> Result<usize, NotifyError> {
    if !CATEGORIES.iter().any(|(c, _)| *c == category) {
        return Err(NotifyError::Raised(format!("ValueError: Unknown notification category: {category}")));
    }
    if !is_configured(settings) {
        if !LOGGED_NOT_CONFIGURED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            eprintln!("Web Push not configured (no VAPID keys); notify() is a no-op.");
        }
        return Ok(0);
    }
    let prefs = get_notification_preferences(&mut *db, user_id).await?;
    if prefs.iter().any(|(c, enabled)| *c == category && !enabled) {
        return Ok(0);
    }
    let subs = sqlx::query("SELECT id, endpoint, p256dh, auth FROM push_subscriptions WHERE user_id = ? ORDER BY id")
        .bind(user_id)
        .fetch_all(&mut *db)
        .await?;
    if subs.is_empty() {
        return Ok(0);
    }
    let payload = dumps_py(&json!({"category": category, "title": title, "body": body, "url": url}));
    let mut sent = 0;
    for row in &subs {
        let id: i64 = row.try_get_unchecked("id")?;
        let sub = Subscription {
            endpoint: row.try_get_unchecked("endpoint")?,
            p256dh: row.try_get_unchecked("p256dh")?,
            auth: row.try_get_unchecked("auth")?,
        };
        match send(&sub, &payload, settings).await {
            Ok(()) => sent += 1,
            Err(SendError::WebPush { status: Some(code @ (404 | 410)), .. }) => {
                eprintln!("Pruning dead push subscription {id} (status {code})");
                sqlx::query("DELETE FROM push_subscriptions WHERE id = ?").bind(id).execute(&mut *db).await?;
            }
            Err(SendError::WebPush { message, .. }) => eprintln!("Push to subscription {id} failed: WebPushException: {message}"),
            Err(SendError::Raised(e)) => return Err(NotifyError::Raised(e)),
        }
    }
    Ok(sent)
}

// ---- one push --------------------------------------------------------------------------------------------------

/// A row of `push_subscriptions` (`subscription_info`).
pub struct Subscription {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

/// The request pywebpush would POST.
pub struct Prepared {
    pub endpoint: String,
    /// Lower-case names, in the order pywebpush's dict holds them.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    // `requests.post(timeout=None)`: no timeout. Redirects: requests follows up to 30, reqwest 10 (same method rules).
    CLIENT.get_or_init(|| reqwest::Client::builder().redirect(reqwest::redirect::Policy::limited(30)).build().expect("an HTTP client"))
}

async fn send(sub: &Subscription, payload: &str, settings: &Settings) -> Result<(), SendError> {
    let now = clock::utc_now().and_utc().timestamp();
    let prepared = prepare(sub, payload, &settings.vapid_private_key, &settings.vapid_subject, now)?;
    let mut request = client().post(&prepared.endpoint);
    for (name, value) in &prepared.headers {
        request = request.header(name, value);
    }
    let response = request.body(prepared.body).send().await.map_err(|e| SendError::Raised(format!("ConnectionError: {e}")))?;
    let status = response.status();
    if status.as_u16() > 202 {
        let reason = status.canonical_reason().unwrap_or("");
        let text = response.text().await.unwrap_or_default();
        return Err(SendError::WebPush {
            message: format!("Push failed: {} {reason}\nResponse body:{text}", status.as_u16()),
            status: Some(status.as_u16()),
        });
    }
    Ok(())
}

/// `webpush(...)` up to the HTTP call, with a fresh random salt and ephemeral key.
fn prepare(sub: &Subscription, payload: &str, vapid_private_key: &str, vapid_subject: &str, now: i64) -> Result<Prepared, SendError> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|e| SendError::Raised(format!("OSError: {e}")))?;
    let ephemeral = random_secret_key()?;
    prepare_with(sub, payload, vapid_private_key, vapid_subject, now, &salt, &ephemeral)
}

fn random_secret_key() -> Result<SecretKey, SendError> {
    loop {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|e| SendError::Raised(format!("OSError: {e}")))?;
        if let Ok(key) = SecretKey::from_slice(&bytes) {
            return Ok(key);
        }
    }
}

/// `urlparse(endpoint)`: `(scheme, netloc)` (CPython 3.12: leading control characters/spaces are stripped, tab, CR
/// and LF are removed, the scheme is lower-cased).
fn urlparse(url: &str) -> (String, String) {
    let cleaned: String = url.trim_start_matches(|c: char| c <= ' ').chars().filter(|c| !matches!(c, '\t' | '\r' | '\n')).collect();
    let (scheme, rest) = match cleaned.find(':') {
        Some(i)
            if i > 0
                && cleaned[..i].chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && cleaned[..i].chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) =>
        {
            (cleaned[..i].to_ascii_lowercase(), &cleaned[i + 1..])
        }
        _ => (String::new(), &cleaned[..]),
    };
    let netloc = match rest.strip_prefix("//") {
        Some(after) => after[..after.find(['/', '?', '#']).unwrap_or(after.len())].to_string(),
        None => String::new(),
    };
    (scheme, netloc)
}

/// `_check_sub` (py_vapid) with `re.match(..., re.IGNORECASE)`. The pattern is `^(mailto:...)|https://...$`: the
/// alternation binds loosest, so the `mailto:` branch has NO end anchor (text after the domain is accepted) and only
/// the `https://` branch ends in `$` (which also allows one trailing newline).
fn check_sub(sub: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(concat!(
            r"(?i)^(?:mailto:.+@(?:localhost|[%\w-]+(?:\.[%\w-]+)+|[0-9a-f]{1,4}:+(?:[0-9a-f]{1,4})?)",
            r"|https://(?:localhost|[\w-]+\.[\w.-]+|(?:[0-9a-f]{1,4}:+)+(?:[0-9a-f]{1,4})?)\n?\z)"
        ))
        .expect("the sub pattern")
    });
    re.is_match(sub)
}

fn check_aud(aud: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"(?i)^https?://[^/:]+(?::\d+)?\n?\z").expect("the aud pattern")).is_match(aud)
}

/// `b64urldecode` (py_vapid.utils): maps `+/` to `-_`, appends `"===="[len % 4:]`, decodes leniently.
fn b64urldecode(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut padded: Vec<u8> = data.iter().map(|&c| match c {
        b'+' => b'-',
        b'/' => b'_',
        other => other,
    }).collect();
    padded.extend_from_slice(&b"===="[data.len() % 4..]);
    pyb64::urlsafe_b64decode(&padded)
}

/// `Vapid.from_string` / `from_file` as `webpush()` picks them.
fn load_vapid_key(raw: &str) -> Result<SecretKey, SendError> {
    let vapid = |m: String| SendError::Raised(format!("VapidException: {m}"));
    if !raw.contains('\0') && std::path::Path::new(raw).is_file() {
        let text = std::fs::read_to_string(raw).map_err(|e| vapid(e.to_string()))?;
        let der_b64: Vec<u8> = if text.contains("-----BEGIN") {
            let lines: Vec<&str> = text.lines().collect();
            if lines.len() < 2 { Vec::new() } else { lines[1..lines.len() - 1].concat().into_bytes() }
        } else {
            text.into_bytes()
        };
        let der = b64urldecode(&der_b64).map_err(vapid)?;
        return secret_from_der(&der).map_err(vapid);
    }
    let pkey: Vec<u8> = raw.bytes().filter(|&b| b != b'\n').collect();
    let decoded = b64urldecode(&pkey).map_err(|e| SendError::Raised(format!("binascii.Error: {e}")))?;
    if decoded.len() == 32 {
        // `from_raw`: `ec.derive_private_key(int(hexlify(...)), SECP256R1)`
        return SecretKey::from_slice(&decoded).map_err(|e| SendError::Raised(format!("ValueError: {e}")));
    }
    secret_from_der(&decoded).map_err(|e| SendError::Raised(format!("ValueError: {e}")))
}

/// `serialization.load_der_private_key`: PKCS#8 or the traditional (SEC1) EC form.
fn secret_from_der(der: &[u8]) -> Result<SecretKey, String> {
    SecretKey::from_pkcs8_der(der).or_else(|_| SecretKey::from_sec1_der(der)).map_err(|_| "Could not deserialize key data.".to_string())
}

/// `Vapid02.sign(claims)`: the `Authorization` header value.
fn vapid_authorization(key: &SecretKey, endpoint: &str, subject: &str, now: i64) -> Result<String, SendError> {
    let (scheme, netloc) = urlparse(endpoint);
    let aud = format!("{scheme}://{netloc}");
    let exp = now + 12 * 60 * 60; // "encryption lives for 12 hours"
    let raised = |m: &str| SendError::Raised(format!("VapidException: {m}"));
    if !check_sub(subject) {
        return Err(raised("Missing 'sub' from claims. 'sub' is your admin email as a mailto: link."));
    }
    if !check_aud(&aud) {
        return Err(raised("Missing 'aud' from claims. 'aud' is the scheme, host and optional port for this transaction e.g. https://example.com:8080"));
    }
    // json.dumps(claims, separators=(",", ":"), sort_keys=True): aud, exp, sub.
    let claims = format!("{{\"aud\":{},\"exp\":{exp},\"sub\":{}}}", dumps_py(&json!(aud)), dumps_py(&json!(subject)));
    let token = format!("{}.{}", URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ES256"}"#), URL_SAFE_NO_PAD.encode(claims));
    let signature: Signature = SigningKey::from(key.clone()).sign(token.as_bytes());
    let public = key.public_key().to_encoded_point(false);
    Ok(format!("vapid t={token}.{},k={}", URL_SAFE_NO_PAD.encode(signature.to_bytes()), URL_SAFE_NO_PAD.encode(public.as_bytes())))
}

/// `WebPusher._repad` + `urlsafe_b64decode` of a subscription key (`data + b"===="[:len % 4]`).
fn decode_sub_key(text: &str) -> Result<Vec<u8>, SendError> {
    let mut data = text.as_bytes().to_vec();
    data.extend_from_slice(&b"===="[..text.len() % 4]);
    pyb64::urlsafe_b64decode(&data).map_err(|e| SendError::Raised(format!("binascii.Error: {e}")))
}

/// Everything of `webpush()` before the network, deterministic given the salt and the ephemeral key.
fn prepare_with(
    sub: &Subscription,
    payload: &str,
    vapid_private_key: &str,
    vapid_subject: &str,
    now: i64,
    salt: &[u8; 16],
    ephemeral: &SecretKey,
) -> Result<Prepared, SendError> {
    if vapid_private_key.is_empty() {
        return Err(web_push("VAPID dict missing 'private_key'"));
    }
    let key = load_vapid_key(vapid_private_key)?;
    let authorization = vapid_authorization(&key, &sub.endpoint, vapid_subject, now)?;

    // WebPusher.__init__
    let receiver_raw = decode_sub_key(&sub.p256dh)?;
    if receiver_raw.is_empty() {
        // `len(x) != 65 and x[0] != "\x04"` indexes the empty key.
        return Err(SendError::Raised("IndexError: index out of range".into()));
    }
    if receiver_raw.len() != 65 {
        return Err(web_push("Invalid p256dh key specified"));
    }
    let auth_secret = decode_sub_key(&sub.auth)?;
    // encode()
    if auth_secret.is_empty() {
        return Err(web_push("No keys specified in subscription info"));
    }
    let body = encrypt_aes128gcm(payload.as_bytes(), &receiver_raw, &auth_secret, salt, ephemeral).map_err(SendError::Raised)?;
    Ok(Prepared {
        endpoint: sub.endpoint.clone(),
        headers: vec![
            ("authorization".into(), authorization),
            ("content-encoding".into(), "aes128gcm".into()),
            ("ttl".into(), "0".into()),
        ],
        body,
    })
}

// ---- RFC 8188 / RFC 8291 ---------------------------------------------------------------------------------------

/// `http_ece.derive_key` for `aes128gcm` with a DH secret: `(content encryption key, base nonce)`.
fn derive_keys(shared: &[u8], auth_secret: &[u8], salt: &[u8], receiver_pub: &[u8], sender_pub: &[u8]) -> Result<([u8; 16], [u8; 12]), String> {
    let mut context = b"WebPush: info\0".to_vec();
    context.extend_from_slice(receiver_pub);
    context.extend_from_slice(sender_pub);
    let mut ikm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(auth_secret), shared).expand(&context, &mut ikm).map_err(|e| e.to_string())?;
    let hk = Hkdf::<Sha256>::new(Some(salt), &ikm);
    let (mut cek, mut nonce) = ([0u8; 16], [0u8; 12]);
    hk.expand(b"Content-Encoding: aes128gcm\0", &mut cek).map_err(|e| e.to_string())?;
    hk.expand(b"Content-Encoding: nonce\0", &mut nonce).map_err(|e| e.to_string())?;
    Ok((cek, nonce))
}

/// `http_ece.iv(base, counter)`.
fn record_nonce(base: &[u8; 12], counter: u64) -> [u8; 12] {
    let mut out = *base;
    for (b, c) in out[4..].iter_mut().zip(counter.to_be_bytes()) {
        *b ^= c;
    }
    out
}

/// `http_ece.encrypt(data, salt, private_key, dh, auth_secret, version="aes128gcm")` with `rs=4096`: header
/// (salt, rs, keyid length, keyid = the ephemeral public key) followed by the records.
pub fn encrypt_aes128gcm(plaintext: &[u8], receiver_pub: &[u8], auth_secret: &[u8], salt: &[u8; 16], ephemeral: &SecretKey) -> Result<Vec<u8>, String> {
    let receiver = PublicKey::from_sec1_bytes(receiver_pub).map_err(|_| "ValueError: Invalid EC key.".to_string())?;
    let sender_pub = ephemeral.public_key().to_encoded_point(false);
    let shared = p256::ecdh::diffie_hellman(ephemeral.to_nonzero_scalar(), receiver.as_affine());
    let (cek, base_nonce) = derive_keys(shared.raw_secret_bytes().as_slice(), auth_secret, salt, receiver_pub, sender_pub.as_bytes())?;
    let cipher = Aes128Gcm::new(&cek.into());
    let chunk = RECORD_SIZE - 17; // one delimiter byte + the 16-byte tag
    let mut out = Vec::with_capacity(21 + 65 + plaintext.len() + 33);
    out.extend_from_slice(salt);
    out.extend_from_slice(&(RECORD_SIZE as u32).to_be_bytes());
    out.push(sender_pub.as_bytes().len() as u8);
    out.extend_from_slice(sender_pub.as_bytes());
    // "the extra one on the loop ensures..." does not apply to aes128gcm: `end = len(content)`.
    let mut counter = 0u64;
    let mut start = 0;
    while start < plaintext.len() {
        let end = (start + chunk).min(plaintext.len());
        let last = start + chunk >= plaintext.len();
        let mut record = plaintext[start..end].to_vec();
        record.push(if last { 2 } else { 1 });
        let nonce = record_nonce(&base_nonce, counter);
        let tag = cipher.encrypt_in_place_detached(Nonce::from_slice(&nonce), b"", &mut record).map_err(|e| e.to_string())?;
        out.extend_from_slice(&record);
        out.extend_from_slice(&tag);
        counter += 1;
        start = end;
    }
    Ok(out)
}

/// The receiving half (`http_ece.decrypt`), used by the tests to read what `encrypt_aes128gcm` produced.
#[cfg(test)]
pub fn decrypt_aes128gcm(body: &[u8], receiver_secret: &SecretKey, auth_secret: &[u8]) -> Result<Vec<u8>, String> {
    let (salt, rs, idlen) = (&body[..16], u32::from_be_bytes(body[16..20].try_into().map_err(|_| "header")?) as usize, body[20] as usize);
    let keyid = &body[21..21 + idlen];
    let content = &body[21 + idlen..];
    let sender = PublicKey::from_sec1_bytes(keyid).map_err(|e| e.to_string())?;
    let receiver_pub = receiver_secret.public_key().to_encoded_point(false);
    let shared = p256::ecdh::diffie_hellman(receiver_secret.to_nonzero_scalar(), sender.as_affine());
    let (cek, base_nonce) = derive_keys(shared.raw_secret_bytes().as_slice(), auth_secret, salt, receiver_pub.as_bytes(), keyid)?;
    let cipher = Aes128Gcm::new(&cek.into());
    let mut out = Vec::new();
    for (counter, record) in content.chunks(rs).enumerate() {
        let (data, tag) = record.split_at(record.len() - 16);
        let mut buf = data.to_vec();
        let nonce = record_nonce(&base_nonce, counter as u64);
        cipher.decrypt_in_place_detached(Nonce::from_slice(&nonce), b"", &mut buf, tag.into()).map_err(|e| e.to_string())?;
        let last = (counter + 1) * rs >= content.len();
        let delimiter = buf.iter().rposition(|&b| b != 0).ok_or("all zero record plaintext")?;
        if buf[delimiter] != if last { 2 } else { 1 } {
            return Err("bad record delimiter".into());
        }
        out.extend_from_slice(&buf[..delimiter]);
    }
    Ok(out)
}

#[cfg(test)]
mod fixture_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::VerifyingKey;
    use p256::ecdsa::signature::Verifier;

    fn secret(n: u8) -> SecretKey {
        SecretKey::from_slice(&[n; 32]).expect("a valid scalar")
    }

    #[test]
    fn urlparse_matches_cpython() {
        assert_eq!(urlparse("https://fcm.googleapis.com/fcm/send/abc"), ("https".into(), "fcm.googleapis.com".into()));
        assert_eq!(urlparse("HTTP://user@Host:8080/x?y#z"), ("http".into(), "user@Host:8080".into()));
        assert_eq!(urlparse("  \thttps://a.b\n/c"), ("https".into(), "a.b".into()));
        assert_eq!(urlparse("no-scheme/path"), (String::new(), String::new()));
        assert_eq!(urlparse("mailto:x@y"), ("mailto".into(), String::new()));
    }

    #[test]
    fn sub_and_aud_checks() {
        assert!(check_sub("mailto:admin@example.com"));
        assert!(check_sub("MAILTO:a@b.co"));
        assert!(check_sub("mailto:a@localhost"));
        assert!(check_sub("https://example.com"));
        assert!(!check_sub("admin@example.com"));
        assert!(!check_sub("mailto:a@nodot"));
        assert!(!check_sub(""));
        assert!(check_aud("https://push.example.com"));
        assert!(check_aud("http://127.0.0.1:8123"));
        assert!(!check_aud("://host"));
        assert!(!check_aud("https://host/path"));
    }

    #[test]
    fn roundtrip_and_multi_record() {
        let receiver = secret(7);
        let public = receiver.public_key().to_encoded_point(false);
        let auth = [9u8; 16];
        for len in [1usize, 100, 4078, 4079, 4080, 8158, 8159, 12000] {
            let plain: Vec<u8> = (0..len).map(|i| (i % 251) as u8 + 1).collect();
            let body = encrypt_aes128gcm(&plain, public.as_bytes(), &auth, &[3u8; 16], &secret(5)).expect("encrypts");
            assert_eq!(decrypt_aes128gcm(&body, &receiver, &auth).expect("decrypts"), plain, "len {len}");
        }
    }

    #[test]
    fn jwt_claims_and_signature() {
        let key = secret(11);
        let header = vapid_authorization(&key, "https://push.example.com/send/xyz", "mailto:admin@example.com", 1_700_000_000).expect("signs");
        let (t, k) = header.strip_prefix("vapid t=").and_then(|r| r.split_once(",k=")).expect("vapid header");
        let (signed, sig) = t.rsplit_once('.').expect("jwt");
        let claims = URL_SAFE_NO_PAD.decode(signed.split('.').nth(1).expect("claims")).expect("b64");
        assert_eq!(
            String::from_utf8(claims).expect("utf8"),
            r#"{"aud":"https://push.example.com","exp":1700043200,"sub":"mailto:admin@example.com"}"#
        );
        let public = PublicKey::from_sec1_bytes(&URL_SAFE_NO_PAD.decode(k).expect("k")).expect("point");
        let signature = Signature::from_slice(&URL_SAFE_NO_PAD.decode(sig).expect("sig")).expect("64 bytes");
        VerifyingKey::from(public).verify(signed.as_bytes(), &signature).expect("a valid ES256 signature");
    }

    #[test]
    fn vapid_key_formats() {
        let key = secret(21);
        let raw = URL_SAFE_NO_PAD.encode(key.to_bytes());
        assert_eq!(load_vapid_key(&raw).expect("raw").to_bytes(), key.to_bytes());
        // PKCS#8 DER, base64url without padding (what `vapid --gen` style keys look like).
        use p256::pkcs8::EncodePrivateKey;
        let der = key.to_pkcs8_der().expect("der");
        assert_eq!(load_vapid_key(&URL_SAFE_NO_PAD.encode(der.as_bytes())).expect("der").to_bytes(), key.to_bytes());
        assert!(load_vapid_key("not a key").is_err());
    }
}
