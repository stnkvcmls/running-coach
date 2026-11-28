"""Cloudflare-Access-shaped test tokens for the auth port: keys, a JWKS and a matrix of tokens that each
break one rule PyJWT enforces (or that PyJWT surprisingly accepts).

Shared by `compare_auth.py` (live servers) and `gen_auth_fixtures.py` (Rust unit-test fixtures). Only the
public halves of the keys ever leave a run; nothing here is a real credential.
"""
import base64
import hashlib
import hmac
import json
from datetime import datetime, timezone

from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import padding, rsa
from jwt.utils import to_base64url_uint

AUD = "test-aud-tag-0123456789abcdef"
TEAM = "test-team.cloudflareaccess.com"
GOOD_KID, OTHER_KID = "kid-good", "kid-other"
UNSET = object()  # a claim to leave out, as opposed to None (JSON null)


def b64(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def pin_epoch(pin: str) -> float:
    return datetime.strptime(pin, "%Y-%m-%d %H:%M:%S").replace(tzinfo=timezone.utc).timestamp()


def jdump(obj) -> bytes:
    return json.dumps(obj, separators=(",", ":")).encode()


class Keys:
    def __init__(self):
        mk = lambda: rsa.generate_private_key(65537, 2048)
        self.good, self.other, self.rogue = mk(), mk(), mk()

    @staticmethod
    def jwk(priv, kid=None, **extra) -> dict:
        nums = priv.public_key().public_numbers()
        jwk = {"kty": "RSA", "alg": "RS256", "use": "sig", "e": to_base64url_uint(nums.e).decode(), "n": to_base64url_uint(nums.n).decode()}
        if kid is not None:
            jwk = {"kid": kid, **jwk}
        return {**jwk, **extra}

    def jwks(self) -> dict:
        return {"keys": [self.jwk(self.good, GOOD_KID), self.jwk(self.other, OTHER_KID)], "public_cert": {"kid": GOOD_KID, "cert": "-----BEGIN CERTIFICATE-----\n"}}


def rs256(priv, signing_input: bytes) -> bytes:
    return priv.sign(signing_input, padding.PKCS1v15(), hashes.SHA256())


def mint(header, payload, key=None, *, sig=None, header_bytes=None, payload_bytes=None) -> str:
    """header/payload as dicts (or raw bytes), signed RS256 with `key` unless `sig` (raw bytes) is given."""
    h = header_bytes if header_bytes is not None else (header if isinstance(header, bytes) else jdump(header))
    p = payload_bytes if payload_bytes is not None else (payload if isinstance(payload, bytes) else jdump(payload))
    signing_input = f"{b64(h)}.{b64(p)}".encode()
    if sig is None:
        sig = rs256(key, signing_input) if key is not None else b""
    return f"{signing_input.decode()}.{b64(sig)}"


def claims(now: float, **over) -> dict:
    base = {
        "aud": [AUD], "email": "alice@example.com", "exp": int(now) + 86400, "iat": int(now) - 60, "nbf": int(now) - 60,
        "iss": f"https://{TEAM}", "type": "app", "identity_nonce": "n0nce", "sub": "11111111-2222-3333-4444-555555555555", "country": "SE",
    }
    for k, v in over.items():
        if v is UNSET:
            base.pop(k, None)
        else:
            base[k] = v
    return base


def cases(K: Keys, now: float, aud: str = AUD):
    """[(name, token)] against `K.jwks()`. The first entry is the plain valid token."""
    out = []
    add = lambda name, token: out.append((name, token))
    gh = {"alg": "RS256", "kid": GOOD_KID, "typ": "JWT"}
    C = lambda **o: claims(now, **o)
    valid = mint(gh, C(), K.good)
    h_, p_, s_ = valid.split(".")

    add("valid alice", valid)
    add("valid bob", mint(gh, C(email="bob@example.com"), K.good))
    add("valid second jwks key", mint({"alg": "RS256", "kid": OTHER_KID}, C(email="carol@example.com"), K.other))
    add("valid aud string", mint(gh, C(aud=aud, email="dave@example.com"), K.good))
    add("valid aud list with others", mint(gh, C(aud=["x", aud, "y"], email="erin@example.com"), K.good))
    add("valid no exp (pyjwt does not require it)", mint(gh, C(exp=UNSET, email="frank@example.com"), K.good))
    add("valid no nbf iat iss", mint(gh, C(nbf=UNSET, iat=UNSET, iss=UNSET, email="gina@example.com"), K.good))
    add("valid exp numeric string", mint(gh, C(exp=str(int(now) + 9999), email="hank@example.com"), K.good))
    add("valid exp float", mint(gh, C(exp=int(now) + 9999.7, email="ivy@example.com"), K.good))
    add("valid padded signature", f"{h_}.{p_}.{s_}" + "=" * (-len(s_) % 4))
    add("valid utf-16 header", mint(None, C(email="jo@example.com"), K.good, header_bytes=jdump(gh).decode().encode("utf-16")))
    add("valid duplicate kid (last wins)", mint(None, C(email="kim@example.com"), K.good, header_bytes=b'{"alg":"RS256","kid":"nope","kid":"kid-good"}'))
    add("valid extra header fields", mint({**gh, "x5t": "abc", "cty": "x"}, C(email="lee@example.com"), K.good))

    add("expired", mint(gh, C(exp=int(now) - 100), K.good))
    add("expired and wrong aud (exp first)", mint(gh, C(exp=int(now) - 100, aud="nope"), K.good))
    add("exp zero", mint(gh, C(exp=0), K.good))
    add("exp true", mint(gh, C(exp=True), K.good))
    add("exp null", mint(gh, C(exp=None), K.good))
    add("exp text", mint(gh, C(exp="soon"), K.good))
    add("exp list", mint(gh, C(exp=[1]), K.good))
    add("exp nan", mint(None, None, K.good, payload_bytes=b'{"aud":"%s","email":"a@b.c","exp":NaN}' % aud.encode(), header_bytes=jdump(gh)))
    add("nbf in the future", mint(gh, C(nbf=int(now) + 5000), K.good))
    add("nbf null", mint(gh, C(nbf=None), K.good))
    add("iat in the future", mint(gh, C(iat=int(now) + 5000), K.good))
    add("iat text", mint(gh, C(iat="x"), K.good))
    add("iat and nbf and exp all bad (iat first)", mint(gh, C(iat=int(now) + 5000, nbf=int(now) + 5000, exp=1), K.good))
    add("nbf and exp bad (nbf first)", mint(gh, C(nbf=int(now) + 5000, exp=1), K.good))
    add("wrong aud", mint(gh, C(aud=["other"]), K.good))
    add("wrong aud string", mint(gh, C(aud="other"), K.good))
    add("aud missing", mint(gh, C(aud=UNSET), K.good))
    add("aud null", mint(gh, C(aud=None), K.good))
    add("aud empty string", mint(gh, C(aud=""), K.good))
    add("aud empty list", mint(gh, C(aud=[]), K.good))
    add("aud number", mint(gh, C(aud=5), K.good))
    add("aud list with number", mint(gh, C(aud=[aud, 5]), K.good))
    add("aud object", mint(gh, C(aud={"a": 1}), K.good))
    add("aud true", mint(gh, C(aud=True), K.good))
    add("aud case differs", mint(gh, C(aud=aud.upper()), K.good))
    add("sub number", mint(gh, C(sub=5), K.good))
    add("jti number", mint(gh, C(jti=5), K.good))
    add("jti string ok", mint(gh, C(jti="abc", email="mia@example.com"), K.good))

    add("wrong kid", mint({**gh, "kid": "nope"}, C(), K.good))
    add("no kid", mint({"alg": "RS256"}, C(), K.good))
    add("kid number", mint({**gh, "kid": 5}, C(), K.good))
    add("kid null", mint({**gh, "kid": None}, C(), K.good))
    add("kid list", mint({**gh, "kid": ["kid-good"]}, C(), K.good))
    add("kid empty", mint({**gh, "kid": ""}, C(), K.good))
    add("kid of good but signed by other key", mint({"alg": "RS256", "kid": OTHER_KID}, C(), K.good))
    add("signed by rogue key", mint(gh, C(), K.rogue))
    add("tampered payload", f"{h_}.{b64(jdump(C(email='root@example.com')))}.{s_}")
    add("tampered header", f"{b64(jdump({**gh, 'typ': 'XXX'}))}.{p_}.{s_}")
    add("signature truncated", f"{h_}.{p_}.{s_[:-8]}")
    add("signature one char short", f"{h_}.{p_}.{s_[:-1]}")
    add("signature empty", f"{h_}.{p_}.")
    add("signature junk char", f"{h_}.{p_}.{s_[:-3]}!!!")
    add("signature trailing bits", f"{h_}.{p_}.{s_[:-1]}{'B' if s_[-1] != 'B' else 'C'}")
    add("signature too many pads", f"{h_}.{p_}.{s_}===")
    add("signature standard alphabet", f"{h_}.{p_}.{s_.replace('-', '+').replace('_', '/')}")
    add("signature 256 zero bytes", mint(gh, C(), sig=b"\x00" * 256))
    add("signature 300 bytes", mint(gh, C(), sig=b"\x01" * 300))

    unsigned = lambda hdr: mint(hdr, C(email="evil@example.com"), None)
    add("alg none unsigned", unsigned({"alg": "none", "kid": GOOD_KID}))
    add("alg None unsigned", unsigned({"alg": "None", "kid": GOOD_KID}))
    pem = K.good.public_key().public_bytes(serialization.Encoding.PEM, serialization.PublicFormat.SubjectPublicKeyInfo)
    hs = lambda secret, hdr: (lambda si: f"{si}.{b64(hmac.new(secret, si.encode(), hashlib.sha256).digest())}")(f"{b64(jdump(hdr))}.{b64(jdump(C(email='evil@example.com')))}")
    add("alg HS256 with public pem as secret", hs(pem, {"alg": "HS256", "kid": GOOD_KID}))
    add("alg HS256 with jwk n as secret", hs(Keys.jwk(K.good)["n"].encode(), {"alg": "HS256", "kid": GOOD_KID}))
    add("alg HS256 with empty secret", hs(b"", {"alg": "HS256", "kid": GOOD_KID}))
    add("alg RS384", mint({**gh, "alg": "RS384"}, C(), K.good))
    add("alg ES256", mint({**gh, "alg": "ES256"}, C(), K.good))
    add("alg lowercase", mint({**gh, "alg": "rs256"}, C(), K.good))
    add("alg missing", mint({"kid": GOOD_KID}, C(), K.good))
    add("alg empty", mint({**gh, "alg": ""}, C(), K.good))
    add("alg null", mint({**gh, "alg": None}, C(), K.good))
    add("alg list", mint({**gh, "alg": ["RS256"]}, C(), K.good))
    add("alg number", mint({**gh, "alg": 0}, C(), K.good))

    add("crit b64 and b64 false", mint({**gh, "crit": ["b64"], "b64": False}, b"", K.good))
    add("b64 false without crit", mint({**gh, "b64": False}, b"", K.good))
    add("b64 false with payload", mint({**gh, "b64": False, "crit": ["b64"]}, C(), K.good))
    add("b64 true with crit", mint({**gh, "crit": ["b64"], "b64": True}, C(email="nina@example.com"), K.good))
    add("crit without b64 header", mint({**gh, "crit": ["b64"]}, C(), K.good))
    add("crit empty list", mint({**gh, "crit": []}, C(), K.good))
    add("crit unsupported", mint({**gh, "crit": ["exp"], "exp": 1}, C(), K.good))
    add("crit string", mint({**gh, "crit": "b64"}, C(), K.good))
    add("crit number entry", mint({**gh, "crit": [1]}, C(), K.good))
    add("crit null", mint({**gh, "crit": None}, C(), K.good))

    for name, tok in [
        ("garbage", "garbage"), ("one dot", "a.b"), ("two dots junk", "a.b.c"), ("only dots", "..."), ("two dots", ".."), ("one dot only", "."),
        ("space", " "), ("jwt-ish prefix", "eyJ"), ("bearer prefix", "Bearer " + valid), ("space inside", valid[:20] + " " + valid[20:]),
        ("extra segment", valid + ".AAAA"), ("extra segment junk", valid + ".!"), ("accent", "café.a.b"), ("long junk", "a" * 20000 + ".b.c"),
        ("empty header segment", f".{p_}.{s_}"), ("empty payload segment", f"{h_}..{s_}"), ("newline-ish", valid + "\\n"),
    ]:
        add(name, tok)

    for name, hb in [
        ("header not json", b"not json"), ("header empty", b""), ("header array", b"[]"), ("header string", b'"x"'), ("header number", b"5"),
        ("header null", b"null"), ("header true", b"true"), ("header empty object", b"{}"), ("header bom", b"\xef\xbb\xbf" + jdump(gh)),
        ("header double bom", b"\xef\xbb\xbf\xef\xbb\xbf" + jdump(gh)), ("header invalid utf8", b'{"kid":"\xff"}'), ("header truncated utf8", b'{"kid":"\xe2\x82'),
        ("header trailing data", jdump(gh) + b" x"), ("header NaN", b'{"alg":NaN}'), ("header unterminated", b'{"alg":"RS256"'),
        ("header trailing comma", b'{"alg":"RS256",}'), ("header multiline error", b'{\n"alg":\n"RS256"\n"kid":1}'), ("header big int", b'{"a":' + b"9" * 4400 + b"}"),
        ("header utf-16 odd", "{}".encode("utf-16-le") + b"\x00\x41\x00"), ("header surrogate escape", b'{"kid":"\\ud800"}'),
    ]:
        add(name, mint(None, C(), K.good, header_bytes=hb))

    for name, pb in [
        ("payload not json", b"not json"), ("payload empty", b""), ("payload array", b"[]"), ("payload string", b'"x"'), ("payload number", b"5"),
        ("payload null", b"null"), ("payload bom", b"\xef\xbb\xbf" + jdump(C())), ("payload invalid utf8", b'{"email":"\xff"}'),
        ("payload trailing data", jdump(C()) + b" x"), ("payload unterminated", b'{"aud":"x"'), ("payload nan email", b'{"aud":"%s","email":NaN}' % aud.encode()),
        ("payload duplicate email (last wins)", b'{"aud":["%s"],"email":"first@example.com","email":"last@example.com"}' % aud.encode()),
        ("payload utf-8 emoji email", ('{"aud":"%s","email":"\U0001f600@example.com"}' % aud).encode()),
    ]:
        add(name, mint(gh, None, K.good, payload_bytes=pb))

    big = "x" * 300
    for name, email in [
        ("email missing", UNSET), ("email empty", ""), ("email null", None), ("email zero", 0), ("email int", 12345), ("email float", 1.5),
        ("email true", True), ("email false", False), ("email empty list", []), ("email list", ["a@example.com"]), ("email empty object", {}),
        ("email object", {"a": 1}), ("email uppercase", "ALICE@example.com"), ("email unicode", "ünï@example.com"), ("email emoji", "\U0001f600@example.com"),
        ("email long", big + "@example.com"), ("email padded", " alice@example.com "), ("email sql-ish", "x'; DROP TABLE users;--@example.com"),
        ("email huge int", 10**30), ("email negative", -5), ("email NaN-ish string", "NaN"),
    ]:
        add(name, mint(gh, C(email=email), K.good))
    return out
