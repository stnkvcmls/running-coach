#!/usr/bin/env bash
# Proof for GET /threshold-estimate and POST /threshold-estimate/apply: the request list on the seed and on mutated
# copies (requests/threshold-*.sql, applied to both databases) at several clock pins, comparing every answer, the
# threshold cache row and the stored profile after the run.
# Usage (repo root): rust/tools/threshold_proof.sh [extra compare_plan.py args]
# Environment: PY (the project venv's python.exe), RC_VENV for worktrees.
set -u
cd "$(dirname "$0")/../.."
PY="${PY:-${RC_VENV:-$(pwd)/.venv2}/Scripts/python.exe}"
REQ=rust/tools/requests/threshold.txt
CACHE="SELECT key, value FROM sync_status WHERE key = 'threshold_estimate'"
PROFILE="SELECT id, user_id, name, threshold_hr, threshold_power, threshold_pace_min_km, max_hr, substr(created_at, 1, 13), substr(updated_at, 1, 13) FROM athlete_profiles"
ARGS=("$@")
fail=0
run() { # pin setup-or-empty
  local pin="$1" setup="$2" label="$1 ${2:-seed}"
  local extra=()
  [ -n "$setup" ] && extra=(--setup-sql "rust/tools/requests/$setup")
  out=$(RC_FAKE_NOW="$pin" "$PY" rust/tools/compare_plan.py "$REQ" --mask-now --mask-db-floats --show 3 \
        --dump-sql "$CACHE" --dump-sql "$PROFILE" "${extra[@]}" "${ARGS[@]}" 2>&1 | grep -v "^INFO")
  rc=$?
  echo "== $label: $(echo "$out" | head -1)"
  echo "$out" | grep -q "DB DIFFERENCE\|, [1-9][0-9]* different" && { echo "$out" | tail -25; fail=1; }
}
for pin in "2026-06-23 18:30:00" "2026-08-15 12:00:00" "2026-10-30 09:00:00" "2026-04-01 12:00:00"; do
  run "$pin" ""
  for s in threshold-mut-a.sql threshold-mut-b.sql threshold-mut-c.sql threshold-mut-d.sql; do run "$pin" "$s"; done
done
run "2026-06-23 18:30:00" threshold-mut-e.sql
for k in a b c d e f g i j k; do run "2026-06-23 18:30:00" "threshold-incr-$k.sql"; done
for k in a b g; do run "2026-08-15 12:00:00" "threshold-incr-$k.sql"; done
exit $fail
