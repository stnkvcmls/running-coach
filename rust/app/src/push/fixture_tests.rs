//! Differential test against the real pywebpush/py_vapid/http_ece (`rust/tools/gen_push_fixtures.py`).

use p256::ecdsa::VerifyingKey;
use p256::ecdsa::signature::Verifier;

use super::*;

const FIXTURES: &str = include_str!("../../tests/fixtures/push_fixtures.jsonl");

fn hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex")).collect()
}

#[test]
fn requests_match_pywebpush() {
    let (mut ok, mut err, mut helpers) = (0, 0, 0);
    for line in FIXTURES.lines() {
        let v: Value = serde_json::from_str(line).expect("json line");
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        match v["kind"].as_str().unwrap_or_default() {
            "sub" => {
                helpers += 1;
                assert_eq!(check_sub(&text("text")), v["result"].as_bool().unwrap_or(false), "sub {:?}", text("text"));
            }
            "urlparse" => {
                helpers += 1;
                assert_eq!(urlparse(&text("text")), (text("scheme"), text("netloc")), "urlparse {:?}", text("text"));
            }
            "webpush" => {
                let name = text("name");
                let mut key = text("vapid_key");
                if key.ends_with("push_vapid.pem") {
                    key = format!("{}/tests/fixtures/push_vapid.pem", env!("CARGO_MANIFEST_DIR"));
                }
                let sub = Subscription { endpoint: text("endpoint"), p256dh: text("p256dh"), auth: text("auth") };
                let salt: [u8; 16] = hex(&text("salt_hex")).try_into().expect("16 bytes");
                let eph = SecretKey::from_slice(&hex(&text("eph_scalar_hex"))).expect("scalar");
                let got = prepare_with(&sub, &text("payload"), &key, &text("subject"), v["now"].as_i64().unwrap_or(0), &salt, &eph);
                if v["outcome"] == "ok" {
                    ok += 1;
                    let got = got.unwrap_or_else(|e| panic!("{name}: expected a request, got {e:?}"));
                    assert_eq!(got.endpoint, text("url"), "{name}");
                    assert_eq!(got.body, hex(&text("body_hex")), "{name}: body");
                    let want = &v["headers"];
                    let header = |n: &str| got.headers.iter().find(|(h, _)| h == n).map(|(_, x)| x.clone()).unwrap_or_default();
                    assert_eq!(header("ttl"), want["ttl"].as_str().unwrap_or_default(), "{name}");
                    assert_eq!(header("content-encoding"), want["content-encoding"].as_str().unwrap_or_default(), "{name}");
                    assert_eq!(got.headers.len(), want.as_object().map_or(0, |o| o.len()), "{name}: same header set");
                    // authorization: same token up to the signature, same k, and a valid signature over it.
                    let split = |a: &str| {
                        let (t, k) = a.strip_prefix("vapid t=").and_then(|r| r.split_once(",k=")).expect("vapid header");
                        let (signed, sig) = t.rsplit_once('.').expect("jwt");
                        (signed.to_string(), sig.to_string(), k.to_string())
                    };
                    let (r_signed, r_sig, r_k) = split(&header("authorization"));
                    let (p_signed, _, p_k) = split(want["authorization"].as_str().unwrap_or_default());
                    assert_eq!((&r_signed, &r_k), (&p_signed, &p_k), "{name}: authorization");
                    let public = PublicKey::from_sec1_bytes(&URL_SAFE_NO_PAD.decode(&r_k).expect("k")).expect("point");
                    let signature = Signature::from_slice(&URL_SAFE_NO_PAD.decode(r_sig).expect("sig")).expect("64 bytes");
                    VerifyingKey::from(public).verify(r_signed.as_bytes(), &signature).unwrap_or_else(|_| panic!("{name}: signature"));
                } else {
                    err += 1;
                    let want_web_push = v["exc"] == "WebPushException";
                    match got {
                        Ok(_) => panic!("{name}: Python raised {} but Rust built a request", v["exc"]),
                        Err(SendError::WebPush { .. }) => assert!(want_web_push, "{name}: Rust says WebPushException, Python {}", v["exc"]),
                        Err(SendError::Raised(m)) => assert!(!want_web_push, "{name}: Rust raised {m}, Python WebPushException"),
                    }
                }
            }
            other => panic!("unknown fixture kind {other}"),
        }
    }
    assert!(ok >= 25 && err >= 15 && helpers >= 30, "fixtures were read: {ok} ok, {err} errors, {helpers} helpers");
}

#[test]
fn rust_decrypts_what_python_encrypted() {
    // The receiver key of the generator is 0x123456789abcdef0 repeated four times.
    let receiver = SecretKey::from_slice(&hex(&"123456789abcdef0".repeat(4))).expect("scalar");
    let auth = hex("000102030405060708090a0b0c0d0e0f");
    let mut checked = 0;
    for line in FIXTURES.lines() {
        let v: Value = serde_json::from_str(line).expect("json");
        if v["kind"] == "webpush" && v["outcome"] == "ok" && v["name"].as_str().is_some_and(|n| n.starts_with("payload")) {
            let plain = decrypt_aes128gcm(&hex(v["body_hex"].as_str().unwrap_or_default()), &receiver, &auth).expect("decrypts");
            assert_eq!(plain, v["payload"].as_str().unwrap_or_default().as_bytes(), "{}", v["name"]);
            checked += 1;
        }
    }
    assert_eq!(checked, 5);
}
