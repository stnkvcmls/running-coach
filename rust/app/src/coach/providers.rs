//! Port of `app/coach/providers.py`: provider/model config, Anthropic `messages` and Gemini
//! `generateContent` REST calls over reqwest, the app's retry/backoff loop, and the SSE streams.
//!
//! The Python code goes through the vendored SDKs (`anthropic` 0.111.0, `google-genai` 3.6.1), so
//! this module reproduces what THEY put on the wire and how they react (read from `.venv2`):
//!
//! * Anthropic: `POST {base}/v1/messages`, headers `x-api-key`, `anthropic-version: 2023-06-01`,
//!   JSON `{"max_tokens", "messages", "model", "system"[, "tool_choice", "tools"]}` (create) or
//!   `{..., "tools", "stream": true}` (the `messages.stream` helper), compact UTF-8 JSON. The SDK
//!   itself retries 408/409/429/>=500 (and `x-should-retry: true`) and connection errors twice
//!   (`_base_client.py:1132`; delay `retry-after-ms`/`retry-after` when 0 < v <= 60, else
//!   `min(0.5 * 2^n, 8)` x (1 - 0.25 * random)) BEFORE the app's own loop sees an error.
//!   Timeouts: connect 5 s, read 600 s (httpx per-operation, not total).
//! * Gemini: `POST {base}/v1/models/{model}:generateContent` (stream: `:streamGenerateContent?alt=sse`),
//!   headers `x-goog-api-key`, `x-server-timeout: 120|300`, body `json.dumps` with Python's default
//!   separators and ASCII escapes, keys in the SDK's pydantic order. NO retries (no `retry_options`).
//!   Timeouts 120 s / 300 s for connect and read.
//!
//! Known gaps (written down in the report too): genai's automatic *continuation* (a candidate with
//! `continuationToken` makes the SDK re-request) is not ported; the real Gemini endpoint is not
//! known to send it. Error texts of transport failures (timeouts, refused connections) are
//! reqwest's, not httpx's. `Retry-After` HTTP-dates use the real clock.

// The pub API below (`call_ai`, `claude_create`, `gemini_generate`, ...) is for the analyze / plan / briefing
// ports that are not merged yet; until they are, only the chat route uses part of it.
#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use reqwest::header::HeaderMap;
use serde_json::{Map, Value, json};
use sqlx::{Row, SqlitePool};

use super::context::SYSTEM_PROMPT;
use super::pytext::{str_value, strip};
use crate::config::Settings;
use crate::routes::activities::pyval::{dumps, dumps_py};

/// What the Python `AITransientError` / `AIFatalError` are, plus every other exception the SDKs can raise
/// (`Other`: neither retried by `_call_ai` nor mapped by the callers; it surfaces as an unexpected error).
#[derive(Debug, Clone, PartialEq)]
pub enum AiError {
    /// `AITransientError`: rate limit, timeout, 5xx.
    Transient(String),
    /// `AIFatalError`: bad credentials, invalid model, bad request.
    Fatal(String),
    /// Any other exception: a missing API key (`TypeError`/`ValueError`), HTTP 409/413/422/529, a 200 with
    /// no text, a mid-stream `error` event, a refused Gemini connection. `str(exc)` is the text.
    Other(String),
}

impl AiError {
    pub fn message(&self) -> &str {
        match self {
            Self::Transient(m) | Self::Fatal(m) | Self::Other(m) => m,
        }
    }
}

impl std::fmt::Display for AiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

// ---------------------------------------------------------------------------------------------
// Configuration (providers.py:130 `_get_ai_config`)

/// `_get_ai_config(db, user_id)`: `(provider, model)` from `sync_status`, falling back to the settings.
pub async fn get_ai_config(
    db: &SqlitePool,
    settings: &Settings,
    user_id: i64,
) -> Result<(String, String), sqlx::Error> {
    let provider_row = stored_value(db, user_id, "ai_provider").await?;
    let model_row = stored_value(db, user_id, "ai_model").await?;
    Ok(resolve_ai_config(settings, provider_row, model_row))
}

/// `SyncStatus` row for `key`: `None` = no row, `Some(None)` = a row whose value is NULL.
async fn stored_value(db: &SqlitePool, user_id: i64, key: &str) -> Result<Option<Option<String>>, sqlx::Error> {
    let row = sqlx::query("SELECT value FROM sync_status WHERE user_id = ? AND key = ? ORDER BY id LIMIT 1")
        .bind(user_id)
        .bind(key)
        .fetch_optional(db)
        .await?;
    row.map(|r| r.try_get::<Option<String>, _>(0)).transpose()
}

