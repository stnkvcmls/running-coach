"""Fake Garmin: a recorded-fixture stand-in for Garmin's servers, UNDER the real `garminconnect` library.

`install()` replaces `garminconnect.client.Client` by `FakeClient`, a subclass of the real client that keeps the
token-file code (`dump/load/loads`) and the real request/error handling (`_run_request`: `API Error {status} -
{message}`, 204 handling, 401 refresh-and-retry) and replaces only the network edges: the HTTP session, the login
strategies, the DI token refresh. The real `garminconnect.Garmin` methods therefore run unchanged (URL building, date
validation, `get_user_summary`'s "No data received from server", the `connectapi` wrapper turning status codes
into exception classes) over scenario-driven answers.

Used by BOTH the original (`rust/tools/run_original.py`, env-gated) and the Garmin sidecar
(`rust/sidecar/garmin_sidecar.py`), so the two builds see identical Garmin responses.

Environment
  RC_FAKE_GARMIN        path of the scenario JSON (see below); install() is a no-op without it
  RC_FAKE_GARMIN_LOG    JSONL file every login attempt / token load+dump / HTTP request is appended to
  GARMIN_TOKEN_DIR      token paths in the log are made relative to it (`$TOKENS/<uid>`), the two builds use
                        different temp dirs

Scenario file
  {"accounts": {"<email>": {"password": "...", "mfa_code": "123456"|null, "login_error": null|"auth"|"429"|"conn"}},
   "routes": [ RULE, ... ]}
  RULE   {"method": "GET", "path": "/x" | "path_re": "/x/\\d+", "params": {"k": "v" | "*"}, "body": {subset},
          "times": n, "respond": RESPOND | "sequence": [RESPOND, ...]}
  RESPOND {"status": 200, "json": any | {"$file": "payloads/f.json" (relative to the fake root, the parent of scenarios/)}, "text": "raw body", "vary": VARY}
  VARY   {"int": {"dotted.field": max_delta}, "float": {"dotted.field": max_delta}, "date_fields": ["calendarDate"]}
         numeric fields are shifted by a deterministic offset in [-delta, +delta] derived from the first
         YYYY-MM-DD in the request (path or query) and the field name; `date_fields` are set to that date.
  First matching rule wins; a rule with `times` stops matching after n answers; a `sequence` rule answers
  successive matching calls in turn (the last element repeats). No rule: 404 {"message": "Not Found"}.
"""
import hashlib
import json
import os
import re
import threading
from pathlib import Path
from urllib.parse import urlsplit

_LOCK = threading.Lock()
_STATE: dict = {"scenario": None, "dir": None, "used": {}, "files": {}, "pending_mfa": None}


def _scenario() -> dict:
    return _STATE["scenario"] or {"accounts": {}, "routes": []}


# ------------------------------------------------------------------------------------------------- log

def _rel(path) -> str:
    """A token path as `$TOKENS/<rest>` (the two builds use different temp dirs)."""
    root = os.environ.get("GARMIN_TOKEN_DIR")
    try:
        p = Path(str(path)).expanduser().resolve()
        if root:
            r = Path(root).expanduser().resolve()
            return "$TOKENS" if p == r else "$TOKENS/" + p.relative_to(r).as_posix()
    except Exception:
        pass
    return str(path).replace("\\", "/")


def _log(event: dict) -> None:
    target = os.environ.get("RC_FAKE_GARMIN_LOG")
    if not target:
        return
    line = json.dumps(event, sort_keys=True, ensure_ascii=False, default=str)
    with _LOCK:
        with open(target, "a", encoding="utf-8") as fh:
            fh.write(line + "\n")


# ------------------------------------------------------------------------------------------------- answers

def _load_file(rel: str):
    cache = _STATE["files"]
    if rel not in cache:
        cache[rel] = json.loads((Path(_STATE["dir"]) / rel).read_text(encoding="utf-8"))
    return json.loads(json.dumps(cache[rel]))  # a fresh copy each time


