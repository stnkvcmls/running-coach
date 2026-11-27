# Cloudflare Access JWT (`PyJWT`) → Rust `jsonwebtoken` Research

## Primary Sources Consulted

- **Cloudflare One / Cloudflare Access Official Documentation**:
  - Validate JWTs: <https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/validating-json/>
  - Application token structure & claims: <https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/application-token/>
  - Authorization cookie (`CF_Authorization`, `CF_Binding`): <https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/>
- **Python `PyJWT` (repo pins `PyJWT[crypto]>=2.8.0`, `.venv2` has `2.15.1`)**:
  - Official API docs: <https://pyjwt.readthedocs.io/en/stable/api.html> (source: <https://github.com/jpadilla/pyjwt/blob/master/docs/api.rst>)
  - Implementation (`2.15.1`, verified against `.venv2/Lib/site-packages/jwt/`):
    - `jwt/api_jwt.py` (lines 1–595): <https://github.com/jpadilla/pyjwt/blob/2.15.1/jwt/api_jwt.py>
    - `jwt/api_jws.py` (lines 1–485): <https://github.com/jpadilla/pyjwt/blob/2.15.1/jwt/api_jws.py>
    - `jwt/algorithms.py` (lines 500–692, `RSAAlgorithm.from_jwk`): <https://github.com/jpadilla/pyjwt/blob/2.15.1/jwt/algorithms.py>
    - `jwt/exceptions.py` (lines 1–113): <https://github.com/jpadilla/pyjwt/blob/2.15.1/jwt/exceptions.py>
    - `jwt/jwks_client.py` (lines 34–200, `PyJWKClient` reference): <https://github.com/jpadilla/pyjwt/blob/2.15.1/jwt/jwks_client.py>
- **Rust `jsonwebtoken` crate (`12.0.0`)**:
  - Crates.io: <https://crates.io/crates/jsonwebtoken> (`max_stable_version = "12.0.0"`, MSRV `1.88.0`, edition `2024`)
  - Docs.rs: <https://docs.rs/jsonwebtoken/12.0.0/jsonwebtoken/>
  - Repository source (`v12.0.0` tag): <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/Cargo.toml>, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/lib.rs>, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/validation.rs>, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/decoding.rs>, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/jwk.rs>, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/errors.rs>, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/header.rs>, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/crypto/mod.rs>

---

## 1. Source of Truth in This Repository

| Location (`file:line`) | Python Symbol / Usage | Exact Runtime Behavior |
| --- | --- | --- |
| `requirements.txt:16` | `PyJWT[crypto]>=2.8.0` | Installed in `.venv2` as `PyJWT==2.15.1` + `cryptography==50.0.2`. |
| `app/config.py:43-54` & `.env.example:19-24` | `auth_enabled: bool = False`<br>`cf_access_team_domain: str = ""` (e.g. `"myteam.cloudflareaccess.com"`)<br>`cf_access_aud: str = ""`<br>`dev_user_email: str = ""`<br>`bind_host: str = "127.0.0.1"`<br>`allow_insecure_bind: bool = False` | Note `cf_access_team_domain` is configured **without** `https://` (`app/auth.py:26` prepends `https://`). |
| `app/main.py:42-75, 674` | `_check_security_config()` | Refuses startup (`RuntimeError`) when `not settings.auth_enabled` and `bind_host not in {"127.0.0.1", "::1", "localhost"}` unless `allow_insecure_bind` is `True`. |
| `app/auth.py:16-32` | `_jwks_cache`, `_jwks_fetched_at`, `_JWKS_TTL = 3600`, `_get_jwks()` | **Does NOT use `PyJWKClient`!** Uses a custom module-level dict cached for `3600`s (`time.time()`), fetched via `httpx.get(f"https://{settings.cf_access_team_domain}/cdn-cgi/access/certs", timeout=10)` + `resp.raise_for_status()`. |
| `app/auth.py:38-46` | `jwt.get_unverified_header(token)` + `RSAAlgorithm.from_jwk(json.dumps(k))` | Extracts `kid = header.get("kid")`, scans `jwks.get("keys", [])` for `k.get("kid") == kid`, parses RSA key via `RSAAlgorithm.from_jwk`. If no match, raises `HTTPException(401, detail="Unknown JWT key ID")`. |
| `app/auth.py:47-56` | `jwt.decode(token, public_key, algorithms=["RS256"], audience=settings.cf_access_aud)` | Calls `jwt.decode` with **no** `leeway`, **no** `issuer`, and **no** `options` kwargs. Catches `ExpiredSignatureError` → `401 "JWT expired"` and `InvalidTokenError` → `401 f"Invalid JWT: {exc}"`. |
| `app/auth.py:58-61` | `email = payload.get("email")` | If missing or `""`, raises `HTTPException(401, detail="JWT missing email claim")`. |
| `app/auth.py:64-71` | `_upsert_user(db, email)` | Finds `User` by `email` or auto-creates a new `User(email=email)` row on first request. |
| `app/auth.py:74-89` | `get_current_user(request, db)` | If `not settings.auth_enabled`: upserts `dev_user_email or garmin_email or "dev@localhost"`. If `auth_enabled`: reads `request.headers.get("Cf-Access-Jwt-Assertion")` (**header only; ignores `CF_Authorization` cookie**); if missing/empty, raises `HTTPException(401, detail="Missing Cf-Access-Jwt-Assertion header")`. |
| `app/api.py:16-20` & `app/routers/*.py` | `api_router = APIRouter(prefix="/api/v1", dependencies=[Depends(get_current_user)])` | Protects every `/api/v1/*` route (including `GET /api/v1/me` at `app/routers/settings.py:54-56`); `/sw.js`, `/static/*`, `/assets/*`, and SPA HTML routes (`app/main.py:785-823`) are unauthenticated. |
| `tests/test_auth.py:1-147` | Identity layer unit tests | Tests `_upsert_user`, `auth_enabled=False` fallback chain, `401` on missing `Cf-Access-Jwt-Assertion` header, user auto-creation on valid token, and `GET /api/v1/me`. |

