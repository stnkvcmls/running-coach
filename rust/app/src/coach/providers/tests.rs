use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

fn settings(base: &str) -> Settings {
    let mut s = Settings::from_env();
    s.anthropic_api_key = "test-key".to_string();
    s.gemini_api_key = "test-key".to_string();
    s.anthropic_base_url = base.to_string();
    s.gemini_base_url = base.to_string();
    s
}

fn http(status: u16, headers: &[(&str, &str)], body: &str) -> String {
    let mut out = format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n", body.len());
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    out.push_str(body);
    out
}

const OK_MESSAGE: &str = r#"{"id":"m","type":"message","role":"assistant","content":[{"type":"text","text":"hi\n**Summary:** s"}]}"#;

/// A scripted HTTP server: answers the n-th connection with the n-th response (the last one repeats); `None`
/// reads the request and then says nothing (for timeouts). Returns the base URL and the raw requests seen.
async fn mock(responses: Vec<Option<String>>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        let mut n = 0;
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let reply = responses.get(n).or(responses.last()).cloned().flatten();
            n += 1;
            let log = log.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let Ok(read) = sock.read(&mut chunk).await else { return };
                    if read == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..read]);
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let want = head
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                            .unwrap_or(0);
                        if body.len() >= want {
                            log.lock().expect("log").push(text.clone());
                            break;
                        }
                    }
                }
                match reply {
                    Some(r) => {
                        let _ = sock.write_all(r.as_bytes()).await;
                        let _ = sock.shutdown().await;
                    }
                    None => tokio::time::sleep(Duration::from_secs(30)).await,
                }
            });
        }
    });
    (base, seen)
}

fn record_sleeps() {
    SLEEPS.with(|log| *log.borrow_mut() = Some(Vec::new()));
}

fn sleeps() -> Vec<f64> {
    SLEEPS.with(|log| log.borrow_mut().take().unwrap_or_default())
}