fn allowed_models<'a>(settings: &'a Settings, provider: &str) -> Vec<&'a str> {
    match settings.available_models.get(provider) {
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

/// The pure part of `_get_ai_config` (the original logs a warning at each fallback; nothing reads it).
pub fn resolve_ai_config(
    settings: &Settings,
    provider_row: Option<Option<String>>,
    model_row: Option<Option<String>>,
) -> (String, String) {
    let mut provider = provider_row.flatten().unwrap_or_else(|| "claude".to_string());
    if !settings.available_models.contains_key(&provider) {
        provider = "claude".to_string();
    }
    let allowed = allowed_models(settings, &provider);
    let stored_model = model_row.flatten().filter(|m| !m.is_empty());
    let model = match stored_model {
        Some(m) if allowed.contains(&m.as_str()) => m,
        _ => {
            // settings.ai_model is a default for the Claude provider; another provider would reject it.
            if allowed.is_empty() || allowed.contains(&settings.ai_model.as_str()) {
                settings.ai_model.clone()
            } else {
                allowed[0].to_string()
            }
        }
    };
    (provider, model)
}

// ---------------------------------------------------------------------------------------------
// The app's retry loop (providers.py:168 `_call_ai`)

const MAX_RETRIES: u32 = 3;
const BACKOFF_BASE: f64 = 2.0;

/// `_call_ai(db, context, trigger_type, user_id, system_prompt)`: `(content, summary, category)`.
pub async fn call_ai(
    db: &SqlitePool,
    settings: &Settings,
    context: &str,
    trigger_type: &str,
    user_id: i64,
    system_prompt: Option<&str>,
) -> Result<(String, String, String), AiError> {
    let (provider, model) = get_ai_config(db, settings, user_id)
        .await
        .map_err(|e| AiError::Other(e.to_string()))?;
    call_ai_with(settings, &provider, &model, context, trigger_type, system_prompt).await
}

/// The retry loop of `_call_ai` for an already resolved `(provider, model)`: three attempts, waits of 1 s and 2 s
/// between them, only `Transient` is retried (`Fatal` and `Other` propagate at once).
pub async fn call_ai_with(
    settings: &Settings,
    provider: &str,
    model: &str,
    context: &str,
    trigger_type: &str,
    system_prompt: Option<&str>,
) -> Result<(String, String, String), AiError> {
    let mut last = AiError::Other("no attempts made".to_string());
    for attempt in 0..MAX_RETRIES {
        let result = if provider == "gemini" {
            call_gemini(settings, context, trigger_type, model, system_prompt).await
        } else {
            call_claude(settings, context, trigger_type, model, system_prompt).await
        };
        match result {
            Ok(done) => return Ok(done),
            Err(AiError::Transient(msg)) => {
                last = AiError::Transient(msg);
                if attempt < MAX_RETRIES - 1 {
                    sleep(BACKOFF_BASE.powi(attempt as i32)).await;
                }
            }
            Err(other) => return Err(other),
        }
    }
    Err(last)
}

// ---------------------------------------------------------------------------------------------
// Prompt framing and summary extraction (providers.py:57-80)

/// `_extract_summary_and_category(content, trigger_type)`.
pub fn extract_summary_and_category(content: &str, trigger_type: &str) -> (String, String) {
    let mut summary = String::new();
    for line in content.split('\n') {
        if strip(line).starts_with("**Summary:**") {
            summary = strip(&strip(line).replace("**Summary:**", "")).to_string();
            break;
        }
    }
    if summary.is_empty() {
        summary = content.split('\n').next().unwrap_or("").chars().take(200).collect();
    }
    let category = match trigger_type {
        "activity" => "workout_analysis",
        "weekly_review" => "training_plan",
        "briefing" => "briefing",
        _ => "recommendation",
    };
    (summary, category.to_string())
}

/// `_build_user_prompt(trigger_type, context)`.
pub fn build_user_prompt(trigger_type: &str, context: &str) -> String {
    let instruction = match trigger_type {
        "briefing" => "Write today's pre-workout briefing based on this data".to_string(),
        other => format!("Analyze this {other} data and provide coaching insights"),
    };
    format!("{instruction}:\n\n{context}")
}

/// `system_prompt or SYSTEM_PROMPT`.
fn system_text(system_prompt: Option<&str>) -> String {
    match system_prompt {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => default_system_prompt(),
    }
}

#[cfg(test)]
thread_local! {
    /// Lets the proof driver stand in for `SYSTEM_PROMPT` while `coach/context.rs` is still a skeleton.
    pub(crate) static SYSTEM_PROMPT_OVERRIDE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

fn default_system_prompt() -> String {
    #[cfg(test)]
    if let Some(text) = SYSTEM_PROMPT_OVERRIDE.with(|o| o.borrow().clone()) {
        return text;
    }
    SYSTEM_PROMPT.to_string()
}

// ---------------------------------------------------------------------------------------------
// Test hooks: recorded instead of slept

#[cfg(test)]
thread_local! {
    pub(crate) static SLEEPS: std::cell::RefCell<Option<Vec<f64>>> = const { std::cell::RefCell::new(None) };
}

/// `time.sleep`: tests that install a recorder (`SLEEPS`) get the requested seconds back instead of waiting.
pub async fn sleep(secs: f64) {
    #[cfg(test)]
    {
        let recorded = SLEEPS.with(|log| {
            log.borrow_mut().as_mut().map(|v| v.push(secs)).is_some()
        });
        if recorded {
            return;
        }
    }
    tokio::time::sleep(Duration::from_secs_f64(secs.max(0.0))).await;
}

fn random01() -> f64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u8(1);
    (hasher.finish() >> 11) as f64 / (1u64 << 53) as f64
}

// ---------------------------------------------------------------------------------------------
// HTTP plumbing

#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    pub connect: Duration,
    pub read: Duration,
}

/// httpx `Timeout(600, connect=5)` of the Anthropic SDK (`_constants.py:9`).
pub const CLAUDE_TIMEOUTS: Timeouts = Timeouts { connect: Duration::from_secs(5), read: Duration::from_secs(600) };
/// `GEMINI_TIMEOUT_SECONDS` (providers.py:34): httpx `Timeout(120)`.
pub const GEMINI_TIMEOUTS: Timeouts = Timeouts { connect: Duration::from_secs(120), read: Duration::from_secs(120) };
/// `GEMINI_PLAN_TIMEOUT_SECONDS` (providers.py:35).
pub const GEMINI_PLAN_TIMEOUTS: Timeouts = Timeouts { connect: Duration::from_secs(300), read: Duration::from_secs(300) };

fn env_nonempty(names: &[&str]) -> Option<String> {
    names.iter().find_map(|n| std::env::var(n).ok().filter(|v| !v.is_empty()))
}

