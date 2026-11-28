"""Route audit: which (method, path) of the Python app still fall through to the Python original?

Lists every route of the original (FastAPI `app.routes`, plus the mounted static files and the SPA
catch-all), sends each one a few probe requests to the Rust build with the fallback log on
(`RUST_ANYTHING_FALLBACK_LOG`), and reports the requests that were proxied to the original.

Probes per route (a fresh throwaway database copy, clock pinned like compare_routes.py):
  typical : path parameters filled with plausible values (int 1, a date, a sync type...), and for a route with a
            body a minimal body generated from its pydantic model; also `{}` when the model needs fields
  odd     : path parameters that do not parse (`abc`, `0`, a bad date), and for a route with a body text that is not JSON
A route is classified from which probes fell through:
  UNPORTED  every probe went to the original: there is no Rust handler for this (method, path)
  INPUT     only the odd probes (or only some probes) went to the original: Rust answers the route and hands the
            inputs it cannot reproduce byte for byte (invalid bodies, odd ids, Garmin on-demand calls) to the original
  RUST      no probe fell through

Usage (repo root, project Python):
  .venv2/Scripts/python.exe rust/tools/audit_routes.py [--json OUT.json] [--rust-bin PATH] [--method-only]
Environment: RC_VENV (worktrees), RC_FAKE_NOW like compare_routes.py. Needs `cargo build` first.
"""
import argparse
import json
import os
import subprocess
import sys
import tempfile
import shutil
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))

LIST_MODE = "--list-routes"
DOCS = ("/docs", "/docs/oauth2-redirect", "/openapi.json", "/redoc")  # FastAPI's generated documentation
# State the seed lacks, applied to the database after the plain pass: a GET route that Rust answered on the seed but
# hands to the original once the data has this shape is reported as state-dependent delegation.
MUTATIONS = {
    "outdoor activity whose stored details hold no route (hasPolyline advertised)":
        "UPDATE activities SET raw_json = '{\"hasPolyline\": true}', laps_json = NULL WHERE id IN (1, 2, 3);",
}

# Values for path parameters. Keyed by parameter name, then by annotation.
TYPICAL = {"type": "activities", "sync_type": "activities", "full_path": "some/page", "file": "sw.js"}
# Why a (method, path) is still proxied, once it was looked at. Anything not listed prints without a reason.
REASONS = {
    ("GET", "/api/v1/threshold-estimate"): "no Rust route yet (settings.py api_get_threshold_estimate)",
    ("POST", "/api/v1/threshold-estimate/apply"): "no Rust route yet (settings.py api_apply_threshold_estimate)",
    ("GET", "/api/v1/activities/{activity_id}"): "the on-demand GPS re-fetch needs Garmin (routers/activities.py:98)",
    ("POST", "/api/v1/races/{race_id}/pacing/push"): "a non-integer id: the original's 422 text is not reproduced, on purpose",
    ("POST", "/api/v1/sync/{sync_type}"): "an unknown sync type / non-integer input: the original answers (405 / 422), on purpose",
    ("POST", "/api/v1/training-plan/days/{day_id}/push-to-garmin"): "a non-integer id: the original's 422 text is not reproduced, on purpose",
    ("GET", "/openapi.json"): "FastAPI's generated documentation: served by the original only, goes away at the lift",
    ("GET", "/docs"): "FastAPI's generated documentation (see /openapi.json)",
    ("GET", "/docs/oauth2-redirect"): "FastAPI's generated documentation (see /openapi.json)",
    ("GET", "/redoc"): "FastAPI's generated documentation (see /openapi.json)",
    ("GET", "/static/{file}"): "static files of the Python app (static/): no Rust file server yet",
    ("GET", "/assets/{file}"): "React build assets (frontend/dist/assets): no Rust file server yet",
    ("GET", "/sw.js"): "service worker file served from static/: no Rust file server yet",
    ("GET", "/{full_path:path}"): "SPA catch-all (index.html or 404): no Rust file server yet",
}
ODD_BY_KIND = {"int": "abc", "date": "not-a-date", "str": "%2F"}