def _resolve_json(value):
    if isinstance(value, dict) and set(value) == {"$file"}:
        return _load_file(value["$file"])
    # A fresh copy every time, like a freshly decoded response: callers (and `vary`) must not share or mutate the scenario.
    return json.loads(json.dumps(value))


def _date_token(path: str, params: dict) -> str:
    for text in [path, *[str(v) for v in (params or {}).values()]]:
        m = re.search(r"\d{4}-\d\d-\d\d", text)
        if m:
            return m.group(0)
    return ""


def _offset(seed: str, field: str, delta: float) -> float:
    h = int(hashlib.sha1(f"{seed}:{field}".encode()).hexdigest()[:8], 16)
    return ((h / 0xFFFFFFFF) * 2 - 1) * delta


def _dig(doc, dotted: str):
    parts = dotted.split(".")
    for p in parts[:-1]:
        if not isinstance(doc, dict) or p not in doc:
            return None, None
        doc = doc[p]
    return (doc, parts[-1]) if isinstance(doc, dict) and parts[-1] in doc else (None, None)


def _vary(doc, vary: dict, seed: str):
    for dotted, delta in (vary.get("int") or {}).items():
        holder, key = _dig(doc, dotted)
        if holder is not None and isinstance(holder[key], (int, float)) and not isinstance(holder[key], bool):
            holder[key] = max(0, int(round(holder[key] + _offset(seed, dotted, delta))))
    for dotted, delta in (vary.get("float") or {}).items():
        holder, key = _dig(doc, dotted)
        if holder is not None and isinstance(holder[key], (int, float)) and not isinstance(holder[key], bool):
            holder[key] = round(holder[key] + _offset(seed, dotted, delta), 1)
    for dotted in vary.get("date_fields") or []:
        holder, key = _dig(doc, dotted)
        if holder is not None:
            holder[key] = seed
    return doc


def _matches(rule: dict, method: str, path: str, params: dict, body) -> bool:
    if (rule.get("method") or "GET").upper() != method.upper():
        return False
    if "path" in rule and rule["path"] != path:
        return False
    if "path_re" in rule and not re.fullmatch(rule["path_re"], path):
        return False
    if "path" not in rule and "path_re" not in rule:
        return False
    for key, want in (rule.get("params") or {}).items():
        if key not in (params or {}):
            return False
        if want != "*" and str(params[key]) != str(want):
            return False
    for key, want in (rule.get("body") or {}).items():
        if not isinstance(body, dict) or body.get(key) != want:
            return False
    return True


def serve(method: str, url: str, params, body):
    """The answer (status, json-or-None, raw text-or-None) the scenario gives this request."""
    path = urlsplit(url).path
    scenario = _scenario()
    with _LOCK:
        for index, rule in enumerate(scenario.get("routes", [])):
            if not _matches(rule, method, path, params, body):
                continue
            used = _STATE["used"].get(index, 0)
            if "times" in rule and used >= rule["times"]:
                continue
            _STATE["used"][index] = used + 1
            if "sequence" in rule:
                respond = rule["sequence"][min(used, len(rule["sequence"]) - 1)]
            else:
                respond = rule.get("respond", {"status": 200, "json": {}})
            status = respond.get("status", 200)
            if "text" in respond:
                return status, None, respond["text"]
            doc = _resolve_json(respond.get("json")) if "json" in respond else None
            if respond.get("vary") and doc is not None:
                doc = _vary(doc, respond["vary"], _date_token(path, params))
            return status, doc, None
    return 404, {"message": "Not Found"}, None


class _Response:
    def __init__(self, status: int, doc, text):
        self.status_code = status
        self._doc = doc
        self.text = text if text is not None else ("" if doc is None and status == 204 else json.dumps(doc))
        self.content = self.text.encode("utf-8")
        self.headers = {"content-type": "application/json"}

    def json(self):
        import requests

        if self._doc is None and self.text is not None and self.status_code != 204:
            try:
                return json.loads(self.text)
            except ValueError as exc:
                raise requests.exceptions.JSONDecodeError(str(exc), self.text, 0) from exc
        return self._doc