/// A client like httpx's default one: proxies from the environment only (`HTTP(S)_PROXY`, `ALL_PROXY`, `NO_PROXY`),
/// never the Windows registry; redirects followed.
fn build_client(t: Timeouts) -> reqwest::Client {
    let mut builder = reqwest::Client::builder().no_proxy().connect_timeout(t.connect).read_timeout(t.read);
    let no_proxy = || reqwest::NoProxy::from_string(&env_nonempty(&["NO_PROXY", "no_proxy"]).unwrap_or_default());
    let all = env_nonempty(&["ALL_PROXY", "all_proxy"]);
    if let Some(url) = env_nonempty(&["HTTPS_PROXY", "https_proxy"]).or_else(|| all.clone())
        && let Ok(p) = reqwest::Proxy::https(&url)
    {
        builder = builder.proxy(p.no_proxy(no_proxy()));
    }
    if let Some(url) = env_nonempty(&["HTTP_PROXY", "http_proxy"]).or(all)
        && let Ok(p) = reqwest::Proxy::http(&url)
    {
        builder = builder.proxy(p.no_proxy(no_proxy()));
    }
    builder.build().unwrap_or_default()
}

fn client_for(t: Timeouts) -> reqwest::Client {
    static CLIENTS: OnceLock<Mutex<HashMap<(u128, u128), reqwest::Client>>> = OnceLock::new();
    let map = CLIENTS.get_or_init(|| Mutex::new(HashMap::new()));
    let Ok(mut guard) = map.lock() else { return build_client(t) };
    guard.entry((t.connect.as_millis(), t.read.as_millis())).or_insert_with(|| build_client(t)).clone()
}

// ---------------------------------------------------------------------------------------------
// Anthropic

const CLAUDE_MAX_RETRIES: u32 = 2;
const INITIAL_RETRY_DELAY: f64 = 0.5;
const MAX_RETRY_DELAY: f64 = 8.0;

const NO_KEY: &str = "\"Could not resolve authentication method. Expected one of api_key, auth_token, or credentials to be set. Or for one of the `X-Api-Key` or `Authorization` headers to be explicitly omitted\"";
const TIMEOUT_MESSAGE: &str = "Request timed out or interrupted. This could be due to a network timeout, dropped connection, or request cancellation. See https://docs.anthropic.com/en/api/errors#long-requests for more details.";
const CONNECTION_MESSAGE: &str = "Connection error.";

/// Why one Anthropic attempt produced no response.
enum Attempt {
    Timeout,
    Connection,
}

impl Attempt {
    fn into_error(self) -> AiError {
        AiError::Transient(match self {
            Self::Timeout => TIMEOUT_MESSAGE,
            Self::Connection => CONNECTION_MESSAGE,
        }.to_string())
    }
}

fn py_float(text: &str) -> Option<f64> {
    text.trim().parse::<f64>().ok()
}

/// `_parse_retry_after_header`: seconds to wait, if the headers say.
fn parse_retry_after(headers: &HeaderMap) -> Option<f64> {
    if let Some(ms) = headers.get("retry-after-ms").and_then(|v| v.to_str().ok()).and_then(py_float) {
        return Some(ms / 1000.0);
    }
    let value = headers.get("retry-after")?.to_str().ok()?;
    if let Some(seconds) = py_float(value) {
        return Some(seconds);
    }
    let at = chrono::DateTime::parse_from_rfc2822(value.trim()).ok()?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64();
    Some(at.timestamp() as f64 - now)
}

/// `_calculate_retry_timeout`: `retries_taken` is the number of retries already made.
fn retry_delay(retries_taken: u32, headers: Option<&HeaderMap>) -> f64 {
    if let Some(wait) = headers.and_then(parse_retry_after)
        && 0.0 < wait
        && wait <= 60.0
    {
        return wait;
    }
    let base = (INITIAL_RETRY_DELAY * 2f64.powi(retries_taken.min(1000) as i32)).min(MAX_RETRY_DELAY);
    let timeout = base * (1.0 - 0.25 * random01());
    timeout.max(0.0)
}

/// `_should_retry` on a failed response.
fn should_retry(status: u16, headers: &HeaderMap) -> bool {
    match headers.get("x-should-retry").and_then(|v| v.to_str().ok()) {
        Some("true") => return true,
        Some("false") => return false,
        _ => {}
    }
    matches!(status, 408 | 409 | 429) || status >= 500
}

/// The app's mapping (chat.py / providers.py `except` clauses) of the SDK exception for an HTTP status.
fn claude_status_error(status: u16, body: &[u8]) -> AiError {
    let text = String::from_utf8_lossy(body);
    let text = strip(&text);
    let message = match serde_json::from_str::<Value>(text) {
        Ok(parsed) => format!("Error code: {status} - {}", str_value(&parsed)),
        Err(_) if text.is_empty() => format!("Error code: {status}"),
        Err(_) => text.to_string(),
    };
    match status {
        400 | 401 | 403 | 404 => AiError::Fatal(message),
        429 | 500..=528 | 530..=599 => AiError::Transient(message),
        // 409, 413, 422, 529 (OverloadedError is NOT an InternalServerError) and every other status are
        // exceptions the app does not catch.
        _ => AiError::Other(message),
    }
}

fn claude_url(settings: &Settings) -> String {
    format!("{}/v1/messages", settings.anthropic_base_url.trim_end_matches('/'))
}

/// A successful Anthropic answer: the open response (stream) or its complete body.
enum Answer {
    Stream(reqwest::Response),
    Body(Vec<u8>),
}

fn attempt_of(e: &reqwest::Error) -> Attempt {
    if e.is_timeout() { Attempt::Timeout } else { Attempt::Connection }
}

