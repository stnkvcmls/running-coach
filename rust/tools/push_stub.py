"""A fake Web Push service, to prove the Web Push sending of the Python original and of the Rust build (ADR-013).

It accepts `POST /push/<name>` (the subscription ENDPOINT is `http://127.0.0.1:PORT/push/<name>`) and answers with the status
the name asks for, after it has done what a real push service must do with the request:

  * decrypts the `aes128gcm` body (RFC 8188 + RFC 8291) with the test subscription's private key and auth secret
    (`RECEIVER_PRIVATE` / `AUTH_SECRET` below: tests insert `p256dh` / `auth` of this keypair into `push_subscriptions`);
  * checks the `Authorization: vapid t=<jwt>,k=<key>` header (RFC 8292): the ES256 signature over the token with `k`,
    that `k` is the expected VAPID public key (when given), and reads the claims `aud`, `exp`, `sub`;
  * logs one JSON line per request (see below). `rust/tools/compare_scheduler.py` diffs the logs of the two builds.

Usage: python push_stub.py PORT LOGFILE [--vapid-public KEY]
Names -> status: ok 201 (default), accepted 202, nocontent 204, bad 400, unauthorized 401, forbidden 403, notfound 404,
gone 410, toolarge 413, rate 429 (+ Retry-After: 1), err 500, unavailable 503 (+ Retry-After: 1),
redirect 307 -> /push/ok on the same server. `/push/<name>.<n>` is the same as `<name>` (several subscriptions of one kind).
`/push/slow` waits 2 s, then 201.

Log line: {"n", "path", "status", "headers": {lower-case names, minus noise}, "body_len", "decrypt_ok", "payload" (the decrypted
text), "vapid": {"scheme", "valid_signature", "key_matches", "aud", "sub", "exp", "alg", "typ", "claim_keys"}}.
"""
from __future__ import annotations

import base64
import json
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import http_ece
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ec, utils
from cryptography.hazmat.primitives import hashes
from cryptography.exceptions import InvalidSignature

# The test subscription (deterministic, test-only).
RECEIVER_PRIVATE = int("5ac6f0d1e2b34c7a9d8e1f2a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e"[:62], 16)
AUTH_SECRET = bytes(range(16, 32))


def b64u(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def b64u_dec(text: str) -> bytes:
    return base64.urlsafe_b64decode(text + "=" * (-len(text) % 4))


def receiver_key():
    return ec.derive_private_key(RECEIVER_PRIVATE, ec.SECP256R1())


def subscription_keys() -> dict:
    """`{"p256dh": ..., "auth": ...}` as a browser would hand them over (unpadded base64url)."""
    pub = receiver_key().public_key().public_bytes(serialization.Encoding.X962, serialization.PublicFormat.UncompressedPoint)
    return {"p256dh": b64u(pub), "auth": b64u(AUTH_SECRET)}


STATUS = {"ok": 201, "accepted": 202, "nocontent": 204, "bad": 400, "unauthorized": 401, "forbidden": 403, "notfound": 404,
          "gone": 410, "toolarge": 413, "rate": 429, "err": 500, "unavailable": 503, "redirect": 307, "slow": 201}
LOCK = threading.Lock()
COUNT = [0]
KEEP = ("authorization", "content-encoding", "ttl", "urgency", "topic", "content-type", "crypto-key", "encryption")


def check_vapid(auth: str, expected_public: str | None) -> dict:
    out = {"scheme": None, "valid_signature": False, "key_matches": None}
    scheme, _, rest = auth.partition(" ")
    out["scheme"] = scheme
    parts = dict(p.split("=", 1) for p in rest.split(",") if "=" in p)
    token, key = parts.get("t", ""), parts.get("k", "")
    try:
        head_b64, claims_b64, sig_b64 = token.split(".")
        header = json.loads(b64u_dec(head_b64))
        claims = json.loads(b64u_dec(claims_b64))
        out.update(alg=header.get("alg"), typ=header.get("typ"), aud=claims.get("aud"), sub=claims.get("sub"), exp=claims.get("exp"),
                   claim_keys=list(claims), claims_sorted=list(claims) == sorted(claims),
                   token_compact=claims_b64 == b64u(json.dumps(claims, separators=(",", ":"), sort_keys=True).encode()))
        public = ec.EllipticCurvePublicKey.from_encoded_point(ec.SECP256R1(), b64u_dec(key))
        sig = b64u_dec(sig_b64)
        public.verify(utils.encode_dss_signature(int.from_bytes(sig[:32], "big"), int.from_bytes(sig[32:], "big")),
                      f"{head_b64}.{claims_b64}".encode(), ec.ECDSA(hashes.SHA256()))
        out["valid_signature"] = len(sig) == 64
        out["key_matches"] = None if expected_public is None else (key == expected_public)
    except (InvalidSignature, ValueError, KeyError) as exc:
        out["error"] = type(exc).__name__
    return out


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    log_path = ""
    expected_public: str | None = None

    def log_message(self, *a):
        pass

    def do_POST(self):  # noqa: N802
        length = int(self.headers.get("content-length") or 0)
        body = self.rfile.read(length) if length else b""
        name = self.path.split("/")[-1].split(".")[0] if self.path.startswith("/push/") else ""
        status = STATUS.get(name, 201)
        entry = {"path": self.path, "status": status, "headers": {k: self.headers.get(k) for k in KEEP if self.headers.get(k) is not None},
                 "body_len": len(body), "decrypt_ok": False, "payload": None, "vapid": None}
        try:
            entry["payload"] = http_ece.decrypt(body, private_key=receiver_key(), auth_secret=AUTH_SECRET).decode("utf-8")
            entry["decrypt_ok"] = True
        except Exception as exc:  # noqa: BLE001
            entry["decrypt_error"] = f"{type(exc).__name__}: {exc}"[:200]
        if self.headers.get("authorization"):
            entry["vapid"] = check_vapid(self.headers["authorization"], self.expected_public)
        with LOCK:
            COUNT[0] += 1
            entry = {"n": COUNT[0], **entry}
            with open(self.log_path, "a", encoding="utf-8") as f:
                f.write(json.dumps(entry, ensure_ascii=False) + "\n")
        if name == "slow":
            time.sleep(2)
        reply = b""
        self.send_response(status)
        if status in (429, 503):
            self.send_header("Retry-After", "1")
        if status == 307:
            self.send_header("Location", "/push/ok")
        if status == 201:
            self.send_header("Location", "https://push.example.test/message/1")
        if status in (400, 401, 403, 404, 410, 413, 429, 500, 503):
            reply = json.dumps({"error": name}).encode()
            self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(reply)))
        self.end_headers()
        self.wfile.write(reply)

    do_GET = do_POST  # noqa: N815 (a redirected request lands as GET for 301/302)


def main():
    port, log = int(sys.argv[1]), sys.argv[2]
    Path(log).write_text("", encoding="utf-8")
    Handler.log_path = log
    if "--vapid-public" in sys.argv:
        Handler.expected_public = sys.argv[sys.argv.index("--vapid-public") + 1]
    ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()


if __name__ == "__main__":
    main()
