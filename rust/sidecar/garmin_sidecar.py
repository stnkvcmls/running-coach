"""Garmin sidecar: the ONLY Python left in the Rust build. A thin method-call RPC around `garminconnect`.

Contract: rust/GARMIN.md section 3. The sidecar has no database, no crypto, no mapping and no error handling of its
own: it holds the `Garmin` clients (cached per user id) and the pending MFA logins, forwards one library method per
request, and answers with the raw JSON result or the exception class name + `str(exc)` verbatim. Standard library
only (plus `garminconnect`); loopback only.

  GARMIN_SIDECAR_PORT / PORT   port to listen on (default 8765)
  GARMIN_SIDECAR_SECRET        if set, every request must carry it in `X-Sidecar-Secret`
  RC_FAKE_GARMIN               test only: scenario file of the recorded-fixture fake (rust/tools/garmin_fake)
"""
import hmac
import json
import os
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

if os.environ.get("RC_FAKE_GARMIN"):  # test only: serve the same recorded fixtures as the original's in-process fake
    sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "tools", "garmin_fake"))
    import fake_garmin

    fake_garmin.install()

from garminconnect import Garmin  # noqa: E402

LIB_VERSION = "0.3.2"
SECRET = os.environ.get("GARMIN_SIDECAR_SECRET", "")
MFA_TTL = 300  # seconds, `_MFA_TTL` in app/garmin_sync.py

_clients: dict[int, Garmin] = {}
_clients_lock = threading.Lock()
_mfa: dict[int, tuple] = {}  # user id -> (Garmin, email, password, started_at), like `_mfa_sessions`
_mfa_lock = threading.Lock()

ALLOWED = {
    "get_full_name", "get_activities", "get_activity", "get_activity_splits", "get_activity_hr_in_timezones",
    "get_activity_weather", "get_activity_split_summaries", "get_activity_typed_splits", "get_activity_details",
    "get_stats", "get_user_summary", "get_heart_rates", "get_sleep_data", "get_all_day_stress", "get_hrv_data",
    "get_body_composition", "get_user_profile", "connectapi", "upload_workout", "schedule_workout",
}


class Bad(Exception):
    """A malformed request (HTTP 400), not a Garmin outcome."""


def _error(exc: BaseException) -> dict:
    return {"ok": False, "error": {"type": type(exc).__name__, "module": type(exc).__module__, "message": str(exc)}}


def _client_for(user_id: int, email: str, password: str, token_dir: str) -> dict:
    """`_get_client_for` (app/garmin_sync.py:77): reuse a live cached client, else log in with the token dir."""
    with _clients_lock:
        client = _clients.get(user_id)
        if client is not None:
            try:
                return {"cached": True, "full_name": client.get_full_name()}
            except Exception:
                _clients.pop(user_id, None)
        os.makedirs(token_dir, exist_ok=True)
        client = Garmin(email, password)
        client.login(token_dir)
        _clients[user_id] = client
        return {"cached": False, "full_name": client.get_full_name()}


def _call(user_id: int, method: str, args: list, kwargs: dict):
    if method not in ALLOWED:
        raise Bad(f"method not allowed: {method}")
    with _clients_lock:
        client = _clients.get(user_id)
    if client is None:
        return {"ok": False, "error": {"type": "NoClient", "module": "sidecar", "message": f"no client for user {user_id}"}}
    return {"ok": True, "result": getattr(client, method)(*args, **kwargs)}


def _purge_mfa() -> None:
    now = time.time()
    with _mfa_lock:
        for uid in [u for u, entry in _mfa.items() if now - entry[-1] > MFA_TTL]:
            _mfa.pop(uid, None)


def _finalize(user_id: int, garmin: Garmin, token_dir: str) -> None:
    """`_finalize_connect`'s token half (app/garmin_sync.py:191): dump tokens, drop the stale cached client."""
    os.makedirs(token_dir, exist_ok=True)
    token_client = getattr(garmin, "client", None) or getattr(garmin, "garth", None)
    token_client.dump(token_dir)
    with _clients_lock:
        _clients.pop(user_id, None)