/// One HTTP exchange with the Anthropic SDK's own retry policy (`_base_client.py:1132`). A non-stream body is read
/// inside the attempt (httpx reads it in `send`), so a failed read is retried like a connection error; a stream is
/// returned as soon as the headers say 2xx. Errors are the app's mapping of the SDK exception.
async fn claude_exchange(settings: &Settings, body: &str, stream: bool, timeouts: Timeouts) -> Result<Answer, AiError> {
    if settings.anthropic_api_key.is_empty() {
        // `_validate_headers` raises TypeError before anything is sent; not retried.
        return Err(AiError::Other(NO_KEY.to_string()));
    }
    let client = client_for(timeouts);
    let url = claude_url(settings);
    for retries_taken in 0..=CLAUDE_MAX_RETRIES {
        let remaining = CLAUDE_MAX_RETRIES - retries_taken;
        let sent = client
            .post(&url)
            .header("x-api-key", &settings.anthropic_api_key)
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json")
            .header("accept", "application/json")
            .body(body.to_string())
            .send()
            .await;
        let response = match sent {
            Ok(r) => r,
            Err(e) => {
                if remaining == 0 {
                    return Err(attempt_of(&e).into_error());
                }
                sleep(retry_delay(retries_taken, None)).await;
                continue;
            }
        };
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let ok = (200..300).contains(&status);
        if stream && ok {
            return Ok(Answer::Stream(response));
        }
        if stream && !ok && remaining > 0 && should_retry(status, &headers) {
            sleep(retry_delay(retries_taken, Some(&headers))).await;
            continue;
        }
        let bytes = match response.bytes().await {
            Ok(b) => b.to_vec(),
            Err(e) => {
                if remaining == 0 {
                    return Err(attempt_of(&e).into_error());
                }
                sleep(retry_delay(retries_taken, None)).await;
                continue;
            }
        };
        if ok {
            return Ok(Answer::Body(bytes));
        }
        if remaining > 0 && should_retry(status, &headers) {
            sleep(retry_delay(retries_taken, Some(&headers))).await;
            continue;
        }
        return Err(claude_status_error(status, &bytes));
    }
    Err(AiError::Other("could not resolve response (should never happen)".to_string()))
}

/// `MODEL_NONSTREAMING_TOKENS` (`_constants.py:20`).
fn model_nonstreaming_tokens(model: &str) -> Option<u64> {
    match model {
        "claude-opus-4-20250514" | "claude-opus-4-0" | "claude-4-opus-20250514" | "anthropic.claude-opus-4-20250514-v1:0"
        | "claude-opus-4@20250514" | "claude-opus-4-1-20250805" | "anthropic.claude-opus-4-1-20250805-v1:0"
        | "claude-opus-4-1@20250805" => Some(8192),
        _ => None,
    }
}

/// `client.messages.create(**body)`: the response JSON. `body` must already hold the keys in the order the SDK
/// sends them (`max_tokens, messages, model, [system], [tool_choice], [tools]`). A failed body read is retried
/// like a connection error (httpx reads the body inside `send`).
pub async fn claude_create(settings: &Settings, body: &Value) -> Result<Value, AiError> {
    claude_create_with(settings, body, CLAUDE_TIMEOUTS).await
}

pub async fn claude_create_with(settings: &Settings, body: &Value, timeouts: Timeouts) -> Result<Value, AiError> {
    // `_calculate_nonstreaming_timeout`: long requests must stream.
    let max_tokens = body.get("max_tokens").and_then(Value::as_u64).unwrap_or(0);
    let model = body.get("model").and_then(Value::as_str).unwrap_or("");
    let expected = 3600.0 * max_tokens as f64 / 128_000.0;
    if expected > 600.0 || model_nonstreaming_tokens(model).is_some_and(|m| max_tokens > m) {
        return Err(AiError::Other("Streaming is required for operations that may take longer than 10 minutes. See https://github.com/anthropics/anthropic-sdk-python#long-requests for more details".to_string()));
    }
    match claude_exchange(settings, &dumps(body), false, timeouts).await? {
        Answer::Body(bytes) => {
            parse_json_body(&bytes)
        }
        Answer::Stream(_) => Err(AiError::Other("unexpected stream".to_string())),
    }
}

/// `response.content[0].text`.
fn first_text_block(message: &Value) -> Result<String, AiError> {
    let first = message.get("content").and_then(Value::as_array).and_then(|c| c.first());
    let Some(block) = first else { return Err(AiError::Other("list index out of range".to_string())) };
    if block.get("type").and_then(Value::as_str) == Some("text") {
        return Ok(block.get("text").and_then(Value::as_str).unwrap_or("").to_string());
    }
    let class = match block.get("type").and_then(Value::as_str) {
        Some("tool_use") => "ToolUseBlock",
        Some("thinking") => "ThinkingBlock",
        Some("redacted_thinking") => "RedactedThinkingBlock",
        Some("server_tool_use") => "ServerToolUseBlock",
        _ => "BaseModel",
    };
    Err(AiError::Other(format!("'{class}' object has no attribute 'text'")))
}

/// `_call_claude(context, trigger_type, model, system_prompt)`: `(content, summary, category)`.
pub async fn call_claude(
    settings: &Settings,
    context: &str,
    trigger_type: &str,
    model: &str,
    system_prompt: Option<&str>,
) -> Result<(String, String, String), AiError> {
    let body = json!({
        "max_tokens": 1024,
        "messages": [{"role": "user", "content": build_user_prompt(trigger_type, context)}],
        "model": model,
        "system": system_text(system_prompt),
    });
    let message = claude_create(settings, &body).await?;
    let content = first_text_block(&message)?;
    let (summary, category) = extract_summary_and_category(&content, trigger_type);
    Ok((content, summary, category))
}

// ---- Anthropic streaming (`client.messages.stream(**body)`)

/// Line splitting at CR, LF or CRLF only (Anthropic's `bytes.splitlines()` and genai's `_SseLineDecoder`).
#[derive(Default)]
struct Lines {
    pending: Vec<u8>,
    after_cr: bool,
}

