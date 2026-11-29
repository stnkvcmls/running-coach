"""Write the snapshots of what FastAPI generates for the documentation routes, for the Rust front door to serve:

  rust/app/src/routes/docs/openapi.json        GET /openapi.json   (the bytes of `JSONResponse(app.openapi())`)
  rust/app/src/routes/docs/docs.html           GET /docs           (FastAPI `get_swagger_ui_html`)
  rust/app/src/routes/docs/oauth2-redirect.html GET /docs/oauth2-redirect
  rust/app/src/routes/docs/redoc.html          GET /redoc          (FastAPI `get_redoc_html`)

The files are what the ORIGINAL answers (fetched through the app's own routes with a test client), byte for byte.
The OpenAPI document changes whenever an endpoint, a pydantic model or a docstring changes; the snapshot would then
be stale and the Rust build would serve an outdated document. Two checks fail when that happens:
`tests/test_rust_docs_snapshot.py` (pytest) and `cargo test` (`routes/docs.rs`, which runs `--check` with the project
Python).

  .venv2/Scripts/python.exe rust/tools/gen_openapi.py            # rewrite the snapshots
  .venv2/Scripts/python.exe rust/tools/gen_openapi.py --check    # exit 1 (and say which) when they differ
"""
import os
import shutil
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "rust" / "app" / "src" / "routes" / "docs"
FILES = {
    "openapi.json": "/openapi.json",
    "docs.html": "/docs",
    "oauth2-redirect.html": "/docs/oauth2-redirect",
    "redoc.html": "/redoc",
}


def render(app) -> dict:
    """{snapshot file name: bytes the original serves for it} for an imported `app.main.app`."""
    from fastapi.testclient import TestClient

    client = TestClient(app)  # no `with`: the lifespan (scheduler, backfill) does not run
    out = {}
    for name, path in FILES.items():
        response = client.get(path)
        assert response.status_code == 200, f"{path}: {response.status_code}"
        out[name] = response.content
    return out


def import_app():
    """`app.main.app` over a throwaway database copy (the module opens its database at import)."""
    tmp = tempfile.mkdtemp(prefix="rc_openapi_")
    shutil.copy(ROOT / "perf" / "perf.db", Path(tmp) / "x.db")
    os.environ["DB_PATH"] = str(Path(tmp) / "x.db")
    sys.path.insert(0, str(ROOT))
    os.chdir(ROOT)
    from app.main import app

    return app, tmp


def stale(rendered: dict) -> list:
    return [name for name, data in rendered.items() if not (OUT / name).exists() or (OUT / name).read_bytes() != data]


if __name__ == "__main__":
    app, tmp = import_app()
    try:
        rendered = render(app)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    if "--check" in sys.argv:
        bad = stale(rendered)
        if bad:
            sys.exit(f"rust/app/src/routes/docs/{', '.join(bad)} differ from what the app serves: run rust/tools/gen_openapi.py")
        print("docs snapshots up to date")
    else:
        OUT.mkdir(parents=True, exist_ok=True)
        for name, data in rendered.items():
            (OUT / name).write_bytes(data)
            print(f"{OUT / name}: {len(data)} bytes")
