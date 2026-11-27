# Google Gemini (`google-genai`) Usage, REST Mapping & Provider Abstraction for Rust Port

Primary sources used in this document:
- Application source in `app/` (`app/coach/providers.py`, `app/ai_coach.py`, `app/coach/chat.py`, `app/coach/plans.py`, `app/workout_translator.py`, `app/config.py`, `app/routers/settings.py`, `app/routers/chat.py`, `app/coach/jobs.py`, `requirements.txt`).
- Vendored Python SDK `google-genai==3.6.1` (`requirements.txt:9` specifies `google-genai>=1.0.0`; `.venv/Lib/site-packages/google/genai/version.py:16` resolves to `3.6.1`) in `.venv/Lib/site-packages/google/genai/`.
- Google Gemini Developer API REST Reference: <https://ai.google.dev/api/generate-content>, <https://ai.google.dev/api/caching>, <https://ai.google.dev/gemini-api/docs/structured-output>, <https://ai.google.dev/gemini-api/docs/function-calling>, <https://ai.google.dev/gemini-api/docs/thinking>, <https://ai.google.dev/gemini-api/docs/troubleshooting>.
- Rust crate documentation index: <https://docs.rs>.

---

## 1. Exact `google-genai` SDK Features Used by the App

### 1.1 File-by-File Inventory of Inspected Modules

| File | `google-genai` SDK Usage Summary |
|---|---|
| `app/coach/providers.py` | Defines `_gemini_client(timeout_seconds)` (`app/coach/providers.py:42-50`), calls `client.models.generate_content(...)` in `_call_gemini` (`app/coach/providers.py:116-136`), resolves `(provider, model)` in `_get_ai_config` (`app/coach/providers.py:139-165`), and dispatches with 3-attempt retry loop in `_call_ai` (`app/coach/providers.py:168-196`). |
| `app/ai_coach.py` | Re-export and test-monkeypatch shim (`app/ai_coach.py:1-15,34-82`). Imports `from google import genai` (`app/ai_coach.py:15`) and re-exports `_call_gemini`, `_stream_gemini`, `_get_ai_config`, `_call_ai`, `generate_training_plan`, `chat_stream`. Makes **zero** direct SDK calls. |
| `app/coach/chat.py` | Converts chat history roles to `"user"`/`"model"` (`_gemini_contents`, `app/coach/chat.py:383-388`), defines `_CHAT_GEMINI_TOOLS` (`app/coach/chat.py:193-204`), calls `client.models.generate_content_stream(...)` in `_gemini_stream_tokens` / `_stream_gemini` (`app/coach/chat.py:391-447`), inspects `part.function_call`, dispatches at most 1 tool, and streams a follow-up `function_response` turn without `tools` (`app/coach/chat.py:432-446`). |
| `app/coach/plans.py` | Defines `_PLAN_GEMINI_RESPONSE_SCHEMA` (`app/coach/plans.py:212-248`) and calls `gemini_client.models.generate_content(...)` with 300s timeout, `response_mime_type="application/json"`, and `response_schema=_PLAN_GEMINI_RESPONSE_SCHEMA` inside a 3-attempt retry loop (`app/coach/plans.py:804-822,875-876`). Also invokes `_shim._call_ai(...)` in `weekly_review` (`app/coach/plans.py:923`) and `generate_briefing` (`app/coach/plans.py:1047-1049`). |
| `app/workout_translator.py` | **Zero `google-genai` or LLM usage.** Deterministic Garmin workout JSON step builder (`app/workout_translator.py:1-299`). |

### 1.2 Feature Matrix with Exact `file:line` Citations

1. **Client instantiation (`genai.Client` & `HttpOptions`)**:
   - `_gemini_client(timeout_seconds=GEMINI_TIMEOUT_SECONDS)` calls `genai.Client(api_key=settings.gemini_api_key, http_options=_genai_types.HttpOptions(timeout=timeout_seconds * 1000))` (`app/coach/providers.py:42-50`).
   - `GEMINI_TIMEOUT_SECONDS = 120` (`120_000` ms) for insights & chat (`app/coach/providers.py:42,120`, `app/coach/chat.py:418`); `GEMINI_PLAN_TIMEOUT_SECONDS = 300` (`300_000` ms) for 4-week plan generation (`app/coach/providers.py:43`, `app/coach/plans.py:52,805`).
   - Uses Gemini Developer API (`vertexai` is omitted/falsy, `.venv/Lib/site-packages/google/genai/client.py:210-258`).

