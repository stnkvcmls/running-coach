"""Generate rust/app/tests/auth_fixtures.jsonl: answers of the REAL Python code (PyJWT 2.15.1 through
app.auth.verify_cf_access_jwt, base64.urlsafe_b64decode, json.loads(bytes), cryptography's Fernet) for the
Rust unit tests to reproduce. Regenerate only when the matrix changes: every run mints fresh keys.

Usage (repo root, project Python):  .venv2/Scripts/python.exe rust/tools/gen_auth_fixtures.py
"""
import base64
import json
import os
import random
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(Path(__file__).resolve().parent))
os.environ.setdefault("DB_PATH", str(Path(tempfile.gettempdir()) / "rc_auth_fixtures.db"))

from cryptography.fernet import Fernet, InvalidToken  # noqa: E402
from fastapi import HTTPException  # noqa: E402
from freezegun import freeze_time  # noqa: E402

import app.auth as auth  # noqa: E402
import auth_tokens as T  # noqa: E402

OUT = ROOT / "rust" / "app" / "tests" / "auth_fixtures.jsonl"
PIN = "2026-06-23 18:30:00"
NOW = T.pin_epoch(PIN) + 12.5
rng = random.Random(20261128)


def python_verdict(token: str, jwks, aud: str) -> dict:
    auth._get_jwks = lambda: jwks
    auth.settings.cf_access_aud = aud
    with freeze_time(datetime.fromtimestamp(NOW, tz=timezone.utc)):
        try:
            auth.verify_cf_access_jwt(token)
            return {"status": 200}
        except HTTPException as e:
            return {"status": e.status_code, "detail": e.detail}
        except Exception as e:  # noqa: BLE001 (an uncaught exception is a bare 500)
            return {"status": 500, "error": type(e).__name__}


def jwt_lines():
    K = T.Keys()
    jwks = K.jwks()
    for name, token in T.cases(K, NOW - 12.5, T.AUD):
        yield {"kind": "jwt", "name": name, "token": token, "jwks": jwks, "aud": T.AUD, "now": NOW, **python_verdict(token, jwks, T.AUD)}
    gh = {"alg": "RS256", "kid": T.GOOD_KID}
    good = T.mint(gh, T.claims(NOW), K.good)
    kidless = T.mint({"alg": "RS256"}, T.claims(NOW), K.good)
    good_jwk = T.Keys.jwk(K.good, T.GOOD_KID)
    variants = {
        "kidless jwk": ({"keys": [T.Keys.jwk(K.good)]}, [kidless, good]),
        "kid null jwk": ({"keys": [{**T.Keys.jwk(K.good), "kid": None}]}, [kidless]),
        "empty keys": ({"keys": []}, [good]),
        "no keys member": ({}, [good]),
        "keys null": ({"keys": None}, [good]),
        "keys string": ({"keys": "abc"}, [good]),
        "keys empty string": ({"keys": ""}, [good]),
        "keys object": ({"keys": {"a": 1}}, [good]),
        "keys empty object": ({"keys": {}}, [good]),
        "keys number": ({"keys": 5}, [good]),
        "jwks list": ([{"keys": []}], [good]),
        "jwks string": ("x", [good]),
        "key not object before match": ({"keys": [5, good_jwk]}, [good]),
        "key not object after match": ({"keys": [good_jwk, 5]}, [good]),
        "malformed after match": ({"keys": [good_jwk, {"kid": "x"}, None]}, [good]),
        "ec key": ({"keys": [{"kid": T.GOOD_KID, "kty": "EC", "crv": "P-256", "x": "AA", "y": "AA"}]}, [good]),
        "no kty": ({"keys": [{k: v for k, v in good_jwk.items() if k != "kty"}]}, [good]),
        "no n": ({"keys": [{k: v for k, v in good_jwk.items() if k != "n"}]}, [good]),
        "n number": ({"keys": [{**good_jwk, "n": 5}]}, [good]),
        "n junk": ({"keys": [{**good_jwk, "n": "!!!"}]}, [good]),
        "n bad padding": ({"keys": [{**good_jwk, "n": good_jwk["n"] + "A"}]}, [good]),
        "e even": ({"keys": [{**good_jwk, "e": "BA"}]}, [good]),
        "e one": ({"keys": [{**good_jwk, "e": "AQ"}]}, [good]),
        "e three": ({"keys": [{**good_jwk, "e": "Aw"}]}, [good]),
        "e leading zero": ({"keys": [{**good_jwk, "e": "AAEAAQ"}]}, [good]),
        "n leading zero": ({"keys": [{**good_jwk, "n": "AA" + good_jwk["n"]}]}, [good]),
        "n tiny": ({"keys": [{**good_jwk, "n": "Aw"}]}, [good]),
        "n zero": ({"keys": [{**good_jwk, "n": "AA"}]}, [good]),
        "standard alphabet n": ({"keys": [{**good_jwk, "n": good_jwk["n"].replace("-", "+").replace("_", "/")}]}, [good]),
        "other key's n": ({"keys": [{**good_jwk, "n": T.Keys.jwk(K.other)["n"]}]}, [good]),
        "first kid match wins": ({"keys": [T.Keys.jwk(K.other, T.GOOD_KID), good_jwk]}, [good]),
        "extra jwk fields": ({"keys": [{**good_jwk, "x5c": ["abc"], "ext": True}]}, [good]),
    }
    for name, (jw, tokens) in variants.items():
        for i, token in enumerate(tokens):
            yield {"kind": "jwt", "name": f"jwks: {name} #{i}", "token": token, "jwks": jw, "aud": T.AUD, "now": NOW, **python_verdict(token, jw, T.AUD)}
    for aud in ["", "other"]:
        yield {"kind": "jwt", "name": f"configured aud {aud!r}", "token": good, "jwks": jwks, "aud": aud, "now": NOW, **python_verdict(good, jwks, aud)}
    yield {"kind": "jwt", "name": "configured aud '' with [''] claim", "jwks": jwks, "aud": "", "now": NOW,
           "token": T.mint(gh, T.claims(NOW, aud=[""]), K.good), **python_verdict(T.mint(gh, T.claims(NOW, aud=[""]), K.good), jwks, "")}


