# Handoff (2026-11-29, after the lift) - load the `rust-anything` skill, read MAP.md first

**Where the port stands:** the lift is done (ADR-016, branch `port/lift`). `rust/app` is the whole application: one process
that listens on `PORT` (default 8000) / `BIND_HOST` (default 127.0.0.1), does the startup work (schema, seeds, security
guard), runs the AI job worker and the scheduler, answers every route itself and serves the SPA, the static files and the
docs. It does not start, call or proxy to the Python original. The only Python it ever runs is the Garmin sidecar
(`rust/sidecar/garmin_sidecar.py`), lazily, on the first Garmin call. The Python app (`app/`, `alembic/`, `tests/`) stays in
the repository as the reference the proof harnesses start on the other side of every comparison.

**What changed for a reader of the old notes:** every mention of the original child, the proxy fallback, `or_original`,
the fallback log, `RC_ORIGINAL_<GROUP>`, `RC_PYTHON_JOBS` / `RC_PYTHON_SCHEDULER` and "handed to the original" is history.
The inputs that used to be handed over now answer in Rust: ROUTES.md, "Lift: inputs that no longer match the original"
(the few that differ from Python are in `rust/tools/known_after_lift.py`, which `compare_routes.py` prints).

**Running it**
- Server (repo root; needs `frontend/dist`, `static/`, the DB directory): `PORT=8000 DB_PATH=... rust/app/target/release/run_original`.
  The binary keeps the name `run_original` (the harnesses and `app replay` use it). `BIND_HOST=0.0.0.0` needs
  `AUTH_ENABLED=true` or `ALLOW_INSECURE_BIND=true` (the guard of ADR-015). `docker-compose.yml` maps `127.0.0.1:8080:8000`.
- Garmin sidecar: `RC_SIDECAR_PYTHON` (else the venv of `RC_VENV`, else `python3`), `GARMIN_SIDECAR_SCRIPT` (else
  `<cwd>/rust/sidecar/garmin_sidecar.py`, else `/app/sidecar/garmin_sidecar.py`), `GARMIN_SIDECAR_URL` for one run elsewhere,
  `GARMIN_SIDECAR_SECRET`. The interpreter needs `garminconnect==0.3.2`.
- Original under a pinned clock (reference side): `.venv2/Scripts/python rust/tools/run_original.py`; re-record ONLY via
  `rust/tools/record.sh`; replay `rust/tools/replay.sh` (revert `rust/app-cases/replay-report.md` after; it says "Fallback
  rate: not reported by this build": nothing can be proxied); route comparison
  `.venv2/Scripts/python.exe rust/tools/compare_routes.py rust/tools/requests/<file>.txt [--stubs] [--mask-now] [--mask-window]`.
- Worktrees: `frontend/dist` and `.venv2` are untracked: copy `frontend/dist`, set `RC_VENV` (and `RC_PYTHON` for `cargo test`).
- Never rebuild `rust/app/target/debug/run_original.exe` while a compare run uses it (Windows keeps the file locked / the run
  would test a different binary).

**Open items (see tasks/todo.md)**: M `rust/Dockerfile` (node stage, rust stage, runtime = binary + python3 + garminconnect),
N CI, the cutover script, O bench and the real-Garmin smoke test (needs the owner's account); the eight `rust/*-rs` crates
are still in the tree (owner's decision); the binary's name.

**Caveats to remember**
- The recording has no AI/Garmin/push/weather traffic (ADR-010): those are proven with the stubs and the compare harnesses,
  not with `app replay`.
- No `.env` file support in Rust (the Python app reads one).
- Gemini (agy) ran out of quota during the port; ports were done by Claude subagents. agy needs `--mode accept-edits`, no
  shell, never `-c`.
- Research notes: rust/research/*.md (Gemini-written; repo facts spot-checked, crate behaviour not).

Older phases of this file (checkpoint 3, 2026-11-28) said 9.2% of the cases still fell back to the Python original and listed
AI, Garmin, jobs, auth, the scheduler and web push as "still Python"; all of that was ported before the lift (MAP.md).
Decisions: rust/DECISIONS.md (ADR-001..016). Plan: tasks/todo.md (bottom).

**Status at the end of the session (2026-11-29):** everything above is merged on `feat/rust-rewrite` (nothing pushed, no PR).
Verified on the final tree: 451 unit tests, clippy `-D warnings` clean, replay 120/120 on the pure binary, every
`compare_*` harness 0 differences against the Python original except the documented `known_after_lift.py` cases,
`compare_schema.py` 73/73, `rust/BENCH.md` (3.4x geometric-mean latency, ~11x burst throughput, 75 MB vs 202 MB resident).

**Not done / owner decisions**
- `rust/Dockerfile`, `rust/docker-compose.rust.yml`, `rust/cutover.sh` and `.github/workflows/rust.yml` are written but were
  never run (no Docker or Actions on the dev machine). Build the image first; try `cutover.sh` (dry run by default) on a copy of `./data`.
- Real Garmin account: never contacted; everything was proven against the fake (`rust/tools/garmin_fake/`). Do a real-login smoke test with
  the owner's account before cutover. Real Web Push services (FCM, autopush) likewise untested.
- Two Garmin findings left as in the original, owner to decide: real data-call 429s never reach the cooldown (garminconnect 0.3.2
  raises a connection error), and `RWD_RUN`/`RWD_WALK` split types are not matched, so run time may never be stored.
- The eight `rust/*-rs` PyO3 crates are gated and proven but unused by `rust/app`; keep, publish or delete. The binary is still named
  `run_original` (harness paths); rename when convenient.
- Open a PR (the branch is large: split by commit range or review per group). Delete `.claude/` worktree leftovers if any appear.

**Found in production (2026-11-29):** Gemini chat failed with `400 ... Function calling is not enabled for api version v1`.
The port had copied the SDK in `.venv2` (google-genai 3.6.1, default `v1`), but the real API only accepts tools on `v1beta`
(`requirements.txt` has `google-genai>=1.0.0`, so the Python image's default depended on the build date). `gemini_url` now
defaults to `v1beta`; `GOOGLE_GENAI_API_VERSION` still overrides. `compare_routes.py` pins the same value on both sides.
Lesson: a stub cannot tell you which API version the real service accepts.
