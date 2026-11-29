//! `app/crypto.py`: Fernet encryption of the per-user Garmin password (`users.garmin_password_encrypted`).
//!
//! Hand-rolled on RustCrypto (`aes`, `cbc`, `hmac`, `sha2`) instead of the `fernet` crate (0.2.2):
//! that crate reports every failure as one opaque error, decodes base64 strictly (Python's
//! `urlsafe_b64decode` skips junk and tolerates missing padding rules the crate rejects), and has no
//! way to fix the IV and timestamp, which the byte-exact vectors in `tests/auth_fixtures.jsonl` need.
//!
//! Wire format (`cryptography/fernet.py`, version 0x80): `base64url(0x80 | time:u64be | iv:16 |
//! AES-128-CBC(PKCS7(plaintext)) | HMAC-SHA256(signing_key, everything before))`, with the 32-byte key
//! split `signing[0..16] | encryption[16..32]`. Python never checks the timestamp (`ttl=None`).
//!
//! Error mapping to the Python exceptions (the Garmin routes decide what each means):
//! - `NotConfigured`: `RuntimeError("encryption_key (ENCRYPTION_KEY) is not configured; ...")`
//!   (empty key, `crypto._fernet`).
//! - `BadKey`: `ValueError("Fernet key must be 32 url-safe base64-encoded bytes.")`.
//! - `InvalidToken`: `cryptography.fernet.InvalidToken` (any damage: base64, version byte, length,
//!   signature, padding). `str()` of it is empty.
//! - `NotUtf8`: `UnicodeDecodeError` from `.decode()` of a correctly decrypted non-UTF-8 plaintext.
//!
//! Not reproduced: a validly signed token whose IV slice is shorter than 16 bytes (only reachable
//! with the key) is `InvalidToken` here, `ValueError("Invalid IV size ...")` in Python.

// Nothing calls this yet: the Garmin credential routes (another port) are its users.
#![allow(dead_code)]

use aes::Aes128;
use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::pyb64;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, PartialEq, Eq)]
pub enum CryptoError {
    NotConfigured,
    BadKey,
    InvalidToken,
    NotUtf8,
}

impl CryptoError {
    /// The Python exception text (`str(exc)`).
    pub fn message(&self) -> &'static str {
        match self {
            Self::NotConfigured => "encryption_key (ENCRYPTION_KEY) is not configured; cannot encrypt/decrypt Garmin credentials.",
            Self::BadKey => "Fernet key must be 32 url-safe base64-encoded bytes.",
            Self::InvalidToken => "",
            Self::NotUtf8 => "'utf-8' codec can't decode the decrypted bytes",
        }
    }
}

/// `crypto.is_configured()`.
pub fn is_configured(key: &str) -> bool {
    !key.is_empty()
}

struct Keys {
    signing: [u8; 16],
    encryption: [u8; 16],
}

/// `Fernet(key.encode())` (after `crypto._fernet`'s emptiness check).
fn keys(key: &str) -> Result<Keys, CryptoError> {
    if key.is_empty() {
        return Err(CryptoError::NotConfigured);
    }
    let raw = pyb64::urlsafe_b64decode(key.as_bytes()).map_err(|_| CryptoError::BadKey)?;
    let raw: [u8; 32] = raw.try_into().map_err(|_| CryptoError::BadKey)?;
    let (signing, encryption) = raw.split_at(16);
    Ok(Keys {
        signing: signing.try_into().map_err(|_| CryptoError::BadKey)?,
        encryption: encryption.try_into().map_err(|_| CryptoError::BadKey)?,
    })
}

fn mac(signing: &[u8; 16], data: &[u8]) -> HmacSha256 {
    // A 16-byte key is always accepted.
    let mut mac = HmacSha256::new_from_slice(signing).unwrap_or_else(|_| unreachable!("HMAC takes any key length"));
    mac.update(data);
    mac
}

/// `Fernet._encrypt_from_parts`: deterministic given the time and IV.
pub fn encrypt_with(key: &str, plaintext: &[u8], time: u64, iv: [u8; 16]) -> Result<String, CryptoError> {
    let keys = keys(key)?;
    let ciphertext = cbc::Encryptor::<Aes128>::new(&keys.encryption.into(), &iv.into()).encrypt_padded_vec_mut::<Pkcs7>(plaintext);
    let mut token = Vec::with_capacity(1 + 8 + 16 + ciphertext.len() + 32);
    token.push(0x80);
    token.extend_from_slice(&time.to_be_bytes());
    token.extend_from_slice(&iv);
    token.extend_from_slice(&ciphertext);
    let tag = mac(&keys.signing, &token).finalize().into_bytes();
    token.extend_from_slice(&tag);
    Ok(base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE, token))
}

/// `crypto.encrypt(plaintext)`: current time (the pinned clock when `RC_FAKE_NOW` is set) and a random IV.
pub fn encrypt(key: &str, plaintext: &str) -> Result<String, CryptoError> {
    let mut iv = [0u8; 16];
    getrandom::fill(&mut iv).map_err(|_| CryptoError::InvalidToken)?;
    let now = crate::clock::utc_now().and_utc().timestamp();
    encrypt_with(key, plaintext.as_bytes(), u64::try_from(now).unwrap_or(0), iv)
}