def list_routes():
    """Runs inside the project venv: the route table of the original app."""
    from fastapi.routing import APIRoute
    from starlette.routing import Mount, Route

    from app.main import app

    out = []
    for r in app.routes:
        if isinstance(r, APIRoute):
            params = []
            for p in r.dependant.path_params:
                ann = getattr(p.field_info, "annotation", None) if hasattr(p, "field_info") else None
                name = getattr(ann, "__name__", str(ann)) if ann else "str"
                params.append({"name": p.name, "kind": "int" if name == "int" else "date" if "date" in name.lower() else "str"})
            body = None
            if r.body_field is not None:
                try:
                    from pydantic import TypeAdapter

                    body = TypeAdapter(r.body_field.field_info.annotation).json_schema()
                except Exception as e:  # pragma: no cover - audit aid only
                    body = {"error": repr(e)}
            kind = "api" if r.path.startswith("/api/") else "spa" if "full_path" in r.path else "static"
            for m in sorted(r.methods or []):
                if m == "HEAD":
                    continue
                out.append({"method": m, "path": r.path, "params": params, "body": body, "kind": kind})
        elif isinstance(r, Mount):
            out.append({"method": "GET", "path": r.path + "/{file}", "params": [{"name": "file", "kind": "str"}],
                        "body": None, "kind": "static", "mount": r.path})
        elif isinstance(r, Route):
            for m in sorted(r.methods or []):
                if m == "HEAD":
                    continue
                kind = "spa" if "full_path" in r.path else "docs" if r.path in DOCS else "static"
                params = [{"name": "full_path", "kind": "str"}] if "full_path" in r.path else []
                out.append({"method": m, "path": r.path, "params": params, "body": None, "kind": kind})
    print(json.dumps(out))


def sample(schema, defs, depth=0):
    """A minimal valid-looking value for a JSON schema (audit aid, not a validator)."""
    if not isinstance(schema, dict):
        return None
    if "$ref" in schema:
        return sample(defs.get(schema["$ref"].split("/")[-1], {}), defs, depth + 1)
    if "default" in schema:
        return schema["default"]
    for key in ("anyOf", "oneOf"):
        if key in schema:
            opts = [o for o in schema[key] if o.get("type") != "null"]
            return sample(opts[0], defs, depth + 1) if opts else None
    if "enum" in schema:
        return schema["enum"][0]
    t = schema.get("type")
    fmt = schema.get("format")
    if t == "object":
        props = schema.get("properties", {})
        return {k: sample(v, defs, depth + 1) for k, v in props.items() if k in schema.get("required", [])} if depth < 6 else {}
    if t == "array":
        return []
    if t == "integer":
        return max(1, schema.get("minimum", 1)) if "minimum" in schema else 1
    if t == "number":
        return float(max(1, schema.get("minimum", 1))) if "minimum" in schema else 1.0
    if t == "boolean":
        return True
    if t == "string":
        if fmt == "date":
            return "2026-06-20"
        if fmt == "date-time":
            return "2026-06-20T08:00:00"
        return "x"
    return None


def fill(path, params, odd):
    for p in params:
        if odd:
            val = ODD_BY_KIND.get(p["kind"], "abc")
        else:
            val = TYPICAL.get(p["name"]) or {"int": "1", "date": "2026-06-20", "str": "1"}[p["kind"]]
            if p["name"] == "file" and path.startswith("/assets/"):
                val = next((f.name for f in (ROOT / "frontend" / "dist" / "assets").iterdir()), val)
        path = path.replace("{" + p["name"] + ":path}", val).replace("{" + p["name"] + "}", val)
    return path