def b64_lines():
    alphabet = b"AQgw=-_+/ \n!\xff\x80=Zz09"
    seen = set()
    for n in range(0, 9):
        for _ in range(60):
            data = bytes(rng.choice(alphabet) for _ in range(n))
            if data in seen:
                continue
            seen.add(data)
            try:
                yield {"kind": "b64", "input": data.hex(), "output": base64.urlsafe_b64decode(data).hex()}
            except Exception as e:  # noqa: BLE001
                yield {"kind": "b64", "input": data.hex(), "error": str(e)}
    for data in [b"YWJj", b"YQ==", b"YQ=", b"YQ", b"YWJjZ", b"YQ==YQ==", b"YQ=x=", b"YQ=\n=", b"Y Q = =", b"====", b"=", b"A=", b"AA=", b"AAA=", b"AAA==", b"AAAA=", b"AAAA==="]:
        try:
            yield {"kind": "b64", "input": data.hex(), "output": base64.urlsafe_b64decode(data).hex()}
        except Exception as e:  # noqa: BLE001
            yield {"kind": "b64", "input": data.hex(), "error": str(e)}


def json_lines():
    docs = [b'{"a":1}', b'{"kid":"x","alg":"RS256"}', b'[1,2,{"b":null}]', b'"str"', b"  \n {\"a\": [1, 2,\n 3]}  ", b'{"a":"\\u00e9\\ud83d\\ude00"}']
    curated = [
        b"", b" ", b"\xef\xbb\xbf", b"\xef\xbb\xbf{}", b"\xef\xbb\xbf\xef\xbb\xbf{}", b"\xff", b"\xff\xfe", b"\xff\xfe{\x00}\x00", b"\xfe\xff\x00{\x00}",
        b"{\x00}\x00", b"\x00{\x00}", b"{\x00}", b"\x00\x00\x00{", b"{\x00\x00\x00}\x00\x00\x00", b"\xff\xfe\x00\x00{\x00\x00\x00}\x00\x00\x00",
        b"\x00\x00\xfe\xff\x00\x00\x00{", b"\xe2\x82", b"\xe2\x82x", b"a\xe2", b"\xc0\x80", b"\xc1\xbf", b"\xe0\x80\x80", b"\xed\xa0\x80", b'{"a":"\xed\xa0\x80"}',
        b"\xf4\x90\x80\x80", b"\xf5\x80\x80\x80", b"\x80", b"\xbf", b"\xf0\x9f\x98", b"\xf0\x9f\x98x", b'{"a":\xf0\x9f}', b"{\n\n  \"a\" 1}", b"{'a':1}",
        b'{"a":1,}', b'[1,]', b'{"a"}', b'{"a":}', b'{1:2}', b"nul", b"NaN", b"-Infinity", b"Infinity", b"-", b"01", b"1.", b"1e", b".5", b"+1", b'"\\x"', b'"\\u12"',
        b'"\t"', b'"\n"', b"{}{}", b"{} x", b"[", b"]", b"{", b"}", b'{"a":1', b'{"a":1 "b":2}', b'["a" "b"]', b'"abc', b"[" * 100 + b"]" * 100, b"[" * 5000, b"9" * 5000,
        b'{"a":' + b"9" * 4301 + b"}", b'{"a":1.5e400}', b'"\\ud800"', b'"\\udc00\\ud800"', "{\"é\":1}".encode("utf-16"), "[\"é\"]".encode("utf-32"),
        "{}".encode("utf-16-le"), "{}".encode("utf-16-be"), "{}".encode("utf-32-le"), "{}".encode("utf-32-be"), "{}".encode("utf-16-le") + b"\x00",
    ]
    inputs = docs + curated
    for _ in range(400):
        base = bytearray(rng.choice(docs))
        for _ in range(rng.randint(1, 3)):
            op = rng.choice("flipdelins")
            pos = rng.randrange(len(base) + 1)
            if op == "f" and base:
                base[min(pos, len(base) - 1)] = rng.randrange(256)
            elif op == "d" and base:
                del base[min(pos, len(base) - 1)]
            else:
                base.insert(pos, rng.choice(b'{}[]",:\\ \n\x00\xff\xe2n1-.e'))
        inputs.append(bytes(base))
    for data in inputs:
        try:
            json.loads(data)
            yield {"kind": "json", "input": data.hex()}
        except (ValueError, RecursionError) as e:
            yield {"kind": "json", "input": data.hex(), "error": str(e)}


