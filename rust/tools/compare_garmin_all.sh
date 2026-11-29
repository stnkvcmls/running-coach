#!/usr/bin/env bash
# The whole Garmin proof: every (requests file, fake-Garmin scenario, clock pin) combination through compare_garmin.py.
# Usage: rust/tools/compare_garmin_all.sh [extra compare_garmin.py args]   (build rust/app first: cargo build)
# One result line per run; non-zero exit when any run differs. A full pass takes about 20 minutes.
set -u
cd "$(dirname "$0")/../.."
PY="${RC_VENV:-C:/Private/Source/running-coach/.venv2}/Scripts/python.exe"
fail=0
run() {  # requests scenario pin
  local out
  out=$("$PY" rust/tools/compare_garmin.py "rust/tools/requests/$1.txt" --scenario "$2" --pin "$3" --mask-now "${@:4}" 2>&1 | grep -v INFO)
  local code=$?
  echo "== $1 / $2 / $3"
  echo "$out" | grep -E "^(scenario|database|Garmin calls|token dirs|DB table)"
  if echo "$out" | grep -qE "[1-9][0-9]* different|table\(s\) differ|^Garmin calls: python|^token dirs: differ"; then fail=1; echo "$out" | head -60; fi
}
for pin in "2026-06-23 18:30:00" "2026-06-25 07:15:00" "2026-09-01 12:00:00" "2027-01-15 09:00:00"; do
  run garmin_hooks base "$pin" "$@"
done
for scenario in errors empty drift weird; do
  run garmin_errors "$scenario" "2026-06-23 18:30:00" "$@"
done
run garmin_errors errors "2026-07-03 08:00:00" "$@"
for scenario in auth_fail login_429 login_conn; do
  run garmin_login "$scenario" "2026-06-23 18:30:00" "$@"
done
for scenario in push_upload_500 push_upload_no_id push_upload_list push_schedule_fail; do
  run garmin_push "$scenario" "2026-06-23 18:30:00" "$@"
done
run garmin_routes base "2026-06-23 18:30:00" "$@"
run garmin_routes base "2026-06-28 06:00:00" "$@"
# GET /activities/{id}: the on-demand GPS re-fetch
for pin in "2026-06-23 18:30:00" "2026-09-10 08:00:00"; do
  run garmin_gps gps "$pin" "$@"
done
run garmin_gps gps "2026-06-23 18:30:00" --no-user "$@"
run garmin_gps auth_fail "2026-06-23 18:30:00" "$@"
run garmin_gps login_conn "2026-06-23 18:30:00" "$@"
exit $fail
