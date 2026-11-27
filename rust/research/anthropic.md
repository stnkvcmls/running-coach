# Anthropic SDK Usage & Raw HTTPS Mapping for Rust Port

Primary sources used in this document:
- Application source in `app/` (`app/coach/providers.py`, `app/ai_coach.py`, `app/coach/chat.py`, `app/coach/plans.py`, `app/workout_translator.py`, `app/coach/jobs.py`, `app/config.py`, `app/routers/chat.py`, `requirements.txt`).
- Vendored Python SDK `anthropic==0.111.0` (`requirements.txt:8`, `.venv/Lib/site-packages/anthropic/_version.py:4`) in `.venv/Lib/site-packages/anthropic/`.
- Anthropic Messages API Reference: <https://platform.claude.com/docs/en/api/messages>, <https://platform.claude.com/docs/en/api/messages-streaming>, <https://platform.claude.com/docs/en/api/errors>, <https://platform.claude.com/docs/en/api/rate-limits>, <https://platform.claude.com/docs/en/api/client-sdks> (`docs.anthropic.com` redirects to `platform.claude.com`).
- Rust crate documentation index: <https://docs.rs>.

---

## 1. Exact Anthropic SDK Features Used by the App

### 1.1 File-by-File Inventory of Inspected Modules

| File | Anthropic SDK Usage Summary |
|---|---|
| `app/coach/providers.py` | Instantiates `anthropic.Anthropic` and calls non-streaming `client.messages.create(...)` in `_call_claude` (`app/coach/providers.py:13,84-113`); wraps `_call_claude` in app-level 3-attempt retry loop `_call_ai` (`app/coach/providers.py:36-37,168-196`). |
| `app/ai_coach.py` | Legacy re-export and test-monkeypatch shim (`app/ai_coach.py:1-15,34-82`). Imports `anthropic` (`app/ai_coach.py:14`) and re-exports `_call_claude`, `_stream_claude`, `generate_training_plan`, `_PLAN_MAX_TOKENS`, `_PLAN_SYSTEM_PROMPT`, `_PLAN_TOOL_SCHEMA`, `AITransientError`, `AIFatalError`. Makes **zero** direct SDK calls itself. |
| `app/coach/chat.py` | Instantiates `anthropic.Anthropic` (`app/coach/chat.py:350`) and calls context-managed streaming `client.messages.stream(...)` (`app/coach/chat.py:326`) with 4 tool definitions (`_CHAT_TOOL_SCHEMAS`, `app/coach/chat.py:123-189`), `stream.get_final_message()` (`app/coach/chat.py:330`), single-turn `tool_use` inspection (`app/coach/chat.py:355-363`), and a second streaming follow-up call carrying `tool_result` without `tools` (`app/coach/chat.py:365-380`). |
| `app/coach/plans.py` | Instantiates `anthropic.Anthropic` (`app/coach/plans.py:824`) and calls non-streaming `client.messages.create(...)` (`app/coach/plans.py:826-833`) with `max_tokens=16000` (`_PLAN_MAX_TOKENS`, `app/coach/plans.py:57`), `tools=[_PLAN_TOOL_SCHEMA]` (`app/coach/plans.py:158-207,830`), and forced `tool_choice={"type": "tool", "name": "generate_plan"}` (`app/coach/plans.py:831`), wrapped in a 3-attempt retry loop (`app/coach/plans.py:802-873`). Also calls `_shim._call_ai(...)` for `weekly_review` (`app/coach/plans.py:923`) and `generate_briefing` (`app/coach/plans.py:1047-1049`). |
| `app/workout_translator.py` | **Zero Anthropic or LLM usage.** Purely deterministic translator converting `TrainingPlanDay` / race pacing targets into Garmin Connect workout step dicts (`translate_plan_day` at `app/workout_translator.py:209-264`, `translate_race_pacing` at `app/workout_translator.py:267-299`). |

*(Supporting callers outside the 5 target files: `app/coach/jobs.py:311,371,441` calls `_shim._call_ai(...)` for post-run activity insights, and `app/coach/jobs.py:92-135` retries failed `AIJob` rows up to `job.max_attempts == 3`; `app/routers/chat.py:90-139` consumes `chat_stream(...)` and serializes FastAPI `StreamingResponse` SSE frames.)*

### 1.2 Feature Matrix with Exact `file:line` Citations

1. **Client instantiation (`anthropic.Anthropic`)**:
   - `anthropic.Anthropic(api_key=settings.anthropic_api_key)` using synchronous `httpx`-backed client (`app/coach/providers.py:88`, `app/coach/chat.py:350`, `app/coach/plans.py:824`; `settings.anthropic_api_key: str = ""` from `ANTHROPIC_API_KEY` env var at `app/config.py:21`).
   - Created fresh per call; neither `AsyncAnthropic`, custom `base_url`, custom `timeout`, nor custom `max_retries` is passed at any call site (`app/coach/providers.py:88`, `app/coach/chat.py:350`, `app/coach/plans.py:824`).

