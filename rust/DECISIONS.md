# Decisions (ADRs)

## ADR-001: Delegate port work to Gemini via Antigravity
Status: accepted (2026-11-27)
Context: Owner asked to "utilize Gemini when possible". `agy` 1.5.17 is installed.
Decision: Gemini (agy) does bulk work: leaf-module ports, Rust test generation, long-file digests, crate research. Claude orchestrates and verifies every result with `diff`, `gate` and `app replay`. Gemini output is never accepted unverified.
Consequences: Port tasks are scoped one unit per delegation; judgement-heavy glue (wiring, tangled core, auth/crypto) stays with Claude.

## ADR-002: Garmin stays in a Python sidecar
Status: accepted (2026-11-27)
Context: `garminconnect` has no Rust crate; Garmin SSO/MFA is undocumented and changes often.
Decision: Only Garmin auth/fetch stays in Python behind a local interface; Rust owns everything else.
Consequences: The lifted app is Rust plus one Python sidecar, not pure Rust. `app lift` must keep it. Sidecar interface to be specified in research/garminconnect.md.

## ADR-003: Same DB, routes and JSON
Status: accepted (2026-11-27)
Context: Existing deployments have a SQLite DB, alembic schema, encrypted Garmin credentials, and a React frontend.
Decision: Open the existing SQLite DB unchanged; keep every /api route, status code and JSON shape (equal after normalizing key order, float formatting, timestamps). React frontend untouched, served by Rust. Fernet-encrypted rows must decrypt.
Consequences: Migrations become sqlx migrations that must yield an identical schema (verified by schema diff). No API redesign during the port.

## ADR-004: Incremental cutover behind an axum front door
Status: accepted (2026-11-27)
Context: 15k lines, ~114 routes, tangled core; must stay runnable at every step.
Decision: axum front door proxies unported routes to the Python app; units move wave by wave with `RUST_ANYTHING_UNIT_<NAME>=original` kill switch; lift at the end. Owner decides final cutover.
Consequences: Checkpoints after each wave and each router group (ADR-008).

## ADR-005: Stack
Status: accepted (2026-11-27)
Decision: axum + tokio + tower-http; sqlx (sqlite), no ORM; reqwest straight to Anthropic Messages and Gemini generateContent REST APIs, same provider switch as app/coach/providers.py; tokio-cron-scheduler replicating the jobs in main.py lifespan(); chrono-tz for pytz; web-push crate; jsonwebtoken for Cloudflare Access JWT; fernet crate for encryption; Docker linux/amd64.
Consequences: Each choice is verified against primary sources in rust/research/ before the units using it are ported.

