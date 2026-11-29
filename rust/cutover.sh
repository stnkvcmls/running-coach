#!/usr/bin/env bash
# Switch a docker-compose deployment from the Python image to the Rust image, and back.
#
#   rust/cutover.sh                 dry run: prints every step, changes nothing
#   rust/cutover.sh --apply         backup the database, stop the Python container, start the Rust one, check it
#   rust/cutover.sh --rollback      (with --apply to execute) stop the Rust container and start the Python one again
#
# Both builds use the same SQLite file and the same schema (the Rust startup applies the same 21 alembic migrations and
# the same seeds, see rust/DECISIONS.md ADR-015), so rolling back needs no data conversion: the database backup below is
# only insurance. Run from the repository root of the deployment (where docker-compose.yml and ./data are).
# Not run during the rewrite (no Docker on the development machine): read it, then try it on a copy of ./data first.
set -euo pipefail

APPLY=0; ROLLBACK=0
for a in "$@"; do
  case "$a" in
    --apply) APPLY=1 ;;
    --rollback) ROLLBACK=1 ;;
    *) echo "unknown argument: $a" >&2; exit 2 ;;
  esac
done

COMPOSE_PY=(docker compose -f docker-compose.yml)
COMPOSE_RS=(docker compose -f docker-compose.yml -f rust/docker-compose.rust.yml)
DB="${DB_FILE:-./data/running_coach.db}"
PORT_CHECK="${HEALTH_URL:-http://127.0.0.1:8080/api/v1/me}"   # docker-compose.yml publishes 127.0.0.1:8080 -> 8000

run() { echo "+ $*"; if [ "$APPLY" = 1 ]; then "$@"; fi; }

wait_healthy() {
  [ "$APPLY" = 1 ] || { echo "+ (wait until $PORT_CHECK answers 200)"; return 0; }
  for _ in $(seq 1 60); do
    if curl -fsS -o /dev/null "$PORT_CHECK"; then echo "healthy: $PORT_CHECK"; return 0; fi
    sleep 2
  done
  echo "NOT healthy after 120 s: $PORT_CHECK" >&2; return 1
}

if [ "$ROLLBACK" = 1 ]; then
  echo "== rollback to the Python image"
  run "${COMPOSE_RS[@]}" stop
  run "${COMPOSE_PY[@]}" up -d
  wait_healthy
  exit 0
fi

echo "== 1. preflight"
[ -f docker-compose.yml ] || { echo "run this from the deployment directory (docker-compose.yml missing)" >&2; exit 1; }
[ -f "$DB" ] || echo "note: $DB does not exist yet (fresh volume): the Rust app will create it"
docker image inspect running-coach-rust:local >/dev/null 2>&1 \
  || echo "note: image running-coach-rust:local not built yet: docker build -f rust/Dockerfile -t running-coach-rust:local ."

echo "== 2. backup the database (consistent snapshot even with WAL)"
STAMP="$(date +%Y%m%d-%H%M%S)"
if [ -f "$DB" ]; then
  if command -v sqlite3 >/dev/null 2>&1; then
    run sqlite3 "$DB" ".backup '${DB}.pre-rust-${STAMP}'"
  else
    run cp -p "$DB" "${DB}.pre-rust-${STAMP}"
    [ -f "${DB}-wal" ] && run cp -p "${DB}-wal" "${DB}-wal.pre-rust-${STAMP}"
  fi
fi

echo "== 3. stop Python, start Rust"
run "${COMPOSE_PY[@]}" stop
run "${COMPOSE_RS[@]}" up -d
wait_healthy

echo "== 4. smoke checks"
if [ "$APPLY" = 1 ]; then
  base="${PORT_CHECK%/api/v1/me}"
  for p in /api/v1/me /api/v1/zones /; do
    code="$(curl -s -o /dev/null -w '%{http_code}' "$base$p")"; echo "GET $p -> $code"
  done
  "${COMPOSE_RS[@]}" logs --tail 30 running-coach
else
  echo "+ (GET /api/v1/me, /api/v1/zones, / ; show the last 30 log lines)"
fi

echo
echo "Rollback:  rust/cutover.sh --rollback --apply     (database snapshot: ${DB}.pre-rust-${STAMP})"
[ "$APPLY" = 1 ] || echo "(dry run: nothing was changed; add --apply to execute)"
