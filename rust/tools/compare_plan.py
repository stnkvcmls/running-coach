"""compare_routes.py for the plan/races group.

GET /season-plan creates the season plan on first read and stamps `generated_at` with the wall
clock (the pinned clock keeps ticking in each process), so two servers started a few
milliseconds apart can never agree to the microsecond. This wrapper masks that one timestamp,
in `/season-plan` bodies only, and otherwise runs rust/tools/compare_routes.py unchanged
(same arguments). Everything else, including every other byte of the season plan, is compared.

  .venv2/Scripts/python.exe rust/tools/compare_plan.py rust/tools/requests/plan.txt [--show 5]
"""
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import compare_routes  # noqa: E402

_STAMP = re.compile(rb'"generated_at":"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?"')
_send = compare_routes.send


def send(port, method, path, body):
    status, content_type, data = _send(port, method, path, body)
    if path.split("?")[0].endswith("/season-plan") and isinstance(data, bytes):
        data = _STAMP.sub(b'"generated_at":"[..]"', data)
    return status, content_type, data


compare_routes.send = send

# `--setup-sql FILE`: run a SQL script on both database copies once both servers are up (the
# original applies its own schema fix-ups at startup), so a request list can exercise data the
# seed does not have (a race without a goal time, other workout types, several plans...). The
# same script goes to both copies.
if "--setup-sql" in sys.argv:
    at = sys.argv.index("--setup-sql")
    _sql = Path(sys.argv[at + 1]).read_text(encoding="utf-8")
    del sys.argv[at : at + 2]
    _make_db, _wait_ready = compare_routes.make_db, compare_routes.wait_ready
    _dests, _ready = [], []

    def make_db(dest):
        _dests.append(dest)
        _make_db(dest)

    def wait_ready(port, proc, timeout=120):
        import sqlite3

        _wait_ready(port, proc, timeout)
        _ready.append(port)
        if len(_ready) == 2:
            for dest in _dests:
                con = sqlite3.connect(dest, timeout=60)
                con.executescript(_sql)
                con.commit()
                con.close()

    compare_routes.make_db = make_db
    compare_routes.wait_ready = wait_ready

if __name__ == "__main__":
    compare_routes.main()