impl Lines {
    fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        for &b in chunk {
            if self.after_cr {
                self.after_cr = false;
                if b == b'\n' {
                    continue;
                }
            }
            match b {
                b'\n' => out.push(self.take()),
                b'\r' => {
                    out.push(self.take());
                    self.after_cr = true;
                }
                _ => self.pending.push(b),
            }
        }
        out
    }

    fn take(&mut self) -> String {
        String::from_utf8_lossy(&std::mem::take(&mut self.pending)).into_owned()
    }

    /// The unterminated last line, if any.
    fn finish(&mut self) -> Option<String> {
        if self.pending.is_empty() { None } else { Some(self.take()) }
    }
}

/// One server-sent event as `anthropic._streaming.SSEDecoder` assembles it.
#[derive(Debug, PartialEq)]
struct Sse {
    event: Option<String>,
    data: String,
}

#[derive(Default)]
struct SseDecoder {
    event: Option<String>,
    data: Vec<String>,
    last_event_id: String,
    retry: bool,
}

impl SseDecoder {
    fn line(&mut self, line: &str) -> Option<Sse> {
        if line.is_empty() {
            let event_empty = self.event.as_deref().is_none_or(str::is_empty);
            if event_empty && self.data.is_empty() && self.last_event_id.is_empty() && !self.retry {
                return None;
            }
            self.retry = false;
            return Some(Sse { event: self.event.take(), data: std::mem::take(&mut self.data).join("\n") });
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => self.data.push(value.to_string()),
            "id" if !value.contains('\0') => self.last_event_id = value.to_string(),
            "retry" if value.trim().parse::<i64>().is_ok() => self.retry = true,
            _ => {}
        }
        None
    }
}

