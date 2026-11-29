//! Python's lenient `base64.urlsafe_b64decode`, byte for byte (CPython 3.12 `binascii.a2b_base64`,
//! non-strict mode), because both `cryptography.fernet` and PyJWT decode with it and an
//! `InvalidToken` / `Invalid ... padding` decision can hinge on what it tolerates.
//!
//! `urlsafe_b64decode` swaps `-_` for `+/` and calls `b64decode(validate=False)`, so the standard
//! alphabet is accepted too; anything else (whitespace, non-ASCII, punctuation) is silently skipped;
//! `=` only counts when it can end the data. The error texts are `binascii.Error`'s.
//! Differentially tested against the real function by `tests/auth_fixtures.jsonl`
//! (made by `rust/tools/gen_auth_fixtures.py`).

/// The 6-bit value of a character after `urlsafe_b64decode`'s translate step.
fn sextet(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

/// `binascii_find_valid(s, len, 1)`: the second valid base64 character (`=` is valid here) in `s`.
fn second_valid(s: &[u8]) -> Option<u8> {
    s.iter().copied().filter(|&c| c <= 0x7f && (c == b'=' || sextet(c).is_some())).nth(1)
}

/// `base64.urlsafe_b64decode(data)`; the error is `str(binascii.Error)`.
pub fn urlsafe_b64decode(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(data.len() / 4 * 3 + 3);
    let (mut quad_pos, mut leftchar, mut leftbits) = (0u8, 0u32, 0u32);
    for (i, &c) in data.iter().enumerate() {
        if c > 0x7f || matches!(c, b'\r' | b'\n' | b' ') {
            continue;
        }
        if c == b'=' {
            if quad_pos < 2 || (quad_pos == 2 && second_valid(&data[i..]) != Some(b'=')) {
                continue;
            }
            leftbits = 0;
            break;
        }
        let Some(v) = sextet(c) else { continue };
        quad_pos = (quad_pos + 1) & 3;
        leftchar = (leftchar << 6) | u32::from(v);
        leftbits += 6;
        if leftbits >= 8 {
            leftbits -= 8;
            out.push(((leftchar >> leftbits) & 0xff) as u8);
            leftchar &= (1 << leftbits) - 1;
        }
    }
    match leftbits {
        0 => Ok(out),
        6 => Err(format!(
            "Invalid base64-encoded string: number of data characters ({}) cannot be 1 more than a multiple of 4",
            out.len() / 3 * 4 + 1
        )),
        _ => Err("Incorrect padding".to_string()),
    }
}

/// PyJWT's `base64url_decode`: pad with `=` to a multiple of 4, then `urlsafe_b64decode`.
pub fn jwt_b64url_decode(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut padded = data.to_vec();
    let rem = data.len() % 4;
    if rem > 0 {
        padded.extend(std::iter::repeat_n(b'=', 4 - rem));
    }
    urlsafe_b64decode(&padded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_and_padded() {
        assert_eq!(urlsafe_b64decode(b"YWJj").unwrap(), b"abc");
        assert_eq!(urlsafe_b64decode(b"YQ==").unwrap(), b"a");
        assert_eq!(urlsafe_b64decode(b"").unwrap(), b"");
    }

    #[test]
    fn both_alphabets_and_junk_are_tolerated() {
        assert_eq!(urlsafe_b64decode(b"-_-_").unwrap(), urlsafe_b64decode(b"+/+/").unwrap());
        assert_eq!(urlsafe_b64decode(b"YW\nJj ").unwrap(), b"abc");
        assert_eq!(urlsafe_b64decode(b"Y!W#Jj").unwrap(), b"abc");
    }

    #[test]
    fn errors_use_binascii_texts() {
        assert_eq!(urlsafe_b64decode(b"YWJjZ").unwrap_err(), "Invalid base64-encoded string: number of data characters (5) cannot be 1 more than a multiple of 4");
        assert_eq!(urlsafe_b64decode(b"YWJjZA").unwrap_err(), "Incorrect padding");
        assert_eq!(urlsafe_b64decode(b"YQ=").unwrap_err(), "Incorrect padding");
    }

    #[test]
    fn jwt_pads_before_decoding() {
        assert_eq!(jwt_b64url_decode(b"YQ").unwrap(), b"a");
    }
}
