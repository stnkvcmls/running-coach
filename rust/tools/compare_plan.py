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

if __name__ == "__main__":
    compare_routes.main()