#[test]
fn ai_config_falls_back_like_python() {
    let mut s = Settings::from_env();
    s.ai_model = "claude-sonnet-4-6".to_string();
    s.available_models = match json!({"claude": ["claude-sonnet-4-6", "claude-haiku"], "gemini": ["g-1", "g-2"]}) {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let row = |v: &str| Some(Some(v.to_string()));
    let cfg = |p, m| resolve_ai_config(&s, p, m);
    assert_eq!(cfg(None, None), ("claude".into(), "claude-sonnet-4-6".into()));
    assert_eq!(cfg(row("gemini"), None), ("gemini".into(), "g-1".into()));
    assert_eq!(cfg(row("gemini"), row("g-2")), ("gemini".into(), "g-2".into()));
    assert_eq!(cfg(row("gemini"), row("claude-haiku")), ("gemini".into(), "g-1".into()));
    assert_eq!(cfg(row("openai"), row("g-2")), ("claude".into(), "claude-sonnet-4-6".into()));
    assert_eq!(cfg(Some(None), row("claude-haiku")), ("claude".into(), "claude-haiku".into()));
    assert_eq!(cfg(row("claude"), row("")), ("claude".into(), "claude-sonnet-4-6".into()));
    s.available_models = Map::new();
    assert_eq!(resolve_ai_config(&s, row("claude"), row("x")), ("claude".into(), "claude-sonnet-4-6".into()));
}

#[tokio::test]
async fn ai_config_reads_sync_status() {
    let pool = sqlx::sqlite::SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.expect("pool");
    sqlx::query("CREATE TABLE sync_status (id INTEGER PRIMARY KEY, user_id INTEGER, key TEXT, value TEXT)")
        .execute(&pool)
        .await
        .expect("table");
    sqlx::query("INSERT INTO sync_status (user_id, key, value) VALUES (1,'ai_provider','gemini'),(1,'ai_model','gemini-2.5-flash'),(2,'ai_provider','claude')")
        .execute(&pool)
        .await
        .expect("rows");
    let s = Settings::from_env();
    assert_eq!(get_ai_config(&pool, &s, 1).await.expect("cfg"), ("gemini".to_string(), "gemini-2.5-flash".to_string()));
    assert_eq!(get_ai_config(&pool, &s, 2).await.expect("cfg").0, "claude");
    assert_eq!(get_ai_config(&pool, &s, 3).await.expect("cfg").0, "claude");
}

#[test]
fn summary_and_category() {
    let (s, c) = extract_summary_and_category("Intro line\n  **Summary:**  the point \nmore", "activity");
    assert_eq!((s.as_str(), c.as_str()), ("the point", "workout_analysis"));
    let (s, c) = extract_summary_and_category(&format!("{}\nx", "é".repeat(250)), "other");
    assert_eq!(s.chars().count(), 200);
    assert_eq!(c, "recommendation");
    let (s, _) = extract_summary_and_category("**Summary:**\nfallback?", "briefing");
    assert_eq!(s, "**Summary:**");
    assert_eq!(build_user_prompt("briefing", "C"), "Write today's pre-workout briefing based on this data:\n\nC");
    assert_eq!(build_user_prompt("weekly_review", "C"), "Analyze this weekly_review data and provide coaching insights:\n\nC");
}

#[test]
fn retry_timing_follows_the_sdk() {
    let mut h = HeaderMap::new();
    assert!((0.375..=0.5).contains(&retry_delay(0, None)));
    assert!((0.75..=1.0).contains(&retry_delay(1, None)));
    assert!((6.0..=8.0).contains(&retry_delay(5, None)));
    h.insert("retry-after", "7".parse().expect("hv"));
    assert_eq!(retry_delay(0, Some(&h)), 7.0);
    h.insert("retry-after-ms", "1500".parse().expect("hv"));
    assert_eq!(retry_delay(0, Some(&h)), 1.5);
    h.insert("retry-after-ms", "0".parse().expect("hv"));
    assert!(retry_delay(0, Some(&h)) <= 0.5, "0 ms is out of range and does not fall back to retry-after");
    h.remove("retry-after-ms");
    h.insert("retry-after", "61".parse().expect("hv"));
    assert!(retry_delay(0, Some(&h)) <= 0.5);
    h.insert("x-should-retry", "false".parse().expect("hv"));
    assert!(!should_retry(500, &h));
    h.insert("x-should-retry", "true".parse().expect("hv"));
    assert!(should_retry(400, &h));
    h.remove("x-should-retry");
    for (code, want) in [(408, true), (409, true), (429, true), (500, true), (529, true), (400, false), (404, false)] {
        assert_eq!(should_retry(code, &h), want, "{code}");
    }
}

#[test]
fn claude_statuses_map_like_the_app() {
    let body = br#"{"type":"error","error":{"type":"api_error","message":"boom"}}"#;
    let msg = "Error code: 500 - {'type': 'error', 'error': {'type': 'api_error', 'message': 'boom'}}";
    assert_eq!(claude_status_error(500, body), AiError::Transient(msg.to_string()));
    assert!(matches!(claude_status_error(429, body), AiError::Transient(_)));
    assert!(matches!(claude_status_error(503, body), AiError::Transient(_)));
    for fatal in [400, 401, 403, 404] {
        assert!(matches!(claude_status_error(fatal, body), AiError::Fatal(_)), "{fatal}");
    }
    for other in [409, 413, 422, 529, 402, 418] {
        assert!(matches!(claude_status_error(other, body), AiError::Other(_)), "{other}");
    }
    assert_eq!(claude_status_error(400, b"  plain text \n"), AiError::Fatal("plain text".to_string()));
    assert_eq!(claude_status_error(400, b""), AiError::Fatal("Error code: 400".to_string()));
    assert_eq!(claude_status_error(400, b"\"just a string\""), AiError::Fatal("Error code: 400 - just a string".to_string()));
}

#[test]
fn gemini_errors_print_like_genai() {
    let body = br#"{"error":{"code":429,"message":"slow down","status":"RESOURCE_EXHAUSTED"}}"#;
    assert_eq!(
        gemini_status_error(429, "Too Many Requests", body),
        AiError::Transient("429 RESOURCE_EXHAUSTED. {'error': {'code': 429, 'message': 'slow down', 'status': 'RESOURCE_EXHAUSTED'}}".to_string())
    );
    assert!(matches!(gemini_status_error(400, "Bad Request", body), AiError::Fatal(_)));
    assert!(matches!(gemini_status_error(503, "Service Unavailable", body), AiError::Transient(_)));
    assert!(matches!(gemini_status_error(204, "No Content", b""), AiError::Other(_)));
    assert_eq!(
        gemini_status_error(500, "Internal Server Error", b"oops"),
        AiError::Transient("500 Internal Server Error. {'message': 'oops', 'status': 'Internal Server Error'}".to_string())
    );
    assert_eq!(
        gemini_status_error(404, "Not Found", br#"[{"status":"NOT_FOUND"}]"#),
        AiError::Fatal("404 NOT_FOUND. {'status': 'NOT_FOUND'}".to_string())
    );
    assert_eq!(gemini_status_error(400, "Bad", br#"{"error":"x"}"#), AiError::Fatal("400 None. {'error': 'x'}".to_string()));
}

#[test]
fn request_bodies_match_the_sdks_byte_for_byte() {
    // Captured from the original's SDKs against rust/tools/ai_stub.py (rust/tools/provider_proof.py rechecks them).
    let gemini = gemini_text_body("Analyze this activity data and provide coaching insights:\n\nctx é 😀", "SYS \"q\"");
    assert_eq!(
        dumps_py(&gemini),
        "{\"contents\": [{\"parts\": [{\"text\": \"Analyze this activity data and provide coaching insights:\\n\\nctx \\u00e9 \\ud83d\\ude00\"}], \"role\": \"user\"}], \"systemInstruction\": {\"parts\": [{\"text\": \"SYS \\\"q\\\"\"}], \"role\": \"user\"}, \"generationConfig\": {}}"
    );
    let claude = json!({"max_tokens": 1024, "messages": [{"role": "user", "content": "é\n"}], "model": "m", "system": "S"});
    assert_eq!(dumps(&claude), "{\"max_tokens\":1024,\"messages\":[{\"role\":\"user\",\"content\":\"é\\n\"}],\"model\":\"m\",\"system\":\"S\"}");
}

#[test]
fn gemini_urls() {
    let mut s = settings("http://h:1/");
    assert_eq!(gemini_url(&s, "gemini-2.5-flash", "generateContent").as_deref(), Ok("http://h:1/v1beta/models/gemini-2.5-flash:generateContent"));
    assert_eq!(
        gemini_url(&s, "models/x", "streamGenerateContent").as_deref(),
        Ok("http://h:1/v1beta/models/x:streamGenerateContent?alt=sse")
    );
    assert!(gemini_url(&s, "a..b", "generateContent").is_err());
    assert!(gemini_url(&s, "", "generateContent").is_err());
    s.gemini_api_key.clear();
}

#[test]
fn gemini_text_skips_thoughts() {
    let r = json!({"candidates": [{"content": {"parts": [{"text": "plan", "thought": true}, {"text": "a"}, {"functionCall": {"name": "x"}}, {"text": "b"}]}}]});
    assert_eq!(gemini_response_text(&r).as_deref(), Some("ab"));
    assert_eq!(gemini_response_text(&json!({"candidates": [{"content": {"parts": [{"functionCall": {"name": "x"}}]}}]})), None);
    assert_eq!(gemini_response_text(&json!({"candidates": [{"finishReason": "SAFETY"}]})), None);
    assert_eq!(gemini_response_text(&json!({"candidates": [{"content": {"parts": [{"text": ""}]}}]})).as_deref(), Some(""));
}

#[test]
fn sse_lines_split_on_cr_lf_crlf() {
    let mut lines = Lines::default();
    let mut got = lines.push(b"a\r");
    got.extend(lines.push(b"\nb\rc\n\n"));
    got.extend(lines.push(b"tail"));
    got.extend(lines.finish());
    assert_eq!(got, ["a", "b", "c", "", "tail"]);
}

#[test]
fn sse_decoder_assembles_events() {
    let mut d = SseDecoder::default();
    let mut out = Vec::new();
    for line in ["event: message_start", "data: {\"a\":", "data: 1}", "", ": comment", "", "data:x", "", "retry: 5", ""] {
        out.extend(d.line(line));
    }
    assert_eq!(out.len(), 3);
    assert_eq!(out[0], Sse { event: Some("message_start".into()), data: "{\"a\":\n1}".into() });
    assert_eq!(out[1], Sse { event: None, data: "x".into() });
    assert_eq!(out[2], Sse { event: None, data: String::new() });
}

#[test]
fn gemini_raw_lines_balance_braces() {
    let mut raw = RawJsonLines::default();
    assert_eq!(raw.add("{"), None);
    assert_eq!(raw.add("  \"error\": {\"msg\": \"}\"}"), None);
    assert_eq!(raw.add("}").as_deref(), Some("{  \"error\": {\"msg\": \"}\"}}"));
}

#[test]
fn blocks_keep_the_sdk_field_order() {
    let text = construct_block(&json!({"type": "text", "text": ""}));
    assert_eq!(dumps(&text), r#"{"citations":null,"text":"","type":"text"}"#);
    let tool = construct_block(&json!({"type": "tool_use", "id": "t1", "name": "n", "input": {}}));
    assert_eq!(dumps(&tool), r#"{"id":"t1","caller":null,"input":{},"name":"n","type":"tool_use"}"#);
    let with_caller = construct_block(&json!({"type": "tool_use", "id": "t1", "name": "n", "input": {}, "caller": {"type": "direct"}, "extra": 1}));
    assert_eq!(dumps(&with_caller), r#"{"id":"t1","caller":{"type":"direct"},"input":{},"name":"n","type":"tool_use","extra":1}"#);
}

fn stream_with(events: &[Value]) -> Result<Vec<Value>, AiError> {
    // `accumulate` needs a response only for IO; feed events through a stream built on a throwaway response.
    let mut snapshot: Option<Value> = None;
    let mut bufs: HashMap<usize, String> = HashMap::new();
    for e in events {
        accumulate_into(&mut snapshot, &mut bufs, e)?;
    }
    Ok(snapshot.and_then(|s| s.get("content").and_then(Value::as_array).cloned()).unwrap_or_default())
}

#[test]
fn accumulation_builds_the_final_message() {
    let content = stream_with(&[
        json!({"type": "message_start", "message": {"id": "m", "content": [], "role": "assistant"}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Hel"}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "lo"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "t", "name": "mark_setback", "input": {}}}),
        json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "{\"tag\": \"kn"}}),
        json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "ee\", \"note\": \"é\"}"}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}}),
    ])
    .expect("accumulates");
    assert_eq!(dumps(&Value::Array(content)), r#"[{"citations":null,"text":"Hello","type":"text"},{"id":"t","caller":null,"input":{"tag":"knee","note":"é"},"name":"mark_setback","type":"tool_use"}]"#);
    assert_eq!(
        stream_with(&[json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})]),
        Err(AiError::Other("Unexpected event order, got content_block_start before \"message_start\"".to_string()))
    );
    assert_eq!(
        stream_with(&[json!({"type": "message_start", "message": {"content": []}}), json!({"type": "content_block_delta", "index": 3, "delta": {"type": "text_delta", "text": "x"}})]),
        Err(AiError::Other("list index out of range".to_string()))
    );
}

#[tokio::test]
async fn claude_retries_like_the_sdk_then_the_app() {
    record_sleeps();
    let busy = http(429, &[("retry-after", "3")], r#"{"type":"error","error":{"type":"rate_limit_error","message":"slow"}}"#);
    let ok = http(200, &[], OK_MESSAGE);
    let (base, seen) = mock(vec![Some(busy.clone()), Some(busy), Some(ok)]).await;
    let got = call_claude(&settings(&base), "ctx", "activity", "m", Some("SYS")).await;
    assert_eq!(got, Ok(("hi\n**Summary:** s".to_string(), "s".to_string(), "workout_analysis".to_string())));
    assert_eq!(seen.lock().expect("seen").len(), 3, "two SDK retries, then the answer");
    assert_eq!(sleeps(), [3.0, 3.0]);
    let request = seen.lock().expect("seen")[0].clone();
    assert!(request.starts_with("POST /v1/messages HTTP/1.1"));
    assert!(request.to_ascii_lowercase().contains("x-api-key: test-key"));
    assert!(request.to_ascii_lowercase().contains("anthropic-version: 2023-06-01"));
    assert!(request.ends_with(r#"{"max_tokens":1024,"messages":[{"role":"user","content":"Analyze this activity data and provide coaching insights:\n\nctx"}],"model":"m","system":"SYS"}"#));
}

#[tokio::test]
async fn call_ai_retries_transient_errors_three_times() {
    record_sleeps();
    let boom = http(500, &[], r#"{"type":"error","error":{"type":"api_error","message":"boom"}}"#);
    let (base, seen) = mock(vec![Some(boom)]).await;
    let got = call_ai_with(&settings(&base), "claude", "m", "ctx", "activity", Some("SYS")).await;
    assert!(matches!(got, Err(AiError::Transient(ref m)) if m.starts_with("Error code: 500 - {")), "{got:?}");
    // 3 app attempts x (1 + 2 SDK retries) requests; SDK waits 0.5/1.0 (jittered), the app waits 1 s and 2 s.
    assert_eq!(seen.lock().expect("seen").len(), 9);
    let waits = sleeps();
    assert_eq!(waits.len(), 8);
    assert_eq!([waits[2], waits[5]], [1.0, 2.0]);
}

#[tokio::test]
async fn fatal_and_other_errors_are_not_retried() {
    record_sleeps();
    let (base, seen) = mock(vec![Some(http(401, &[], r#"{"type":"error","error":{"type":"authentication_error","message":"bad key"}}"#))]).await;
    let got = call_ai_with(&settings(&base), "claude", "m", "c", "activity", Some("S")).await;
    assert!(matches!(got, Err(AiError::Fatal(_))));
    assert_eq!(seen.lock().expect("seen").len(), 1);
    assert!(sleeps().is_empty());
    record_sleeps();
    let (base, seen) = mock(vec![Some(http(529, &[], r#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#))]).await;
    let got = call_ai_with(&settings(&base), "claude", "m", "c", "activity", Some("S")).await;
    assert!(matches!(got, Err(AiError::Other(_))), "529 is not an InternalServerError: {got:?}");
    assert_eq!(seen.lock().expect("seen").len(), 3, "the SDK still retries it");
    assert_eq!(sleeps().len(), 2);
}

#[tokio::test]
async fn missing_keys_fail_like_the_sdks() {
    let mut s = settings("http://127.0.0.1:1");
    s.anthropic_api_key.clear();
    assert_eq!(call_claude(&s, "c", "activity", "m", Some("S")).await, Err(AiError::Other(NO_KEY.to_string())));
    s.gemini_api_key.clear();
    // The SDK falls back to GOOGLE_API_KEY / GEMINI_API_KEY from the environment.
    if env_nonempty(&["GOOGLE_API_KEY", "GEMINI_API_KEY"]).is_none() {
        assert_eq!(call_gemini(&s, "c", "activity", "m", Some("S")).await, Err(AiError::Other(GEMINI_NO_KEY.to_string())));
    }
}

#[tokio::test]
async fn connection_failures_are_transient_for_claude_only() {
    record_sleeps();
    let free = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", free.local_addr().expect("addr"));
    drop(free);
    let s = settings(&base);
    assert_eq!(call_claude(&s, "c", "activity", "m", Some("S")).await, Err(AiError::Transient("Connection error.".to_string())));
    assert_eq!(sleeps().len(), 2);
    // httpx.ConnectError is not a TimeoutException: the Gemini code does not catch it.
    assert!(matches!(call_gemini(&s, "c", "activity", "m", Some("S")).await, Err(AiError::Other(_))));
}

#[tokio::test]
async fn claude_read_timeouts_retry_then_map_to_transient() {
    record_sleeps();
    let (base, seen) = mock(vec![None]).await;
    let short = Timeouts { connect: Duration::from_secs(1), read: Duration::from_millis(150) };
    let got = claude_create_with(&settings(&base), &json!({"max_tokens": 1, "messages": [], "model": "m"}), short).await;
    assert_eq!(got, Err(AiError::Transient(TIMEOUT_MESSAGE.to_string())));
    assert_eq!(seen.lock().expect("seen").len(), 3);
    assert_eq!(sleeps().len(), 2);
}

#[tokio::test]
async fn gemini_has_no_sdk_retries() {
    record_sleeps();
    let busy = http(429, &[], r#"{"error":{"code":429,"message":"slow","status":"RESOURCE_EXHAUSTED"}}"#);
    let (base, seen) = mock(vec![Some(busy)]).await;
    let got = call_gemini(&settings(&base), "c", "activity", "gemini-2.5-flash", Some("S")).await;
    assert!(matches!(got, Err(AiError::Transient(ref m)) if m.starts_with("429 RESOURCE_EXHAUSTED. {")), "{got:?}");
    assert_eq!(seen.lock().expect("seen").len(), 1);
    let request = seen.lock().expect("seen")[0].to_ascii_lowercase();
    assert!(request.starts_with("post /v1beta/models/gemini-2.5-flash:generatecontent http/1.1"));
    assert!(request.contains("x-goog-api-key: test-key") && request.contains("x-server-timeout: 120"));
    assert!(sleeps().is_empty());
}

#[tokio::test]
async fn gemini_answers_and_empty_answers() {
    let body = r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"x\n**Summary:** sum"}]},"finishReason":"STOP"}]}"#;
    let (base, _) = mock(vec![Some(http(200, &[], body))]).await;
    assert_eq!(
        call_gemini(&settings(&base), "c", "briefing", "m", Some("S")).await,
        Ok(("x\n**Summary:** sum".to_string(), "sum".to_string(), "briefing".to_string()))
    );
    let (base, _) = mock(vec![Some(http(200, &[], r#"{"candidates":[{"finishReason":"SAFETY"}]}"#))]).await;
    assert_eq!(
        call_gemini(&settings(&base), "c", "briefing", "m", Some("S")).await,
        Err(AiError::Other("'NoneType' object has no attribute 'split'".to_string()))
    );
}

#[tokio::test]
async fn claude_empty_or_non_text_content_is_an_attribute_error() {
    let (base, _) = mock(vec![Some(http(200, &[], r#"{"content":[]}"#))]).await;
    assert_eq!(call_claude(&settings(&base), "c", "a", "m", None).await, Err(AiError::Other("list index out of range".to_string())));
    let (base, _) = mock(vec![Some(http(200, &[], r#"{"content":[{"type":"tool_use","id":"x","name":"n","input":{}}]}"#))]).await;
    assert_eq!(
        call_claude(&settings(&base), "c", "a", "m", None).await,
        Err(AiError::Other("'ToolUseBlock' object has no attribute 'text'".to_string()))
    );
}

#[tokio::test]
async fn streaming_open_maps_status_errors() {
    record_sleeps();
    let (base, seen) = mock(vec![Some(http(400, &[], r#"{"type":"error","error":{"type":"invalid_request_error","message":"no"}}"#))]).await;
    let got = claude_stream(&settings(&base), &json!({"stream": true})).await;
    assert!(matches!(got, Err(AiError::Fatal(_))));
    assert_eq!(seen.lock().expect("seen").len(), 1);
    let (base, _) = mock(vec![Some(http(500, &[], "{}"))]).await;
    let got = gemini_stream(&settings(&base), "m", &json!({})).await;
    assert!(matches!(got, Err(AiError::Transient(_))));
}

#[tokio::test]
async fn claude_stream_yields_tokens_and_errors() {
    let sse = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"content\":[]}}\n\n\
               event: ping\ndata: {\"type\":\"ping\"}\n\n\
               event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
               event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n\
               event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
    let (base, _) = mock(vec![Some(http(200, &[("content-type", "text/event-stream")], sse))]).await;
    let mut stream = claude_stream(&settings(&base), &json!({"stream": true})).await.expect("open");
    assert_eq!(stream.next_token().await, Ok(Some("Hi".to_string())));
    assert_eq!(
        stream.next_token().await,
        Err(AiError::Other("{'type': 'error', 'error': {'type': 'overloaded_error', 'message': 'Overloaded'}}".to_string()))
    );
}

#[tokio::test]
async fn gemini_stream_yields_chunks_and_calls() {
    let sse = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hel\"}]}}]}\r\n\r\n\
               data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"explain_workout\",\"args\":{\"date\":\"2026-06-24\"}}}]}}]}\r\n\r\n";
    let (base, _) = mock(vec![Some(http(200, &[("content-type", "text/event-stream")], sse))]).await;
    let mut stream = gemini_stream(&settings(&base), "m", &json!({})).await.expect("open");
    let first = stream.next_chunk().await.expect("chunk").expect("some");
    assert_eq!(first.text.as_deref(), Some("Hel"));
    let second = stream.next_chunk().await.expect("chunk").expect("some");
    assert_eq!(second.text, None);
    assert_eq!(second.function_calls, [FunctionCall { name: Some("explain_workout".into()), args: Some(json!({"date": "2026-06-24"})) }]);
    assert_eq!(stream.next_chunk().await, Ok(None));
    let (base, _) = mock(vec![Some(http(200, &[], "data: {\"error\":{\"code\":429,\"message\":\"m\",\"status\":\"RESOURCE_EXHAUSTED\"}}\n\n"))]).await;
    let mut stream = gemini_stream(&settings(&base), "m", &json!({})).await.expect("open");
    assert!(matches!(stream.next_chunk().await, Err(AiError::Transient(_))));
}
