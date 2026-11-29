"""The Rust front door serves FastAPI's generated documentation from snapshots (rust/app/src/routes/docs/*).

The OpenAPI document changes with every endpoint, model or docstring of this app, so the snapshot goes stale as soon as
one of them changes. This fails then; regenerate with `python rust/tools/gen_openapi.py`.
"""
import importlib.util
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def _generator():
    spec = importlib.util.spec_from_file_location("gen_openapi", ROOT / "rust" / "tools" / "gen_openapi.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def test_rust_docs_snapshots_match_the_live_app():
    import app.main as main

    gen = _generator()
    rendered = gen.render(main.app)
    stale = gen.stale(rendered)
    assert not stale, f"rust/app/src/routes/docs/{stale} differ from the app: run rust/tools/gen_openapi.py"


def test_the_openapi_snapshot_is_the_apps_schema():
    import json

    import app.main as main

    snapshot = json.loads((ROOT / "rust" / "app" / "src" / "routes" / "docs" / "openapi.json").read_text(encoding="utf-8"))
    assert snapshot == main.app.openapi()
