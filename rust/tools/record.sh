#!/usr/bin/env bash
# Re-record the ORIGINAL app's HTTP cases. Always use this script: a bare `app record .`
# drops --inputs and overwrites the saved cases with a 2-case recording.
set -euo pipefail
cd "$(dirname "$0")/../.."
PY="$(pwd)/.venv2/Scripts/python.exe"
"$PY" rust/tools/gen_inputs.py
rm -rf rust/app-cases
rust-anything app record . --http --effects http --inputs rust/tools/inputs.jsonl \
  --no-traps --normalize timestamps --timeout 60 --ready-timeout 90 \
  --db-reset "$PY rust/tools/reset_db.py" --db-dump "$PY rust/tools/dump_db.py" \
  -- "$PY" rust/tools/run_original.py
