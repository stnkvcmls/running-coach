# Handoff (2026-11-28, checkpoint 3) - load the `rust-anything` skill, read MAP.md first

**Where the port stands:** the pure-function layer (eight gated crates) and every non-AI route group are done.
The Rust front door (`rust/app`) answers all read routes and the DB-only writes itself; 120/120 recorded cases
replay, 9.2% still fall back to the Python original, and per-group differential runs (`compare_routes.py`,
`compare_plan.py`, `trends_inject_check.py`, `compare_activities_mutated.py`) show 0 differences. Branch
`feat/rust-rewrite`; ROUTES.md has the conventions and 18 traps.

**Phase 2 (in progress) = what still goes to Python:** AI (chat POST, analyze, plan generate/adapt/realign,
briefings), jobs worker, Garmin (sync, credentials, push-to-garmin, health-detail), threshold-estimate, JWT auth,
the scheduler, web-push sending. Read PHASE2.md: the proof tooling is `rust/tools/ai_stub.py` (stand-in for
Anthropic/Gemini) and `compare_routes.py --stubs`, which diffs both the HTTP answers and what each server sent
upstream. Order: coach/context (prompt text) + providers/chat + auth/Fernet in parallel worktrees, then jobs,
analyze, briefings, plans, then Garmin sidecar, scheduler, push. See the "Phase 2 plan" in tasks/todo.md.

**Caveats to remember**
- The recording has no AI/Garmin/push/weather traffic (ADR-010); phase 2 is proven with the stub and the compare
  harnesses, not with `app replay`.
- Known gaps: three copies of the Python-JSON/pydantic validation port (daily, profile, coach) to merge into one
  module; HEAD on a GET route (Rust answers, FastAPI 405); no `.env` file support in Rust; inputs the ports cannot
  reproduce are handed to the original from inside the handler.
- The Rust front door starts the Python original as a child; killing only the parent leaks it (the compare harness
  now kills the process tree). Check for stray `run_original.py` processes if a run was interrupted.
- Gemini (agy) and its Claude-model option ran out of quota earlier; ports were done by Claude subagents. agy needs
  `--mode accept-edits`, no shell, never `-c`.
- Research notes: rust/research/*.md (Gemini-written; repo facts spot-checked, crate behaviour not).

**How to run things:** original under a pinned clock: `.venv2/Scripts/python rust/tools/run_original.py`; re-record
ONLY via `rust/tools/record.sh`; replay `rust/tools/replay.sh` (revert `rust/app-cases/replay-report.md` after);
route comparison `.venv2/Scripts/python.exe rust/tools/compare_routes.py rust/tools/requests/<file>.txt [--stubs]`.
Decisions: rust/DECISIONS.md (ADR-001..011). Plan: tasks/todo.md (bottom).
