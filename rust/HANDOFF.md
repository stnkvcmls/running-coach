# Handoff (2026-11-27, checkpoint 2) - load the `rust-anything` skill, read MAP.md first

**Where the port stands:** the pure-function layer is done. Eight crates pass `gate`: nutrition, streams, intensity, adherence, pacing, training-load, threshold, utils (all `rust/<name>-rs`, PyO3 bindings, recorded cases + differential fixtures). The front door (`rust/app`) still proxies EVERY request to the Python original: replay 120/120, fallback rate 100%. No route is ported yet.

**Next phase = the route groups (the bulk of the work).** Port against sqlx, claim one group in MAP.md at a time, prove with `rust-anything app replay .` (the 120 recorded HTTP cases), wire with `rust-anything app wire . <unit> --route ...`. Suggested order: simple reads (me, settings, zones, athlete-profile, coach-memory, notification-preferences, ai-config), then trends (training-load, wellness, aerobic, intensity, performance-curve, personal-records), then activities/daily/calendar, then today/training-plan, then chat/AI/jobs, then Garmin sidecar + scheduler + push/auth last. The DB-bound functions kept out of the crates (see MAP.md "Functions kept out of the crates") are ported here, inside their routes. The eight crates are plain libraries for the Rust route code to call (their `port.rs` functions).

**Caveats to remember**
- The recording has no Garmin/AI/push/weather traffic; those routes are only exercised through their no-key/validation errors (ADR-010). Add stubbed-effect cases (`--effect-response`) before porting them.
- Several crate functions are proven by differential fixtures (rust/tools/gen_*_fixtures.py), not recorded cases, because the harness hands Pydantic/ORM args to the original as dicts (see RULES.md). Zone-classification in intensity-rs is unit-test only.
- Gemini (agy) and its Claude-model option both ran out of quota during this session; ports 5-8 were done by Claude subagents. agy needs `--mode accept-edits`, no shell, never `-c` (it resumes other jobs' conversations).
- Research notes: rust/research/*.md (Gemini-written; repo facts and crate versions spot-checked, crate behaviour claims not).

**How to run things:** original under a pinned clock: `.venv2/Scripts/python rust/tools/run_original.py`; re-record ONLY via `rust/tools/record.sh`; replay `rust-anything app replay .`; per-crate `rust-anything build|diff|gate rust/<name>-rs` with `.venv2/Scripts` first on PATH.
Decisions: rust/DECISIONS.md (ADR-001..010). Plan: tasks/todo.md (bottom).
