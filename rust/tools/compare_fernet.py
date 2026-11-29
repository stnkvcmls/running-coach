"""Cross-decryption between app/crypto.py (cryptography's Fernet) and rust/app/src/crypto.rs, both ways.

1. Python encrypts a spread of plaintexts under several keys (what `crypto.encrypt` writes into
   users.garmin_password_encrypted) -> the Rust test `crypto::tests::interop_with_python` decrypts every one and
   asserts the plaintext, then encrypts the same plaintexts itself (random IV, current time) ->
2. Python decrypts the Rust tokens with `app.crypto.decrypt` (the real module, with ENCRYPTION_KEY set) and
   compares. Fixed-IV/time byte-exact vectors and failure classes are covered separately by the Rust test
   `crypto::tests::matches_cryptography_vectors` against rust/app/tests/auth_fixtures.jsonl.

Usage (repo root, project Python):  .venv2/Scripts/python.exe rust/tools/compare_fernet.py
"""
import json
import os
import random
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

from cryptography.fernet import Fernet  # noqa: E402

PLAINTEXTS = ["", "x", "pässwörd-\U0001f642", "correct horse battery staple", "a" * 15, "b" * 16, "c" * 17, "d" * 1000, "line\nbreak\ttab", " \u0000nul"]


def main():
    tmp = Path(tempfile.mkdtemp(prefix="rc_fernet_"))
    rng = random.Random(7)
    rows = []
    for _ in range(4):
        key = Fernet.generate_key().decode()
        f = Fernet(key.encode())
        for plain in PLAINTEXTS + ["".join(chr(rng.randrange(0x20, 0x2FF)) for _ in range(rng.randrange(0, 80)))]:
            rows.append({"key": key, "plain": plain, "token": f.encrypt(plain.encode()).decode()})
    (tmp / "py.jsonl").write_text("".join(json.dumps(r) + "\n" for r in rows), encoding="utf-8")
    env = {**os.environ, "RC_FERNET_IN": str(tmp / "py.jsonl"), "RC_FERNET_OUT": str(tmp / "rs.jsonl")}
    done = subprocess.run(["cargo", "test", "--manifest-path", str(ROOT / "rust" / "app" / "Cargo.toml"), "crypto::tests::interop_with_python"],
                          env=env, capture_output=True, text=True, encoding="utf-8")
    if done.returncode != 0:
        print(done.stdout[-3000:], done.stderr[-3000:])
        raise SystemExit("Rust could not decrypt Python's tokens (or the test failed)")
    print(f"python -> rust: {len(rows)} tokens decrypted by Rust")

    from app import crypto
    from app.config import settings

    bad = 0
    # split on "\n" only: str.splitlines() also breaks at U+2028, which Rust's JSON writer leaves raw
    out = [json.loads(line) for line in (tmp / "rs.jsonl").read_text(encoding="utf-8").split("\n") if line]
    for row, original in zip(out, rows):
        settings.encryption_key = row["key"]
        if crypto.decrypt(row["token"]) != row["plain"] or row["plain"] != original["plain"] or row["token"] == original["token"]:
            bad += 1
            print("MISMATCH", row["plain"][:40])
    print(f"rust -> python: {len(out)} tokens decrypted by app.crypto.decrypt, {bad} mismatches (tokens differ per call: {len({r['token'] for r in out}) == len(out)})")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
