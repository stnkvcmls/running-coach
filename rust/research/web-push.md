# Web Push & VAPID (`pywebpush` / `py_vapid`) → Rust `web-push` Research

## Primary Sources Consulted

- **IETF Web Push & HTTP Encryption RFCs**:
  - RFC 8030 (Generic Event Delivery Using HTTP Push — `TTL`, `Urgency`, `Topic`, status codes): <https://www.rfc-editor.org/rfc/rfc8030>
  - RFC 8188 (Encrypted Content-Encoding for HTTP — `aes128gcm` record & header format): <https://www.rfc-editor.org/rfc/rfc8188>
  - RFC 8291 (Message Encryption for Web Push — ECDH P-256 + `auth` HKDF + `aes128gcm` profile): <https://www.rfc-editor.org/rfc/rfc8291>
  - RFC 8292 (Voluntary Application Server Identification (VAPID) for Web Push): <https://www.rfc-editor.org/rfc/rfc8292>
- **Python `pywebpush` (`2.0.3`), `py_vapid` (`1.9.6`), and `http_ece` (`1.2.1`)**:
  - `pywebpush`: <https://github.com/web-push-libs/pywebpush/blob/2.0.3/pywebpush/__init__.py> (verified against `.venv2/Lib/site-packages/pywebpush/__init__.py`, lines 1–586)
  - `py_vapid`: <https://github.com/web-push-libs/vapid/blob/master/python/py_vapid/__init__.py>, <https://github.com/web-push-libs/vapid/blob/master/python/py_vapid/utils.py>, <https://github.com/web-push-libs/vapid/blob/master/python/py_vapid/jwt.py>, <https://github.com/web-push-libs/vapid/blob/master/python/py_vapid/main.py> (verified against `.venv2/Lib/site-packages/py_vapid/`, `1.9.6`)
  - `http_ece`: <https://github.com/martinthomson/encrypted-content-encoding/blob/main/python/http_ece/__init__.py> (verified against `.venv2/Lib/site-packages/http_ece/__init__.py`, `1.2.1`)
- **Rust `web-push` (`0.11.0`) & Ecosystem Alternatives**:
  - `web-push` crates.io & docs.rs: <https://crates.io/crates/web-push> (`max_stable_version = "0.11.0"`), <https://docs.rs/web-push/0.11.0/web_push/>
  - `web-push` repository (`v0.11.0` tag): <https://github.com/pimeys/rust-web-push/blob/v0.11.0/Cargo.toml>, <https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/lib.rs>, <https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/error.rs>, <https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/message.rs>, <https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/http_ece.rs>, <https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/clients/request_builder.rs>, <https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/vapid/builder.rs>, <https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/vapid/key.rs>, <https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/vapid/signer.rs>
  - Transitive `ece` crate (`2.4.2`): <https://crates.io/crates/ece> (API dependencies/features: <https://crates.io/api/v1/crates/ece>)
  - VAPID-only crate `vapid` (`0.6.0`): <https://crates.io/crates/vapid>, <https://docs.rs/crate/vapid/0.6.0/source/src/lib.rs>
  - Pure-Rust sans-I/O alternative `web-push-native` (`0.5.0`): <https://crates.io/crates/web-push-native>, <https://github.com/leotaku/web-push-native/blob/v0.5.0/web_push/Cargo.toml>, <https://github.com/leotaku/web-push-native/blob/v0.5.0/web_push/src/lib.rs>

---

## 1. Source of Truth in This Repository