## ADR-006: Branch
Status: accepted (2026-11-27)
Decision: `feat/rust-rewrite` off main (colour pass merged in PR #157).

## ADR-007: Recording isolation
Status: accepted (2026-11-27)
Decision: Record the original with a throwaway SQLite DB and stubbed Garmin, Anthropic, Gemini, weather and push calls (`--effects http`), AUTH_ENABLED=false with ALLOW_INSECURE_BIND=true on loopback. Never touch real accounts.

## ADR-008: Checkpoints
Status: accepted (2026-11-27)
Decision: Stop for owner go-ahead after each wave and each router group; update MAP.md and write HANDOFF.md at each.

## ADR-009: Targets
Status: accepted (2026-11-27)
Decision: Windows for development; linux/amd64 Docker image replacing the Python stage (Node frontend stage kept; sidecar image/stage for Garmin).

## ADR-010: Recording harness, pinned clock, no generated traps
Status: accepted (2026-11-27)
Context: The seed DB (perf/perf.db) ends 2026-06-23 and the app reads the wall clock ~67 times, so cases recorded today would go stale. `app record`'s 300 generated traps are mostly POST/PUT/PATCH/DELETE on the nonexistent path `/api/héllo wörld/...`; replayed against the *original* they intermittently got no response (uvicorn/HTTP-parser behaviour, not app logic), so even Python could not pass its own recording.
Decision: (1) `rust/tools/run_original.py` runs the original under freezegun at 2026-06-23 18:30 UTC (`.venv2`, dev-only; the Rust app takes the same pin from `RC_FAKE_NOW`). (2) Record with `--no-traps` and cover non-ASCII/emoji through explicit cases on real routes (`rust/tools/gen_inputs.py`). (3) Case names carry an `a-`/`b-` prefix and number so name order == dependency order: cases share one server run and DB and replay runs them in name order. (4) `--db-dump` is restricted to the small mutable tables, not the full DB. (5) Always re-record via `rust/tools/record.sh`; a bare `app record .` overwrites the cases with a 2-case recording.
Consequences: Transport-level behaviour on malformed paths is not part of the contract. Noise seen: `values` (timestamps) only; no `order`/`lines` noise. Original passes 120/120, stable across repeated replays. Garmin/AI/push/weather effects are not exercised yet (no credentials, outbound sink only): the routes that call them are covered only through their no-key/validation error paths.

## ADR-011: Routes are hand-written in rust/app, proven by replay; `app wire` is not used
Status: accepted (2026-11-27)
Context: `app wire` adds a bridged unit crate (function-level recordings, gate) to the front door and rewrites `rust/app/src/units/mod.rs` on every run. Route handlers are DB-bound request handlers: they have no function-level recordings, so there is nothing for `wire` to gate. The proxy already logs every fallback, so the fallback rate drops as routes move into Rust without `wire`.
Decision: Handlers live in `rust/app/src/routes/<group>.rs`; `units/mod.rs` is hand-written (ported routes first, `original::proxy` as the fallback; every route wrapped so unported methods still proxy). Each group has a kill switch `RC_ORIGINAL_<GROUP>=1`. Proof per group: `rust/tools/replay.sh` (recorded cases) plus `rust/tools/compare_routes.py` (differential run of the Rust build against the original on the same seed data over a wide request list). With `AUTH_ENABLED=true` no ported route is mounted until the Cloudflare Access JWT check is ported. The eight `*-rs` crates are not dependencies of `rust/app` until the lift turns them into plain libraries; route code ports what it needs privately.
Consequences: `app lift` may need manual steps (it expects wired units): decide at lift time. Conventions: rust/ROUTES.md.

## ADR-012: The AI job worker runs in Rust; exactly one process runs it
Status: accepted (2026-11-28)
Context: `app/main.py` runs the AI job worker (APScheduler: `ai_job_worker` every 30 s, `ai_job_reaper` every 10 min, plus a reap of every `running` job at startup). The Python child behind the front door keeps doing that unless told otherwise, and the Rust front door now ports the queue (`coach/jobs.rs`) and the worker (`scheduler.rs`). Two workers on one `ai_jobs` table would not double-process a job (the claim is one atomic UPDATE in each) but would split the work between two implementations, and the startup reap of one would flip the other's live jobs back to `pending` (double execution). Zero workers would leave jobs unprocessed.
Decision: `scheduler::rust_worker_enabled()` is the single decision. The Rust worker runs unless `RC_ORIGINAL_JOBS=1` (kill switch: Python keeps the whole worker) or VAPID keys are configured (`VAPID_PUBLIC_KEY` and `VAPID_PRIVATE_KEY`: web push is not ported, so only Python can notify; the worker stays with it). `original.rs` starts the child with `RC_PYTHON_JOBS` set explicitly from that decision (`0` = Rust runs it, `1` = Python runs it), overriding whatever the environment held, so no combination of the two variables leaves both or neither running. `app/main.py` reads `RC_PYTHON_JOBS` (unset = on, as before) and when it is `0` skips exactly the registration of `ai_job_worker` and `ai_job_reaper` and the startup reap; nothing else changes. Each side logs one line (`AI job worker: Rust` / `Python` / `skipped (...)`), which `rust/tools/compare_jobs.py` checks (`--expect-worker`). The Rust reap at startup runs after the child listens (the child creates and migrates the database first); `Original::start` waits for that.
Consequences: Running the Python app alone (no front door) is unchanged. The job handlers for plans (`generate_plan`, `weekly_review`, `generate_briefing`) are called through `coach/plans.rs`; until that port is merged they panic, which the worker records as the job's error (retry rules apply), so merge the plans port together with this one or set `RC_ORIGINAL_JOBS=1`. Proof: `rust/tools/compare_jobs.py` (requests `rust/tools/requests/jobs-*.txt`). Not ported: Web Push sending (`notifications.notify` is a no-op in Rust, which is what the original does without VAPID keys).
