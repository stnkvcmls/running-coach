# `cryptography.fernet.Fernet` → Rust `fernet` Research

## Primary Sources Consulted

- **Fernet Specification**:
  - Fernet Spec (`0x80`): <https://github.com/fernet/spec/blob/master/Spec.md> (test vectors: <https://github.com/fernet/spec/blob/master/generate.json>, <https://github.com/fernet/spec/blob/master/verify.json>, <https://github.com/fernet/spec/blob/master/invalid.json>)
  - RFC 4648 §5 (`base64url` encoding): <https://www.rfc-editor.org/rfc/rfc4648#section-5>
  - RFC 5652 §6.3 (PKCS#7 / CMS block padding): <https://www.rfc-editor.org/rfc/rfc5652#section-6.3>
- **Python `cryptography` (repo pins `cryptography>=42.0.0`, `.venv2` has `50.0.2`)**:
  - Official docs: <https://cryptography.io/en/latest/fernet/> (source: <https://github.com/pyca/cryptography/blob/main/docs/fernet.rst>)
  - Implementation: <https://github.com/pyca/cryptography/blob/50.0.2/src/cryptography/fernet.py> (verified line-for-line against `.venv2/Lib/site-packages/cryptography/fernet.py`, lines 1–240)
- **Rust `fernet` crate (`0.2.2`)**:
  - Crates.io: <https://crates.io/crates/fernet> (`max_stable_version = "0.2.2"`)
  - Docs.rs: <https://docs.rs/fernet/0.2.2/fernet/>
  - Repository source (`0.2.2` tag): <https://github.com/mozilla-services/fernet-rs/blob/0.2.2/Cargo.toml>, <https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs> (lines 1–667), and bundled spec test vectors <https://github.com/mozilla-services/fernet-rs/tree/0.2.2/tests>

---

## 1. Source of Truth in This Repository

All Fernet usage in the Python application is centralized in `app/crypto.py` to encrypt/decrypt per-user Garmin passwords stored in `users.garmin_password_encrypted`:

| Location (`file:line`) | Python Symbol / Usage | Exact Runtime Behavior |
| --- | --- | --- |
| `requirements.txt:17` | `cryptography>=42.0.0` | Installed in `.venv2` as `cryptography==50.0.2`. |
| `app/config.py:47` & `.env.example:17-18,25` | `encryption_key: str = ""` (`ENCRYPTION_KEY`) | Loaded via `pydantic-settings` (`app/config.py:63`). Generated once by operators with `Fernet.generate_key().decode()`. |
| `app/models.py:53` | `User.garmin_password_encrypted = Column(Text, nullable=True)` | Stores URL-safe base64 Fernet token string (`str`) in SQLite `TEXT`. |
| `app/crypto.py:16-18` | `is_configured() -> bool` | `return bool(settings.encryption_key)` — checks **non-empty string truthiness only**, *not* whether the key is valid 32-byte base64url. |
| `app/crypto.py:21-28` | `_fernet() -> Fernet` | Raises `RuntimeError` if `not settings.encryption_key`; otherwise constructs `Fernet(key.encode() if isinstance(key, str) else key)` fresh on each call. |
| `app/crypto.py:31-33` | `encrypt(plaintext: str) -> str` | `_fernet().encrypt(plaintext.encode()).decode()` — UTF-8 encodes plaintext, returns ASCII/UTF-8 base64url token string. |
| `app/crypto.py:36-38` | `decrypt(ciphertext: str) -> str` | `_fernet().decrypt(ciphertext.encode()).decode()` — calls `Fernet.decrypt(token, ttl=None)` (no TTL passed), UTF-8 decodes plaintext. |
| `app/garmin_sync.py:61-63` | `_user_credentials(user)` | Calls `crypto.decrypt(user.garmin_password_encrypted)` when truthy; falls back to `settings.garmin_password` when `None`/`""`. |
| `app/garmin_sync.py:148-152, 199` | `_store_credentials(...)` | Encrypts password via `crypto.encrypt(password)` after interactive connect (`172`) or MFA completion (`187`). |
| `app/garmin_sync.py:299-306` | `seed_bootstrap_user()` | On startup (`app/main.py:680-683`), encrypts `settings.garmin_password` if `crypto.is_configured()`. Catches broad `Exception` (`305`) and logs without aborting startup if `ENCRYPTION_KEY` is malformed. |
| `app/routers/settings.py:233-248` | `POST /api/v1/garmin-credentials` | If `not crypto.is_configured()`, raises `HTTPException(400, "Server is missing ENCRYPTION_KEY; set it before connecting Garmin.")`. If `ENCRYPTION_KEY` is non-empty but invalid, `Fernet(key)` raises `ValueError`, caught by `except Exception as exc:` (`245-247`) → `HTTPException(400, f"Garmin login failed: {exc}")`. |
| `app/main.py:171, 178-193` | `_authenticate_or_flag(user)` | Catches `(GarminConnectAuthenticationError, InvalidToken)` (`181`) → logs traceback and calls `mark_garmin_needs_reauth(user.id, True)` (`183`, which also sends a `"reauth"` Web Push notification at `app/garmin_sync.py:248`). Any other exception (e.g., `RuntimeError` if `ENCRYPTION_KEY` was cleared, or `ValueError` if malformed) hits `except Exception` (`188`) and logs a transient warning *without* setting `garmin_needs_reauth`. |
| `tests/test_garmin_connect.py:22-60` | Unit tests for `app/crypto.py` | Verifies round-trip (`45-46`), `is_configured()` returning `True` for `"abc"` (`49-53`), and `RuntimeError` when `encryption_key == ""` (`56-59`). |

---

## 2. Findings (All Claims Sourced)

### 2.1 Fernet Token & Key Wire Format

Per the Fernet specification (<https://github.com/fernet/spec/blob/master/Spec.md>) and Python `cryptography.fernet.Fernet` (<https://github.com/pyca/cryptography/blob/50.0.2/src/cryptography/fernet.py#L38-L85>):

1. **Key format**:
   - 32 raw bytes (`256` bits) concatenated as `Signing-key (16 bytes / 128 bits) ‖ Encryption-key (16 bytes / 128 bits)` (<https://github.com/fernet/spec/blob/master/Spec.md#key-format>).
   - Encoded with RFC 4648 §5 URL-safe base64 (`-` and `_` instead of `+` and `/`) **with `=` padding**: 32 bytes always encodes to **44 ASCII characters** ending in a single `=` (`cryptography/fernet.py:39-55`, <https://github.com/pyca/cryptography/blob/50.0.2/src/cryptography/fernet.py#L39-L55>; `fernet-rs/src/lib.rs:170-193, 664-666`, <https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L170-L193>).
2. **Token format**:
   - RFC 4648 §5 `base64url` encoding (with `=` padding) of:
     $$\text{Version (1B)} \;\|\; \text{Timestamp (8B)} \;\|\; \text{IV (16B)} \;\|\; \text{Ciphertext (}16k\text{ B, }k \ge 1\text{)} \;\|\; \text{HMAC (32B)}$$
     (<https://github.com/fernet/spec/blob/master/Spec.md#token-format>).
   - **Version**: single byte `0x80` (`128`), currently the only version in the spec (<https://github.com/fernet/spec/blob/master/Spec.md#version>).
   - **Timestamp**: 64-bit unsigned big-endian integer (`u64`) recording Unix epoch seconds in UTC when encrypted — visible in plaintext before decryption (<https://github.com/fernet/spec/blob/master/Spec.md#timestamp>; <https://cryptography.io/en/latest/fernet/#cryptography.fernet.Fernet.encrypt>).
   - **IV**: 16-byte (`128`-bit) random AES-CBC initialization vector from CSPRNG (`os.urandom(16)` in `cryptography/fernet.py:61`; `getrandom::getrandom(&mut iv)` in `fernet-rs/src/lib.rs:224`).
   - **Ciphertext**: plaintext padded to a multiple of 16 bytes using PKCS#7 (`1..=16` padding bytes, so `b""` pads to 16 bytes; <https://www.rfc-editor.org/rfc/rfc5652#section-6.3>), encrypted with AES-128-CBC using `Encryption-key` (`key[16..32]`) and `IV` (<https://github.com/fernet/spec/blob/master/Spec.md#generating>).
   - **HMAC**: 32-byte HMAC-SHA256 under `Signing-key` (`key[0..16]`) over the **raw binary bytes** `Version ‖ Timestamp ‖ IV ‖ Ciphertext` (not the base64 representation), verified in constant time before AES decryption (<https://github.com/fernet/spec/blob/master/Spec.md#hmac>; `cryptography/fernet.py:81-84, 129-135`; `fernet-rs/src/lib.rs:334, 364-368`).
   - Minimum decoded token length is `1 + 8 + 16 + 16 + 32 = 73` bytes (`100` base64url characters including `==`).

### 2.2 Rust Crate Compatibility & Bidirectional Interoperability

- **Crate & current version**: `fernet` **`0.2.2`** on crates.io (<https://crates.io/crates/fernet>) and docs.rs (<https://docs.rs/fernet/0.2.2/fernet/>), maintained at <https://github.com/mozilla-services/fernet-rs> (co-authored by Alex Gaynor, co-author of Python `cryptography`).
- **Bidirectional byte-compatibility (`Python -> Rust` and `Rust -> Python`)**: **Yes — 100% compatible in both directions.**
  - Both slice `signing_key = key[..16]` and `encryption_key = key[16..]` (<https://github.com/pyca/cryptography/blob/50.0.2/src/cryptography/fernet.py#L49-L50>; <https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L176-L180>).
  - Both apply PKCS#7 128-bit padding, AES-128-CBC, HMAC-SHA256 over `0x80 || current_time.to_be_bytes() || iv || ciphertext`, and emit padded RFC 4648 `URL_SAFE` base64 (<https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L254-L270>, <https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L664-L666>).
  - `fernet` `0.2.2` runs the official `fernet/spec` conformance vectors (`generate.json`, `verify.json`, `invalid.json`) in its test suite (`test_generate_vectors`, `test_verify_vectors`, `test_invalid_vectors` at <https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L471-L523>).
  - Existing `users.garmin_password_encrypted` values written by Python decrypt directly via `fernet::Fernet::decrypt`, and tokens written by `fernet::Fernet::encrypt` decrypt directly in Python `cryptography.fernet.Fernet.decrypt` (critical during incremental cutover behind the axum proxy per ADR-003/ADR-004).
- **Crypto backend Cargo features** (<https://github.com/mozilla-services/fernet-rs/blob/0.2.2/Cargo.toml#L18-L35>):
  - `default = ["openssl"]` links `openssl = "0.10"` (`openssl-sys`).
  - `rustcrypto = ["aes", "cbc", "sha2", "hmac", "subtle"]` uses pure-Rust crates with zero C dependencies and constant-time HMAC comparison via `subtle::ConstantTimeEq` (<https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L364-L368>), plus `Zeroize` on drop for key bytes (<https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L42-L47>).

### 2.3 TTL, Timestamps, and Clock Skew

| Operation / Rule | Python `cryptography.fernet.Fernet` (`50.0.2`) | Rust `fernet::Fernet` (`0.2.2`) |
| --- | --- | --- |
| Decrypt without TTL | `f.decrypt(token)` (`ttl=None`, <https://github.com/pyca/cryptography/blob/50.0.2/src/cryptography/fernet.py#L86-L92>) | `f.decrypt(token: &str)` (<https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L275-L281>) |
| Decrypt with TTL | `f.decrypt(token, ttl=secs)` (`ttl: int`) | `f.decrypt_with_ttl(token: &str, ttl_secs: u64)` (<https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L289-L295>) |
| Explicit mock clock | `f.encrypt_at_time(data, now)` / `f.decrypt_at_time(token, ttl, now)` — **`ttl` cannot be `None`** (`ValueError`, <https://github.com/pyca/cryptography/blob/50.0.2/src/cryptography/fernet.py#L94-L102>) | `f.encrypt_at_time(data, now)` / `f.decrypt_at_time(token, ttl: Option<u64>, now)` — **gated behind feature `fernet_danger_timestamps`** (<https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L217-L220>, <https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L310-L318>); allows `ttl = None` |
| Past expiry check (`ttl` set) | Fails (`InvalidToken`) when `timestamp + ttl < current_time` (`fernet.py:145-146`) | Fails (`Err(DecryptionError)`) when `timestamp + ttl < current_time` (`src/lib.rs:401-405`; note the doc comment at line 285 has a `>` typo, while the code uses `<`) |
| Future clock-skew check (`MAX_CLOCK_SKEW = 60`s) | Checked **ONLY when `ttl is not None`**: `current_time + 60 < timestamp` (`fernet.py:25, 143-150`) | Checked **UNCONDITIONALLY even when `ttl` is `None` (`decrypt()`)**: `current_time + 60 < timestamp` (<https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L39>, <https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L407-L409>) |
| Extract timestamp | `f.extract_timestamp(token) -> int` (verifies HMAC, `fernet.py:104-108`) | **Not provided** in `fernet` `0.2.2` |

### 2.4 Error Mapping (`Python` → `Rust`)

| Failure Condition | Python Exception (`cryptography` / `app/crypto.py`) | Rust Return Type (`fernet` `0.2.2` / `std`) | Required App Behavior |
| --- | --- | --- | --- |
| `ENCRYPTION_KEY` empty (`""`) | `RuntimeError` (`app/crypto.py:23-27`) | Custom `CryptoError::NotConfigured` | `400` pre-check on `POST /api/v1/garmin-credentials` (`settings.py:234-238`); transient warning in `_authenticate_or_flag` (`main.py:188`). |
| `ENCRYPTION_KEY` non-empty but invalid base64 or decoded length `!= 32` | `ValueError("Fernet key must be 32 url-safe base64-encoded bytes.")` (`cryptography/fernet.py:40-47`) | `Fernet::new(key)` returns **`Option::None`** (not `Result`, <https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L170-L185>) | Map `None` → `CryptoError::InvalidKey`: becomes `400` in `POST /api/v1/garmin-credentials`, logged & ignored in `seed_bootstrap_user`, transient warning in `_authenticate_or_flag`. |
| Bad token base64, version byte `!= 0x80`, truncated token, future skew `> 60s`, TTL expired, HMAC mismatch, bad CBC block/PKCS#7 padding | `cryptography.fernet.InvalidToken` (`cryptography/fernet.py:21-22, 118-168`) | `Fernet::decrypt(token)` returns **`Err(fernet::DecryptionError)`** (unit struct implementing `std::error::Error`, <https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L53-L62>) | Map `Err(DecryptionError)` → `CryptoError::InvalidToken`: caught in `_authenticate_or_flag` (`main.py:181-184`) to call `mark_garmin_needs_reauth(user_id, true)`. |
| Decrypted plaintext is not valid UTF-8 | `UnicodeDecodeError` (`app/crypto.py:38` `.decode()`) | `String::from_utf8(bytes)` returns `Err(std::string::FromUtf8Error)` | Map to non-`InvalidToken` error (Python `UnicodeDecodeError` is `ValueError`, not `InvalidToken`). |

---

## 3. Semantic Traps

1. **Unconditional Future Clock-Skew Check in Rust `Fernet::decrypt` (`MAX_CLOCK_SKEW = 60`s)**:
   - In Python `cryptography`, `decrypt(token, ttl=None)` (`app/crypto.py:38`) skips **all** timestamp checks (`cryptography/fernet.py:88-92, 143-150`).
   - In Rust `fernet` `0.2.2`, `Fernet::decrypt` still runs `if current_time + 60 < timestamp { return Err(DecryptionError); }` (<https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L407-L409>).
   - **Impact on this repo**: Never feed ADR-010's pinned `RC_FAKE_NOW` (`2026-06-23T18:30:00Z`) into `decrypt_at_time` against a database whose passwords were encrypted at a later wall-clock date, or decryption will fail with `DecryptionError` and falsely flag users with `garmin_needs_reauth = true`! Letting `Fernet::decrypt` read real `SystemTime::now()` avoids this as long as container clocks are NTP-synced within 60s.
2. **Base64 Padding & Whitespace Asymmetry Between Python `base64.urlsafe_b64decode` and Rust `fernet`**:
   - Both Python and Rust **emit** `=` padding when generating keys (`44` chars) and tokens (`cryptography/fernet.py:55,84`; `fernet-rs/src/lib.rs:664-666`).
   - On **decode**, Rust's `b64_decode_url` calls `URL_SAFE_NO_PAD.decode(input.trim_end_matches('='))` (<https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L660-L662>):
     - Rust **accepts unpadded** keys/tokens (43-char keys work in Rust, but **fail in Python** with `binascii.Error: Incorrect padding` → `ValueError` / `InvalidToken`!). Never strip `=` when storing tokens or keys that Python (or the Garmin sidecar) might read.
     - Python's `base64.urlsafe_b64decode` silently ignores embedded/trailing `\r`/`\n`/whitespace and even tolerates standard `+`/`/`, whereas Rust's `URL_SAFE_NO_PAD` strictly rejects whitespace (`\n`, `' '`) and `+`/`/`, returning `None` from `Fernet::new`! Trim trailing `\r\n` if loading `ENCRYPTION_KEY` from secret files, or match `.env` behavior carefully.
3. **`bytes` vs `&str` / `String` API Flip**:
   - Python `Fernet.generate_key() -> bytes`, `encrypt(bytes) -> bytes`, `decrypt(bytes | str) -> bytes` (`cryptography/fernet.py:54-92`), so `app/crypto.py` manually `.encode()`s and `.decode()`s at every boundary.
   - Rust `Fernet::new(&str) -> Option<Fernet>`, `Fernet::generate_key() -> String`, `Fernet::encrypt(&[u8]) -> String`, `Fernet::decrypt(&str) -> Result<Vec<u8>, DecryptionError>` (<https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L170-L281>): base64 keys/tokens are already `&str`/`String`, while plaintext is `&[u8]`/`Vec<u8>`.
4. **`is_configured()` Truthiness vs Key Validity (`tests/test_garmin_connect.py:49-53`)**:
   - `crypto.is_configured()` returns `True` whenever `settings.encryption_key` is non-empty — even for `"abc"` (`test_is_configured` explicitly asserts this).
   - Do **not** eagerly parse `Fernet::new(&settings.encryption_key).expect(...)` at process startup (which would crash startup on malformed `ENCRYPTION_KEY`, whereas `seed_bootstrap_user` at `app/garmin_sync.py:305` catches and logs), and do **not** implement `is_configured()` as `parsed_fernet.is_some()`. Check `!settings.encryption_key.is_empty()` for `is_configured()`, and validate lazily via `Fernet::new` in `encrypt`/`decrypt`.
5. **`MultiFernet` Limitations in `fernet` `0.2.2`**:
   - `app/crypto.py` uses single-key `Fernet` (and its module docstring explicitly notes key rotation is unsupported today). If key rotation via `MultiFernet` is ever added later, note that `fernet::MultiFernet` (<https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L65-L150>) **lacks `rotate()`, `decrypt_with_ttl()`, and `decrypt_at_time()`**, and `MultiFernet::new(vec![])` **panics** (`assert!(!keys.is_empty())`) instead of returning an error like Python's `ValueError`.
6. **Default Feature Pulls in C OpenSSL**:
   - Writing `fernet = "0.2.2"` without `default-features = false` enables `openssl = "0.10"`, breaking pure-Rust builds on Windows without a local OpenSSL installation (<https://github.com/mozilla-services/fernet-rs/blob/0.2.2/Cargo.toml#L18-L26>).
7. **Unchecked `timestamp + ttl` Addition in `fernet` `0.2.2` Debug Builds**:
   - In `_decrypt_parse` (<https://github.com/mozilla-services/fernet-rs/blob/0.2.2/src/lib.rs#L397-L405>), `timestamp` is read from the *unverified* token before HMAC validation, and `timestamp + ttl` can panic with integer overflow in debug builds when `ttl` is `Some(...)` and a crafted token sets `timestamp = u64::MAX`. Using `Fernet::decrypt` (`ttl = None`, matching `app/crypto.py:38`) skips line 402 completely and is unaffected.

---

## 4. Recommended Crate + Version

```toml
[dependencies]
fernet = { version = "0.2.2", default-features = false, features = ["rustcrypto"] }
```

---

## 5. Suggested Rust Code Sketch

```rust
use fernet::{DecryptionError, Fernet};
use std::string::FromUtf8Error;

#[derive(Debug)]
pub enum CryptoError {
    NotConfigured,
    InvalidKey,
    InvalidToken,
    InvalidUtf8(FromUtf8Error),
}

impl std::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotConfigured => write!(
                f,
                "encryption_key (ENCRYPTION_KEY) is not configured; cannot encrypt/decrypt Garmin credentials."
            ),
            Self::InvalidKey => write!(f, "Fernet key must be 32 url-safe base64-encoded bytes."),
            Self::InvalidToken => write!(f, "Invalid Fernet token"),
            Self::InvalidUtf8(e) => write!(f, "Decrypted credential is not valid UTF-8: {e}"),
        }
    }
}

impl std::error::Error for CryptoError {}

/// Mirrors `app/crypto.py:is_configured` (non-empty check only; preserves `test_is_configured`).
pub fn is_configured(encryption_key: &str) -> bool {
    !encryption_key.is_empty()
}

fn build_fernet(encryption_key: &str) -> Result<Fernet, CryptoError> {
    if encryption_key.is_empty() {
        return Err(CryptoError::NotConfigured);
    }
    Fernet::new(encryption_key).ok_or(CryptoError::InvalidKey)
}

/// Mirrors `app/crypto.py:encrypt` — returns 44/100+ char padded base64url token for SQLite `TEXT`.
pub fn encrypt(encryption_key: &str, plaintext: &str) -> Result<String, CryptoError> {
    let f = build_fernet(encryption_key)?;
    Ok(f.encrypt(plaintext.as_bytes()))
}

/// Mirrors `app/crypto.py:decrypt` — `Err(CryptoError::InvalidToken)` maps to `needs_reauth = true`
/// in `_authenticate_or_flag`, while `NotConfigured` / `InvalidKey` remain transient config errors.
pub fn decrypt(encryption_key: &str, ciphertext: &str) -> Result<String, CryptoError> {
    let f = build_fernet(encryption_key)?;
    let bytes = f
        .decrypt(ciphertext)
        .map_err(|DecryptionError| CryptoError::InvalidToken)?;
    String::from_utf8(bytes).map_err(CryptoError::InvalidUtf8)
}
```