/// `Fernet.decrypt(token.encode())` without a ttl: the plaintext bytes.
pub fn decrypt_bytes(key: &str, token: &str) -> Result<Vec<u8>, CryptoError> {
    let keys = keys(key)?;
    let data = pyb64::urlsafe_b64decode(token.as_bytes()).map_err(|_| CryptoError::InvalidToken)?;
    if data.first() != Some(&0x80) || data.len() < 9 {
        return Err(CryptoError::InvalidToken);
    }
    // `data[-32:]` is the whole token when it is shorter than 32 bytes, which cannot match.
    let (signed, tag) = data.split_at(data.len().saturating_sub(32));
    if tag.len() != 32 || mac(&keys.signing, signed).verify_slice(tag).is_err() {
        return Err(CryptoError::InvalidToken);
    }
    let iv: [u8; 16] = data.get(9..25).and_then(|s| s.try_into().ok()).ok_or(CryptoError::InvalidToken)?;
    let ciphertext = data.get(25..data.len() - 32).unwrap_or(&[]);
    cbc::Decryptor::<Aes128>::new(&keys.encryption.into(), &iv.into())
        .decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
        .map_err(|_| CryptoError::InvalidToken)
}

/// `crypto.decrypt(ciphertext)`: the plaintext as `str`.
pub fn decrypt(key: &str, token: &str) -> Result<String, CryptoError> {
    String::from_utf8(decrypt_bytes(key, token)?).map_err(|_| CryptoError::NotUtf8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const KEY: &str = "ZmFrZWZha2VmYWtlZmFrZWZha2VmYWtlZmFrZWZha2U=";

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap_or(0)).collect()
    }

    #[test]
    fn round_trip() {
        for text in ["", "p", "pässwörd-🙂", &"x".repeat(1000)] {
            let token = encrypt(KEY, text).unwrap();
            assert_eq!(decrypt(KEY, &token).unwrap(), text);
        }
    }

    #[test]
    fn same_inputs_same_token_and_distinct_ivs_differ() {
        let a = encrypt_with(KEY, b"secret", 1_700_000_000, [7; 16]).unwrap();
        assert_eq!(a, encrypt_with(KEY, b"secret", 1_700_000_000, [7; 16]).unwrap());
        assert_ne!(a, encrypt_with(KEY, b"secret", 1_700_000_000, [8; 16]).unwrap());
    }

    #[test]
    fn error_classes() {
        assert_eq!(encrypt("", "x"), Err(CryptoError::NotConfigured));
        assert_eq!(decrypt("not a key", "x"), Err(CryptoError::BadKey));
        assert_eq!(decrypt("c2hvcnQ=", "x"), Err(CryptoError::BadKey));
        let token = encrypt(KEY, "secret").unwrap();
        let other = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVowMTIzNDU=";
        assert_eq!(decrypt(other, &token), Err(CryptoError::InvalidToken));
        assert_eq!(decrypt(KEY, ""), Err(CryptoError::InvalidToken));
        assert_eq!(decrypt(KEY, &token[..token.len() - 4]), Err(CryptoError::InvalidToken));
        let mut flipped = token.into_bytes();
        flipped[20] = if flipped[20] == b'A' { b'B' } else { b'A' };
        assert_eq!(decrypt(KEY, &String::from_utf8(flipped).unwrap()), Err(CryptoError::InvalidToken));
    }

    #[test]
    fn non_utf8_plaintext_is_its_own_error() {
        let token = encrypt_with(KEY, &[0xff, 0xfe], 1, [0; 16]).unwrap();
        assert_eq!(decrypt(KEY, &token), Err(CryptoError::NotUtf8));
        assert_eq!(decrypt_bytes(KEY, &token).unwrap(), [0xff, 0xfe]);
    }

    /// Vectors made by the real `cryptography` library (`gen_auth_fixtures.py`): fixed-IV/time tokens must
    /// match byte for byte, and every decrypt outcome (plaintext or `InvalidToken`) must agree.
    #[test]
    fn matches_cryptography_vectors() {
        let lines = include_str!("../tests/auth_fixtures.jsonl");
        let mut seen = 0;
        for line in lines.lines() {
            let v: Value = serde_json::from_str(line).unwrap();
            match v["kind"].as_str() {
                Some("fernet_encrypt") => {
                    let iv: [u8; 16] = hex(v["iv"].as_str().unwrap()).try_into().unwrap();
                    let got = encrypt_with(v["key"].as_str().unwrap(), &hex(v["plain"].as_str().unwrap()), v["time"].as_u64().unwrap(), iv);
                    assert_eq!(got.unwrap(), v["token"].as_str().unwrap(), "{line}");
                    seen += 1;
                }
                Some("fernet_decrypt") => {
                    let got = decrypt_bytes(v["key"].as_str().unwrap(), v["token"].as_str().unwrap());
                    match v["plain"].as_str() {
                        Some(p) => assert_eq!(got.unwrap(), hex(p), "{line}"),
                        None => assert_eq!(got, Err(CryptoError::InvalidToken), "{line}"),
                    }
                    seen += 1;
                }
                _ => {}
            }
        }
        assert!(seen > 20, "fixtures missing");
    }

    /// Cross-decryption with Python, driven by `rust/tools/compare_fernet.py`: reads tokens Python made
    /// (`RC_FERNET_IN`), checks them, and writes fresh Rust tokens for Python to decrypt (`RC_FERNET_OUT`).
    #[test]
    fn interop_with_python() {
        let (Ok(input), Ok(output)) = (std::env::var("RC_FERNET_IN"), std::env::var("RC_FERNET_OUT")) else {
            return;
        };
        let mut out = String::new();
        for line in std::fs::read_to_string(input).unwrap().lines() {
            let v: Value = serde_json::from_str(line).unwrap();
            let (key, plain) = (v["key"].as_str().unwrap(), v["plain"].as_str().unwrap());
            assert_eq!(decrypt(key, v["token"].as_str().unwrap()).unwrap(), plain);
            let token = encrypt(key, plain).unwrap();
            out.push_str(&serde_json::json!({ "key": key, "plain": plain, "token": token }).to_string());
            out.push('\n');
        }
        std::fs::write(output, out).unwrap();
    }
}