---

## 2. Findings (All Claims Sourced)

### 2.1 Cloudflare Access JWT Specification (Official Docs)

1. **Token transport (`Cf-Access-Jwt-Assertion` header vs `CF_Authorization` cookie)**:
   - Cloudflare sends the signed application token on every authenticated proxied request in the `Cf-Access-Jwt-Assertion` HTTP request header (<https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/validating-json/>).
   - Browser sessions also carry the application token in the `CF_Authorization` cookie on the protected application domain (distinct from the global SSO `CF_Authorization` cookie on `<team>.cloudflareaccess.com` and the edge-stripped `CF_Binding` cookie; <https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/>).
   - **Cloudflare explicitly recommends validating the `Cf-Access-Jwt-Assertion` header** rather than the `CF_Authorization` cookie because the cookie is not guaranteed to be sent (e.g., non-browser/service-token requests; <https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/validating-json/>). `app/auth.py:84` follows this recommendation and reads only the header.
2. **JWKS endpoint & key rotation**:
   - URL: `https://<your-team-name>.cloudflareaccess.com/cdn-cgi/access/certs` (<https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/validating-json/#access-signing-keys>).
   - Response JSON includes `"keys"` (JWK array of **two** RSA keys with `"kty": "RSA"`, `"alg": "RS256"`, `"use": "sig"`, `"kid"`, `"e"`, `"n"` — current key + previous key), `"public_cert"`, and `"public_certs"`.
   - Cloudflare rotates signing keys every **6 weeks** by default (or manually via API), keeping the previous key valid for **7 days** after rotation; origins must match the JWT header's `kid` against `keys` rather than hardcoding a key or reading `public_cert` (<https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/validating-json/#access-signing-keys>).
3. **Header, algorithm, and payload claims**:
   - Header: `{"alg": "RS256", "kid": "<hex>", "typ": "JWT"}` (<https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/application-token/#header>).
   - Identity-based payload claims (<https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/application-token/#identity-based-authentication>):
     - `aud`: JSON array of strings (`["<64-hex-char AUD tag>"]`) identifying the Access application.
     - `iss`: `"https://<your-team-name>.cloudflareaccess.com"` (Cloudflare docs instruct origins to verify `iss` matches the expected team domain URL).
     - `email`: authenticated user's email address (`str`). *(Absent on Service Token auth, which sets `"common_name"` and `"sub": ""` instead — <https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/application-token/#service-token-authentication>.)*
     - `exp`, `iat`, `nbf`: Unix timestamps (`int`; `nbf` is present on identity tokens, omitted in Cloudflare's service-token example).
     - `sub`, `type` (`"app"`), `identity_nonce`, `country`.

### 2.2 Exact `PyJWT` Options Used by `app/auth.py` vs `jsonwebtoken` `12.0.0` Equivalents

| Concern | `app/auth.py` + `PyJWT` `2.15.1` Effective Behavior | Exact `jsonwebtoken` `12.0.0` Equivalent |
| --- | --- | --- |
| Crypto backend | `PyJWT[crypto]` uses `cryptography` (`RSAAlgorithm`, `jwt/algorithms.py:502-692`) | **Must enable Cargo feature `rust_crypto` or `aws_lc_rs`** (`default = ["use_pem"]` has **no** crypto provider and **panics at runtime** on `decode()`; <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/Cargo.toml#L55-L66>, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/crypto/mod.rs#L123-L136>, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/crypto/mod.rs#L230-L241>). |
| Unverified header & `kid` | `header = jwt.get_unverified_header(token)`; `kid = header.get("kid")` (`app/auth.py:38-39`; `jwt/api_jws.py:315-325`) | `let header = jsonwebtoken::decode_header(token)?;` → `header.kid: Option<String>` (<https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/decoding.rs#L350-L355>, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/header.rs#L1448>). |
| JWKS caching | Custom global dict cached for `_JWKS_TTL = 3600`s via `httpx.get(..., timeout=10)` (`app/auth.py:16-32`). *(Note: `PyJWKClient` is **not** used; for comparison, `PyJWKClient` defaults to `lifespan=300`s + `cooldown_duration=30`s forced refresh on unknown `kid`, `jwt/jwks_client.py:35-98`.)* | `tokio::sync::RwLock<Option<(Instant, JwkSet)>>` with `Duration::from_secs(3600)` fetched via `reqwest::Client` (`timeout = 10s`), deserialized directly into `jsonwebtoken::jwk::JwkSet` (<https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/jwk.rs#L1055-L1068>). |
| JWK lookup & RSA key parse | Linear scan `k.get("kid") == kid` + `RSAAlgorithm.from_jwk(json.dumps(k))` (`app/auth.py:41-44`; `jwt/algorithms.py:611-680`) | `jwk_set.find(&kid)` → `Option<&Jwk>` (<https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/jwk.rs#L1063-L1067>) + `DecodingKey::from_jwk(jwk)` (<https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/decoding.rs#L226-L247>). |
| `algorithms` | `algorithms=["RS256"]` (`app/auth.py:50`) | `let mut v = Validation::new(Algorithm::RS256);` (`v.algorithms == vec![Algorithm::RS256]`; note `Validation::default()` uses `HS256`! <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/validation.rs#L269-L324>). |
| `leeway` | Omitted → PyJWT default `leeway = 0` seconds (`jwt/api_jwt.py:320`) | `v.leeway = 0;` (**default in `Validation::new` is `60`s**, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/validation.rs#L201>, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/validation.rs#L285>). |
| `exp` validation | `verify_exp = True` default (`jwt/api_jwt.py:55, 409-410, 499-513`); `require = []` default | `v.validate_exp = true` (default `true`) + `"exp"` in `v.required_spec_claims` (default `{"exp"}`, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/validation.rs#L196>, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/validation.rs#L280-L288>). |
| `nbf` validation | `verify_nbf = True` default when `nbf` is present (`jwt/api_jwt.py:56, 406-407, 485-497`) | **Must set `v.validate_nbf = true;`** (**default in `Validation::new` is `false`**, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/validation.rs#L223>, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/validation.rs#L289>). |
| `iat` validation | `verify_iat = True` default when `iat` is present (`iat <= now + leeway`, `jwt/api_jwt.py:57, 403-404, 470-483`) | **Not built into `Validation`** (`src/validation.rs:341-353`); enforce manually on deserialized `Claims` if strict parity is desired. |
| `audience` | `audience=settings.cf_access_aud`, `verify_aud=True`, `strict_aud=False`: requires `"aud"` claim to exist and match (`str` or `list[str]` containing `cf_access_aud`, `jwt/api_jwt.py:515-563`) | `v.set_audience(&[&settings.cf_access_aud]);` **PLUS `v.set_required_spec_claims(&["exp", "aud"]);`** (accepts both JSON string and JSON string array; <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/validation.rs#L300-L317>, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/validation.rs#L375-L380>, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/validation.rs#L484-L510>). |
| `issuer` | **Omitted in `app/auth.py:47-52`** (`issuer=None` → PyJWT skips `iss` check, `jwt/api_jwt.py:568-569`) | Leave `v.iss = None` for exact Python parity, OR set `v.set_issuer(&[format!("https://{}", settings.cf_access_team_domain)])` + add `"iss"` to `required_spec_claims` if hardening per Cloudflare docs. |

---

## 3. Semantic Differences & Traps

1. **CRITICAL SECURITY + PARITY TRAP — `set_audience` Does NOT Require `"aud"` to Be Present in `jsonwebtoken`**:
   - In `PyJWT` (`jwt/api_jwt.py:529-532`, <https://github.com/jpadilla/pyjwt/blob/2.15.1/jwt/api_jwt.py#L529-L532>), passing `audience=settings.cf_access_aud` raises `MissingRequiredClaimError("aud")` if the token lacks an `"aud"` claim.
   - In `jsonwebtoken` `12.0.0` (`src/validation.rs:238-240, 484-510`, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/validation.rs#L484-L510>), `validation.set_audience(&[...])` only checks `"aud"` **if `"aud"` is present in the token**; if `"aud"` is omitted or `null`, `(TryParse::NotPresent, Some(_))` falls through to `_ => {}` and **succeeds**!
   - **Fix**: Always call `validation.set_required_spec_claims(&["exp", "aud"]);` (note `set_required_spec_claims` *replaces* the default `{"exp"}` set, so include `"exp"` explicitly; <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/validation.rs#L315-L317>).
2. **Runtime Panic Without Explicit Crypto Provider Feature in `jsonwebtoken` `12.0.0`**:
   - `jsonwebtoken` `12.0.0` defaults to `features = ["use_pem"]` with neither `rust_crypto` nor `aws_lc_rs` enabled (<https://github.com/Keats/jsonwebtoken/blob/v12.0.0/Cargo.toml#L55-L66>). It compiles cleanly, then **panics on the first `decode()` call** via `CryptoProvider::get_default()` (<https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/crypto/mod.rs#L230-L241>). Enable `features = ["rust_crypto"]` (pure Rust, no CMake/NASM needed on Windows) and optionally assert `jsonwebtoken::crypto::CryptoProvider::try_get_default().is_some()` at startup.
3. **Default `leeway` (`60`s vs `0`s) and Default `validate_nbf` (`false` vs `true`)**:
   - `Validation::new(Algorithm::RS256)` sets `leeway = 60` and `validate_nbf = false` (<https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/validation.rs#L285-L290>), whereas `PyJWT` defaults to `leeway = 0` and `verify_nbf = True` (<https://github.com/jpadilla/pyjwt/blob/2.15.1/jwt/api_jwt.py#L56>, <https://github.com/jpadilla/pyjwt/blob/2.15.1/jwt/api_jwt.py#L320>).
   - Also note the 1-second boundary difference: `PyJWT` rejects when `exp <= now - leeway` (`jwt/api_jwt.py:512`), whereas `jsonwebtoken` rejects when `exp < now - leeway` (`src/validation.rs:442-445`), and `jsonwebtoken` coerces float `exp`/`nbf` via `.round()` (`src/validation.rs:539-540`) while `PyJWT` truncates via `int()` (`jwt/api_jwt.py:492, 506`).
4. **`cf_access_team_domain` Has No `https://` Prefix in Repo Config**:
   - `.env.example:22` and `app/config.py:44` store `cf_access_team_domain = "myteam.cloudflareaccess.com"` (bare host), and `app/auth.py:26` builds `f"https://{settings.cf_access_team_domain}/cdn-cgi/access/certs"`. Meanwhile, Cloudflare's JWT `"iss"` claim is `"https://myteam.cloudflareaccess.com"` (<https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/application-token/#identity-based-authentication>). Also guard against an operator accidentally including `https://` or a trailing `/` in `CF_ACCESS_TEAM_DOMAIN`.
5. **All Auth Failures in This App Return HTTP `401` (Never `403`)**:
   - Cloudflare's reference snippets in `validating-json/` return `403` in JS/Python examples and `401` in Go (<https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/authorization-cookie/validating-json/#programmatic-verification>), whereas `app/auth.py` (`46, 54, 56, 60, 86`) **uniformly returns `401 Unauthorized`** for missing headers, unknown `kid`, expired tokens, invalid claims/signatures, and missing `email`. Preserve `401` per ADR-003.
6. **JWKS Cache Miss on Key Rotation & Uncaught JWKS Fetch Errors**:
   - `app/auth.py:21-31` caches JWKS for 1 hour (`3600`s) with **no** refresh-on-unknown-`kid` (unlike `PyJWKClient`'s `30`s cooldown refresh at `jwt/jwks_client.py:62-68, 96-98`). Because Cloudflare keeps rotated keys in `/certs` only *after* rotation, a newly rotated key arriving while an origin holds a pre-rotation cached JWKS fails with `401 "Unknown JWT key ID"` for up to 1 hour unless refreshed on unknown `kid` (with a cooldown, e.g. 30s, to prevent DoS on forged `kid`s).
   - Also note: if `_get_jwks()` fails (`httpx.HTTPError`) or `RSAAlgorithm.from_jwk` raises `InvalidKeyError` (`PyJWTError` subclass, *not* `InvalidTokenError`, <https://github.com/jpadilla/pyjwt/blob/2.15.1/jwt/exceptions.py#L59>), `app/auth.py` lets the exception bubble out as HTTP `500`.
7. **`decode_header` Uses Strict Unpadded `base64url` in `jsonwebtoken`**:
   - `PyJWT` tolerates up to two `=` padding chars on JWT segments (`jwt/api_jws.py:327-349`), whereas `jsonwebtoken` uses `base64::engine::general_purpose::URL_SAFE_NO_PAD` strictly per RFC 7515 (`src/serialization.rs:380-393`, <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/serialization.rs#L380-L393>). Real Cloudflare Access JWTs are unpadded RFC 7515 JWS tokens, so only synthetic padded test tokens are affected.
8. **`header.kid == None` Edge Case**:
   - In `app/auth.py:39-44`, if a token lacks `"kid"` (`kid is None`) and a JWK also lacked `"kid"`, `None == None` would match in Python. `JwkSet::find(&self, kid: &str)` requires `&str` and `jwk.common.key_id.is_some()` (<https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/jwk.rs#L1063-L1067>); explicitly map `header.kid == None` to `401 "Unknown JWT key ID"`.

---

## 4. Error Mapping Table (`app/auth.py` HTTP Status ↔ `PyJWT` ↔ `jsonwebtoken::errors::ErrorKind`)

All `ErrorKind` variants verified from <https://github.com/Keats/jsonwebtoken/blob/v12.0.0/src/errors.rs#L1098-L1151>:

| Failure Case | `PyJWT` Exception / Condition | `app/auth.py` Status & `detail` (`401`/`403`/`500`) | `jsonwebtoken` `12.0.0` `ErrorKind` / Rust Condition |
| --- | --- | --- | --- |
| Missing/empty `Cf-Access-Jwt-Assertion` header | `not token` (`app/auth.py:84-86`) | **401** `"Missing Cf-Access-Jwt-Assertion header"` *(never 403)* | Header missing or `.is_empty()` before `decode_header` |
| Malformed JWT structure (`!= 3` dot segments, bad `crit`/`b64` header) | `DecodeError` / `InvalidTokenError` (`api_jws.py:252-274`) | **401** `f"Invalid JWT: {exc}"` | `ErrorKind::InvalidToken` |
| Invalid base64url in header/payload/signature | `DecodeError` (`api_jws.py:327-350`) | **401** `f"Invalid JWT: {exc}"` | `ErrorKind::Base64(base64::DecodeError)` |
| Invalid UTF-8 or malformed JSON in header/claims | `DecodeError` (`api_jwt.py:297-303`) | **401** `f"Invalid JWT: {exc}"` | `ErrorKind::Json(_)` / `ErrorKind::Utf8(_)` |
| Unrecognized header `alg` string (e.g. `"none"` or `"bogus"`) | `InvalidAlgorithmError` (`DecodeError` / `InvalidTokenError`) | **401** `f"Invalid JWT: {exc}"` | `ErrorKind::Json(_)` during `Header` deserialize (`Algorithm` enum rejects `"none"`, `src/algorithms.rs:287-317`) |
| Disallowed `alg` in header (e.g. `"HS256"` / `"RS384"` when expecting `"RS256"`) | `InvalidAlgorithmError` | **401** `f"Invalid JWT: {exc}"` | `ErrorKind::InvalidAlgorithm` (`src/decoding.rs:296-298`) |
| Missing `kid` or `kid` not in JWKS `keys` | `public_key is None` (`app/auth.py:45-46`) | **401** `"Unknown JWT key ID"` | `header.kid.is_none()` or `jwk_set.find(kid).is_none()` |
| Malformed JWK in `/certs` response | `InvalidKeyError` (`PyJWTError`, *not* `InvalidTokenError`!) | **500** uncaught in Python (or map to **401**/**502**) | `DecodingKey::from_jwk` → `ErrorKind::InvalidKeyFormat`, `ErrorKind::Base64(_)`, `ErrorKind::InvalidRsaKey(_)`, `ErrorKind::UnsupportedAlgorithm` |
| RSA signature mismatch | `InvalidSignatureError` (`DecodeError` subclass) | **401** `f"Invalid JWT: {exc}"` | `ErrorKind::InvalidSignature` (`src/decoding.rs:378-380`) |
| Token expired (`exp`) | `ExpiredSignatureError` (`app/auth.py:53-54`) | **401** `"JWT expired"` | `ErrorKind::ExpiredSignature` (`src/validation.rs:442-445`) |
| Token not yet valid (`nbf > now + leeway`) | `ImmatureSignatureError` (`InvalidTokenError` subclass) | **401** `f"Invalid JWT: {exc}"` | `ErrorKind::ImmatureSignature` (when `validate_nbf = true`, `src/validation.rs:448-451`) |
| Future or non-integer `iat` | `ImmatureSignatureError` / `InvalidIssuedAtError` | **401** `f"Invalid JWT: {exc}"` | Manual check on `Claims.iat` (`Validation` ignores `iat`) |
| Non-numeric `exp` / `nbf` or non-string `aud` / `iss` / `sub` | `DecodeError` / `InvalidAudienceError` / `InvalidIssuerError` / `InvalidSubjectError` | **401** `f"Invalid JWT: {exc}"` | `ErrorKind::InvalidClaimFormat(String)` (`src/validation.rs:430-492`) |
| Missing `"aud"` (or `"exp"` / `"iss"`) | `MissingRequiredClaimError("aud")` (`InvalidTokenError` subclass) | **401** `f"Invalid JWT: {exc}"` | `ErrorKind::MissingRequiredClaim(String)` (requires `"aud"` in `required_spec_claims`!) |
| `"aud"` does not contain `cf_access_aud` | `InvalidAudienceError` (`InvalidTokenError` subclass) | **401** `f"Invalid JWT: {exc}"` | `ErrorKind::InvalidAudience` (`src/validation.rs:493-508`) |
| `"iss"` mismatch (if enabled) | `InvalidIssuerError` (`InvalidTokenError` subclass) | **401** `f"Invalid JWT: {exc}"` | `ErrorKind::InvalidIssuer` (`src/validation.rs:468-477`) |
| Missing or empty `"email"` claim (e.g. CF Service Token) | `not payload.get("email")` (`app/auth.py:58-60`) | **401** `"JWT missing email claim"` | `claims.email.as_deref().unwrap_or("").is_empty()` |
| JWKS HTTP fetch failure / timeout | `httpx.HTTPError` (`app/auth.py:27-28`) | **500** uncaught in Python | `reqwest::Error` → HTTP `500` (or `502`) |

---

## 5. Recommended Crate + Version

```toml
[dependencies]
jsonwebtoken = { version = "12.0.0", default-features = false, features = ["rust_crypto"] }
```

*(Note: `rust/app/Cargo.toml` already uses `edition = "2024"`, `axum = "0.8"`, `reqwest = "0.12"`, and `tokio = "1"`, matching `jsonwebtoken` `12.0.0`'s `edition = "2024"` / MSRV `1.88.0`.)*

---

## 6. Suggested Rust Code Sketch

```rust
use axum::http::{HeaderMap, StatusCode};
use jsonwebtoken::{
    Algorithm, DecodingKey, Validation, decode, decode_header,
    errors::ErrorKind,
    jwk::JwkSet,
};
use serde::Deserialize;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

const JWKS_TTL: Duration = Duration::from_secs(3600);
const JWKS_REFRESH_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
struct CfAccessClaims {
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    iat: Option<f64>,
}

pub struct CfAccessVerifier {
    certs_url: String,
    aud: String,
    http: reqwest::Client,
    cache: RwLock<Option<(Instant, JwkSet)>>,
}

impl CfAccessVerifier {
    pub fn new(team_domain: &str, aud: String) -> Self {
        let host = team_domain
            .trim_start_matches("https://")
            .trim_end_matches('/');
        Self {
            certs_url: format!("https://{host}/cdn-cgi/access/certs"),
            aud,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .expect("reqwest client"),
            cache: RwLock::new(None),
        }
    }

    async fn get_jwks(&self, force_refresh_on_miss: bool) -> Result<JwkSet, (StatusCode, String)> {
        {
            let guard = self.cache.read().await;
            if let Some((fetched_at, ref jwks)) = *guard {
                let age = fetched_at.elapsed();
                if age < JWKS_TTL && (!force_refresh_on_miss || age < JWKS_REFRESH_COOLDOWN) {
                    return Ok(jwks.clone());
                }
            }
        }
        let jwks: JwkSet = self
            .http
            .get(&self.certs_url)
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("JWKS fetch failed: {e}")))?
            .json()
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, format!("JWKS parse failed: {e}")))?;
        *self.cache.write().await = Some((Instant::now(), jwks.clone()));
        Ok(jwks)
    }

    pub async fn verify_request(&self, headers: &HeaderMap) -> Result<String, (StatusCode, String)> {
        let token = headers
            .get("Cf-Access-Jwt-Assertion")
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                (StatusCode::UNAUTHORIZED, "Missing Cf-Access-Jwt-Assertion header".into())
            })?;

        let header = decode_header(token)
            .map_err(|e| (StatusCode::UNAUTHORIZED, format!("Invalid JWT: {e}")))?;
        let kid = header
            .kid
            .as_deref()
            .ok_or_else(|| (StatusCode::UNAUTHORIZED, "Unknown JWT key ID".into()))?;

        let mut jwks = self.get_jwks(false).await?;
        let jwk = match jwks.find(kid) {
            Some(k) => k,
            None => {
                jwks = self.get_jwks(true).await?;
                jwks.find(kid)
                    .ok_or_else(|| (StatusCode::UNAUTHORIZED, "Unknown JWT key ID".into()))?
            }
        };

        let decoding_key = DecodingKey::from_jwk(jwk)
            .map_err(|e| (StatusCode::UNAUTHORIZED, format!("Invalid JWT: {e}")))?;

        let mut validation = Validation::new(Algorithm::RS256);
        validation.leeway = 0; // Match PyJWT default (jsonwebtoken defaults to 60s)
        validation.validate_exp = true;
        validation.validate_nbf = true; // Match PyJWT default (jsonwebtoken defaults to false)
        validation.set_audience(&[&self.aud]);
        validation.set_required_spec_claims(&["exp", "aud"]); // Critical: require "aud" presence!

        let data = decode::<CfAccessClaims>(token, &decoding_key, &validation).map_err(|err| {
            match err.kind() {
                ErrorKind::ExpiredSignature => (StatusCode::UNAUTHORIZED, "JWT expired".into()),
                _ => (StatusCode::UNAUTHORIZED, format!("Invalid JWT: {err}")),
            }
        })?;

        if let Some(iat) = data.claims.iat {
            if (iat as u64) > jsonwebtoken::get_current_timestamp() {
                return Err((StatusCode::UNAUTHORIZED, "Invalid JWT: The token is not yet valid (iat)".into()));
            }
        }

        let email = data.claims.email.filter(|e| !e.is_empty()).ok_or_else(|| {
            (StatusCode::UNAUTHORIZED, "JWT missing email claim".into())
        })?;
        Ok(email)
    }
}
```