def _connect_start(b: dict) -> dict:
    _purge_mfa()
    garmin = Garmin(b["email"], b["password"], return_on_mfa=True)
    result, _ = garmin.login()  # no tokenstore: forces the credential login
    if result == "needs_mfa":
        with _mfa_lock:
            _mfa[b["user_id"]] = (garmin, b["email"], b["password"], time.time())
        return {"ok": True, "result": {"status": "mfa_required"}}
    _finalize(b["user_id"], garmin, b["token_dir"])
    return {"ok": True, "result": {"status": "connected"}}


def _connect_mfa(b: dict) -> dict:
    with _mfa_lock:
        entry = _mfa.pop(b["user_id"], None)
    if entry is None:
        raise ValueError("No pending Garmin MFA login; restart the connect flow.")
    garmin, email, password, started = entry
    if time.time() - started > MFA_TTL:
        raise ValueError("MFA session expired; restart the connect flow.")
    garmin.resume_login(None, b["code"])  # client_state is held on the client instance
    _finalize(b["user_id"], garmin, b["token_dir"])
    return {"ok": True, "result": {"status": "connected", "email": email, "password": password}}


def _drop(b: dict) -> dict:
    with _mfa_lock:
        _mfa.pop(b["user_id"], None)
    with _clients_lock:
        _clients.pop(b["user_id"], None)
    return {"ok": True, "result": None}


def route(method: str, path: str, query: dict, body: dict):
    if method == "GET" and path == "/healthz":
        return {"ok": True, "lib": LIB_VERSION, "fake": bool(os.environ.get("RC_FAKE_GARMIN"))}
    if method == "GET" and path == "/v1/connect/pending":
        with _mfa_lock:
            return {"ok": True, "result": {"mfa_pending": int(query["user_id"][0]) in _mfa}}
    if method != "POST":
        return None
    try:
        if path == "/v1/client":
            return {"ok": True, "result": _client_for(body["user_id"], body["email"], body["password"], body["token_dir"])}
        if path == "/v1/call":
            return _call(body["user_id"], body["method"], body.get("args") or [], body.get("kwargs") or {})
        if path == "/v1/connect/start":
            return _connect_start(body)
        if path == "/v1/connect/mfa":
            return _connect_mfa(body)
        if path == "/v1/client/drop":
            return _drop(body)
    except Bad:
        raise
    except KeyError as exc:  # a missing field of OUR request (the Garmin methods' KeyErrors are inside _call too)
        if path != "/v1/call" and str(exc).strip("'") in ("user_id", "email", "password", "token_dir", "code"):
            raise Bad(f"missing field {exc}") from exc
        return _error(exc)
    except Exception as exc:  # the Garmin outcome: class name + text verbatim
        return _error(exc)
    return None


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_args):  # silent: no credentials or health data in logs
        pass

    def _send(self, status: int, doc: dict) -> None:
        raw = json.dumps(doc, default=str).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def _handle(self, method: str) -> None:
        if SECRET and self.path != "/healthz" and not hmac.compare_digest(self.headers.get("X-Sidecar-Secret", ""), SECRET):
            return self._send(401, {"ok": False, "error": {"type": "Forbidden", "message": "bad secret"}})
        parts = urlsplit(self.path)
        body: dict = {}
        if method == "POST":
            length = int(self.headers.get("Content-Length") or 0)
            try:
                body = json.loads(self.rfile.read(length) or b"{}")
                assert isinstance(body, dict)
            except Exception:
                return self._send(400, {"ok": False, "error": {"type": "BadRequest", "message": "body is not a JSON object"}})
        try:
            doc = route(method, parts.path, parse_qs(parts.query), body)
        except Bad as exc:
            return self._send(400, {"ok": False, "error": {"type": "BadRequest", "message": str(exc)}})
        except Exception as exc:  # a sidecar bug, not a Garmin outcome
            return self._send(500, {"ok": False, "error": {"type": "SidecarInternalError", "message": repr(exc)}})
        if doc is None:
            return self._send(404, {"ok": False, "error": {"type": "NotFound", "message": parts.path}})
        self._send(200, doc)

    def do_GET(self):  # noqa: N802
        self._handle("GET")

    def do_POST(self):  # noqa: N802
        self._handle("POST")


def main() -> None:
    port = int(os.environ.get("GARMIN_SIDECAR_PORT") or os.environ.get("PORT") or 8765)
    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    server.daemon_threads = True
    server.serve_forever()


if __name__ == "__main__":
    main()