| Location (`file:line`) | Symbol / Endpoint | Exact Usage & Storage Details |
| --- | --- | --- |
| `requirements.txt:18` | `pywebpush==2.0.3` | Pulls `py_vapid==1.9.6` and `http_ece==1.2.1` in `.venv2`. |
| `app/config.py:56-61` | `vapid_public_key: str = ""`<br>`vapid_private_key: str = ""`<br>`vapid_subject: str = "mailto:admin@example.com"` | Loaded from `VAPID_PUBLIC_KEY`, `VAPID_PRIVATE_KEY`, `VAPID_SUBJECT` env vars / `.env`. Comment at line 56 recommends generating keys via `vapid --gen`. |
| `app/models.py:504-524` | `PushSubscription` (`push_subscriptions`) | Columns: `id`, `user_id`, `endpoint` (`UNIQUE`), `p256dh` (`Text`), `auth` (`Text`), `user_agent` (`Text`, nullable), `created_at`. Per-user category opt-outs live as JSON in `sync_status` (`key="notification_preferences"`, `app/notifications.py:41, 65-99`). |
| `app/routers/notifications.py:32-37` | `GET /api/v1/push/vapid-public-key` | Returns `VapidPublicKeyResponse(public_key=settings.vapid_public_key, configured=notifications_mod.is_configured())` verbatim (`app/schemas.py:949-951`). |
| `app/routers/notifications.py:40-80` | `POST` / `DELETE /api/v1/push-subscriptions` | Upserts by `endpoint` (reassigning `user_id`, `p256dh`, `auth`, `user_agent`); deletes by `(user_id, endpoint)`. |
| `frontend/src/components/settings/NotificationsSection.tsx:16-21, 95-104` & `static/sw.js:70-108` | Browser `pushManager.subscribe` + Service Worker `push` listener | Frontend pads `vapid.public_key` with `=`, converts `-_` → `+/`, decodes to `Uint8Array`, and passes as `applicationServerKey`. Service Worker parses `event.data.json()` (`{category, title, body, url}`) and calls `showNotification(..., { tag: payload.category })`. |
| `app/notifications.py:30-62` | `CATEGORIES`, `PushPayload`, `is_configured()` | `is_configured()` returns `bool(settings.vapid_public_key and settings.vapid_private_key)` (`62`) — note `vapid_public_key` is **not** used during `notify()`, only served to browsers and checked here. |
| `app/notifications.py:102-160` | `notify(db, user_id, category, title, body, url=None) -> int` | Validates `category in CATEGORIES` (`ValueError` otherwise); no-ops returning `0` if not configured, category opted out, or no subscriptions. Calls `webpush(subscription_info=..., data=payload, vapid_private_key=settings.vapid_private_key, vapid_claims={"sub": settings.vapid_subject})` (`145-150`, **no `ttl`, `headers`, or `content_encoding` kwargs passed**). On `WebPushException`, prunes `sub` from DB **iff `exc.response.status_code in (404, 410)`** (`153-157`); logs warning otherwise. Called from 9 sites (`app/garmin_sync.py:248`, `app/main.py:412,479,518`, `app/coach/jobs.py:182,229,330`, `app/coach/plans.py:938,1063`). |
| `tests/test_notifications.py:1-163` | Push unit tests | Tests `is_configured`, preference merging, multi-subscription fan-out, payload JSON shape, pruning on `410`, and keeping subscription on `500`. |

---

## 2. Findings (All Claims Sourced)

### 2.1 Crate Comparison: `web-push` vs `vapid` (VAPID-only) vs `web-push-native`

