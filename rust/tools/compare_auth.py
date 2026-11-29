"""Prove the Rust Cloudflare Access JWT auth against the Python original with AUTH_ENABLED=true.

Starts BOTH servers on throwaway copies of the seed DB (clock pinned the same way as compare_routes.py), each
with a stub JWKS endpoint of its own (RC_CF_JWKS_URL: honoured by rust/tools/run_original.py on the Python
side and by config.rs on the Rust side), mints tokens (rust/tools/auth_tokens.py: valid, expired, wrong
audience/kid/signature, alg none and HS256 confusion, crit/b64 headers, garbage, empty, odd emails, ...)
and sends the same requests to both, diffing status, content-type and body bytes. Afterwards it diffs the
database tables of the two servers (the `users` rows above all).

Phases (each starts a fresh pair of servers):
  matrix   every token against GET /api/v1/me; a route x token matrix of reads and writes (ported and
           proxied); header oddities (empty, duplicate, latin-1, lower-case name, cookie, Authorization);
           bad-JSON bodies; then the database diff
  jwks     JWKS fetch failures (500, bad JSON, redirect, [] / {} refetched every time), the 1 h cache
           (no negative caching, no refresh on an unknown kid after a rotation) and the fetch counts
  broken   a truthy but unusable JWKS is cached for an hour (500 every time, one fetch)
  race     12 concurrent first requests for one new user: exactly one row afterwards, only 200/500 answers

Usage (repo root, project Python):  .venv2/Scripts/python.exe rust/tools/compare_auth.py [--phases matrix,jwks]
Environment: RC_VENV, RC_FAKE_NOW as for compare_routes.py. Build the Rust binary first (cargo build in rust/app).
"""
import argparse
import hashlib
import http.client
import http.server
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from datetime import datetime, timedelta
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import auth_tokens as T  # noqa: E402
import compare_routes as CR  # noqa: E402

ROOT, PIN = CR.ROOT, CR.PIN
HEADER = "Cf-Access-Jwt-Assertion"
WEIGHT = re.compile(r'"weight": [0-9.e+-]+')
_TS = re.compile(r"(\d{4}-\d\d-\d\d)([T ])(\d\d:\d\d:\d\d)(\.\d+)?")


# ---------------------------------------------------------------------------------------------
# The JWKS stub: /py/certs for the Python server, /rs/certs for the Rust one (and its child original).

class Stub:
    def __init__(self):
        self.mode = {"py": "ok", "rs": "ok"}
        self.jwks = {"py": None, "rs": None}
        self.hits = {"py": 0, "rs": 0}
        stub = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def do_GET(self):
                who = self.path.split("/")[1]
                stub.hits[who] += 1
                mode = stub.mode[who]
                if mode == "500":
                    return self._send(500, b"boom", "text/plain")
                if mode == "302":
                    self.send_response(302)
                    self.send_header("Location", f"/{who}/ok-certs")
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                if mode == "badjson":
                    return self._send(200, b"this is not json", "application/json")
                if mode == "empty":
                    return self._send(200, b"", "application/json")
                if mode == "201":
                    return self._send(201, json.dumps(stub.jwks[who]).encode(), "application/json")
                self._send(200, json.dumps(stub.jwks[who]).encode(), "application/json")

            def _send(self, code, body, ctype):
                self.send_response(code)
                self.send_header("Content-Type", ctype)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.server.server_address[1]
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def set(self, mode, jwks=None):
        for who in ("py", "rs"):
            self.mode[who] = mode
            if jwks is not None:
                self.jwks[who] = jwks

    def reset_hits(self):
        self.hits = {"py": 0, "rs": 0}


# ---------------------------------------------------------------------------------------------
# A pair of servers.