class _Session:
    """Stands in for `requests.Session()` in `Client._run_request`."""

    def request(self, method, url, headers=None, params=None, json=None, **_kwargs):  # noqa: A002
        entry = {"ev": "http", "method": method, "path": urlsplit(url).path}
        if params:
            entry["params"] = {k: v for k, v in params.items()}
        if json is not None:
            entry["json"] = json
        _log(entry)
        status, doc, text = serve(method, url, params, json)
        return _Response(status, doc, text)


_SESSION = _Session()


# ------------------------------------------------------------------------------------------------- client

def _make_client_class():
    from garminconnect import client as real
    from garminconnect.exceptions import (
        GarminConnectAuthenticationError,
        GarminConnectConnectionError,
        GarminConnectTooManyRequestsError,
    )

    class FakeClient(real.Client):
        def _fresh_api_session(self):
            return _SESSION

        def _token_expires_soon(self) -> bool:
            return False

        def _refresh_session(self) -> None:
            _log({"ev": "refresh"})

        def _set_tokens(self) -> None:
            self.di_token, self.di_refresh_token, self.di_client_id = "fake-di-token", "fake-di-refresh", "FAKE_CLIENT"

        def login(self, email, password, prompt_mfa=None, return_on_mfa=False):
            _log({"ev": "login", "email": email, "password": password, "return_on_mfa": bool(return_on_mfa),
                  "prompt_mfa": prompt_mfa is not None})
            account = _scenario().get("accounts", {}).get(email)
            if account is None or account.get("password") != password:
                raise GarminConnectAuthenticationError("401 Unauthorized (Invalid Username or Password)")
            error = account.get("login_error")
            if error == "auth":
                raise GarminConnectAuthenticationError("401 Unauthorized (Invalid Username or Password)")
            if error == "429":
                raise GarminConnectTooManyRequestsError(
                    "All login strategies rate limited (429). Try again later or check your IP/network.")
            if error == "conn":
                raise GarminConnectConnectionError("All login strategies exhausted: simulated outage")
            if account.get("mfa_code"):
                if return_on_mfa:
                    _STATE["pending_mfa"] = email
                    return "needs_mfa", None
                if prompt_mfa:
                    self._complete_mfa(prompt_mfa())
                    return None, None
                raise GarminConnectAuthenticationError("MFA Required but no prompt_mfa mechanism supplied")
            self._set_tokens()
            return None, None

        def _complete_mfa(self, mfa_code: str) -> None:
            email = _STATE["pending_mfa"]
            _log({"ev": "mfa", "email": email, "code": mfa_code})
            account = _scenario().get("accounts", {}).get(email or "", {})
            if not account.get("mfa_code") or account["mfa_code"] != mfa_code:
                raise GarminConnectAuthenticationError(
                    "MFA verification failed: ['https://sso.garmin.com/mobile/api/mfa/verifyCode: "
                    "{'status': {'statusCode': '400'}}']")
            _STATE["pending_mfa"] = None
            self._set_tokens()

        def dump(self, path: str) -> None:
            _log({"ev": "dump", "path": _rel(path)})
            super().dump(path)

        def load(self, path: str) -> None:
            _log({"ev": "load", "path": _rel(path)})
            super().load(path)

    return FakeClient


def install(scenario_path: str | None = None) -> bool:
    """Patch `garminconnect.client.Client`; returns False (and does nothing) without a scenario."""
    path = scenario_path or os.environ.get("RC_FAKE_GARMIN")
    if not path:
        return False
    with open(path, encoding="utf-8") as fh:
        _STATE.update(scenario=json.load(fh), dir=str(Path(path).resolve().parent.parent), used={}, files={}, pending_mfa=None)
    import garminconnect.client as real

    real.Client = _make_client_class()
    return True