2. **Non-streaming `client.messages.create(...)`**:
   - **Coaching insights** (`_call_claude`, `app/coach/providers.py:91-96`):
     - `model=model` (default `"claude-sonnet-4-6"`, `app/config.py:37`; allowlist `["claude-opus-4-8", "claude-opus-4-7", "claude-sonnet-4-6", "claude-haiku-4-5-20251001"]` at `app/config.py:4-7`).
     - `max_tokens=1024` (`app/coach/providers.py:93`).
     - `system=system_prompt or SYSTEM_PROMPT` (`app/coach/providers.py:94`; `SYSTEM_PROMPT` at `app/coach/context.py:31-75`, overridden by `_BRIEFING_SYSTEM_PROMPT` at `app/coach/plans.py:949-964,1048`).
     - `messages=[{"role": "user", "content": user_prompt}]` (`app/coach/providers.py:95`).
     - Reads `response.content[0].text` (`app/coach/providers.py:111`).
   - **Structured 4-week training plan** (`generate_training_plan`, `app/coach/plans.py:826-833`):
     - `model=model`, `max_tokens=_PLAN_MAX_TOKENS` (`16000`, `app/coach/plans.py:57,828`), `system=_PLAN_SYSTEM_PROMPT` (`app/coach/plans.py:60-155,829`), `tools=[_PLAN_TOOL_SCHEMA]` (`app/coach/plans.py:158-207,830`), `tool_choice={"type": "tool", "name": "generate_plan"}` (`app/coach/plans.py:831`), `messages=[{"role": "user", "content": plan_prompt}]` (`app/coach/plans.py:832`).
     - Iterates `response.content`: extracts `block.input` (already a parsed Python `dict`) from the first block with `block.type == "tool_use" and block.name == "generate_plan"`, re-serializing `raw = json.dumps(plan_data)` for DB archival (`app/coach/plans.py:849-853`); falls back to `block.text` + `_parse_plan_json(raw)` if `plan_data is None` (`app/coach/plans.py:855-859,875-876`).

3. **Streaming `client.messages.stream(...)`**:
   - Used exclusively in `_claude_stream_tokens` / `_stream_claude` (`app/coach/chat.py:318-380`):
     - Enters `with client.messages.stream(**stream_kwargs) as stream:` (`app/coach/chat.py:326`), which delegates to `Messages.stream` -> `MessageStreamManager` -> `MessageStream` (`.venv/Lib/site-packages/anthropic/resources/messages/messages.py:1049-1197`, `.venv/Lib/site-packages/anthropic/lib/streaming/_messages.py:51-196`).
     - Turn 1 passes `model=model, max_tokens=2048, system=system, tools=_CHAT_TOOL_SCHEMAS, messages=history` (`app/coach/chat.py:351-353`), where `history` is `[{"role": "user"|"assistant", "content": "<str>"}, ...]` loaded from `ChatMessage` rows (`app/routers/chat.py:81-87`, `app/coach/chat.py:467`) and `system = CHAT_SYSTEM_PROMPT + "\n\n---\n\n" + context` (`app/coach/chat.py:465`).
     - Filters raw stream events for `event.type == "content_block_delta" and event.delta.type == "text_delta"` and yields `{"type": "token", "text": event.delta.text}` (`app/coach/chat.py:327-329`).
     - Calls `final_message = stream.get_final_message()` after stream exhaustion (`app/coach/chat.py:330`).

