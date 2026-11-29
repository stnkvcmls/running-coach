"""Regenerate the text/JSON assets `rust/app/src/coach/plans/` embeds, from the ORIGINAL `app/coach/plans.py`:

  plan_system_prompt.txt     `_PLAN_SYSTEM_PROMPT` with the routine catalogue replaced by the placeholder
                             `{routine_catalog}` (the Rust code fills it from its own catalogue; the proof diffs the
                             result against the original's prompt byte for byte)
  briefing_system_prompt.txt `_BRIEFING_SYSTEM_PROMPT`
  plan_tool_schema.json      `_PLAN_TOOL_SCHEMA`, key order kept
  plan_gemini_schema.json    the `responseSchema` the google-genai SDK actually sends for `_PLAN_GEMINI_RESPONSE_SCHEMA`
                             (upper-case types, `property_ordering`, alphabetical keys): captured from a real SDK call
                             against `ai_stub.py`, because the dict in plans.py is not what goes on the wire.

Usage (repo root): .venv2/Scripts/python.exe rust/tools/gen_plans_assets.py
"""
import json
import os
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "rust" / "app" / "src" / "coach" / "plans"
sys.path.insert(0, str(ROOT))
os.chdir(ROOT)
os.environ.setdefault("DB_PATH", str(Path(tempfile.gettempdir()) / "rc_gen_plans_assets.db"))


def wire_gemini_schema():
    from google import genai
    from google.genai import types

    from app.coach import plans

    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    tmp = Path(tempfile.mkdtemp(prefix="rc_assets_"))
    log = tmp / "log.jsonl"
    stub = subprocess.Popen([sys.executable, str(ROOT / "rust" / "tools" / "ai_stub.py"), str(port), str(log)])
    try:
        for _ in range(100):
            try:
                socket.create_connection(("127.0.0.1", port), timeout=0.2).close()
                break
            except OSError:
                time.sleep(0.1)
        client = genai.Client(api_key="k", http_options=types.HttpOptions(timeout=300000, base_url=f"http://127.0.0.1:{port}"))
        client.models.generate_content(
            model="m", contents="p",
            config=types.GenerateContentConfig(system_instruction="s", response_mime_type="application/json",
                                               response_schema=plans._PLAN_GEMINI_RESPONSE_SCHEMA))
        body = json.loads(log.read_text(encoding="utf-8").splitlines()[0])["body"]
        return body["generationConfig"]["responseSchema"]
    finally:
        stub.kill()


def main():
    from app.coach import plans
    from app.strength_routines import catalog_summary

    system = plans._PLAN_SYSTEM_PROMPT
    catalog = catalog_summary()
    assert system.count(catalog) == 1, "the catalogue must appear exactly once"
    assert "{routine_catalog}" not in system
    OUT.mkdir(parents=True, exist_ok=True)
    (OUT / "plan_system_prompt.txt").write_text(system.replace(catalog, "{routine_catalog}"), encoding="utf-8", newline="")
    (OUT / "briefing_system_prompt.txt").write_text(plans._BRIEFING_SYSTEM_PROMPT, encoding="utf-8", newline="")
    (OUT / "plan_tool_schema.json").write_text(json.dumps(plans._PLAN_TOOL_SCHEMA, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="")
    (OUT / "plan_gemini_schema.json").write_text(json.dumps(wire_gemini_schema(), indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="")
    print("wrote", sorted(p.name for p in OUT.iterdir()))


main()
