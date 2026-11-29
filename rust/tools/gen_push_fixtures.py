"""Fixtures for the Web Push unit tests of rust/app/src/push.rs (written to rust/app/tests/fixtures/push_fixtures.jsonl).

Every case is produced by the REAL libraries of .venv2 (pywebpush 2.0.3, py_vapid 1.9.6, http_ece 1.2.1): `webpush()` is
called with `requests.post` patched to capture the request, `time.time`, `os.urandom` (the salt) and the ephemeral key
generator pinned, so the whole request (body bytes included) is deterministic except the ECDSA signature (OpenSSL
picks a random k; the Rust test verifies that signature instead of comparing it).

Run: .venv2/Scripts/python rust/tools/gen_push_fixtures.py
Line kinds:
  {"kind":"webpush", ...inputs..., "outcome":"ok","headers":{...},"body_hex":...}    (a request pywebpush would send)
  {"kind":"webpush", ...inputs..., "outcome":"error","exc":"WebPushException"|"VapidException"|...}
  {"kind":"sub"|"aud"|"urlparse", "text":..., "result":...}                           (small helpers)
"""
from __future__ import annotations

import base64
import json
import os
import sys
import time
from pathlib import Path
from unittest import mock

import http_ece
import py_vapid
import pywebpush
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ec

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "rust" / "app" / "tests" / "fixtures" / "push_fixtures.jsonl"
PEM = ROOT / "rust" / "app" / "tests" / "fixtures" / "push_vapid.pem"

NOW = 1_800_000_000


def b64u(b: bytes) -> str:
    return base64.urlsafe_b64encode(b).rstrip(b"=").decode()


def key_from_int(n: int):
    return ec.derive_private_key(n, ec.SECP256R1())


def pub_bytes(key) -> bytes:
    return key.public_key().public_bytes(serialization.Encoding.X962, serialization.PublicFormat.UncompressedPoint)


class Captured(Exception):
    pass


def run_webpush(sub, data, vapid_key, subject, salt: bytes, eph_scalar: int):
    """Call the real `webpush()`, return ('ok', headers, body) or ('error', exception)."""
    captured = {}

    class Resp:
        status_code = 201
        reason = "Created"
        text = ""

    def fake_post(url, timeout=None, **params):
        captured["url"] = url
        captured["headers"] = dict(params["headers"])
        captured["body"] = params["data"]
        captured["timeout"] = timeout
        return Resp()

    eph = key_from_int(eph_scalar)
    with mock.patch("requests.post", fake_post), mock.patch("time.time", lambda: NOW), \
            mock.patch("http_ece.os.urandom", lambda n: salt[:n]), \
            mock.patch("pywebpush.ec.generate_private_key", lambda *a, **k: eph):
        try:
            pywebpush.webpush(
                subscription_info=sub, data=data, vapid_private_key=vapid_key,
                vapid_claims={"sub": subject},
            )
        except Exception as exc:  # noqa: BLE001
            return "error", exc
    return "ok", captured