1. **`web-push` `0.11.0`** (<https://crates.io/crates/web-push>, ADR-005 choice):
   - Full RFC 8030 + RFC 8188/8291 (`aes128gcm` & legacy `aesgcm`) + RFC 8292 VAPID implementation.
   - Feature flags (<https://github.com/pimeys/rust-web-push/blob/v0.11.0/Cargo.toml#L17-L29>):
     - `default = ["isahc-client"]`: pulls in `isahc 1.4.0` (`curl-sys` C `libcurl`).
     - `hyper-client`: pulls in legacy `hyper 0.14` + `hyper-tls 0.5`.
     - `default-features = false`: disables bundled HTTP clients and exposes `WebPushMessageBuilder`, `VapidSignatureBuilder`, `PartialVapidSignatureBuilder`, and `request_builder::{build_request, parse_response}` (<https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/clients/request_builder.rs#L734-L793>), allowing requests to be sent over the app's existing `reqwest 0.12` client (`rust/app/Cargo.toml:14`) **with an explicit timeout** (both `IsahcWebPushClient::send` and `HyperWebPushClient::send` document *"Never times out"* — <https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/clients/mod.rs#L693>).
   - **Build note**: `web-push` `0.11.0` unconditionally depends on `ece = "2.2"` (resolves to `ece 2.4.2`), whose default feature `backend-openssl` links `openssl = "0.10"` (`openssl-sys`; <https://crates.io/api/v1/crates/ece/2.4.2/dependencies>).
2. **VAPID-only crate `vapid` `0.6.0`** (<https://crates.io/crates/vapid>, <https://docs.rs/crate/vapid/0.6.0/source/src/lib.rs>):
   - **Not suitable on its own and NOT recommended**:
     - Generates only the RFC 8292 `Authorization: vapid t=...,k=...` header — provides **no** RFC 8188/8291 payload encryption (`app/notifications.py` always sends an encrypted JSON payload).
     - Also depends on `openssl = "0.10"`, only loads keys from a PEM file path (`Key::from_pem(path)` — no raw base64url scalar loader), rejects `https://` `sub` claims (`!sub.starts_with("mailto")` at `src/lib.rs:1052`), and contains **undefined behavior** (`unsafe { &String::from_utf8_unchecked(sigval) }` on raw 64-byte binary ECDSA `(r, s)` signature bytes at `src/lib.rs:1143`, <https://docs.rs/crate/vapid/0.6.0/source/src/lib.rs>).
3. **Pure-Rust alternative `web-push-native` `0.5.0`** (<https://crates.io/crates/web-push-native>, <https://github.com/leotaku/web-push-native/blob/v0.5.0/web_push/Cargo.toml>):
   - Pure RustCrypto (`p256`, `aes-gcm`, `hkdf`, `jwt-simple`, `http = "1"`), sans-I/O `WebPushBuilder` with zero C (`openssl-sys`/`curl-sys`) dependencies. Worth keeping as a fallback if Windows `openssl-sys` build friction arises, though it lacks `web-push`'s typed `WebPushError` HTTP status parser (`parse_response`) and multi-format PEM/DER key helpers.

### 2.2 VAPID Key Formats (`pywebpush` / `py_vapid` vs `web-push` `0.11.0`)

- **What `vapid --gen` + `vapid --applicationServerKey` (`app/config.py:56`) produces** (<https://github.com/web-push-libs/vapid/blob/master/python/py_vapid/main.py#L79-L93>, <https://github.com/web-push-libs/vapid/blob/master/python/py_vapid/__init__.py#L202-L214>):
  - `private_key.pem`: **PKCS#8 PEM** (`-----BEGIN PRIVATE KEY-----`), encoding the P-256 (`secp256r1` / `prime256v1`) private key.
  - `public_key.pem`: SPKI PEM (`-----BEGIN PUBLIC KEY-----`).
  - `--applicationServerKey`: **87-character unpadded `base64url`** of the **65-byte X9.62 uncompressed EC public point** (`0x04 || X[32] || Y[32]`, always starting with `'B'`; RFC 8292 §3.2 & §4.1, <https://www.rfc-editor.org/rfc/rfc8292#section-3.2>).
- **What `pywebpush` accepts in `settings.vapid_private_key`** (<https://github.com/web-push-libs/pywebpush/blob/2.0.3/pywebpush/__init__.py#L547-L560>, <https://github.com/web-push-libs/vapid/blob/master/python/py_vapid/__init__.py#L108-L149>):
  1. **Filesystem path** (`os.path.isfile(vapid_private_key)` → `Vapid.from_file`): PEM file (`-----BEGIN PRIVATE KEY-----` PKCS#8 or `-----BEGIN EC PRIVATE KEY-----` SEC1) or base64-encoded DER file.
  2. **Raw 32-byte private scalar string** (`Vapid.from_string`: `len(b64urldecode(pkey)) == 32` → `Vapid.from_raw`): 43-char unpadded (or 44-char `=`-padded) base64/base64url string (the format emitted by Node `web-push generate-vapid-keys` and `vapid::Key::to_private_raw()`).
  3. **Base64/base64url-encoded DER string without PEM header/footer lines** (`Vapid.from_string`: `len != 32` → `Vapid.from_der` → `load_der_private_key`): e.g., pasting the body lines of `private_key.pem` (PKCS#8 DER) into `.env`. *(Ironically, passing full `-----BEGIN PRIVATE KEY-----...` inline in an env var **fails** in `py_vapid`'s `from_string` because `from_string` strips `\n` without stripping `-----BEGIN...-----` armor!)*
- **What Rust `web-push` `0.11.0` accepts in `VapidSignatureBuilder`** (<https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/vapid/builder.rs#L1239-L1391>):
  1. `from_pem` / `from_pem_no_sub(R: Read)`: accepts **both** PKCS#8 PEM (`-----BEGIN PRIVATE KEY-----`) and SEC1 PEM (`-----BEGIN EC PRIVATE KEY-----`), reading bytes from `R` (not a file path — caller must open the file if `Path::new(k).is_file()`).
  2. `from_der` / `from_der_no_sub(R: Read)`: uses `sec1_decode::parse_der` (<https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/vapid/builder.rs#L1273>), so it accepts **SEC1 DER only — NOT PKCS#8 DER**!
  3. `from_base64` / `from_base64_no_sub(&str)`: uses `ct_codecs::Base64UrlSafeNoPadding::decode_to_vec(encoded, None)` + `ES256KeyPair::from_bytes` (<https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/vapid/builder.rs#L1318-L1321>), accepting **strictly unpadded base64url of a raw 32-byte scalar only**.

### 2.3 Content Encoding: `aes128gcm` vs `aesgcm` (RFC 8188, RFC 8291, RFC 8292)

- **`aes128gcm` (Standard — RFC 8188 + RFC 8291)**:
  - Default in both `pywebpush` (`content_encoding="aes128gcm"`, <https://github.com/web-push-libs/pywebpush/blob/2.0.3/pywebpush/__init__.py#L466>) and `web-push` (`ContentEncoding::Aes128Gcm`, <https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/http_ece.rs#L429-L435>).
  - Derives IKM via ECDH P-256 (`ua_public` = 65B `p256dh`, ephemeral `as_private`/`as_public`) + HKDF-SHA256 salted with 16B `auth` secret and info `"WebPush: info\0" || ua_public || as_public` (<https://www.rfc-editor.org/rfc/rfc8291#section-3.4>).
  - Places the 86-byte header `salt (16B) || rs (4B BE u32) || idlen (1B = 65) || keyid (65B uncompressed ephemeral pubkey)` directly at the start of the `application/octet-stream` body followed by a single `AEAD_AES_128_GCM` record with `0x02` delimiter (<https://www.rfc-editor.org/rfc/rfc8188#section-2.1>; <https://www.rfc-editor.org/rfc/rfc8291#section-4>).
  - Uses RFC 8292 VAPID header `Authorization: vapid t=<ES256-JWT>, k=<base64url-unpadded-65B-pubkey>` (<https://www.rfc-editor.org/rfc/rfc8292#section-3>; `web-push` `src/http_ece.rs:527-535`).
- **`aesgcm` (Deprecated Draft — DO NOT USE)**:
  - Pre-RFC draft encoding putting `Encryption: salt=...` and `Crypto-Key: dh=...;p256ecdsa=...` in HTTP headers (`pywebpush/__init__.py:253-268, 340-353`). RFC 8291 §4 mandates: *"An application server MUST NOT use other content encodings for push messages. ... The Content-Encoding header field therefore has exactly one value, which is 'aes128gcm'."* (<https://www.rfc-editor.org/rfc/rfc8291#section-4>).

### 2.4 `TTL`, `Urgency`, and `Topic` Headers (RFC 8030 §5.2–5.4)

| Header | RFC 8030 Rule | `app/notifications.py` (`pywebpush` `2.0.3`) | Rust `web-push` `0.11.0` (`WebPushMessageBuilder`) |
| --- | --- | --- | --- |
| `TTL` | **REQUIRED** non-negative integer seconds; push service MUST return `400` if omitted (`TTL: 0` = deliver immediately if online, else discard immediately; <https://www.rfc-editor.org/rfc/rfc8030#section-5.2>). | Omitted in `notify()` → `pywebpush` defaults `ttl=0`, sending **`TTL: 0`** (<https://github.com/web-push-libs/pywebpush/blob/2.0.3/pywebpush/__init__.py#L393-L395>, <https://github.com/web-push-libs/pywebpush/blob/2.0.3/pywebpush/__init__.py#L469>). | Defaults `ttl` to **`2_419_200` (28 days)** in `WebPushMessageBuilder::new` (<https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/message.rs#L451-L458>), **contradicting its own `set_ttl` doc comment**! |
| `Urgency` | Optional (`very-low` \| `low` \| `normal` \| `high`), defaults to `normal` when omitted (<https://www.rfc-editor.org/rfc/rfc8030#section-5.3>). | Omitted (not sent). | `urgency: None` default (not sent unless `set_urgency(Urgency::...)` is called; `src/clients/request_builder.rs:743-745`). |
| `Topic` | Optional, `<= 32` chars from RFC 4648 base64url alphabet `[A-Za-z0-9-_]`; coalesces pending offline messages (<https://www.rfc-editor.org/rfc/rfc8030#section-5.4>). | Omitted (client-side SW uses notification `tag: payload.category` instead, `static/sw.js:87`). | `topic: None` default; `set_topic` validates `len <= 32` & base64url chars, else `Err(WebPushError::InvalidTopic)` (`src/message.rs:495-506`). |

### 2.5 VAPID Claims (`sub`, `aud`, `exp`)

- **`aud`** (RFC 8292 §2, **REQUIRED**): origin (`scheme://host[:port]`) of the subscription `endpoint` (<https://www.rfc-editor.org/rfc/rfc8292#section-2>). Auto-populated by both `pywebpush` (`{}://{}`, `url.scheme`, `url.netloc` at `pywebpush/__init__.py:532-535`) and `web-push` (`VapidSigner::sign` at <https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/vapid/signer.rs#L1594-L1598>) — **except see Trap #4 below regarding non-standard ports!**
- **`exp`** (RFC 8292 §2, **REQUIRED**, **max 24h** from request time): both `pywebpush` (`int(time.time()) + 12 * 3600`, `pywebpush/__init__.py:542`) and `web-push` (`Duration::from_hours(12)`, <https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/vapid/builder.rs#L1365>) default to **now + 12 hours**, well within RFC 8292's 24-hour ceiling.
- **`sub`** (RFC 8292 §2.1, `mailto:` or `https:` contact URI): `app/notifications.py:149` passes `{"sub": settings.vapid_subject}` (default `"mailto:admin@example.com"`). In `web-push`, pass `sig_builder.add_claim("sub", settings.vapid_subject.as_str())`; if omitted, `VapidSigner` silently injects `"mailto:example@example.com"` (<https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/vapid/signer.rs#L1614-L1617>).

### 2.6 Expired Subscriptions (`404` / `410`) & Error Signalling

- **RFC 8030 §7.3**: mandates `404 (Not Found)` when pushing to an expired subscription (<https://www.rfc-editor.org/rfc/rfc8030#section-7.3>); push services (FCM, Mozilla Autopush, APNs Web Push) also return `410 (Gone)` when unsubscribed.
- **Python (`pywebpush` + `app/notifications.py:152-159`)**:
  - `pywebpush` raises `WebPushException(..., response=response)` whenever `response.status_code > 202` (<https://github.com/web-push-libs/pywebpush/blob/2.0.3/pywebpush/__init__.py#L578-L585>).
  - `app/notifications.py` inspects `getattr(exc.response, "status_code", None)` and deletes the `PushSubscription` row **only on `404` or `410`**; all other status codes (e.g. `400`, `401`, `403`, `429`, `500`) log a warning and keep the row.
- **Rust (`web-push` `0.11.0` `request_builder::parse_response`, <https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/clients/request_builder.rs#L769-L793>)**:
  - `200..=299` (`is_success()`, e.g. `201 Created` / `202 Accepted` per RFC 8030 §5–5.1) → `Ok(())`
  - `404 Not Found` → `Err(WebPushError::EndpointNotFound(ErrorInfo))` → **prune subscription**
  - `410 Gone` → `Err(WebPushError::EndpointNotValid(ErrorInfo))` → **prune subscription**
  - `400` → `BadRequest(ErrorInfo)` | `401` → `Unauthorized(ErrorInfo)` | `413` → `PayloadTooLarge` | `500..=599` → `ServerError { retry_after, info }` | `403` / `429` / others → `Other(ErrorInfo)` → **log warning, keep subscription**.

---

## 3. Semantic Traps

1. **`TTL: 0` in `pywebpush` vs `TTL: 2_419_200` (28 Days) + Misleading Docstring in `web-push`**:
   - `app/notifications.py` omits `ttl`, causing `pywebpush` to send `TTL: 0` (`pywebpush/__init__.py:393-395, 469`), whereas `WebPushMessageBuilder::new` in `web-push` `0.11.0` sets `ttl: 2_419_200` (28 days) even though `set_ttl`'s rustdoc falsely claims unset messages are deleted immediately (<https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/message.rs#L451-L463>). Set `builder.set_ttl(0)` for exact wire parity with Python, or explicitly choose e.g. `86_400` (24h) as a documented improvement.
2. **Reusing Stored `VAPID_PRIVATE_KEY` Across All Formats `pywebpush` Accepts**:
   - Existing deployments may have set `VAPID_PRIVATE_KEY` to (a) a PEM file path (`private_key.pem` from `vapid --gen`), (b) a 43/44-char raw 32-byte scalar, (c) an inline PEM string, or (d) single-line base64 PKCS#8 DER copied from `private_key.pem`!
   - In `web-push` `0.11.0`: `from_base64_no_sub` rejects `=` padding, `+`/`/`, PEM, and DER; `from_der_no_sub` **rejects PKCS#8 DER** (`sec1_decode::parse_der` only supports SEC1 DER, <https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/vapid/builder.rs#L1273>); `from_pem_no_sub` does not open file paths.
   - **Solution (shown in §5)**: write a unified key loader that checks `Path::new(k).is_file()` → `-----BEGIN` PEM → base64url decode (`==` stripped, `+/` normalized to `-_`): if 32 bytes use `from_base64_no_sub`, else try `from_der_no_sub` (SEC1 DER) and fall back to wrapping in `-----BEGIN PRIVATE KEY-----\n...\n-----END PRIVATE KEY-----` for `from_pem_no_sub` (PKCS#8 DER)!
3. **`VAPID_PUBLIC_KEY` (`applicationServerKey`) Padding & Key-Pair Mismatch**:
   - RFC 8292 §3.2/§4.1 requires the 65-byte uncompressed public key (`0x04 || X || Y`) as **unpadded** `base64url` (87 chars). While `NotificationsSection.tsx:16-21` tolerates `=` padding on the frontend, `GET /api/v1/push/vapid-public-key` returns `settings.vapid_public_key` verbatim (`app/routers/notifications.py:35`). Verify at startup that `PartialVapidSignatureBuilder::get_public_key()` matches `settings.vapid_public_key` (warn if mismatched).
4. **Port Stripping & `.unwrap()` Panic in `web-push` `VapidSigner` `aud` Calculation**:
   - `VapidSigner::sign` builds `aud` via `format!("{}://{}", endpoint.scheme_str().unwrap(), endpoint.host().unwrap())` (<https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/vapid/signer.rs#L1596>), which **drops `:port`** (violating RFC 8292 §2 origin serialization on non-default ports such as local test servers `http://127.0.0.1:8080/...`, whereas `pywebpush` uses `url.netloc` which keeps `:port`) and **panics** if a stored `endpoint` URI lacks a scheme/host! Always pre-validate `endpoint` as an `http`/`https` `Uri` and explicitly set `sig_builder.add_claim("aud", format!("{scheme}://{authority}"))`.
5. **Base64 Padding Rejection on Client `p256dh` / `auth` Keys**:
   - `pywebpush` re-pads `p256dh` and `auth` (`pywebpush/__init__.py:180-188, 194-196`), whereas `web-push` uses `Base64UrlSafeNoPadding::decode_to_vec(..., None)` (`src/message.rs:509-512`), failing with `InvalidCryptoKeys` if a browser/client sent `=` padding. Strip trailing `'='` on `p256dh` and `auth` before building `SubscriptionInfo`.
6. **Hardcoded 3,052-Byte Plaintext Cap in `web-push` `0.11.0`**:
   - Despite comments claiming 3,800 or 3,070 chars (and RFC 8291 §4 allowing 3,993 bytes), `HttpEce::encrypt` rejects `content.len() > 3052` with `WebPushError::PayloadTooLarge` (<https://github.com/pimeys/rust-web-push/blob/v0.11.0/src/http_ece.rs#L478-L480>). Keep `PushPayload` JSON under 3,052 UTF-8 bytes.
7. **No Timeout in Bundled `web-push` Clients + `http 0.2` vs `http 1.x`**:
   - Both `IsahcWebPushClient` and `HyperWebPushClient` never time out (`src/clients/mod.rs:693`) and pull in `curl-sys` or `hyper 0.14`. Use `web-push` with `default-features = false` + `request_builder::{build_request, parse_response}` bridged to `reqwest 0.12` (translating `http 0.2` headers/status to `reqwest` `http 1.x` in ~15 lines) with a per-request timeout (e.g. 10s), catching `reqwest::Error` per subscription so one dead host never aborts the loop (fixing `app/notifications.py:145`'s uncaught `requests.RequestException` bug).

---

## 4. Recommended Crate + Version

```toml
[dependencies]
web-push = { version = "0.11.0", default-features = false }
http_02 = { package = "http", version = "0.2" } # request_builder uses http 0.2 (axum 0.8 uses http 1.x)
base64 = "0.22" # or ct-codecs for stripping/re-encoding VAPID keys if needed
```

*(Note: ensure OpenSSL dev headers/libs exist in the Docker builder and Windows dev environment for transitive `ece 2.4.2`; if pure-Rust zero-OpenSSL builds are required later, swap the builder layer to `web-push-native = "0.5.0"`.)*

---

## 5. Suggested Rust Code Sketch

```rust
use base64::{Engine as _, engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD}};
use std::path::Path;
use std::time::Duration;
use web_push::{
    ContentEncoding, PartialVapidSignatureBuilder, SubscriptionInfo, VapidSignatureBuilder,
    WebPushError, WebPushMessageBuilder, request_builder,
};

/// Loads any `VAPID_PRIVATE_KEY` accepted by `pywebpush`/`py_vapid`:
/// PEM/DER file path, inline PKCS#8/SEC1 PEM, raw 32-byte base64/base64url, or base64 DER.
pub fn load_vapid_key(raw_cfg: &str) -> Result<PartialVapidSignatureBuilder, WebPushError> {
    let trimmed = raw_cfg.trim();
    if Path::new(trimmed).is_file() {
        let bytes = std::fs::read(trimmed)?;
        if bytes.windows(10).any(|w| w == b"-----BEGIN") {
            return VapidSignatureBuilder::from_pem_no_sub(bytes.as_slice());
        }
        return load_vapid_key(&String::from_utf8_lossy(&bytes));
    }
    if trimmed.contains("-----BEGIN") {
        return VapidSignatureBuilder::from_pem_no_sub(trimmed.as_bytes());
    }
    let normalized: String = trimmed
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '=')
        .map(|c| match c { '+' => '-', '/' => '_', _ => c })
        .collect();
    let decoded = URL_SAFE_NO_PAD
        .decode(&normalized)
        .map_err(|_| WebPushError::InvalidCryptoKeys)?;
    if decoded.len() == 32 {
        return VapidSignatureBuilder::from_base64_no_sub(&normalized);
    }
    if let Ok(b) = VapidSignatureBuilder::from_der_no_sub(decoded.as_slice()) {
        return Ok(b); // SEC1 DER
    }
    // PKCS#8 DER (e.g. body of `vapid --gen`'s `private_key.pem`) wrapped back into PEM:
    let pem = format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        STANDARD.encode(&decoded)
    );
    VapidSignatureBuilder::from_pem_no_sub(pem.as_bytes())
}

pub enum PushOutcome {
    Sent,
    PruneSubscription, // 404 EndpointNotFound or 410 EndpointNotValid
    TransientFailure(String),
}

pub async fn send_push_once(
    http: &reqwest::Client,
    vapid: &PartialVapidSignatureBuilder,
    vapid_subject: &str,
    endpoint: &str,
    p256dh: &str,
    auth: &str,
    payload_json: &str,
) -> PushOutcome {
    let sub = SubscriptionInfo::new(
        endpoint,
        p256dh.trim().trim_end_matches('='),
        auth.trim().trim_end_matches('='),
    );
    let uri: http_02::Uri = match endpoint.parse() {
        Ok(u) if u.scheme_str().is_some() && u.authority().is_some() => u,
        _ => return PushOutcome::TransientFailure("invalid subscription endpoint URI".into()),
    };
    let aud = format!("{}://{}", uri.scheme_str().unwrap(), uri.authority().unwrap());

    let mut sig_builder = vapid.clone().add_sub_info(&sub);
    sig_builder.add_claim("aud", aud); // Preserves `:port` (fixes web-push host-only bug)
    sig_builder.add_claim("sub", vapid_subject);
    let sig = match sig_builder.build() {
        Ok(s) => s,
        Err(e) => return PushOutcome::TransientFailure(e.to_string()),
    };

    let mut msg_builder = WebPushMessageBuilder::new(&sub);
    msg_builder.set_ttl(0); // Match pywebpush default TTL=0 (web-push defaults to 2_419_200!)
    msg_builder.set_payload(ContentEncoding::Aes128Gcm, payload_json.as_bytes());
    msg_builder.set_vapid_signature(sig);

    let raw_req: http_02::Request<Vec<u8>> = match msg_builder.build() {
        Ok(m) => request_builder::build_request(m),
        Err(e) => return PushOutcome::TransientFailure(e.to_string()),
    };

    let mut req = http.post(raw_req.uri().to_string()).timeout(Duration::from_secs(10));
    for (name, val) in raw_req.headers() {
        if let Ok(v) = val.to_str() {
            req = req.header(name.as_str(), v);
        }
    }
    let resp = match req.body(raw_req.into_body()).send().await {
        Ok(r) => r,
        Err(e) => return PushOutcome::TransientFailure(e.to_string()),
    };
    let status = http_02::StatusCode::from_u16(resp.status().as_u16()).unwrap();
    let body = resp.bytes().await.map(|b| b.to_vec()).unwrap_or_default();

    match request_builder::parse_response(status, body) {
        Ok(()) => PushOutcome::Sent,
        Err(WebPushError::EndpointNotFound(_) | WebPushError::EndpointNotValid(_)) => {
            PushOutcome::PruneSubscription
        }
        Err(e) => PushOutcome::TransientFailure(e.to_string()),
    }
}
```