2. **Non-streaming `client.models.generate_content(...)`**:
   - **Coaching insights (`_call_gemini`, `app/coach/providers.py:123-135`)**:
     - `model=model`, `contents=user_prompt` (passed as bare `str`, transformed by SDK `t_contents` into `[{"role": "user", "parts": [{"text": user_prompt}]}]` at `.venv/Lib/site-packages/google/genai/_transformers.py:394-496`), `config=_genai_types.GenerateContentConfig(system_instruction=system_prompt or SYSTEM_PROMPT)` (`app/coach/providers.py:123-127`).
     - Reads `content = response.text` (`app/coach/providers.py:134`).
   - **Structured JSON 4-week training plan (`generate_training_plan`, `app/coach/plans.py:807-822`)**:
     - `model=model`, `contents=plan_prompt` (`str`), `config=_genai_types.GenerateContentConfig(system_instruction=_PLAN_SYSTEM_PROMPT, response_mime_type="application/json", response_schema=_PLAN_GEMINI_RESPONSE_SCHEMA)` (`app/coach/plans.py:807-815`).
     - `_PLAN_GEMINI_RESPONSE_SCHEMA` is a raw Python `dict` using lowercase JSON Schema types (`"object"`, `"string"`, `"integer"`, `"number"`, `"array"`) **without** `enum` or `["string", "null"]` type unions — nullable fields (`target_distance_km`, `target_pace_display`, `notes`, `routine_id`) are omitted from `"required"` instead (`app/coach/plans.py:209-248`).
     - Reads `raw = response.text` (`app/coach/plans.py:822`) and parses via `_parse_plan_json(raw)` (which strips optional ```json fences and calls `json.loads`, `app/coach/plans.py:592-601,876`).

3. **Streaming `client.models.generate_content_stream(...)` & Function Calling (`app/coach/chat.py:383-447`)**:
   - `_gemini_contents(history)` maps message roles: `"user"` -> `"user"`, anything else (`"assistant"`) -> `"model"`, with `parts=[{"text": msg["content"]}]` (`app/coach/chat.py:383-388`).
   - **Turn 1**: `client.models.generate_content_stream(model=model, contents=contents, config=_genai_types.GenerateContentConfig(system_instruction=system, tools=_CHAT_GEMINI_TOOLS))` (`app/coach/chat.py:399,421-428`).
   - `_CHAT_GEMINI_TOOLS` is `[{"function_declarations": [{"name": ..., "description": ..., "parameters": schema["input_schema"]}, ...]}]` derived from `_CHAT_TOOL_SCHEMAS` (`app/coach/chat.py:193-204`).
   - For each streamed `GenerateContentResponse` `chunk`:
     - If `chunk.text` is truthy, yields `{"type": "token", "text": chunk.text}` (`app/coach/chat.py:400-401`).
     - Scans `chunk.candidates` -> `candidate.content.parts` for `part.function_call`, keeping the last non-`None` `function_call` (`app/coach/chat.py:402-406`).
   - **Turn 2 (if `function_call` found)**:
     - Extracts `tool_args = dict(function_call.args or {})` (`app/coach/chat.py:432`), executes `_dispatch_chat_tool(db, user_id, function_call.name, tool_args)` (`app/coach/chat.py:433`), yields optional `action` (`app/coach/chat.py:434-435`), and appends:
       - `{"role": "model", "parts": [{"function_call": {"name": function_call.name, "args": tool_args}}]}` (`app/coach/chat.py:438`)
       - `{"role": "user", "parts": [{"function_response": {"name": function_call.name, "response": result}}]}` (`app/coach/chat.py:439`)
     - Streams Turn 2 with `GenerateContentConfig(system_instruction=system)` (`tools` omitted, `app/coach/chat.py:441-446`).

4. **Unused Gemini config fields**: `max_output_tokens`, `temperature`, `top_p`, `top_k`, `thinking_config`, `safety_settings`, `tool_config` / `function_calling_config`, and `cached_content` are **not** passed anywhere in `app/`.

5. **Error classes caught (`app/coach/providers.py:128-133`, `app/coach/chat.py:407-412`, `app/coach/plans.py:816-821`)**:
   - `(_genai_errors.ServerError, httpx.TimeoutException)` -> `AITransientError` (`ServerError` covers 5xx, `.venv/Lib/site-packages/google/genai/errors.py:67-71,148-153`).
   - `_genai_errors.ClientError`: if `getattr(exc, "code", None) == 429` -> `AITransientError`; all other 4xx -> `AIFatalError` (`ClientError` covers 4xx, `.venv/Lib/site-packages/google/genai/errors.py:61-65,146-147`).

---

## 2. Mapping to Raw Gemini REST Endpoints (`reqwest`)

### 2.1 Base URL, API Version & Endpoints

- **Base URL**: `https://generativelanguage.googleapis.com` (`.venv/Lib/site-packages/google/genai/_api_client.py:1325`; <https://ai.google.dev/api/generate-content>).
- **API Version (`v1` vs `v1beta`)**:
  - Official Gemini REST docs (<https://ai.google.dev/api/generate-content>) document `/v1beta/models/{model}:generateContent` and `/v1beta/models/{model}:streamGenerateContent`, and `app/config.py:5,9` comments cite `/v1beta/models`.
  - However, vendored `google-genai==3.6.1` sets `GOOGLE_AI_API_DEFAULT_VERSION = 'v1'` (`.venv/Lib/site-packages/google/genai/_api_client.py:153,1327-1331,2013`) unless `GOOGLE_GENAI_API_VERSION` env var or `HttpOptions.api_version` overrides it! (See Trap #4 — preview/Gemma models and newer schema fields require `v1beta`.)
- **Model resource prefix**: SDK `t_model` normalizes bare `"gemini-2.5-flash"` -> `"models/gemini-2.5-flash"` (`.venv/Lib/site-packages/google/genai/_transformers.py:173-190`).
- **Two HTTP endpoints** (`.venv/Lib/site-packages/google/genai/models.py:4554,4652`, <https://ai.google.dev/api/generate-content>):
  1. Non-streaming: `POST https://generativelanguage.googleapis.com/{api_version}/models/{model}:generateContent`
  2. Streaming (SSE): `POST https://generativelanguage.googleapis.com/{api_version}/models/{model}:streamGenerateContent?alt=sse`
     *(CRITICAL: `?alt=sse` switches wire framing from a chunked JSON array `[{...},\r\n{...}]` to Server-Sent Events `data: {...}\r\n\r\n` — `.venv/Lib/site-packages/google/genai/models.py:4652`, `.venv/Lib/site-packages/google/genai/_api_client.py:1007-1035`, <https://ai.google.dev/api/generate-content#method:-models.streamgeneratecontent>.)*

### 2.2 Headers

- `x-goog-api-key: <GEMINI_API_KEY>` (`.venv/Lib/site-packages/google/genai/_api_client.py:1335-1337`; stripped of leading/trailing whitespace; <https://ai.google.dev/api/generate-content>).
- `Content-Type: application/json` (`.venv/Lib/site-packages/google/genai/_api_client.py:1333`).
- `X-Server-Timeout: <ceil(timeout_seconds)>` (`120` or `300`, injected by `populate_server_timeout_header` at `.venv/Lib/site-packages/google/genai/_api_client.py:253-259,2063` so Google's frontend enforces the same deadline server-side).

### 2.3 Request JSON Body Shapes

Per `.venv/Lib/site-packages/google/genai/models.py:1308-1522,1742-1775`, `.venv/Lib/site-packages/google/genai/_transformers.py:678-845`, and <https://ai.google.dev/api/generate-content>:
- **Top-level field placement**: Note that in Python, `system_instruction` and `tools` are passed inside `GenerateContentConfig`, **but on the REST wire `_GenerateContentConfig_to_mldev` hoists `systemInstruction` and `tools` to the root request object** alongside `contents` and `generationConfig` (`.venv/Lib/site-packages/google/genai/models.py:1316-1325,1415-1423`)!

1. **Non-streaming insights (`_call_gemini`)**:
   ```json
   {
     "systemInstruction": { "parts": [{ "text": "<SYSTEM_PROMPT>" }] },
     "contents": [
       { "role": "user", "parts": [{ "text": "<user_prompt>" }] }
     ],
     "generationConfig": {}
   }
   ```

2. **Non-streaming structured JSON plan (`generate_training_plan`)** (`app/coach/plans.py:212-248,807-815`, `.venv/Lib/site-packages/google/genai/_transformers.py:807-832`, <https://ai.google.dev/api/caching#Schema>):
   ```json
   {
     "systemInstruction": { "parts": [{ "text": "<_PLAN_SYSTEM_PROMPT>" }] },
     "contents": [
       { "role": "user", "parts": [{ "text": "<plan_prompt>" }] }
     ],
     "generationConfig": {
       "responseMimeType": "application/json",
       "responseSchema": {
         "type": "OBJECT",
         "properties": {
           "phase": { "type": "STRING" },
           "overview": { "type": "STRING" },
           "weeks": { "type": "ARRAY", "items": { "...": "..." } }
         },
         "required": ["phase", "overview", "weeks"],
         "propertyOrdering": ["phase", "overview", "weeks"]
       }
     }
   }
   ```
   *(SDK `process_schema` at `.venv/Lib/site-packages/google/genai/_transformers.py:807-832` uppercases `Schema.type` enum values — `"OBJECT"`, `"STRING"`, `"INTEGER"`, `"NUMBER"`, `"ARRAY"` — and injects `propertyOrdering` matching dict insertion order! Alternatively, REST `v1beta` `generationConfig.responseJsonSchema` accepts standard lowercase JSON Schema directly per <https://ai.google.dev/api/generate-content#generationconfig>.)*

3. **Streaming chat with function calling (`_stream_gemini`)** (`app/coach/chat.py:193-204,421-446`, `.venv/Lib/site-packages/google/genai/models.py:678-765`, <https://ai.google.dev/api/caching#Tool>):
   - **Turn 1**:
     ```json
     {
       "systemInstruction": { "parts": [{ "text": "<CHAT_SYSTEM_PROMPT + context>" }] },
       "contents": [
         { "role": "user", "parts": [{ "text": "Can you explain Monday's workout?" }] }
       ],
       "tools": [
         {
           "functionDeclarations": [
             {
               "name": "explain_workout",
               "description": "...",
               "parameters": {
                 "type": "OBJECT",
                 "properties": { "date": { "type": "STRING", "description": "..." } },
                 "required": ["date"]
               }
             }
           ]
         }
       ]
     }
     ```
   - **Turn 2 (appending `functionCall` + `functionResponse`, omitting `tools`)**:
     ```json
     {
       "systemInstruction": { "parts": [{ "text": "<CHAT_SYSTEM_PROMPT + context>" }] },
       "contents": [
         { "role": "user", "parts": [{ "text": "Can you explain Monday's workout?" }] },
         {
           "role": "model",
           "parts": [
             {
               "functionCall": { "name": "explain_workout", "args": { "date": "2026-11-30" } },
               "thoughtSignature": "<base64 string if returned by Gemini 2.5/3 — MUST preserve!>"
             }
           ]
         },
         {
           "role": "user",
           "parts": [
             {
               "functionResponse": {
                 "name": "explain_workout",
                 "response": { "status": "ok", "date": "2026-11-30", "workout_type": "easy" }
               }
             }
           ]
         }
       ]
     }
     ```

### 2.4 Response JSON, SSE Stream Chunks, Safety Ratings, `finishReason` & `promptFeedback`

Both `:generateContent` (single JSON body) and `:streamGenerateContent?alt=sse` (`data: <JSON>\r\n\r\n` frames; note there is **no** `[DONE]` sentinel — stream ends on EOF, `.venv/Lib/site-packages/google/genai/_api_client.py:1007-1035`) emit `GenerateContentResponse` objects (<https://ai.google.dev/api/generate-content#generatecontentresponse>, `.venv/Lib/site-packages/google/genai/types.py:8648-9192`):
```json
{
  "candidates": [
    {
      "content": {
        "role": "model",
        "parts": [
          { "thought": true, "text": "Internal reasoning..." },
          { "text": "**Summary:** Great threshold session.\n\n..." },
          { "functionCall": { "name": "mark_setback", "args": { "tag": "calf", "note": "tight" } }, "thoughtSignature": "..." }
        ]
      },
      "finishReason": "STOP",
      "safetyRatings": [
        { "category": "HARM_CATEGORY_DANGEROUS_CONTENT", "probability": "NEGLIGIBLE", "blocked": false }
      ]
    }
  ],
  "promptFeedback": {
    "blockReason": "SAFETY",
    "safetyRatings": []
  },
  "usageMetadata": { "promptTokenCount": 950, "candidatesTokenCount": 210, "totalTokenCount": 1160 }
}
```
- **`promptFeedback.blockReason` (`BlockedReason`)**: Returned with **HTTP `200 OK`** and **missing/empty `candidates`** when the input prompt is blocked! Values include `"SAFETY"`, `"OTHER"`, `"BLOCKLIST"`, `"PROHIBITED_CONTENT"`, `"IMAGE_SAFETY"`, `"MODEL_ARMOR"`, `"JAILBREAK"` (`.venv/Lib/site-packages/google/genai/types.py:523-541`, <https://ai.google.dev/api/generate-content#PromptFeedback>).
- **`candidates[0].finishReason` (`FinishReason`)**: Normal completion is `"STOP"` (even when returning a `functionCall`!). Non-normal values include `"MAX_TOKENS"`, `"SAFETY"`, `"RECITATION"`, `"LANGUAGE"`, `"OTHER"`, `"BLOCKLIST"`, `"PROHIBITED_CONTENT"`, `"SPII"`, `"MALFORMED_FUNCTION_CALL"`, `"IMAGE_SAFETY"`, `"UNEXPECTED_TOOL_CALL"`, `"NO_IMAGE"`, `"MISSING_THOUGHT_SIGNATURE"` (`.venv/Lib/site-packages/google/genai/types.py:544-567`, <https://ai.google.dev/api/generate-content#FinishReason>).
- **Text extraction rules (`response.text` in `.venv/Lib/site-packages/google/genai/types.py:9147-9182`)**:
  - Concatenates `part.text` across `candidates[0].content.parts` **while skipping any part with `"thought": true`** (`isinstance(part.thought, bool) and part.thought`, `types.py:9177-9178`)!

### 2.5 Error JSON Shape (`google.rpc.Status`)

Per `.venv/Lib/site-packages/google/genai/errors.py:84-153` and <https://ai.google.dev/gemini-api/docs/troubleshooting>:
```json
{
  "error": {
    "code": 429,
    "message": "Resource has been exhausted (e.g. check quota).",
    "status": "RESOURCE_EXHAUSTED",
    "details": [
      { "@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "RATE_LIMIT_EXCEEDED" }
    ]
  }
}
```
*(In `:streamGenerateContent?alt=sse`, if an error occurs before headers or as an SSE `data:` frame containing `{"error": ...}`, `_api_client.py:1013-1028` parses `error.code` and raises `APIError.raise_for_response`.)*
- Common codes (<https://ai.google.dev/gemini-api/docs/troubleshooting>): `400 INVALID_ARGUMENT` / `FAILED_PRECONDITION` (includes **invalid API key** `API_KEY_INVALID`!), `403 PERMISSION_DENIED`, `404 NOT_FOUND`, `429 RESOURCE_EXHAUSTED`, `500 INTERNAL`, `503 UNAVAILABLE`, `504 DEADLINE_EXCEEDED`.

---

## 3. Vendored SDK Retry/Timeout Defaults & Rust Crate Check

1. **Default SDK timeout is `None` (infinite!)**: In `google-genai==3.6.1`, `HttpOptions.timeout` defaults to `None` (`.venv/Lib/site-packages/google/genai/types.py:3056-3060`), which sets `httpx` timeout to `None` (`.venv/Lib/site-packages/google/genai/_api_client.py:384-394,1719-1720`). That is why `app/coach/providers.py:39-50` explicitly passes `timeout=120 * 1000` (`120s`) and `300 * 1000` (`300s`). Note **`HttpOptions.timeout` is in milliseconds** (`types.py:3058`), converted via `timeout / 1000.0` (`_api_client.py:391`).
2. **Default SDK retries is `0` (1 attempt total!)**: Although `_api_client.py:785-797` defines `_RETRY_ATTEMPTS = 5` and `_RETRY_HTTP_STATUS_CODES = (408, 429, 500, 502, 503, 504)`, `HttpOptions.retry_options` defaults to `None` (`.venv/Lib/site-packages/google/genai/types.py:3074-3076`), and `retry_args(None)` returns `{'stop': tenacity.stop_after_attempt(1), 'reraise': True}` (`.venv/Lib/site-packages/google/genai/_api_client.py:815-816`)! Because `_gemini_client()` (`app/coach/providers.py:46-50`) does **not** set `retry_options`, **the Gemini SDK performs zero internal retries** — only the app's outer `_MAX_RETRIES = 3` loop (`1s`, `2s` sleeps at `app/coach/providers.py:36-37,182-196` and `app/coach/plans.py:802-873`) runs!
3. **Rust crate check (`docs.rs`)**: Google publishes **no official Rust SDK** for the Gemini Developer API. Community crates (`gemini-rust` `2.1.0` <https://docs.rs/gemini-rust/latest/gemini_rust/>, `gemini-genai` `0.4.0` <https://docs.rs/gemini-genai/latest/gemini_genai/>, `google-genai` `0.0.2` <https://docs.rs/google-genai/latest/google_genai/>, `genai` `0.7.3` <https://docs.rs/genai/latest/genai/>) are unofficial. Raw `reqwest` + `serde` sharing the same HTTP/SSE engine as Anthropic is cleaner and smaller.

---

## 4. Provider Switching & Rust Trait Abstraction

### 4.1 Exact Provider Switching Mechanism in the App

1. **Environment variables & defaults (`app/config.py:3-41,63`)**:
   - Loaded via `pydantic_settings.BaseSettings` from `.env` (`app/config.py:18,63`):
     - `ANTHROPIC_API_KEY` -> `settings.anthropic_api_key: str = ""` (`app/config.py:21`)
     - `GEMINI_API_KEY` -> `settings.gemini_api_key: str = ""` (`app/config.py:22`)
     - `AI_MODEL` -> `settings.ai_model: str = "claude-sonnet-4-6"` (`app/config.py:37`)
     - `AVAILABLE_MODELS` -> `settings.available_models: dict[str, list[str]]` (`app/config.py:3-15,38-40`):
       - `"claude"`: `["claude-opus-4-8", "claude-opus-4-7", "claude-sonnet-4-6", "claude-haiku-4-5-20251001"]`
       - `"gemini"`: `["gemini-2.5-flash", "gemini-3-flash-preview", "gemini-3.1-flash-lite", "gemini-3.5-flash", "gemma-4-26b-a4b-it", "gemma-4-31b-it"]`
   - Note: There is **no** `AI_PROVIDER` env var (`app/config.py:18-56`); fresh databases always default to `"claude"`.

2. **Database persistence & HTTP settings endpoints (`app/routers/settings.py:160-216`)**:
   - Stored per user in SQLite `sync_status` (`SyncStatus` model, `user_id`, `key`, `value`):
     - `key = "ai_provider"` (`"claude"` or `"gemini"`)
     - `key = "ai_model"` (model ID string)
   - Mutated by `POST /api/v1/ai-config` (`update_ai_config`, `app/routers/settings.py:188-216`), which validates `body.provider in app_settings.available_models` and `body.model in app_settings.available_models[body.provider]` (HTTP `422` otherwise).
   - Inspected by `GET /api/v1/ai-config` (`get_ai_config`, `app/routers/settings.py:163-185`), which returns `has_anthropic_key: bool(app_settings.anthropic_api_key)` and `has_gemini_key: bool(app_settings.gemini_api_key)`.

3. **Runtime resolution (`_get_ai_config`, `app/coach/providers.py:139-165`)**:
   - Reads `SyncStatus` rows for `"ai_provider"` and `"ai_model"`.
   - Defaults `provider` to `"claude"`; if stored `provider not in settings.available_models`, logs warning and resets to `"claude"` (`providers.py:151-154`).
   - If `stored_model` is in `settings.available_models.get(provider, [])`, uses `stored_model` (`providers.py:156-157`).
   - Otherwise falls back to `settings.ai_model` **only if** `settings.ai_model in allowed or not allowed`, else `allowed[0]` (`"gemini-2.5-flash"` for Gemini) (`providers.py:163-164`) — preventing `"claude-sonnet-4-6"` from ever being sent to Gemini.

4. **All 3 provider dispatch sites**:
   - `app/coach/providers.py:178-179` (`_call_ai`): `provider == "gemini"` -> `_call_gemini` else `_call_claude`.
   - `app/coach/chat.py:463,468` (`chat_stream`): `provider == "gemini"` -> `_stream_gemini` else `_stream_claude`.
   - `app/coach/plans.py:787,804,823` (`generate_training_plan`): `if provider == "gemini": ... else: ...`.

### 4.2 Provider Differences a Rust Trait Abstraction Must Absorb

A clean Rust `AiProvider` trait needs 3 operations (`complete_text`, `generate_plan_json`, `stream_chat_turn`), absorbing these wire differences:

| Dimension | Anthropic (`claude`) | Google (`gemini`) | Rust Trait Normalization |
|---|---|---|---|
| **Auth & version headers** | `x-api-key`, `anthropic-version: 2023-06-01` (`_client.py:342,363`) | `x-goog-api-key`, `X-Server-Timeout` (`_api_client.py:258,1337`) | Encapsulated per provider impl. |
| **Message roles** | `"user"`, `"assistant"` | `"user"`, `"model"` (`chat.py:386`) | Domain `Role::{User, Assistant}` mapped internally. |
| **System prompt** | Top-level `"system": "<str>"`, `max_tokens` **mandatory** | Top-level `"systemInstruction": {"parts":[{"text":"..."}]}`, `maxOutputTokens` optional (`models.py:1316-1325`) | Pass `system: &str` and `max_tokens: Option<u32>` (defaulted on Claude, optional on Gemini). |
| **Structured 4-week plan** | Forced `tool_choice` (`generate_plan`), union nullables `["string","null"]`, returns parsed JSON `input` object (`plans.py:158-207,830-853`) | `generationConfig` `responseMimeType: "application/json"` + `responseSchema` (no union types; optional keys omitted), returns JSON **text** (`plans.py:212-248,810-822`) | `generate_plan(...) -> Result<(PlanData, String), AiError>` returning parsed struct + canonical raw JSON string. |
| **Streaming tool calls** | `tool_use` starts empty `{}` and streams partial JSON strings via `input_json_delta`, matched on Turn 2 via `tool_use_id` (`chat.py:372`, `_messages.py:475-483`) | `functionCall` arrives with complete `args` object + optional `thoughtSignature` (no call ID used), matched on Turn 2 via `functionResponse.name` (`chat.py:404-406,438-440`) | Provider returns `ChatTurnOutcome { streamed_text, tool_call: Option<OpaqueToolCall> }` where `OpaqueToolCall` retains provider-specific replay state (`tool_use_id` + blocks for Claude; raw `Part`s including `thoughtSignature` for Gemini). |
| **Thinking / hidden parts** | `thinking` block separate from `text` block | `parts[]` mixes `{"thought": true, "text": "..."}` with output `{"text": "..."}` (`types.py:9177-9178`) | Strip `"thought": true` parts before emitting tokens or assembling response text. |
| **HTTP 200 content failures** | Explicit `stop_reason: "refusal"` or SSE `event: error` | HTTP `200 OK` with `promptFeedback.blockReason` (no `candidates`) or `finishReason: "SAFETY" \| "RECITATION" \| "MALFORMED_FUNCTION_CALL"` and empty `parts` (`types.py:523-567`) | Convert blocked/empty HTTP 200 responses into `AIFatalError` (or `AITransientError` if retryable) — never panic/unwrap empty text. |
| **HTTP error codes & retries** | Bad key = `401`, overload = `529`, SDK retries 2x + app retries 3x (`9` attempts) | Bad key = `400 INVALID_ARGUMENT`, overload = `503`, SDK retries 0x + app retries 3x (`3` attempts); timeouts `120s`/`300s` vs Claude `600s` | Centralize retry policy in Rust so retry count and timeouts (`120s`/`300s` vs `600s`) are explicit per provider, and map `429`/`408`/`5xx`/network -> `AITransientError`, other `4xx` -> `AIFatalError`. |

---

## Feature list the Rust client must cover

1. **Endpoints & headers**: `POST {base_url}/{api_version}/models/{model}:generateContent` and `:streamGenerateContent?alt=sse` on `https://generativelanguage.googleapis.com` (`api_version` defaulting to `v1beta` with env override), sending `x-goog-api-key`, `Content-Type: application/json`, and `X-Server-Timeout: <120|300>` (`.venv/Lib/site-packages/google/genai/_api_client.py:258,1325-1337`, `models.py:4554,4652`, <https://ai.google.dev/api/generate-content>).
2. **Per-operation client timeouts**: `120s` for insights and chat (`GEMINI_TIMEOUT_SECONDS`), `300s` for 4-week plan generation (`GEMINI_PLAN_TIMEOUT_SECONDS`), `5s` connect timeout (`app/coach/providers.py:42-50`, `app/coach/plans.py:805`).
3. **Non-streaming insights**: Top-level `systemInstruction: {"parts": [{"text": ...}]}` and `contents: [{"role": "user", "parts": [{"text": ...}]}]`; extract concatenated non-`thought` text parts (`app/coach/providers.py:123-135`, `.venv/Lib/site-packages/google/genai/types.py:9177-9178`).
4. **Structured JSON plan generation**: `generationConfig` with `responseMimeType: "application/json"` and `responseSchema` (with `propertyOrdering` or `v1beta` `responseJsonSchema`, omitting nullable keys rather than union types), plus markdown-fence-tolerant JSON parsing (`app/coach/plans.py:209-248,592-601,807-822`).
5. **SSE streaming chat + 1-round-trip function calling**:
   - Parse `data: <GenerateContentResponse>\r\n\r\n` SSE frames until EOF (no `[DONE]` marker) (`.venv/Lib/site-packages/google/genai/_api_client.py:1007-1035`).
   - Emit non-`thought` `part.text` deltas and capture `part.functionCall` **along with its sibling `thoughtSignature` and raw model `parts`** (`app/coach/chat.py:399-406`, `.venv/Lib/site-packages/google/genai/types.py:2649-2652`).
   - Replay model turn + `user` `functionResponse` turn with `tools` omitted (`app/coach/chat.py:437-446`).
6. **Provider config & error normalization**: Read `SyncStatus` (`ai_provider`, `ai_model`) with `settings.available_models` validation and cross-provider default fallback (`app/coach/providers.py:139-165`), 3-attempt exponential backoff (`1s`, `2s` on `AITransientError`, `0` inner SDK retries, `app/coach/providers.py:36-37,182-196`), mapping `429`, `408`, `5xx`, and all `reqwest` timeout/connect/read errors to `AITransientError`, and non-429 `4xx` / `promptFeedback` / `SAFETY` blocks to `AIFatalError`.

---

## Top traps

1. **HTTP `200 OK` safety / `promptFeedback` blocks return `response.text == None` and crash Python**: When Gemini blocks a prompt (`promptFeedback.blockReason`) or stops a candidate for `SAFETY`, `RECITATION`, or `MALFORMED_FUNCTION_CALL`, the HTTP status is still `200 OK`, `candidates` or `content.parts` is empty, and `response.text` returns `None` (`.venv/Lib/site-packages/google/genai/types.py:9153-9158`). Both `app/coach/providers.py:134,56` (`content.split("\n")`) and `app/coach/plans.py:822,594` (`raw.strip()`) crash with `AttributeError: 'NoneType' object has no attribute ...`! Rust must explicitly inspect `promptFeedback.blockReason` and `candidates[0].finishReason` before reading `parts`.
2. **Raw REST exposes `"thought": true` parts that `response.text` silently filtered out**: Gemini 2.5 and Gemini 3 models (`gemini-2.5-flash`, `gemini-3-flash-preview`, `gemini-3.1-flash-lite`, `gemini-3.5-flash` in `app/config.py:9-11`) have thinking enabled by default (<https://ai.google.dev/gemini-api/docs/thinking>) and can emit `Part` objects with `"thought": true`. The Python SDK's `.text` getter skips `part.thought == True` (`.venv/Lib/site-packages/google/genai/types.py:9177-9178`). A naive raw REST client that concatenates every `part.text` will leak internal chain-of-thought into coaching insights, chat SSE, or JSON plan payloads!
3. **Gemini 3 `thoughtSignature` is stripped on chat tool follow-ups (`HTTP 400`)**: Gemini 3 models attach a mandatory `"thoughtSignature"` field on `functionCall` parts and return `400 INVALID_ARGUMENT` / `finishReason: "MISSING_THOUGHT_SIGNATURE"` if the follow-up `role: "model"` message omits that signature or preceding thought parts (<https://ai.google.dev/gemini-api/docs/thinking#signatures>, `.venv/Lib/site-packages/google/genai/types.py:566,2649-2652`). `app/coach/chat.py:438` reconstructs `{"function_call": {"name": ..., "args": ...}}` from scratch, dropping `thought_signature`! In Rust, echo back the exact serialized `Candidate.content` (`parts` verbatim, including `thoughtSignature`) on Turn 2.
4. **API version mismatch (`v1` in `google-genai==3.6.1` vs `v1beta` for preview/Gemma/schema features)**: Vendored `google-genai==3.6.1` defaults `GOOGLE_AI_API_DEFAULT_VERSION = 'v1'` (`.venv/Lib/site-packages/google/genai/_api_client.py:153,1327-1331`), whereas `app/config.py:5,9-13` lists preview and Gemma models (`gemini-3-flash-preview`, `gemma-4-26b-a4b-it`, `gemma-4-31b-it`) and `ai.google.dev` documents `systemInstruction`, `tools`, and `responseSchema` under `/v1beta/` (<https://ai.google.dev/api/generate-content>). Target `/v1beta` by default in Rust (configurable via `GOOGLE_GENAI_API_VERSION`).
5. **Omitting `?alt=sse` on `:streamGenerateContent` breaks SSE parsing**: Without `?alt=sse`, `:streamGenerateContent` streams a pretty-printed JSON array (`[\r\n{...},\r\n{...}\r\n]`), **not** `data: {...}\r\n\r\n` SSE lines (`.venv/Lib/site-packages/google/genai/models.py:4652`, <https://ai.google.dev/api/generate-content#method:-models.streamgeneratecontent>). Also remember Gemini's SSE stream has **no** `data: [DONE]` marker — it terminates cleanly at HTTP chunked EOF (`.venv/Lib/site-packages/google/genai/_api_client.py:1007-1035`).
6. **`google-genai` runs ZERO internal retries (`HttpOptions.retry_options` is `None`)**: Despite `_RETRY_ATTEMPTS = 5` existing in `_api_client.py:785`, `retry_args(None)` disables retries (`stop_after_attempt(1)`, `.venv/Lib/site-packages/google/genai/_api_client.py:815-816`). Replicating Python behaviour means 3 total attempts (`_MAX_RETRIES = 3`), not `3 × 5 = 15`.
7. **`httpx.ConnectError` / network drops escape Python's Gemini `try/except`**: `app/coach/providers.py:128`, `chat.py:407`, and `plans.py:816` catch `(_genai_errors.ServerError, httpx.TimeoutException)`, missing `httpx.ConnectError`, `httpx.ReadError`, and `httpx2.TimeoutException` (which is a sibling hierarchy in `httpx` (`httpx.NetworkError` vs `httpx.TimeoutException`) and `.venv/Lib/site-packages/google/genai/_api_client.py:41-51`). Map all `reqwest::Error` transport/connect/timeout/body-read failures to `AITransientError`.
8. **Gemini `Schema` rejects `["string", "null"]` unions and Gemma models have feature limits**: Unlike Anthropic's `_PLAN_TOOL_SCHEMA`, Gemini's OpenAPI `Schema` rejects array-typed `type` unions (`app/coach/plans.py:210-211`, <https://ai.google.dev/api/caching#Schema>) and benefits from `propertyOrdering` (`.venv/Lib/site-packages/google/genai/_transformers.py:818-824`). Also note `gemma-4-*` models in `app/config.py:12-13` may reject `tools` or `responseSchema` with `400 INVALID_ARGUMENT` depending on model capability on `generativelanguage.googleapis.com` (`AIFatalError`).
9. **`GET /api/v1/ai-config` vs `_get_ai_config` model default divergence + empty API key `ValueError`**: When `ai_provider="gemini"` is stored in `SyncStatus` without an `ai_model` row, `_get_ai_config` (`app/coach/providers.py:163-164`) resolves `"gemini-2.5-flash"`, whereas `GET /api/v1/ai-config` (`app/routers/settings.py:178`) naively returns `app_settings.ai_model` (`"claude-sonnet-4-6"`). Also, if `GEMINI_API_KEY=""`, `genai.Client(api_key="")` raises `ValueError("No API key was provided...")` (`.venv/Lib/site-packages/google/genai/_api_client.py:1320-1324`), escaping `providers.py:120` uncaught — return `AIFatalError` in Rust and unify config resolution.