def main() -> None:
    lines: list[dict] = []
    receiver = key_from_int(0x1234_5678_9ABC_DEF0_1234_5678_9ABC_DEF0_1234_5678_9ABC_DEF0_1234_5678_9ABC_DEF0)
    receiver_pub = b64u(pub_bytes(receiver))
    auth = b64u(bytes(range(16)))
    vapid = key_from_int(0x0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F_0F0F)
    raw = b64u(vapid.private_numbers().private_value.to_bytes(32, "big"))
    der = b64u(vapid.private_bytes(serialization.Encoding.DER, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))
    sec1 = b64u(vapid.private_bytes(serialization.Encoding.DER, serialization.PrivateFormat.TraditionalOpenSSL, serialization.NoEncryption()))
    PEM.write_bytes(vapid.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))
    ENDPOINT = "https://push.example.com/send/abcdef"
    SUB = "mailto:admin@example.com"
    salt = bytes(range(100, 116))
    eph_scalar = 0x00AB_CDEF_0123_4567_89AB_CDEF_0123_4567_89AB_CDEF_0123_4567_89AB_CDEF_0123

    payloads = [
        json.dumps({"category": "insight", "title": "New coaching insight", "body": "Easy run, good form", "url": "/activities/12"}),
        json.dumps({"category": "weekly_review", "title": "Your weekly review is ready", "body": "T\u00fcr \u2014 \U0001f3c3 caf\u00e9 \"quoted\" \\ back", "url": None}),
        json.dumps({"category": "briefing", "title": "x", "body": "y" * 5000, "url": "/"}),   # two records
        json.dumps({"category": "system_health", "title": "x", "body": "z" * 4000, "url": "/settings"}),
        "a",
    ]

    def case(name, sub, data, key, subject, **extra):
        status, res = run_webpush(sub, data, key, subject, salt, eph_scalar)
        line = {
            "kind": "webpush", "name": name, "endpoint": sub["endpoint"], "p256dh": sub["keys"]["p256dh"],
            "auth": sub["keys"]["auth"], "payload": data, "vapid_key": key, "subject": subject, "now": NOW,
            "salt_hex": salt.hex(), "eph_scalar_hex": f"{eph_scalar:064x}",
        }
        if status == "ok":
            line.update(outcome="ok", headers=res["headers"], body_hex=res["body"].hex(), url=res["url"], timeout=res["timeout"])
        else:
            line.update(outcome="error", exc=type(res).__name__, text=str(res)[:200])
        lines.append(line)

    base_sub = {"endpoint": ENDPOINT, "keys": {"p256dh": receiver_pub, "auth": auth}}
    for i, payload in enumerate(payloads):
        case(f"payload{i}", base_sub, payload, raw, SUB)
    for name, key in (("key-raw", raw), ("key-der", der), ("key-sec1", sec1), ("key-pem-file", str(PEM)), ("key-newline", raw[:20] + "\n" + raw[20:])):
        case(name, base_sub, payloads[0], key, SUB)
    for ep in ("https://fcm.googleapis.com/fcm/send/abc", "http://127.0.0.1:8123/push/1", "https://updates.push.services.mozilla.com:443/wpush/v2/x",
               "https://user:pw@push.example.com/x", "HTTPS://Push.Example.COM/x", "  https://push.example.com/x", "push.example.com/x",
               "ftp://push.example.com/x", "https:///nohost", "https://exa mple.com/x", "https://[::1]:8080/x"):
        case("endpoint:" + ep, {"endpoint": ep, "keys": base_sub["keys"]}, payloads[0], raw, SUB)
    for subject in ("mailto:admin@example.com", "mailto:a@b.co garbage", "MAILTO:x@Y.IO", "admin@example.com", "https://example.com", "https://example.com\n",
                    "https://example.com/path", "mailto:a@nodot", "", "mailto:a@localhost", "mailto:\u00e9@d\u00f6main.org", "mailto:a@b.c\u00f6m"):
        case("subject:" + subject, base_sub, payloads[0], raw, subject)
    # subscription keys: padding, standard alphabet, wrong sizes, empty, junk
    std = base64.b64encode(pub_bytes(receiver)).decode()
    for name, p256dh, authk in (
        ("keys-padded", receiver_pub + "=" * (-len(receiver_pub) % 4), auth),
        ("keys-std-alphabet", std, auth),
        ("auth-padded", receiver_pub, auth + "=" * (-len(auth) % 4)),
        ("p256dh-short", b64u(b"\x04" + bytes(30)), auth),
        ("p256dh-empty", "", auth),
        ("p256dh-not-on-curve", b64u(b"\x04" + bytes(64)), auth),
        ("p256dh-compressed-65", b64u(b"\x02" + bytes(64)), auth),
        ("auth-empty", receiver_pub, ""),
        ("auth-junk", receiver_pub, "!!!!"),
        ("p256dh-bad-b64", "A", auth),
        ("auth-1-mod-4", receiver_pub, "AAAAA"),
    ):
        case(name, {"endpoint": ENDPOINT, "keys": {"p256dh": p256dh, "auth": authk}}, payloads[0], raw, SUB)
    for name, key in (("key-garbage", "not-a-key!!"), ("key-short", "AAAA"), ("key-zero", b64u(bytes(32))), ("key-other", b64u(bytes(range(33, 65))))):
        case(name, base_sub, payloads[0], key, SUB)

    # helper tables
    for text in ("mailto:admin@example.com", "mailto:a@b.co garbage", "mailto:@x.io", "mailto:a@b", "MAILTO:A@B.CO", "https://example.com", "https://example.com\n",
                 "https://example.com\n\n", "https://a.b/c", "https://localhost", "https://[::1]", "https://dead:beef:", "http://example.com", "",
                 "mailto:a b@c.de", "mailto:a@\u00fcnic\u00f6de.com", "mailto:a@x.y\nz"):
        lines.append({"kind": "sub", "text": text, "result": py_vapid._check_sub(text)})
    from urllib.parse import urlparse
    for text in ("https://fcm.googleapis.com/fcm/send/abc", "HTTP://user@Host:8080/x?y#z", "  \thttps://a.b\n/c", "no-scheme/path", "mailto:x@y", "https:/x", "//host/p",
                 "a1+b-c.d://h/x", "1http://h", ":x", "https://h?q", "https://h#f", "\x01https://h/x", "https://[::1]:80/"):
        u = urlparse(text)
        lines.append({"kind": "urlparse", "text": text, "scheme": u.scheme, "netloc": u.netloc})

    OUT.write_text("".join(json.dumps(line) + "\n" for line in lines), encoding="utf-8")
    print(f"wrote {len(lines)} cases to {OUT}")


if __name__ == "__main__":
    sys.exit(main())
