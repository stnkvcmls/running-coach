#!/usr/bin/env bash
# Replay the recorded HTTP cases against the Rust front door (ported routes in Rust, the rest
# proxied to the Python original). Usage: rust/tools/replay.sh [extra app replay args, e.g. --case NAME]
# The binary gets the same environment run_original.py gives the original: same throwaway DB,
# pinned clock, no credentials (ADR-007, ADR-010).
set -euo pipefail
cd "$(dirname "$0")/../.."
export PATH="${RC_VENV:-$(pwd)/.venv2}/Scripts:$PATH"
( cd rust/app && cargo build --quiet )
export DB_PATH="$(pwd)/rust/.record/running_coach.db"
export AUTH_ENABLED=false
export RC_FAKE_NOW="${RC_FAKE_NOW:-2026-06-23 18:30:00}"
export GARMIN_EMAIL="" GARMIN_PASSWORD="" ANTHROPIC_API_KEY="" GEMINI_API_KEY="" TIMEZONE=UTC
export RUST_ANYTHING_FALLBACK_LOG="${RUST_ANYTHING_FALLBACK_LOG:-$(pwd)/rust/.record/fallbacks.log}"
rm -f "$RUST_ANYTHING_FALLBACK_LOG"
rust-anything app replay . --build rust/app/target/debug/run_original "$@"
