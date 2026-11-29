"""Prove rust/app/src/coach/providers.rs against the Python SDK paths, byte for byte, without the app around them.

For every scenario in a scenarios file this starts two `ai_stub.py` servers (raw logging on), runs the ORIGINAL
code (`rust/tools/provider_driver.py`: `_call_claude`, `_call_gemini`, `_call_ai`, `_stream_claude`,
`_stream_gemini`) against one and the Rust twin (the ignored test `drive` in `coach/chat/tests.rs`) against the other,
then diffs (1) what each returned (results, events, error class and message, requested sleeps) and (2) every
request each stub logged: path, query, the headers that carry meaning, and the raw body text.

Scenarios file (JSON list): {"name": ..., "rules": [stub rules, see ai_stub.py], "scenario": {see provider_driver.py}}

Usage (repo root):  .venv2/Scripts/python.exe rust/tools/provider_proof.py [FILE] [--only NAME] [--python-only] [-v]
Environment: RC_VENV (folder holding the virtualenv, worktrees), CARGO_TARGET_DIR is respected.
"""
import argparse
import sys as _s
_s.stdout.reconfigure(encoding="utf-8")
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
TOOLS = ROOT / "rust" / "tools"
PY = sys.executable
# Headers that carry meaning on the wire (user-agent and x-stainless-* telemetry are not reproduced).
KEEP_HEADERS = ("x-api-key", "anthropic-version", "content-type", "accept", "x-goog-api-key", "x-server-timeout",
                "authorization")


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def start_stub(rules, tmp, tag):
    port, log = free_port(), tmp / f"{tag}.jsonl"
    rules_file = tmp / f"{tag}-rules.json"
    rules_file.write_text(json.dumps(rules), encoding="utf-8")
    p = subprocess.Popen([PY, str(TOOLS / "ai_stub.py"), str(port), str(log), str(rules_file)],
                         env={**os.environ, "AI_STUB_RAW": "1"}, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(100):
        try:
            socket.create_connection(("127.0.0.1", port), timeout=0.2).close()
            return p, port, log
        except OSError:
            time.sleep(0.1)
    raise SystemExit("stub did not start")


def env_for(port):
    base = f"http://127.0.0.1:{port}"
    return {**os.environ, "ANTHROPIC_API_KEY": "test-key", "GEMINI_API_KEY": "test-key", "ANTHROPIC_BASE_URL": base,
            "GOOGLE_GEMINI_BASE_URL": base, "RC_PROVIDER_STUB": base}


def last_json_line(text, prefix=""):
    for line in reversed(text.splitlines()):
        if line.startswith(prefix) and line[len(prefix):].lstrip().startswith("{"):
            return json.loads(line[len(prefix):])
    return None


def run_python(scenario, port):
    r = subprocess.run([PY, str(TOOLS / "provider_driver.py"), json.dumps(scenario)], env=env_for(port), cwd=ROOT,
                       capture_output=True, text=True, encoding="utf-8")
    res = last_json_line(r.stdout)
    return res if res is not None else {"driver_failed": (r.stdout + r.stderr)[-1500:]}


def build_test_exe(extra_args):
    """The test binary holding the Rust driver, built once (cargo's own output is the only place that names it)."""
    cmd = ["cargo", "test", "--manifest-path", str(ROOT / "rust" / "app" / "Cargo.toml"), "--no-run",
           "--message-format=json", *extra_args]
    r = subprocess.run(cmd, env={**os.environ, "CARGO_NET_OFFLINE": "true"}, cwd=ROOT, capture_output=True, text=True,
                       encoding="utf-8")
    exe = None
    for line in r.stdout.splitlines():
        try:
            m = json.loads(line)
        except ValueError:
            continue
        # the unit-test binary of the bin target (integration tests under tests/ are other executables)
        if (m.get("reason") == "compiler-artifact" and m.get("profile", {}).get("test") and m.get("executable")
                and "bin" in m.get("target", {}).get("kind", [])):
            exe = m["executable"]
    if not exe:
        raise SystemExit("could not build the Rust test binary:\n" + r.stderr[-3000:])
    return exe


def run_rust(exe, scenario, port):
    r = subprocess.run([exe, "coach::chat::tests::drive", "--ignored", "--nocapture", "--exact"],
                       env={**env_for(port), "RC_PROVIDER_SCENARIO": json.dumps(scenario)}, cwd=ROOT,
                       capture_output=True, text=True, encoding="utf-8")
    res = last_json_line(r.stdout, "RESULT:")
    return res if res is not None else {"driver_failed": (r.stdout + r.stderr)[-1500:]}


def entries(log):
    out = []
    for line in log.read_text(encoding="utf-8").splitlines():
        e = json.loads(line)
        e.pop("n", None)
        e["headers"] = {k: v for k, v in e.get("headers", {}).items() if k in KEEP_HEADERS}
        out.append(e)
    return out


def close(a, b):
    """Sleep lists: the SDK adds random jitter (x0.75..1.0), so allow 26% apart; app-level waits are exact."""
    return len(a) == len(b) and all(abs(x - y) <= 0.26 * max(x, y) for x, y in zip(a, b))


def compare(name, py, rs, py_log, rs_log, verbose):
    problems = []
    pa, ra = dict(py), dict(rs)
    ps, rsl = pa.pop("sleeps", None), ra.pop("sleeps", None)
    if pa != ra:
        problems.append(f"result differs:\n    python: {json.dumps(pa, ensure_ascii=False)[:1500]}\n    rust:   {json.dumps(ra, ensure_ascii=False)[:1500]}")
    if ps is not None and rsl is not None and not close(ps, rsl):
        problems.append(f"sleeps differ: python {ps} rust {rsl}")
    a, b = entries(py_log), entries(rs_log)
    if len(a) != len(b):
        problems.append(f"upstream request count: python {len(a)}, rust {len(b)}")
    for i, (x, y) in enumerate(zip(a, b)):
        for key in sorted(set(x) | set(y)):
            if x.get(key) != y.get(key):
                problems.append(f"upstream #{i + 1} {key}:\n    python: {json.dumps(x.get(key), ensure_ascii=False)[:1200]}\n    rust:   {json.dumps(y.get(key), ensure_ascii=False)[:1200]}")
    if verbose:
        print(f"    python: {json.dumps(py, ensure_ascii=False)[:600]}")
        for e in a:
            print(f"    upstream {e['path']} {e['headers']} {e['raw'][:300]}")
    return problems, len(a)


def run_one(sc, idx, args, tmp, exe, default_system):
    """One scenario: the Python original against its stub, the Rust twin against its own.
    Returns (printed lines, problems, upstream request count)."""
    scenario = sc["scenario"] if sc.get("real_prompt") else {**sc["scenario"], "default_system": default_system}
    procs = []
    try:
        p1, port1, log1 = start_stub(sc["rules"], tmp, f"py{idx}")
        procs.append(p1)
        py = run_python(scenario, port1)
        if args.python_only:
            lines = [f"{sc['name']}: {json.dumps(py, ensure_ascii=False)[:800]}"]
            lines += [f"    upstream {e['path']} {e['headers']} {e['raw'][:400]}" for e in entries(log1)]
            return lines, [], 0
        p2, port2, log2 = start_stub(sc["rules"], tmp, f"rs{idx}")
        procs.append(p2)
        rs = run_rust(exe, scenario, port2)
        problems, n = compare(sc["name"], py, rs, log1, log2, args.v)
        if problems and sc.get("pending_until_context"):
            return [f"PEND {sc['name']}: differs until the context port has merged"], [], n
        head = f"{'ok  ' if not problems else 'FAIL'} {sc['name']} ({n} upstream request(s))"
        return [head] + ["  - " + p for p in problems], problems, n
    finally:
        for p in procs:
            p.kill()


def main():
    from concurrent.futures import ThreadPoolExecutor

    ap = argparse.ArgumentParser()
    ap.add_argument("file", nargs="?", default=str(TOOLS / "requests" / "providers.scenarios.json"))
    ap.add_argument("--only", default="")
    ap.add_argument("--python-only", action="store_true")
    ap.add_argument("-v", action="store_true")
    ap.add_argument("--jobs", type=int, default=6, help="scenarios run side by side")
    ap.add_argument("--cargo-arg", action="append", default=[])
    args = ap.parse_args()
    scenarios = [s for s in json.loads(Path(args.file).read_text(encoding="utf-8")) if args.only in s["name"]]
    tmp = Path(tempfile.mkdtemp(prefix="rc_provider_"))
    exe = None if args.python_only else build_test_exe(args.cargo_arg)
    # `coach/context.rs` may still be a skeleton: the Rust twin gets the original's SYSTEM_PROMPT for the default-prompt
    # paths, and the `system_prompt` scenario (marked pending_until_context) checks the real constant separately.
    default_system = (run_python({"fn": "system_prompt"}, 9).get("ok") or [""])[0]
    try:
        with ThreadPoolExecutor(max_workers=args.jobs) as pool:
            futures = [pool.submit(run_one, sc, i, args, tmp, exe, default_system) for i, sc in enumerate(scenarios)]
            results = [f.result() for f in futures]
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    bad = pending = total = 0
    for lines, problems, n in results:
        print("\n".join(lines))
        total += n
        bad += bool(problems)
        pending += lines[0].startswith("PEND")
    if not args.python_only:
        print(f"\n{len(scenarios)} scenarios, {bad} with differences, {pending} pending the context port, "
              f"{total} upstream requests compared byte for byte")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