/// `model_dump()` field order and defaults of the content-block models (`anthropic/types/*_block.py`); what
/// `accumulate_event` stores for a `content_block_start`.
fn construct_block(block: &Value) -> Value {
    let Some(map) = block.as_object() else { return block.clone() };
    // (field, default when absent)
    let declared: &[(&str, Option<Value>)] = match map.get("type").and_then(Value::as_str) {
        Some("text") => &[("citations", Some(Value::Null)), ("text", None), ("type", None)],
        Some("tool_use" | "server_tool_use") => {
            &[("id", None), ("caller", Some(Value::Null)), ("input", None), ("name", None), ("type", None)]
        }
        Some("thinking") => &[("signature", None), ("thinking", None), ("type", None)],
        Some("redacted_thinking") => &[("data", None), ("type", None)],
        _ => return block.clone(),
    };
    let mut out = Map::new();
    for (field, default) in declared {
        if let Some(v) = map.get(*field) {
            out.insert((*field).to_string(), v.clone());
        } else if let Some(d) = default {
            out.insert((*field).to_string(), d.clone());
        }
    }
    for (k, v) in map {
        if !out.contains_key(k) {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

/// An open Anthropic stream plus the `MessageStream` accumulator (`lib/streaming/_messages.py:433`).
pub struct ClaudeStream {
    response: reqwest::Response,
    lines: Lines,
    decoder: SseDecoder,
    ready: VecDeque<Result<Value, AiError>>,
    finished: bool,
    /// `message_start`'s message; `content` grows with the blocks.
    snapshot: Option<Value>,
    json_bufs: HashMap<usize, String>,
}

/// `client.messages.stream(**body)`: opens the stream (status errors and retries happen here).
pub async fn claude_stream(settings: &Settings, body: &Value) -> Result<ClaudeStream, AiError> {
    let Answer::Stream(response) = claude_exchange(settings, &dumps(body), true, CLAUDE_TIMEOUTS).await? else {
        return Err(AiError::Other("unexpected body".to_string()));
    };
    Ok(ClaudeStream {
        response,
        lines: Lines::default(),
        decoder: SseDecoder::default(),
        ready: VecDeque::new(),
        finished: false,
        snapshot: None,
        json_bufs: HashMap::new(),
    })
}

fn index_error() -> AiError {
    AiError::Other("list index out of range".to_string())
}

impl ClaudeStream {
    /// The next text delta, `None` at the end of the stream. Errors are the app's mapping of what the SDK raises.
    pub async fn next_token(&mut self) -> Result<Option<String>, AiError> {
        loop {
            while let Some(event) = self.ready.pop_front() {
                let event = event?;
                self.accumulate(&event)?;
                if event.get("type").and_then(Value::as_str) == Some("content_block_delta")
                    && event.pointer("/delta/type").and_then(Value::as_str) == Some("text_delta")
                {
                    let text = event.pointer("/delta/text").and_then(Value::as_str).unwrap_or("").to_string();
                    return Ok(Some(text));
                }
            }
            if self.finished {
                return Ok(None);
            }
            match self.response.chunk().await {
                Ok(Some(bytes)) => {
                    for line in self.lines.push(&bytes) {
                        self.line(&line);
                    }
                }
                Ok(None) => {
                    if let Some(line) = self.lines.finish() {
                        self.line(&line);
                    }
                    self.finished = true;
                }
                // Mid-stream read failures reach the app as raw httpx errors: not mapped.
                Err(e) => return Err(AiError::Other(e.to_string())),
            }
        }
    }

    /// Feeds one line to the decoder; a finished event is queued (errors too, so they surface in stream order).
    fn line(&mut self, line: &str) {
        let Some(sse) = self.decoder.line(line) else { return };
        let Some(name) = sse.event.as_deref() else { return };
        match name {
            "message_start" | "message_delta" | "message_stop" | "content_block_start" | "content_block_delta"
            | "content_block_stop" => {
                let parsed = parse_json_body(sse.data.as_bytes())
                    .map(|mut data| {
                        if let Some(map) = data.as_object_mut()
                            && !map.contains_key("type")
                        {
                            map.insert("type".to_string(), Value::String(name.to_string()));
                        }
                        data
                    });
                self.ready.push_back(parsed);
            }
            "error" => {
                // `_make_status_error(err_msg, response=<the 200 response>)`: a plain APIStatusError, not mapped.
                let message = match serde_json::from_str::<Value>(&sse.data) {
                    Ok(body) => str_value(&body),
                    Err(_) if sse.data.is_empty() => "Error code: 200".to_string(),
                    Err(_) => sse.data.clone(),
                };
                self.ready.push_back(Err(AiError::Other(message)));
            }
            _ => {}
        }
    }

    fn accumulate(&mut self, event: &Value) -> Result<(), AiError> {
        accumulate_into(&mut self.snapshot, &mut self.json_bufs, event)
    }

    /// `get_final_message().content`: the accumulated blocks, in the field order the SDK serialises them.
    pub fn final_content(&self) -> Result<Vec<Value>, AiError> {
        // `assert self.__final_message_snapshot is not None`
        let Some(snapshot) = &self.snapshot else { return Err(AiError::Other(String::new())) };
        Ok(snapshot.get("content").and_then(Value::as_array).cloned().unwrap_or_default())
    }
}

/// `accumulate_event` (`lib/streaming/_messages.py:433`): folds one event into the message snapshot.
fn accumulate_into(
    snapshot: &mut Option<Value>,
    json_bufs: &mut HashMap<usize, String>,
    event: &Value,
) -> Result<(), AiError> {
    let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
    if snapshot.is_none() {
        if kind != "message_start" {
            return Err(AiError::Other(format!("Unexpected event order, got {kind} before \"message_start\"")));
        }
        *snapshot = Some(event.get("message").cloned().unwrap_or_else(|| json!({})));
        return Ok(());
    }
    let Some(snapshot) = snapshot.as_mut() else { return Ok(()) };
    let index = event.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
    match kind {
        "content_block_start" => {
            let block = construct_block(event.get("content_block").unwrap_or(&Value::Null));
            if let Some(content) = snapshot.get_mut("content").and_then(Value::as_array_mut) {
                content.push(block);
            } else if let Some(map) = snapshot.as_object_mut() {
                map.insert("content".to_string(), Value::Array(vec![block]));
            }
        }
        "content_block_delta" => {
            let content = snapshot.get_mut("content").and_then(Value::as_array_mut).ok_or_else(index_error)?;
            let block = content.get_mut(index).ok_or_else(index_error)?;
            let block_type = block.get("type").and_then(Value::as_str).unwrap_or("").to_string();
            let delta = event.get("delta").cloned().unwrap_or(Value::Null);
            match delta.get("type").and_then(Value::as_str) {
                Some("text_delta") if block_type == "text" => {
                    let add = delta.get("text").and_then(Value::as_str).unwrap_or("");
                    let text = block.get("text").and_then(Value::as_str).unwrap_or("");
                    block["text"] = Value::String(format!("{text}{add}"));
                }
                Some("input_json_delta") if block_type == "tool_use" || block_type == "server_tool_use" => {
                    let buf = json_bufs.entry(index).or_default();
                    buf.push_str(delta.get("partial_json").and_then(Value::as_str).unwrap_or(""));
                    // jiter's partial parse only matters for the final value, which is the full document
                    // (a truncated document keeps the last complete parse: a known approximation).
                    if let Ok(parsed) = serde_json::from_str::<Value>(buf) {
                        block["input"] = parsed;
                    }
                }
                Some("citations_delta") if block_type == "text" => {
                    let citation = delta.get("citation").cloned().unwrap_or(Value::Null);
                    match block.get_mut("citations").and_then(Value::as_array_mut) {
                        Some(list) => list.push(citation),
                        None => block["citations"] = Value::Array(vec![citation]),
                    }
                }
                Some("thinking_delta") if block_type == "thinking" => {
                    let add = delta.get("thinking").and_then(Value::as_str).unwrap_or("");
                    let text = block.get("thinking").and_then(Value::as_str).unwrap_or("");
                    block["thinking"] = Value::String(format!("{text}{add}"));
                }
                Some("signature_delta") if block_type == "thinking" => {
                    block["signature"] = delta.get("signature").cloned().unwrap_or(Value::Null);
                }
                _ => {}
            }
        }
        _ => {}
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Gemini

const GEMINI_NO_KEY: &str = "No API key was provided. Please pass a valid API key. Learn how to create an API key at https://aistudio.google.com/docs/api-key.";

/// `genai.Client(api_key=settings.gemini_api_key)` resolves the key like the SDK: the argument, else
/// `GOOGLE_API_KEY`, else `GEMINI_API_KEY`; stripped.
fn gemini_key(settings: &Settings) -> Result<String, AiError> {
    let key = if settings.gemini_api_key.is_empty() {
        env_nonempty(&["GOOGLE_API_KEY", "GEMINI_API_KEY"]).unwrap_or_default()
    } else {
        settings.gemini_api_key.clone()
    };
    let key = key.trim().to_string();
    if key.is_empty() { Err(AiError::Other(GEMINI_NO_KEY.to_string())) } else { Ok(key) }
}

/// `{base}/{version}/models/{model}:{method}`; `GOOGLE_GENAI_API_VERSION` as the SDK reads it. Default `v1beta`, NOT the SDK's `v1`: the chat uses function calling,
/// which the real API rejects on `v1` ("Function calling is not enabled for api version v1"); older SDKs defaulted to v1beta.
fn gemini_url(settings: &Settings, model: &str, method: &str) -> Result<String, AiError> {
    // `t_model`
    if model.is_empty() {
        return Err(AiError::Other("model is required.".to_string()));
    }
    if model.contains("..") || model.contains('?') || model.contains('&') {
        return Err(AiError::Other("invalid model parameter.".to_string()));
    }
    let path = if model.starts_with("models/") || model.starts_with("tunedModels/") {
        model.to_string()
    } else {
        format!("models/{model}")
    };
    let version = match std::env::var("GOOGLE_GENAI_API_VERSION").ok().filter(|v| !v.is_empty()) {
        Some(v) if v == "beta" => "v1beta".to_string(),
        Some(v) => v,
        None => "v1beta".to_string(),
    };
    let query = if method == "streamGenerateContent" { "?alt=sse" } else { "" };
    Ok(format!("{}/{version}/{path}:{method}{query}", settings.gemini_base_url.trim_end_matches('/')))
}

/// `APIError._get_status`.
fn gemini_status(details: &Value) -> Value {
    let Some(map) = details.as_object() else { return Value::Null };
    if let Some(s) = map.get("status") {
        return s.clone();
    }
    match map.get("error") {
        None => Value::Null,
        Some(Value::Object(e)) => e.get("status").cloned().unwrap_or(Value::Null),
        Some(_) => Value::Null,
    }
}

/// `APIError.raise_error(code, response_json)` mapped like the app's `except` clauses.
fn gemini_api_error(code: Option<i64>, details: Value) -> AiError {
    let details = match details {
        Value::Array(mut items) if items.len() == 1 => items.remove(0),
        other => other,
    };
    let Some(status_code) = code else {
        return AiError::Other("'<=' not supported between instances of 'int' and 'NoneType'".to_string());
    };
    let text = format!("{status_code} {}. {}", str_value(&gemini_status(&details)), str_value(&details));
    match status_code {
        429 => AiError::Transient(text),
        400..=499 => AiError::Fatal(text),
        500..=599 => AiError::Transient(text),
        _ => AiError::Other(text),
    }
}

/// `raise_for_response` for a non-200 answer.
fn gemini_status_error(status: u16, reason: &str, body: &[u8]) -> AiError {
    let details = match serde_json::from_slice::<Value>(body) {
        Ok(v) => v,
        Err(_) => json!({"message": String::from_utf8_lossy(body), "status": reason}),
    };
    gemini_api_error(Some(i64::from(status)), details)
}

fn gemini_transport_error(e: &reqwest::Error) -> AiError {
    // httpx.TimeoutException is transient; any other httpx error (refused, reset) is not mapped.
    if e.is_timeout() { AiError::Transient("timed out".to_string()) } else { AiError::Other(e.to_string()) }
}

async fn gemini_send(
    settings: &Settings,
    model: &str,
    method: &str,
    body: &Value,
    timeouts: Timeouts,
) -> Result<reqwest::Response, AiError> {
    let key = gemini_key(settings)?;
    let url = gemini_url(settings, model, method)?;
    let response = client_for(timeouts)
        .post(url)
        .header("content-type", "application/json")
        .header("x-goog-api-key", key)
        .header("x-server-timeout", timeouts.read.as_secs().to_string())
        .body(dumps_py(body))
        .send()
        .await
        .map_err(|e| gemini_transport_error(&e))?;
    let status = response.status();
    if status.as_u16() == 200 {
        return Ok(response);
    }
    let reason = status.canonical_reason().unwrap_or("").to_string();
    let bytes = response.bytes().await.map_err(|e| gemini_transport_error(&e))?;
    Err(gemini_status_error(status.as_u16(), &reason, &bytes))
}

/// `client.models.generate_content(model, contents, config)` with a ready request body (keys in the SDK's
/// order); the response JSON.
pub async fn gemini_generate(
    settings: &Settings,
    model: &str,
    body: &Value,
    timeouts: Timeouts,
) -> Result<Value, AiError> {
    let response = gemini_send(settings, model, "generateContent", body, timeouts).await?;
    let bytes = response.bytes().await.map_err(|e| gemini_transport_error(&e))?;
    // genai reads an EMPTY 200 body as an empty response (`{}`: no candidates, `.text` is None), not as bad JSON
    // (found by rust/tools/plans_proof.py, scenario `shape-empty-body`).
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    parse_json_body(&bytes)
}

/// `json.loads` of a response body: the value, or the `JSONDecodeError` text Python prints
/// (`Expecting value: line 1 column 1 (char 0)`).
fn parse_json_body(bytes: &[u8]) -> Result<Value, AiError> {
    serde_json::from_slice(bytes).map_err(|_| {
        let text = String::from_utf8_lossy(bytes);
        let message = match crate::routes::pyval::parse(&text) {
            Err(crate::routes::pyval::ParseFail::Json(e)) => {
                let before: Vec<char> = text.chars().take(e.pos).collect();
                let line = before.iter().filter(|c| **c == '\n').count() + 1;
                let col = match before.iter().rposition(|c| *c == '\n') {
                    Some(nl) => e.pos - nl,
                    None => e.pos + 1,
                };
                format!("{}: line {line} column {col} (char {})", e.msg, e.pos)
            }
            _ => "invalid JSON".to_string(),
        };
        AiError::Other(message)
    })
}

/// The request body of `_call_gemini`.
pub fn gemini_text_body(user_prompt: &str, system: &str) -> Value {
    json!({
        "contents": [{"parts": [{"text": user_prompt}], "role": "user"}],
        "systemInstruction": {"parts": [{"text": system}], "role": "user"},
        "generationConfig": {},
    })
}

/// `GenerateContentResponse.text`: the first candidate's non-thought text parts, `None` when there are none.
pub fn gemini_response_text(response: &Value) -> Option<String> {
    let parts = response.pointer("/candidates/0/content/parts")?.as_array()?;
    let mut text = String::new();
    let mut any = false;
    for part in parts {
        if let Some(t) = part.get("text").and_then(Value::as_str) {
            if part.get("thought").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            any = true;
            text.push_str(t);
        }
    }
    any.then_some(text)
}

/// `_call_gemini(context, trigger_type, model, system_prompt)`: `(content, summary, category)`.
pub async fn call_gemini(
    settings: &Settings,
    context: &str,
    trigger_type: &str,
    model: &str,
    system_prompt: Option<&str>,
) -> Result<(String, String, String), AiError> {
    let body = gemini_text_body(&build_user_prompt(trigger_type, context), &system_text(system_prompt));
    let response = gemini_generate(settings, model, &body, GEMINI_TIMEOUTS).await?;
    let Some(content) = gemini_response_text(&response) else {
        return Err(AiError::Other("'NoneType' object has no attribute 'split'".to_string()));
    };
    let (summary, category) = extract_summary_and_category(&content, trigger_type);
    Ok((content, summary, category))
}

// ---- Gemini streaming (`generate_content_stream`)

/// genai's `_RawJsonLineBuffer`: lines that are not `data: ` lines (an error body printed line by line)
/// accumulate until their braces balance outside strings.
#[derive(Default)]
struct RawJsonLines {
    lines: Vec<String>,
    depth: i64,
    in_string: bool,
    escaped: bool,
}

impl RawJsonLines {
    fn add(&mut self, line: &str) -> Option<String> {
        for c in line.chars() {
            if self.in_string {
                if self.escaped {
                    self.escaped = false;
                } else if c == '\\' {
                    self.escaped = true;
                } else if c == '"' {
                    self.in_string = false;
                }
            } else if c == '"' {
                self.in_string = true;
            } else if c == '{' {
                self.depth += 1;
            } else if c == '}' {
                self.depth -= 1;
            }
        }
        self.lines.push(line.to_string());
        if self.depth == 0 { Some(self.flush()) } else { None }
    }

    fn flush(&mut self) -> String {
        let chunk = self.lines.concat();
        *self = Self::default();
        chunk
    }
}

/// A function call part of a streamed chunk.
#[derive(Clone, Debug, PartialEq)]
pub struct FunctionCall {
    pub name: Option<String>,
    pub args: Option<Value>,
}

/// One streamed chunk, reduced to what the chat flow reads.
#[derive(Debug, PartialEq)]
pub struct GeminiChunk {
    /// `chunk.text` (None when the first candidate has no text part).
    pub text: Option<String>,
    /// Function calls of every candidate, in order.
    pub function_calls: Vec<FunctionCall>,
}

pub struct GeminiStream {
    response: reqwest::Response,
    lines: Lines,
    data: Vec<String>,
    raw: RawJsonLines,
    ready: VecDeque<String>,
    finished: bool,
}

/// `generate_content_stream(model, contents, config)`: opens the stream (a non-200 answer fails here).
pub async fn gemini_stream(settings: &Settings, model: &str, body: &Value) -> Result<GeminiStream, AiError> {
    let response = gemini_send(settings, model, "streamGenerateContent", body, GEMINI_TIMEOUTS).await?;
    Ok(GeminiStream {
        response,
        lines: Lines::default(),
        data: Vec::new(),
        raw: RawJsonLines::default(),
        ready: VecDeque::new(),
        finished: false,
    })
}

impl GeminiStream {
    pub async fn next_chunk(&mut self) -> Result<Option<GeminiChunk>, AiError> {
        loop {
            if let Some(text) = self.ready.pop_front() {
                return Ok(Some(parse_gemini_chunk(&text)?));
            }
            if self.finished {
                return Ok(None);
            }
            match self.response.chunk().await {
                Ok(Some(bytes)) => {
                    for line in self.lines.push(&bytes) {
                        self.line(line);
                    }
                }
                Ok(None) => {
                    if let Some(line) = self.lines.finish() {
                        self.line(line);
                    }
                    self.finished = true;
                    if !self.raw.lines.is_empty() {
                        let rest = self.raw.flush();
                        if !rest.is_empty() {
                            self.ready.push_back(rest);
                        }
                    }
                    if !self.data.is_empty() {
                        self.ready.push_back(std::mem::take(&mut self.data).join("\n"));
                    }
                }
                Err(e) => return Err(gemini_transport_error(&e)),
            }
        }
    }

    /// `_iter_response_stream`'s per-line step.
    fn line(&mut self, line: String) {
        if line.is_empty() {
            if !self.data.is_empty() {
                self.ready.push_back(std::mem::take(&mut self.data).join("\n"));
            }
        } else if let Some(rest) = line.strip_prefix("data: ") {
            self.data.push(rest.to_string());
        } else if let Some(chunk) = self.raw.add(&line) {
            self.ready.push_back(chunk);
        }
    }
}

/// `request_streamed`'s per-chunk work plus the response model's `text` / function-call accessors.
fn parse_gemini_chunk(text: &str) -> Result<GeminiChunk, AiError> {
    let value: Value = serde_json::from_str(text)
        .map_err(|_| AiError::Other(format!("Failed to parse response as JSON. Raw response: {text}")))?;
    // `json.dumps(chunk).startswith('{"error":')`: an error object in the stream.
    if value.as_object().and_then(|m| m.keys().next()).is_some_and(|k| k == "error") {
        let code = match value.pointer("/error/code") {
            Some(Value::Number(n)) => n.as_i64(),
            _ => None,
        };
        return Err(gemini_api_error(code, value));
    }
    let mut function_calls = Vec::new();
    for candidate in value.get("candidates").and_then(Value::as_array).into_iter().flatten() {
        for part in candidate.pointer("/content/parts").and_then(Value::as_array).into_iter().flatten() {
            if let Some(fc) = part.get("functionCall").filter(|v| !v.is_null()) {
                function_calls.push(FunctionCall {
                    name: fc.get("name").and_then(Value::as_str).map(str::to_string),
                    args: fc.get("args").filter(|a| !a.is_null()).cloned(),
                });
            }
        }
    }
    Ok(GeminiChunk { text: gemini_response_text(&value), function_calls })
}

#[cfg(test)]
mod tests;