def probes(route):
    """[(label, path, body)] for one route."""
    typical, odd = fill(route["path"], route["params"], False), fill(route["path"], route["params"], True)
    needs_body = route["method"] in ("POST", "PUT", "PATCH") and route["body"] is not None
    out = []
    if needs_body:
        schema = route["body"]
        defs = schema.get("$defs", {})
        out.append(("typical", typical, json.dumps(sample(schema, defs))))
        out.append(("empty-object", typical, "{}"))
        out.append(("odd-body", typical, "not json"))
        if route["params"]:
            out.append(("odd-path", odd, json.dumps(sample(schema, defs))))
    else:
        out.append(("typical", typical, "{}" if route["method"] in ("POST", "PUT", "PATCH") else None))
        if route["params"]:
            out.append(("odd-path", odd, "{}" if route["method"] in ("POST", "PUT", "PATCH") else None))
    return out


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser()
    ap.add_argument("--json", help="write the full result as JSON")
    ap.add_argument("--rust-bin", default=str(ROOT / "rust" / "app" / "target" / "debug" / "run_original.exe"))
    args = ap.parse_args()
    import compare_routes as cr

    tmp = Path(tempfile.mkdtemp(prefix="rc_audit_"))
    procs = []
    try:
        env = {**os.environ, "DB_PATH": str(tmp / "list.db")}
        shutil.copy(ROOT / "perf" / "perf.db", tmp / "list.db")
        listing = subprocess.run([sys.executable, str(Path(__file__).resolve()), LIST_MODE], env=env, cwd=ROOT,
                                 capture_output=True, text=True)
        if listing.returncode != 0:
            raise SystemExit("listing the original's routes failed:\n" + listing.stderr[-2000:])
        routes = json.loads(listing.stdout.strip().splitlines()[-1])
        db = tmp / "rs" / "running_coach.db"
        cr.make_db(db)
        port = cr.free_port()
        fb_log = tmp / "fallbacks.log"
        rs = subprocess.Popen([args.rust_bin], env={**cr.base_env(db, port), "RUST_ANYTHING_FALLBACK_LOG": str(fb_log),
                                                    "RC_DB_OVERRIDE": str(db)}, cwd=ROOT,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        procs.append(rs)
        cr.wait_ready(port, rs)

        def lines():
            return len(fb_log.read_text(encoding="utf-8").splitlines()) if fb_log.exists() else 0

        # Destructive and spawning routes last, so reads see the seed data.
        order = sorted(routes, key=lambda r: (r["method"] != "GET", r["method"] == "DELETE", r["path"]))
        def run(route):
            outcome = []
            for label, path, body in probes(route):
                before = lines()
                status, _ctype, _data = cr.send(port, route["method"], path, body)
                outcome.append({"probe": label, "path": path, "status": status, "proxied": lines() > before})
            return outcome

        result = []
        for route in order:
            outcome = run(route)
            proxied = [o for o in outcome if o["proxied"]]
            cls = "RUST" if not proxied else "UNPORTED" if len(proxied) == len(outcome) else "INPUT"
            result.append({"method": route["method"], "path": route["path"], "kind": route["kind"], "class": cls, "probes": outcome,
                           "route": route})
        # Second pass: data shapes the seed does not have (GET only: a mutated database must not be changed further).
        import sqlite3

        for name, sql in MUTATIONS.items():
            con = sqlite3.connect(db, timeout=60)
            con.executescript(sql)
            con.commit()
            con.close()
            for r in result:
                if r["route"]["method"] == "GET" and r["route"]["kind"] == "api" and r["route"]["params"]:
                    outcome = run(r["route"])
                    hit = [o for o in outcome if o["proxied"]]
                    if hit and r["class"] == "RUST":
                        r["class"] = "INPUT"
                        r["probes"] += [{**o, "probe": f"{o['probe']} + data: {name}"} for o in hit]
        by = lambda c: [r for r in result if r["class"] == c]  # noqa: E731
        print(f"{len(result)} routes of the original: {len(by('RUST'))} answered by Rust on every probe, "
              f"{len(by('INPUT'))} with input-dependent delegation, {len(by('UNPORTED'))} with no Rust handler")
        for cls, title in (("UNPORTED", "No Rust handler (every probe proxied)"), ("INPUT", "Input-dependent delegation")):
            rows = by(cls)
            if rows:
                print(f"\n{title}:")
                for r in rows:
                    which = ", ".join(f"{o['probe']}[{o['status']}]" for o in r["probes"] if o["proxied"])
                    print(f"  {r['method']:6} {r['path']}  <- {which}  ({r['kind']})")
                    why = REASONS.get((r["method"], r["path"]))
                    if why:
                        print(f"         why: {why}")
        for r in result:
            r.pop("route")
        if args.json:
            Path(args.json).write_text(json.dumps(result, indent=1), encoding="utf-8")
    finally:
        for p in procs:
            if os.name == "nt":
                subprocess.run(["taskkill", "/F", "/T", "/PID", str(p.pid)], capture_output=True)
            else:
                p.terminate()
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    if LIST_MODE in sys.argv:
        sys.path.insert(0, str(ROOT))
        os.chdir(ROOT)
        list_routes()
    else:
        main()