def fernet_lines():
    keys = [Fernet.generate_key().decode() for _ in range(3)] + ["ZmFrZWZha2VmYWtlZmFrZWZha2VmYWtlZmFrZWZha2U="]
    for key in keys:
        f = Fernet(key.encode())
        for n in [0, 1, 15, 16, 17, 31, 32, 33, 47, 48, 64, 100, 255]:
            plain = bytes(rng.randrange(256) for _ in range(n))
            t, iv = rng.randrange(0, 2**40), bytes(rng.randrange(256) for _ in range(16))
            yield {"kind": "fernet_encrypt", "key": key, "plain": plain.hex(), "time": t, "iv": iv.hex(), "token": f._encrypt_from_parts(plain, t, iv).decode()}
    key = keys[0]
    f, other = Fernet(key.encode()), Fernet(keys[1].encode())
    good = f.encrypt(b"correct horse battery staple").decode()
    raw = base64.urlsafe_b64decode(good)
    variants = {"valid": good, "wrong key": other.encrypt(b"x").decode(), "empty": "", "garbage": "!!!!", "newline": good + "\n", "leading space": " " + good,
                "no padding": good.rstrip("="), "standard alphabet": good.replace("-", "+").replace("_", "/"), "inner junk": good[:10] + "!!" + good[10:],
                "truncated 4": good[:-4], "truncated 1": good[:-1], "extra char": good + "A", "extra block": good + "AAAA", "double padding": good + "==",
                "only version": b64u(b"\x80"), "short": b64u(b"\x80" + b"\x00" * 7), "nine bytes": b64u(b"\x80" + b"\x00" * 8), "41 bytes": b64u(b"\x80" + b"\x00" * 40),
                "bad version": b64u(b"\x81" + raw[1:]), "zero version": b64u(b"\x00" + raw[1:])}
    for i, region in [(0, "version"), (3, "time"), (12, "iv"), (30, "cipher"), (len(raw) - 40, "cipher end"), (len(raw) - 5, "tag")]:
        flipped = bytearray(raw)
        flipped[i] ^= 1
        variants[f"flip {region}"] = b64u(bytes(flipped))
    for cut in [1, 16, 32, 33, 48]:
        variants[f"cut {cut} bytes"] = b64u(raw[:-cut])
    for name, token in variants.items():
        try:
            plain = f.decrypt(token.encode()).hex()
            yield {"kind": "fernet_decrypt", "name": name, "key": key, "token": token, "plain": plain}
        except InvalidToken:
            yield {"kind": "fernet_decrypt", "name": name, "key": key, "token": token}


def b64u(raw: bytes) -> str:
    return base64.urlsafe_b64encode(raw).decode()


def main():
    lines = [*jwt_lines(), *b64_lines(), *json_lines(), *fernet_lines()]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    with open(OUT, "w", encoding="utf-8", newline="\n") as fh:
        for line in lines:
            fh.write(json.dumps(line, ensure_ascii=True) + "\n")
    kinds = {}
    for line in lines:
        kinds[line["kind"]] = kinds.get(line["kind"], 0) + 1
    print(f"wrote {len(lines)} lines to {OUT}: {kinds}")


if __name__ == "__main__":
    main()