class Pair:
    def __init__(self, stub: Stub, rust_bin: str):
        self.tmp = Path(tempfile.mkdtemp(prefix="rc_auth_"))
        self.procs = []
        self.db = {"py": self.tmp / "py" / "running_coach.db", "rs": self.tmp / "rs" / "running_coach.db"}
        for db in self.db.values():
            CR.make_db(db)
        self.port = {"py": CR.free_port(), "rs": CR.free_port()}
        self.fb_log = self.tmp / "fallbacks.log"
        auth_env = {"AUTH_ENABLED": "true", "RC_AUTH_ENABLED": "true", "CF_ACCESS_TEAM_DOMAIN": T.TEAM, "CF_ACCESS_AUD": T.AUD}
        env = {who: {**CR.base_env(self.db[who], self.port[who]), **auth_env, "RC_DB_OVERRIDE": str(self.db[who]),
                     "RC_CF_JWKS_URL": f"http://127.0.0.1:{stub.port}/{who}/certs"} for who in ("py", "rs")}
        self.procs.append(subprocess.Popen([sys.executable, str(ROOT / "rust" / "tools" / "run_original.py")], env=env["py"], cwd=ROOT,
                                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        self.procs.append(subprocess.Popen([rust_bin], env={**env["rs"], "RUST_ANYTHING_FALLBACK_LOG": str(self.fb_log)}, cwd=ROOT,
                                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        for who, proc in zip(("py", "rs"), self.procs):
            self._wait(self.port[who], proc)

    @staticmethod
    def _wait(port, proc, timeout=180):
        end = time.time() + timeout
        while time.time() < end:
            if proc.poll() is not None:
                raise SystemExit(f"server on :{port} exited early ({proc.returncode})")
            if send(port, "GET", "/api/v1/me")[0] is not None:
                return
            time.sleep(0.5)
        raise SystemExit(f"server on :{port} never became ready")

    def fallbacks(self):
        return len(self.fb_log.read_text(encoding="utf-8").splitlines()) if self.fb_log.exists() else 0

    def close(self):
        for p in self.procs:
            if os.name == "nt":
                subprocess.run(["taskkill", "/F", "/T", "/PID", str(p.pid)], capture_output=True)
            else:
                p.terminate()
        for p in self.procs:
            try:
                p.wait(timeout=10)
            except Exception:  # noqa: BLE001
                p.kill()
        time.sleep(0.5)

    def cleanup(self):
        shutil.rmtree(self.tmp, ignore_errors=True)


def send(port, method, path, body=None, headers=()):
    """(status, content-type, body bytes). `headers` is a list of (name, value) so a name can repeat."""
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=120)
    try:
        conn.putrequest(method, path, skip_accept_encoding=True)
        data = body.encode("utf-8") if isinstance(body, str) else body
        for name, value in headers:
            conn.putheader(name, value)
        if data is not None:
            conn.putheader("Content-Type", "application/json")
            conn.putheader("Content-Length", str(len(data)))
        conn.endheaders(data)
        r = conn.getresponse()
        return r.status, r.getheader("content-type"), r.read()
    except (http.client.HTTPException, ConnectionError, TimeoutError) as e:
        return None, None, repr(e).encode()
    finally:
        conn.close()


def mask(answer):
    status, ctype, body = answer
    start = datetime.strptime(PIN, "%Y-%m-%d %H:%M:%S")

    def swap(m):
        at = datetime.strptime(f"{m.group(1)} {m.group(3)}", "%Y-%m-%d %H:%M:%S")
        return "[now]" if start <= at < start + timedelta(hours=1) else m.group(0)

    return status, ctype, _TS.sub(swap, body.decode("utf-8", "replace")).encode()


# Trailing whitespace in a header value: uvicorn keeps it (so the token's last segment gets spaces and PyJWT says
# "Invalid crypto padding"), hyper strips it before the app sees it. That is the HTTP parser, not the auth code;
# Cloudflare never sends it. Reported, not counted.
KNOWN_PARSER_DIFFS = {"header: padded header value", "header: tab in value"}


class Run:
    """Sends each request to both servers and keeps score."""

    def __init__(self, pair: Pair, show: int):
        self.pair, self.show = pair, show
        self.total, self.diffs, self.by_rust, self.by_original, self.status_counts = 0, [], 0, 0, {}
        self.known = []

    def both(self, name, method, path, body=None, headers=()):
        a = mask(send(self.pair.port["py"], method, path, body, headers))
        before = self.pair.fallbacks()
        b = mask(send(self.pair.port["rs"], method, path, body, headers))
        proxied = self.pair.fallbacks() != before
        self.total += 1
        self.by_original += proxied
        self.by_rust += not proxied
        self.status_counts[a[0]] = self.status_counts.get(a[0], 0) + 1
        if a != b:
            (self.known if name in KNOWN_PARSER_DIFFS else self.diffs).append((name, method, path, body, a, b, not proxied))
        return a, b, proxied

    def report(self, label):
        print(f"[{label}] {self.total} requests: {self.total - len(self.diffs)} identical, {len(self.diffs)} different; "
              f"{self.by_rust} answered by Rust itself, {self.by_original} proxied to the original; python statuses {dict(sorted(self.status_counts.items(), key=lambda kv: str(kv[0])))}")
        for name, method, path, body, a, b, by_rust in self.diffs[: self.show]:
            print(f"\n--- {name}: {method} {path} {(body or '')[:120]} (rust answered itself: {by_rust})")
            print(f"python: {a[0]} {a[1]} {a[2][:400]!r}")
            print(f"rust:   {b[0]} {b[1]} {b[2][:400]!r}")
        for name, method, path, *_ in self.diffs[self.show:]:
            print(f"also different: {name}: {method} {path}")
        for name, method, path, _, a, b, _ in self.known:
            print(f"known HTTP-parser difference (not counted): {name}: {method} {path}: python {a[0]} {a[2][:80]!r} / rust {b[0]} {b[2][:60]!r}")
        return len(self.diffs)


def dump_tables(db: Path):
    """{table: (rows, md5 of the masked rows, masked rows)}"""
    start = datetime.strptime(PIN, "%Y-%m-%d %H:%M:%S")

    def swap(m):
        at = datetime.strptime(f"{m.group(1)} {m.group(3)}", "%Y-%m-%d %H:%M:%S")
        return "[now]" if start <= at < start + timedelta(hours=1) else m.group(0)

    out = {}
    con = sqlite3.connect(db)
    for (name,) in con.execute("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name"):
        # sync_status.threshold_estimate (written by GET /threshold-estimate, which both servers answer with the
        # Python code) weights efforts by their age in fractional days, so the two processes' clocks differ in the
        # 7th digit; that is not what this harness is about.
        rows = [WEIGHT.sub('"weight": W', _TS.sub(swap, repr(r))) for r in con.execute(f'SELECT * FROM "{name}" ORDER BY rowid')]
        out[name] = (len(rows), hashlib.md5("\n".join(rows).encode()).hexdigest(), rows)
    con.close()
    return out


def diff_databases(pair: Pair, show: int) -> int:
    py, rs = dump_tables(pair.db["py"]), dump_tables(pair.db["rs"])
    bad = 0
    for table in sorted(set(py) | set(rs)):
        a, b = py.get(table), rs.get(table)
        if a is None or b is None or a[:2] != b[:2]:
            bad += 1
            print(f"DB DIFF in table {table}: python {a[:2] if a else None} rust {b[:2] if b else None}")
            for i, (ra, rb) in enumerate(zip(a[2] if a else [], b[2] if b else [])):
                if ra != rb:
                    at = next(k for k in range(min(len(ra), len(rb)) + 1) if ra[k:k + 1] != rb[k:k + 1])
                    print(f"  first differing row #{i}, first difference at char {at}:\n    python ...{ra[max(0, at - 80):at + 120]}\n    rust   ...{rb[max(0, at - 80):at + 120]}")
                    break
    users = py["users"][2]
    print(f"[db] {len(py)} tables compared, {bad} different; users after the run ({len(users)}): " + ", ".join(r.split(",")[1].strip(" '") for r in users[:40]))
    return bad


# ---------------------------------------------------------------------------------------------

READS = [
    "/api/v1/me", "/api/v1/settings", "/api/v1/today", "/api/v1/activities?limit=3", "/api/v1/activities/1", "/api/v1/activities/999999",
    "/api/v1/activities?limit=abc", "/api/v1/strength-routines", "/api/v1/training-plan", "/api/v1/season-plan", "/api/v1/zones",
    "/api/v1/athlete-profile", "/api/v1/coach-memory", "/api/v1/chat", "/api/v1/notification-preferences", "/api/v1/push/vapid-public-key",
    "/api/v1/ai-config", "/api/v1/training-load", "/api/v1/personal-records", "/api/v1/calendar?month=2026-06", "/api/v1/daily-summaries",
    "/api/v1/races/1/pacing", "/api/v1/jobs/1", "/api/v1/threshold-estimate",
    # not ported: the front door proxies them, the original verifies the token itself
    "/api/v1/health-detail", "/api/v1/garmin-credentials/status",
]
WRITES = [
    ("POST", "/api/v1/coach-memory", '{"category": "niggle", "tag": "left achilles", "note": "tight after long runs"}'),
    ("PUT", "/api/v1/coach-memory/1", '{"note": "updated note"}'),
    ("PATCH", "/api/v1/activities/1/rpe", '{"rpe": 7}'),
    ("POST", "/api/v1/daily-checkin?date=2026-05-05", '{"soreness": 3, "energy": 4, "mood": 5, "soreness_note": "left calf"}'),
    ("POST", "/api/v1/ai-config", '{"provider": "gemini", "model": "gemini-2.5-flash"}'),
    ("POST", "/api/v1/push-subscriptions", '{"endpoint": "https://push.example/e1", "keys": {"p256dh": "p1", "auth": "a1"}}'),
    ("PUT", "/api/v1/notification-preferences", '{"enabled": false}'),
    ("DELETE", "/api/v1/chat", None),
    ("DELETE", "/api/v1/coach-memory/1", None),
    ("POST", "/api/v1/coach-memory", '{"tag":'),                    # invalid JSON: FastAPI answers 422 before it looks at the token
    ("PUT", "/api/v1/zones", "not json"),
    ("PATCH", "/api/v1/activities/1/rpe", b'{"rpe": 7}\xff'),
    ("POST", "/api/v1/ai-config", '{"provider": 5}'),                # valid JSON, invalid fields: 401 first, then 422
    ("PATCH", "/api/v1/activities/abc/rpe", '{"rpe": 7}'),
    # plan routes that enqueue / write (rust/app/src/routes/plan/actions.rs)
    ("POST", "/api/v1/training-plan/generate", None),
    ("POST", "/api/v1/training-plan/days/2/briefing", None),
    ("POST", "/api/v1/training-plan/days/abc/briefing", None),
    ("POST", "/api/v1/training-plan/adapt-day", '{"plan_day_id": 3, "action": "dismiss"}'),
    ("POST", "/api/v1/training-plan/adapt-day", '{"plan_day_id": "x"'),  # invalid JSON: 422 before the token is looked at
    ("POST", "/api/v1/training-plan/realign", '{"action": "dismiss"}'),
    ("POST", "/api/v1/training-plan/realign", '{"action": "nope"}'),
    ("POST", "/api/v1/training-plan/realign", "not json"),
    # threshold estimate (rust/app/src/routes/profile/threshold.rs): a body route, so unparsable JSON answers 422 before the token
    ("POST", "/api/v1/threshold-estimate/apply", '{"fields": ["max_hr"]}'),
    ("POST", "/api/v1/threshold-estimate/apply", '{"fields":'),
    ("POST", "/api/v1/threshold-estimate/apply", '{"fields": [1]}'),
    # HEAD: FastAPI answers 405 before it looks at the token (rust/app/src/routes/head.rs)
    ("HEAD", "/api/v1/me", None),
    ("HEAD", "/api/v1/threshold-estimate", None),
    ("HEAD", "/api/v1/nonexistent", None),
]


def phase_matrix(stub, rust_bin, show):
    K = T.Keys()
    stub.set("ok", K.jwks())
    now = T.pin_epoch(PIN)
    pair = Pair(stub, rust_bin)
    try:
        run = Run(pair, show)
        tok = {name: token for name, token in T.cases(K, now)}
        tok["seed user (dev@localhost)"] = T.mint({"alg": "RS256", "kid": T.GOOD_KID}, T.claims(now, email="dev@localhost"), K.good)
        for name, token in T.cases(K, now):
            run.both(f"token: {name}", "GET", "/api/v1/me", headers=[(HEADER, token)])
        run.both("token: seed user", "GET", "/api/v1/me", headers=[(HEADER, tok["seed user (dev@localhost)"])])

        routes = [("GET", p, None) for p in READS] + WRITES
        for who in ("seed user (dev@localhost)", "valid alice", "valid bob", "expired", "signed by rogue key", "alg none unsigned", "aud missing"):
            for method, path, body in routes:
                run.both(f"{who}", method, path, body, [(HEADER, tok[who])])
        for method, path, body in routes:
            run.both("no header", method, path, body)
        # user isolation: alice's memory is invisible to bob and to the seed user, and vice versa
        alice, bob, seed = (tok["valid alice"], tok["valid bob"], tok["seed user (dev@localhost)"])
        for who, token in (("alice", alice), ("bob", bob), ("seed", seed)):
            run.both(f"isolation {who}", "POST", "/api/v1/coach-memory", json.dumps({"tag": f"owned by {who}", "note": "n"}), [(HEADER, token)])
        for who, token in (("alice", alice), ("bob", bob), ("seed", seed)):
            a, b, _ = run.both(f"isolation {who}", "GET", "/api/v1/coach-memory", headers=[(HEADER, token)])
            print(f"  isolation, {who} sees: {re.findall(rb'owned by [a-z]+', a[2])}")

        good = tok["valid alice"]
        odd = [
            ("empty header", [(HEADER, "")]), ("blank header", [(HEADER, " ")]), ("lower-case name", [(HEADER.lower(), good)]),
            ("upper-case name", [(HEADER.upper(), good)]), ("two headers, valid first", [(HEADER, good), (HEADER, "garbage")]),
            ("two headers, garbage first", [(HEADER, "garbage"), (HEADER, good)]), ("latin-1 byte", [(HEADER, b"caf\xe9.a.b")]),
            ("latin-1 byte in valid token", [(HEADER, good.encode() + b"\xe9")]), ("Authorization bearer", [("Authorization", "Bearer " + good)]),
            ("cookie CF_Authorization", [("Cookie", "CF_Authorization=" + good)]), ("padded header value", [(HEADER, "  " + good + "  ")]),
            ("other header name", [("Cf-Access-Jwt-Assertion-X", good)]), ("tab in value", [(HEADER, good + "\t")]),
            ("token 60 KB", [(HEADER, "a" * 60000 + ".b.c")]),
        ]
        for name, headers in odd:
            run.both(f"header: {name}", "GET", "/api/v1/me", headers=headers)
            run.both(f"header: {name}", "GET", "/api/v1/health-detail", headers=headers)
        run.both("unknown api path", "GET", "/api/v1/nope", headers=[(HEADER, good)])
        run.both("unknown api path, no token", "GET", "/api/v1/nope")
        run.both("wrong method", "DELETE", "/api/v1/me", headers=[(HEADER, good)])
        run.both("wrong method, no token", "DELETE", "/api/v1/me")
        run.both("openapi (no auth in the original)", "GET", "/openapi.json")
        # Static files, the service worker, the SPA and the docs need no token (Rust serves them: routes/statics.rs)
        assets = sorted((ROOT / "frontend" / "dist" / "assets").glob("*.css"))[:1]
        open_paths = ["/", "/calendar", "/sw.js", "/static/sw.js", "/static/manifest.json", "/static/nope", "/static/", "/assets/nope",
                      "/docs", "/redoc", "/docs/oauth2-redirect", "/api/nope", "/api/v1/today/"]
        open_paths += [f"/assets/{p.name}" for p in assets]
        for path in open_paths:
            run.both("open path, no token", "GET", path)
            run.both("open path, garbage token", "GET", path, headers=[(HEADER, "garbage")])
            run.both("open path, expired token", "GET", path, headers=[(HEADER, tok["expired"])])
        run.both("open path, POST", "POST", "/static/sw.js", headers=[(HEADER, good)])
        run.both("open path, POST", "POST", "/calendar")
        run.both("open path, HEAD", "HEAD", "/static/sw.js")
        run.both("open path, HEAD", "HEAD", "/docs")
        failures = run.report("matrix")
        pair.close()
        failures += diff_databases(pair, show)
        return failures
    finally:
        pair.close()
        pair.cleanup()


def phase_jwks(stub, rust_bin, show):
    K = T.Keys()
    now = T.pin_epoch(PIN)
    good = T.mint({"alg": "RS256", "kid": T.GOOD_KID}, T.claims(now), K.good)
    stub.set("500", K.jwks())
    stub.reset_hits()
    pair = Pair(stub, rust_bin)
    try:
        run = Run(pair, show)
        H = lambda t: [(HEADER, t)]
        run.both("500: missing header (no fetch)", "GET", "/api/v1/me")
        run.both("500: garbage token still needs the JWKS", "GET", "/api/v1/me", headers=H("garbage"))
        run.both("500: valid token", "GET", "/api/v1/me", headers=H(good))
        run.both("500: proxied route", "GET", "/api/v1/health-detail", headers=H(good))
        for mode in ("badjson", "empty", "302", "201"):
            stub.set(mode)
            run.both(f"{mode}: valid token", "GET", "/api/v1/me", headers=H(good))
        stub.set("ok", [])
        run.both("[] (falsy: refetched, and a list has no .get)", "GET", "/api/v1/me", headers=H(good))
        run.both("[] again", "GET", "/api/v1/me", headers=H(good))
        stub.set("ok", {})
        run.both("{} (falsy: refetched; no keys -> unknown kid)", "GET", "/api/v1/me", headers=H(good))
        run.both("{} again", "GET", "/api/v1/me", headers=H(good))
        stub.set("ok", K.jwks())
        run.both("recovered", "GET", "/api/v1/me", headers=H(good))
        stub.set("500")
        for i in range(3):
            run.both(f"cached while the endpoint is down #{i}", "GET", "/api/v1/me", headers=H(good))
        rotated = T.Keys()
        new_kid = T.mint({"alg": "RS256", "kid": "kid-new"}, T.claims(now, email="new@example.com"), rotated.good)
        stub.set("ok", {"keys": [T.Keys.jwk(rotated.good, "kid-new")]})
        run.both("rotation: unknown kid, no refresh (1 h cache)", "GET", "/api/v1/me", headers=H(new_kid))
        run.both("rotation: old key still served from the cache", "GET", "/api/v1/me", headers=H(good))
        failures = run.report("jwks")
        print(f"[jwks] fetches: python {stub.hits['py']}, rust(+child) {stub.hits['rs']}")
        if stub.hits["py"] != stub.hits["rs"]:
            print("FETCH COUNT DIFFERS")
            failures += 1
        return failures
    finally:
        pair.close()
        pair.cleanup()


def phase_broken(stub, rust_bin, show):
    K = T.Keys()
    now = T.pin_epoch(PIN)
    good = T.mint({"alg": "RS256", "kid": T.GOOD_KID}, T.claims(now), K.good)
    stub.set("ok", {"keys": "x"})
    stub.reset_hits()
    pair = Pair(stub, rust_bin)
    try:
        run = Run(pair, show)
        for i in range(3):
            run.both(f"truthy broken JWKS #{i}", "GET", "/api/v1/me", headers=[(HEADER, good)])
        stub.set("ok", K.jwks())
        run.both("endpoint fixed, but the broken JWKS is cached", "GET", "/api/v1/me", headers=[(HEADER, good)])
        failures = run.report("broken")
        print(f"[broken] fetches: python {stub.hits['py']}, rust(+child) {stub.hits['rs']}")
        if stub.hits["py"] != stub.hits["rs"]:
            print("FETCH COUNT DIFFERS")
            failures += 1
        return failures
    finally:
        pair.close()
        pair.cleanup()


def phase_race(stub, rust_bin, show):
    K = T.Keys()
    now = T.pin_epoch(PIN)
    stub.set("ok", K.jwks())
    pair = Pair(stub, rust_bin)
    failures = 0
    try:
        token = T.mint({"alg": "RS256", "kid": T.GOOD_KID}, T.claims(now, email="race@example.com"), K.good)
        results = {}
        for who in ("py", "rs"):
            statuses, lock = [], threading.Lock()

            def go():
                s = send(pair.port[who], "GET", "/api/v1/me", headers=[(HEADER, token)])[0]
                with lock:
                    statuses.append(s)

            threads = [threading.Thread(target=go) for _ in range(12)]
            [t.start() for t in threads]
            [t.join() for t in threads]
            results[who] = sorted(statuses, key=str)
        pair.close()
        for who in ("py", "rs"):
            rows = sqlite3.connect(pair.db[who]).execute("SELECT COUNT(*) FROM users WHERE email='race@example.com'").fetchone()[0]
            ok = rows == 1 and set(results[who]) <= {200, 500}
            print(f"[race] {who}: statuses {results[who]}, rows for the new user: {rows} -> {'ok' if ok else 'BAD'}")
            failures += not ok
        return failures
    finally:
        pair.close()
        pair.cleanup()


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser()
    ap.add_argument("--phases", default="matrix,jwks,broken,race")
    ap.add_argument("--show", type=int, default=8)
    ap.add_argument("--rust-bin", default=str(ROOT / "rust" / "app" / "target" / "debug" / "run_original.exe"))
    args = ap.parse_args()
    stub = Stub()
    failures = 0
    for name in args.phases.split(","):
        print(f"=== phase {name}")
        failures += {"matrix": phase_matrix, "jwks": phase_jwks, "broken": phase_broken, "race": phase_race}[name](stub, args.rust_bin, args.show)
    print("RESULT:", "all identical" if not failures else f"{failures} difference(s)")
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