4. **Tools / `tool_use` / `tool_choice` / `tool_result`**:
   - **Plan generation forced tool**: 1 tool (`generate_plan`) whose `input_schema` uses JSON Schema `"enum"` constraints and JSON Schema draft-2020-12 union nullable types (`{"type": ["number", "null"]}`, `{"type": ["string", "null"]}`) (`app/coach/plans.py:158-207`), forced via `tool_choice={"type": "tool", "name": "generate_plan"}` (`app/coach/plans.py:831`).
   - **Chat optional tools**: 4 tools in `_CHAT_TOOL_SCHEMAS` (`regenerate_plan`, `adjust_upcoming_week`, `mark_setback`, `explain_workout`) with `input_schema` objects (`app/coach/chat.py:123-189`); `tool_choice` is omitted (defaults to `{"type": "auto"}` per <https://platform.claude.com/docs/en/api/messages>).
   - **Chat `tool_result` round-trip**: Finds first `b.type == "tool_use"` block in `final_message.content` (`app/coach/chat.py:355-357`), dispatches `_dispatch_chat_tool(db, user_id, tool_use_block.name, tool_use_block.input)` (`app/coach/chat.py:361`), yields optional `{"type": "action", "action": action}` (`app/coach/chat.py:362-363`), then streams Turn 2 with:
     - `{"role": "assistant", "content": final_message.content}` (full list of assistant content blocks, including any preceding `text` block plus the `tool_use` block) (`app/coach/chat.py:366`).
     - `{"role": "user", "content": [{"type": "tool_result", "tool_use_id": tool_use_block.id, "content": json.dumps(result)}]}` (`app/coach/chat.py:367-376`).
     - **Omits `tools` on Turn 2** (`app/coach/chat.py:378-380`), bounding chat to at most 1 tool execution per user message.

5. **System prompts & `max_tokens`**:
   - `system` is always passed as a plain `str` (never block-array or `cache_control` objects) (`app/coach/providers.py:94`, `app/coach/chat.py:352,379,465`, `app/coach/plans.py:829`).
   - `max_tokens` values: `1024` (`app/coach/providers.py:93`), `2048` (`app/coach/chat.py:352,379`), `16000` (`app/coach/plans.py:57,828`).

6. **Extended thinking & other parameters**:
   - **Extended thinking (`thinking`) is NOT used anywhere** in the codebase (`app/coach/providers.py:91-96`, `app/coach/chat.py:351-380`, `app/coach/plans.py:826-833`).
   - `temperature`, `top_p`, `top_k`, `stop_sequences`, `metadata`, `output_config`, and `anthropic-beta` headers are **not** passed anywhere.

7. **Error classes caught & app-level retries**:
   - Identical `try/except` blocks appear in all three call sites (`app/coach/providers.py:97-110`, `app/coach/chat.py:331-344`, `app/coach/plans.py:834-847`):
     - Mapped to `AITransientError` (`app/coach/providers.py:28-29`): `anthropic.RateLimitError`, `anthropic.APITimeoutError`, `anthropic.APIConnectionError`, `anthropic.InternalServerError`.
     - Mapped to `AIFatalError` (`app/coach/providers.py:32-33`): `anthropic.AuthenticationError`, `anthropic.PermissionDeniedError`, `anthropic.BadRequestError`, `anthropic.NotFoundError`.
   - App-level retry loops (`_MAX_RETRIES = 3`, `_BACKOFF_BASE = 2`, sleeps `2**0 = 1s` then `2**1 = 2s` on `AITransientError`, re-raises `AIFatalError` immediately):
     - `_call_ai` (`app/coach/providers.py:36-37,182-196`).
     - `generate_training_plan` (`app/coach/plans.py:802-873`).
     - Chat streaming has **no** app-level retry loop; `app/routers/chat.py:99-111` catches `(AITransientError, AIFatalError)` and emits SSE `data: {"error": ...}\n\n`.

---

## 2. Mapping to Raw HTTPS Messages API (`reqwest`)

### 2.1 Endpoint & Required Request Headers

- **Method & URL**: `POST https://api.anthropic.com/v1/messages` (`.venv/Lib/site-packages/anthropic/_client.py:232`, `.venv/Lib/site-packages/anthropic/resources/messages/messages.py:1019,1222`; overridable via `ANTHROPIC_BASE_URL` env var in `.venv/Lib/site-packages/anthropic/_client.py:224-225`; official spec: <https://platform.claude.com/docs/en/api/messages>).
- **Headers**:
  - `x-api-key: <ANTHROPIC_API_KEY>` (sent as `X-Api-Key` by SDK at `.venv/Lib/site-packages/anthropic/_client.py:342`; HTTP/2 & HTTP/1.1 case-insensitive; documented as `x-api-key` at <https://platform.claude.com/docs/en/api/messages>).
  - `anthropic-version: 2023-06-01` (`.venv/Lib/site-packages/anthropic/_client.py:363`; required on every request per <https://platform.claude.com/docs/en/api/messages>).
  - `content-type: application/json` (`.venv/Lib/site-packages/anthropic/_base_client.py:718`; <https://platform.claude.com/docs/en/api/messages>).
  - `accept: application/json` (or `text/event-stream` when `"stream": true`; SDK sends `Accept: application/json` on both and switches parser on `"stream": True` at `.venv/Lib/site-packages/anthropic/_base_client.py:717`, `.venv/Lib/site-packages/anthropic/resources/messages/messages.py:1022,1225`).

### 2.2 Request JSON Body Shapes

1. **Non-streaming text generation (`_call_claude`)** (<https://platform.claude.com/docs/en/api/messages>, `.venv/Lib/site-packages/anthropic/resources/messages/messages.py:1003-1024`):
   ```json
   {
     "model": "claude-sonnet-4-6",
     "max_tokens": 1024,
     "system": "<system prompt string>",
     "messages": [
       { "role": "user", "content": "<user prompt string>" }
     ]
   }
   ```

2. **Non-streaming forced-tool plan generation (`generate_training_plan`)** (`app/coach/plans.py:158-207,826-833`, <https://platform.claude.com/docs/en/api/messages>):
   ```json
   {
     "model": "claude-sonnet-4-6",
     "max_tokens": 16000,
     "system": "<_PLAN_SYSTEM_PROMPT>",
     "tools": [
       {
         "name": "generate_plan",
         "description": "Return the 4-week running training plan as a structured object.",
         "input_schema": { "type": "object", "properties": { "...": "..." }, "required": ["phase", "overview", "weeks"] }
       }
     ],
     "tool_choice": { "type": "tool", "name": "generate_plan" },
     "messages": [
       { "role": "user", "content": "<plan_prompt>" }
     ]
   }
   ```

3. **Streaming chat Turn 1 & Turn 2 (`_stream_claude`)** (`app/coach/chat.py:351-380`, `.venv/Lib/site-packages/anthropic/lib/streaming/_messages.py:114-121`, <https://platform.claude.com/docs/en/api/messages>):
   - **Turn 1**: adds `"stream": true` and `"tools": _CHAT_TOOL_SCHEMAS` (`max_tokens: 2048`), with `messages` containing `{"role": "user"|"assistant", "content": "<string>"}` items.
   - **Turn 2 (after `tool_use`)**: `"stream": true`, `max_tokens: 2048`, `"tools"` omitted, and `messages` appended with:
     ```json
     [
       {
         "role": "assistant",
         "content": [
           { "type": "text", "text": "Let me check that workout..." },
           { "type": "tool_use", "id": "toolu_01...", "name": "explain_workout", "input": { "date": "2026-11-30" } }
         ]
       },
       {
         "role": "user",
         "content": [
           { "type": "tool_result", "tool_use_id": "toolu_01...", "content": "{\"status\": \"ok\", ...}" }
         ]
       }
     ]
     ```

### 2.3 Non-Streaming Response JSON Body Shape

Per `.venv/Lib/site-packages/anthropic/types/message.py:17-128`, `.venv/Lib/site-packages/anthropic/types/text_block.py:12-23`, `.venv/Lib/site-packages/anthropic/types/tool_use_block.py:11-29`, and <https://platform.claude.com/docs/en/api/messages>:
```json
{
  "id": "msg_01...",
  "type": "message",
  "role": "assistant",
  "model": "claude-sonnet-4-6",
  "content": [
    { "type": "text", "text": "**Summary:** Strong aerobic run.\n\n..." },
    { "type": "tool_use", "id": "toolu_01...", "name": "generate_plan", "input": { "phase": "build", "overview": "...", "weeks": [] } }
  ],
  "stop_reason": "end_turn",
  "stop_sequence": null,
  "usage": { "input_tokens": 1420, "output_tokens": 385 }
}
```
- `stop_reason` variants: `"end_turn"`, `"max_tokens"`, `"stop_sequence"`, `"tool_use"`, `"pause_turn"`, `"refusal"` (`.venv/Lib/site-packages/anthropic/types/stop_reason.py`, `.venv/Lib/site-packages/anthropic/types/message.py:33`).
- `content` block `"type"` variants in SDK: `"text"`, `"thinking"`, `"redacted_thinking"`, `"tool_use"`, `"server_tool_use"`, `"web_search_tool_result"`, etc. (`.venv/Lib/site-packages/anthropic/types/content_block.py:17-37`). Rust should deserialize `content` with `#[serde(tag = "type")]` plus an `#[serde(other)] Unknown` catch-all variant so new Anthropic block types never break deserialization.

### 2.4 SSE Streaming Events (`"stream": true`)

Response has HTTP `200 OK` and `Content-Type: text/event-stream`. Each SSE frame consists of `event: <type>\ndata: <json>\n\n` (`.venv/Lib/site-packages/anthropic/_streaming.py:97-165,244-296`, `.venv/Lib/site-packages/anthropic/lib/streaming/_messages.py:433-520`, <https://platform.claude.com/docs/en/api/messages-streaming>):

| SSE `event:` | `data:` JSON Payload Shape | Required Rust Client Action |
|---|---|---|
| `message_start` | `{"type":"message_start","message":{"id":"msg_...","type":"message","role":"assistant","content":[],"model":"...","stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":...,"output_tokens":...}}}` | Initialize message accumulator (`content = Vec::new()`). |
| `content_block_start` | `{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}` **or** `{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_...","name":"explain_workout","input":{}}}` | Create slot at `index`. Note: `tool_use.input` is always empty `{}` here (`.venv/Lib/site-packages/anthropic/lib/streaming/_messages.py:446-456`, <https://platform.claude.com/docs/en/api/messages-streaming>). |
| `ping` | `{"type":"ping"}` | Ignore keepalive frame (`.venv/Lib/site-packages/anthropic/_streaming.py:148-149`). |
| `content_block_delta` | Text: `{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}` (`.venv/Lib/site-packages/anthropic/types/text_delta.py:10-13`)<br>Tool JSON: `{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"date\":"}}` (`.venv/Lib/site-packages/anthropic/types/input_json_delta.py:10-16`) | On `text_delta`: emit token to caller AND append to text block at `index`.<br>On `input_json_delta`: append `partial_json` to raw JSON string buffer for block `index` (`.venv/Lib/site-packages/anthropic/lib/streaming/_messages.py:475-483`). (Ignore `thinking_delta` / `signature_delta` / `citations_delta` if unused.) |
| `content_block_stop` | `{"type":"content_block_stop","index":1}` | If block at `index` is `tool_use`, parse accumulated JSON buffer into `serde_json::Value` (if buffer is empty `""`, default to `{}` for zero-arg tools like `regenerate_plan`; `.venv/Lib/site-packages/anthropic/lib/streaming/_messages.py:479-483`). |
| `message_delta` | `{"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},"usage":{"output_tokens":42}}` | Record `stop_reason`. |
| `message_stop` | `{"type":"message_stop"}` | Finalize message and return accumulated `content` blocks to caller. |
| `error` | `{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}` | Raise stream error immediately (`.venv/Lib/site-packages/anthropic/_streaming.py:151-164`, <https://platform.claude.com/docs/en/api/messages-streaming>). Map `"overloaded_error"`, `"rate_limit_error"`, `"api_error"` -> `AITransientError`; others -> `AIFatalError`. |

### 2.5 Error HTTP Statuses & Body Shape

Per <https://platform.claude.com/docs/en/api/errors>, `.venv/Lib/site-packages/anthropic/_exceptions.py:65-153`, and `.venv/Lib/site-packages/anthropic/_client.py:512-549`:
```json
{
  "type": "error",
  "error": {
    "type": "rate_limit_error",
    "message": "This request would exceed your organization's rate limit..."
  },
  "request_id": "req_011CP..."
}
```
*(Also returned in response header `request-id`, `.venv/Lib/site-packages/anthropic/_exceptions.py:77`.)*

| HTTP Status | Anthropic `error.type` | Python SDK Exception | App Error Mapping |
|---|---|---|---|
| `400` | `invalid_request_error` | `BadRequestError` (`_client.py:519-520`) | `AIFatalError` (`providers.py:107,110`) |
| `401` | `authentication_error` | `AuthenticationError` (`_client.py:522-523`) | `AIFatalError` (`providers.py:105,110`) |
| `403` | `permission_error` | `PermissionDeniedError` (`_client.py:525-526`) | `AIFatalError` (`providers.py:106,110`) |
| `404` | `not_found_error` | `NotFoundError` (`_client.py:528-529`) | `AIFatalError` (`providers.py:108,110`) |
| `408` | *(timeout)* | `APIStatusError` (`_client.py:548`) | Retried by SDK (`_base_client.py:855-857`); map to `AITransientError` in Rust |
| `409` | *(conflict/lock)* | `ConflictError` (`_client.py:531-532`) | Retried by SDK (`_base_client.py:860-862`); uncaught after exhaustion in Python |
| `413` | `request_too_large` | `RequestTooLargeError` (`_client.py:534-535`) | Uncaught in Python; map to `AIFatalError` in Rust |
| `422` | *(unprocessable)* | `UnprocessableEntityError` (`_client.py:537-538`) | Uncaught in Python; map to `AIFatalError` in Rust |
| `429` | `rate_limit_error` | `RateLimitError` (`_client.py:540-541`) | `AITransientError` (`providers.py:98,103`) |
| `500` | `api_error` | `InternalServerError` (`_client.py:546-547`) | `AITransientError` (`providers.py:101,103`) |
| `502` / `503` / `504` | *(gateway/service)* | `InternalServerError` (`_client.py:546-547`) | `AITransientError` (`providers.py:101,103`) |
| `529` | `overloaded_error` | `OverloadedError` (`_client.py:543-544`) | **TRAP**: Retried internally by SDK (`>=500` at `_base_client.py:870`), then escapes Python `except` block (see Trap #1); **must** map to `AITransientError` in Rust |

---

## 3. Existing Rust Crates vs Raw `reqwest`

- **Official SDK status**: Anthropic does **not** publish an official Rust SDK. Per <https://platform.claude.com/docs/en/api/client-sdks>, official SDKs exist only for Python, TypeScript, Go, Java, C#, Ruby, and PHP.
- **Survey of community crates on `docs.rs`**:
  - `async-anthropic` (`0.6.0`, <https://docs.rs/async-anthropic/latest/async_anthropic/>), `anthropic-async` (`0.5.4`, <https://docs.rs/anthropic-async/latest/anthropic_async/>), `misanthropic` (`0.5.1` / `1.0.0-alpha.25`, <https://docs.rs/misanthropic/latest/misanthropic/>), `anthropic-sdk-rust` (`0.1.1`, <https://docs.rs/anthropic-sdk-rust/latest/anthropic_sdk_rust/>), `anthropic_rust` (`0.2.3`, <https://docs.rs/anthropic_rust/latest/anthropic_rust/>): all are unofficial community wrappers at `0.x` or `alpha` versions with small maintainer bus-factor. None guarantees exact parity with the Stainless Python SDK's retry headers (`x-should-retry`, `retry-after-ms`), HTTP 529 handling, and JSON Schema union types (`["string", "null"]`).
  - `genai` (`0.7.3`, <https://docs.rs/genai/latest/genai/>) and `rig-core` (`0.46.0`, <https://docs.rs/rig-core/latest/rig/>): active multi-provider abstractions, but `rig-core` pulls in a heavy agent/vector-store framework, and `genai` imposes its own cross-provider request/stream/error model rather than giving direct control over Anthropic's `tool_choice` forced schema vs Gemini's `responseSchema` + `thoughtSignature` and custom retry/timeout semantics.
- **Recommendation: Use raw `reqwest` + `serde` + `eventsource-stream` (or a ~50-line SSE frame parser over `reqwest::Response::bytes_stream`)**.
  - The app hits **one single HTTP endpoint** (`POST /v1/messages`) with 5 request fields (`model`, `max_tokens`, `system`, `messages`, `stream`, `tools`, `tool_choice`).
  - Writing ~180 lines of typed Rust structs over `reqwest` eliminates third-party `0.x` churn, lets Anthropic and Gemini share one `reqwest::Client` connection pool and retry middleware, and lets us fix the 529 `OverloadedError` and SSE `input_json_delta` edge cases directly.

---

## 4. Vendored SDK Default Retry & Timeout Behaviours (`anthropic==0.111.0`)

All values below are verified from `.venv/Lib/site-packages/anthropic/`:

1. **Default `max_retries`**: `DEFAULT_MAX_RETRIES = 2` (`.venv/Lib/site-packages/anthropic/_constants.py:10`, wired into `SyncAPIClient.__init__` at `.venv/Lib/site-packages/anthropic/_base_client.py:986`), meaning **1 initial attempt + up to 2 SDK retries = 3 HTTP attempts per SDK call**.
2. **Default `timeout`**: `DEFAULT_TIMEOUT = httpx.Timeout(timeout=10 * 60, connect=5.0)` — **600 seconds total/read/write/pool timeout, 5.0 seconds TCP/TLS connect timeout** (`.venv/Lib/site-packages/anthropic/_constants.py:9`, `.venv/Lib/site-packages/anthropic/_base_client.py:908,985`).
3. **Default connection pool limits**: `max_connections=1000`, `max_keepalive_connections=100`, `SO_KEEPALIVE=True` (`.venv/Lib/site-packages/anthropic/_constants.py:11`, `.venv/Lib/site-packages/anthropic/_base_client.py:909,913`). *(Note: Python app instantiates a new `Anthropic()` per call without closing it, forfeiting keepalive pooling; a shared `reqwest::Client` in Rust fixes this cleanly.)*
4. **Non-streaming `max_tokens` / timeout guard** (`_calculate_nonstreaming_timeout` at `.venv/Lib/site-packages/anthropic/_base_client.py:769-782`, invoked ONLY when `not stream and timeout is NotGiven` in `Messages.create` at `.venv/Lib/site-packages/anthropic/resources/messages/messages.py:999-1002`):
   - Computes `expected_time = 3600 * max_tokens / 128_000`.
   - Raises `ValueError("Streaming is required for operations that may take longer than 10 minutes...")` if `expected_time > 600` (i.e. **`max_tokens > 21_333`**) OR if `max_tokens > MODEL_NONSTREAMING_TOKENS[model]` (`8_192` for legacy `claude-opus-4-0` / `claude-opus-4-1-*` IDs in `.venv/Lib/site-packages/anthropic/_constants.py:20-29`).
   - App's `_PLAN_MAX_TOKENS = 16000` (`app/coach/plans.py:57`) yields `expected_time = 450s <= 600s`, passing the guard with 25% headroom; raising `_PLAN_MAX_TOKENS` past `21333` without streaming or an explicit timeout would raise `ValueError`.
5. **Retry eligibility (`_should_retry` & `_should_retry_exception`)** (`.venv/Lib/site-packages/anthropic/_base_client.py:842-900`):
   - **Header override first**: If response header `x-should-retry` equals `"true"`, **always retry** regardless of status code; if `"false"`, **never retry** regardless of status code (`_base_client.py:844-852`).
   - **Retryable HTTP status codes** (when `x-should-retry` is absent): `408` (Request Timeout), `409` (Conflict/Lock Timeout), `429` (Rate Limit), and **`>= 500`** (which includes `500`, `502`, `503`, `504`, and `529` Overloaded) (`_base_client.py:855-873`).
   - **Retryable transport errors**: `APIConnectionError` and its subclass `APITimeoutError` (connect failure, DNS failure, read/write timeout, dropped stream before response headers) (`_base_client.py:897-898,1045-1052`). *(Note: once HTTP 200 SSE streaming starts, mid-stream `event: error` happens inside Consumer iteration after `_request` has returned, so SDK retries do NOT re-run a partially streamed response — `.venv/Lib/site-packages/anthropic/_streaming.py:151-164`.)*
6. **Backoff & `Retry-After` calculation (`_parse_retry_after_header` & `_calculate_retry_timeout`)** (`.venv/Lib/site-packages/anthropic/_constants.py:13-14`, `.venv/Lib/site-packages/anthropic/_base_client.py:784-840`):
   - Precedence for server-supplied delay (`_base_client.py:793-817`):
     1. `retry-after-ms` header parsed as `float(ms) / 1000.0`.
     2. `retry-after` header parsed as `float(seconds)`.
     3. `retry-after` header parsed as RFC 2822 HTTP-date (`parsedate_tz` minus current wall clock).
   - **60-second sanity window**: Server `retry_after` is honored **if and only if `0 < retry_after <= 60.0`** (`_base_client.py:828-829`). If absent, `<= 0`, or `> 60`, SDK falls back to exponential backoff!
   - **Exponential backoff with multiplicative jitter** (`_base_client.py:832-840`):
     - `INITIAL_RETRY_DELAY = 0.5`s, `MAX_RETRY_DELAY = 8.0`s (`_constants.py:13-14`).
     - `sleep_seconds = min(0.5 * 2.0 ** retries_taken, 8.0)` (`0.5s` before retry 1, `1.0s` before retry 2).
     - `jitter = 1.0 - 0.25 * rand_f64_0_to_1()` (uniform in `[0.75, 1.0]`, so retry 1 sleeps `0.375s–0.50s` and retry 2 sleeps `0.75s–1.00s`).
   - Diagnostic retry header sent by SDK: `x-stainless-retry-count: <0|1|2>` (`.venv/Lib/site-packages/anthropic/_base_client.py:591-597` — optional in Rust, not required by API).

---

## Feature list the Rust client must cover

1. **Endpoint & auth**: `POST {base_url}/v1/messages` (default `https://api.anthropic.com`, `ANTHROPIC_BASE_URL` override) with `x-api-key`, `anthropic-version: 2023-06-01`, and `content-type: application/json` (`.venv/Lib/site-packages/anthropic/_client.py:225,232,342,363`).
2. **Non-streaming text completion**: `model`, `max_tokens: 1024`, top-level `system: String`, single `user` message; extract first `text` block from `content[]` (`app/coach/providers.py:91-96,111`).
3. **Non-streaming forced-tool structured output (plan generation)**: `max_tokens: 16000`, `system`, `tools: [generate_plan]` (preserving `enum` arrays and `["string", "null"]` / `["number", "null"]` union types in `input_schema`), `tool_choice: {"type": "tool", "name": "generate_plan"}`; extract parsed JSON object from `tool_use.input` with text-block JSON-parse fallback (`app/coach/plans.py:57,158-207,826-859`).
4. **SSE streaming chat with single-round-trip tool use**:
   - Parse SSE frames (`message_start`, `content_block_start`, `ping`, `content_block_delta`, `content_block_stop`, `message_delta`, `message_stop`, `error`) (<https://platform.claude.com/docs/en/api/messages-streaming>).
   - Stream `text_delta` chunks immediately to caller while accumulating both `text` blocks and `tool_use` blocks (concatenating `input_json_delta.partial_json` chunks into a buffer and parsing JSON at `content_block_stop`, defaulting `""` -> `{}`) (`app/coach/chat.py:327-330`, `.venv/Lib/site-packages/anthropic/lib/streaming/_messages.py:464-483`).
   - Support Turn 2 follow-up carrying full assistant `content` block array + user `tool_result` block (`tool_use_id`, serialized JSON `content`) with `tools` omitted (`app/coach/chat.py:365-380`).
5. **SDK-equivalent timeout & retry policy**:
   - Connect timeout `5s`, request timeout `600s` (`.venv/Lib/site-packages/anthropic/_constants.py:9`).
   - Non-streaming guard rejecting `max_tokens > 21_333` unless streaming or explicit timeout is set (`.venv/Lib/site-packages/anthropic/_base_client.py:769-778`).
   - Up to 2 client-level retries honoring `x-should-retry` (`true`/`false`), retrying `408`, `409`, `429`, `>=500` (including `529`), and transport/connect/timeout failures, using `retry-after-ms` / `retry-after` when `0 < delay <= 60s` and `min(0.5 * 2^n, 8.0) * uniform(0.75, 1.0)` otherwise (`.venv/Lib/site-packages/anthropic/_base_client.py:784-900`), plus clear coordination with app-level `_MAX_RETRIES = 3` (`app/coach/providers.py:36,182-196`).
6. **Unified error classification**: Map `429`, `408`, `500–599` (explicitly including `529` and mid-stream SSE `overloaded_error`/`rate_limit_error`/`api_error`), and network/timeout errors to `AITransientError`; map `400`, `401`, `403`, `404`, `413`, `422` (and missing/empty API key) to `AIFatalError` (`app/coach/providers.py:97-110`, `.venv/Lib/site-packages/anthropic/_client.py:512-548`).

---

## Top traps

1. **HTTP `529 OverloadedError` escapes Python's `except` blocks**: In `anthropic==0.111.0`, `OverloadedError` (`status_code = 529`) subclasses `APIStatusError`, **not** `InternalServerError` (`.venv/Lib/site-packages/anthropic/_exceptions.py:144-153`), and `_make_status_error` checks `status_code == 529` *before* `status_code >= 500` (`.venv/Lib/site-packages/anthropic/_client.py:543-547`). Although the SDK retries 529 twice internally (`_base_client.py:870`), on exhaustion it raises `OverloadedError`, which misses `(RateLimitError, APITimeoutError, APIConnectionError, InternalServerError)` in `app/coach/providers.py:97-103`, `app/coach/chat.py:331-337`, and `app/coach/plans.py:834-840`! In raw `reqwest`, map all `429`, `408`, and `500..=599` (especially `529`) to `AITransientError`.
2. **Raw SSE sends `tool_use.input` as `{}` then streams partial JSON strings**: `app/coach/chat.py:330,361` relies on `stream.get_final_message()` returning a parsed `tool_use.input` dict. Over raw HTTPS SSE, `content_block_start` **always** carries `"input": {}`, followed by N `content_block_delta` events of `"type": "input_json_delta"` with `"partial_json"` string fragments that are invalid JSON until concatenated at `content_block_stop` — and for zero-argument tools like `regenerate_plan` (`app/coach/chat.py:125-132`), zero `input_json_delta` chunks may arrive, leaving the buffer `""` which must deserialize to `{}` (`.venv/Lib/site-packages/anthropic/lib/streaming/_messages.py:446-483`, <https://platform.claude.com/docs/en/api/messages-streaming>).
3. **Mid-stream SSE `event: error` arrives after HTTP `200 OK`**: Anthropic can emit `event: error` mid-stream (e.g., `overloaded_error`) long after headers returned `200 OK` (`.venv/Lib/site-packages/anthropic/_streaming.py:151-164`, <https://platform.claude.com/docs/en/api/messages-streaming>). Checking `response.status()` alone misses mid-stream failures; the SSE parser must handle `event: error` and convert it into `AITransientError`/`AIFatalError` so `app/routers/chat.py:99-111` sends `data: {"error": ...}` instead of silently truncating the reply as `[DONE]`.
4. **Multiple parallel `tool_use` blocks in one turn cause HTTP `400` on Turn 2**: Anthropic allows a model to emit multiple `tool_use` blocks in a single assistant turn unless `"disable_parallel_tool_use": true` is set on `tool_choice` (<https://platform.claude.com/docs/en/api/messages>). `app/coach/chat.py:355-376` echoes *all* `final_message.content` blocks in the assistant message (`chat.py:366`) but sends a `tool_result` for **only the first** `tool_use` block (`next(...)` at `chat.py:355`). Anthropic's API rejects Turn 2 with `400 invalid_request_error` if any `tool_use` block in the preceding assistant message lacks a matching `tool_result` (<https://platform.claude.com/docs/en/api/messages>). In Rust, either pass `"tool_choice": {"type": "auto", "disable_parallel_tool_use": true}` on chat Turn 1, or filter/respond to every `tool_use` block.
5. **Empty `ANTHROPIC_API_KEY=""` raises `TypeError`, not `AuthenticationError`**: `app/config.py:21` defaults `anthropic_api_key` to `""`. In `anthropic==0.111.0`, `_validate_headers` checks `if headers.get("X-Api-Key"):` (falsy for `""`) and raises `TypeError("Could not resolve authentication method...")` (`.venv/Lib/site-packages/anthropic/_client.py:379-391`), which is **not** caught by `except anthropic.AuthenticationError` (`app/coach/providers.py:104-110`)! In Rust, validate non-empty API key up front and return `AIFatalError` cleanly.
6. **Three stacked retry layers multiply transient latency (`3 × 3 × 3 = 27` HTTP attempts)**: SDK `max_retries=2` (3 HTTP attempts, `.venv/Lib/site-packages/anthropic/_constants.py:10`) × `_call_ai` / `generate_training_plan` `_MAX_RETRIES=3` (`app/coach/providers.py:36,182`, `app/coach/plans.py:802`) = **9 HTTP requests per job execution**, × `AIJob.max_attempts=3` (`app/coach/jobs.py:121-131`, `app/models.py`) = **27 total HTTP calls** on sustained 429/5xx! Replicate intentionally or consolidate retries deliberately when porting `providers.py`/`jobs.py`.
7. **Truncation when `stop_reason == "max_tokens"` on 16k-token plan output**: Neither `app/coach/providers.py:111` nor `app/coach/plans.py:849-859` checks `response.stop_reason`. If a verbose 28-day plan hits `_PLAN_MAX_TOKENS = 16000` (`app/coach/plans.py:57`), Anthropic stops mid-tool-input (<https://platform.claude.com/docs/en/api/messages>). Rust should log/surface `stop_reason == "max_tokens"` explicitly.
8. **`response.content[0].text` panics/fails if non-text blocks precede text**: `app/coach/providers.py:111` indexes `response.content[0].text` directly. If future models or config emit a `thinking` or `redacted_thinking` block first (`.venv/Lib/site-packages/anthropic/types/content_block.py:29-31`), indexing `[0]` as `TextBlock` fails. Always find the first `ContentBlock::Text` in Rust.
