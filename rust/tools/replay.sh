#!/usr/bin/env bash
# Replay the recorded HTTP cases against the Rust server (the lifted binary: nothing is proxied, no Python original is
# started; the Garmin sidecar is the only Python it ever starts, and only when a Garmin route needs it).
# Usage: rust/tools/replay.sh [extra app replay args, e.g. --case NAME]
# The binary gets the same environment run_original.py gives the original: same throwaway DB,
# pinned clock, no credentials (ADR-007, ADR-010).
set -euo pipefail
cd "$(dirname "$0")/../.."
export PATH="${RC_VENV:-$(pwd)/.venv2}/Scripts:$PATH"
export RC_VENV="${RC_VENV:-$(pwd)/.venv2}"
( cd rust/app && cargo build --quiet )
export DB_PATH="$(pwd)/rust/.record/running_coach.db"
export AUTH_ENABLED=false
export RC_FAKE_NOW="${RC_FAKE_NOW:-2026-06-23 18:30:00}"
export GARMIN_EMAIL="" GARMIN_PASSWORD="" ANTHROPIC_API_KEY="" GEMINI_API_KEY="" TIMEZONE=UTC
# `rust-anything app replay` reports "Fallback rate: not reported by this build": the binary has no proxy and so no
# fallback log to write (ADR-016). That line IS the statement "nothing was proxied"; the replay is 120/120 or it is not.
rust-anything app replay . --build rust/app/target/debug/run_original "$@"
