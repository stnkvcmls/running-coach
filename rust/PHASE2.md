# Phase 2 brief (AI / auth / Garmin / jobs / scheduler)

> After the lift (ADR-016) nothing is proxied and there is no Python original at run time: read "or_original", "proxied",
> "kill switch" and "Python child" below as history. The proof you owe is unchanged: the harnesses still start the Python
> original as the reference side.

Read first: `ROUTES.md` (conventions and traps 1-18; they all still apply), `DECISIONS.md` (ADR-003, 010, 011),
`RULES.md`, `research/*.md` for your topic (Gemini-written: repo facts and crate versions are spot-checked
only, so verify against the Python source and the real SDK behaviour before relying on them).

## The contract
Same HTTP behaviour as the Python original, and for anything that calls a model: **the same bytes sent
upstream**. `rust/tools/ai_stub.py` stands in for Anthropic and Gemini; `rust/tools/compare_routes.py FILE --stubs`
starts the Python original and the Rust build, each with its own stub (`ANTHROPIC_BASE_URL`,
`GOOGLE_GEMINI_BASE_URL`, test keys), sends your requests to both, diffs the HTTP answers (add `--mask-now`
for clock-derived fields) AND diffs the logged upstream requests (path, auth header, JSON body, in order).
`--stub-rules rules.json` scripts the stub (tool calls, errors, delays; see the docstring of `ai_stub.py`).
`SLEEP 2` lines in a requests file wait for background work. The Rust build reads the base URLs and keys from
`config::Settings` (`anthropic_base_url`, `gemini_base_url`, `*_api_key`).

The Anthropic SDK retries 408/409/429/5xx and connection errors 2 times by itself (0.5s..8s backoff, honours
Retry-After) BEFORE the app's own `_call_ai` retry loop sees an error; the google-genai SDK has its own
behaviour. The stub log shows how many requests really went out, so a stub rule answering 500/429 will
expose differences: reproduce what the installed SDK versions (`.venv2`) actually do, reading their source.

## Layout
- Rust app: `rust/app/src/`. New AI code lives in `src/coach/<module>.rs` (skeleton committed: `context.rs`,
  `providers.rs` with the cross-module signatures). Routes go in `src/routes/<group>.rs` registered in
  `routes/mod.rs` like the finished groups. (Obsolete after the lift, ADR-016: `or_original(...)` used to keep unported
  methods on Python and `RC_ORIGINAL_<GROUP>=1` was the kill switch per group; both are gone.)
- No ORM; plain `sqlx::query*`. The schema belongs to alembic/Python.
- Python source is the spec: cite `file:line` in comments for non-obvious behaviour.
- Add crates only when needed and say why in your report.

## Proof you owe (all of it, before you report done)
1. `cargo test` and `cargo clippy -- -D warnings` clean in `rust/app`.
2. `rust/tools/replay.sh` stays 120/120 (revert `rust/app-cases/replay-report.md` afterwards; never edit or
   re-record `rust/app-cases/`).
3. A requests file `rust/tools/requests/<topic>.txt` plus (if needed) a stub rules file
   `rust/tools/requests/<topic>.rules.json`, run with `compare_routes.py ... --stubs`: 0 differences in HTTP
   answers and in upstream requests, and every request of yours answered by Rust itself (the report line
   "answered by Rust itself"). Run it at more than one `RC_FAKE_NOW` where dates matter.
4. Anything you could not reproduce or reach is written down in your report AND in a comment at the code.
   Never edit a request or fixture to make a difference go away.

## Environment (Windows)
- Use `.venv2/Scripts/python.exe` (bash: `C:/Private/Source/running-coach/.venv2/...`); in a worktree set
  `RC_VENV` to the main checkout (the venv and `frontend/dist` are untracked) and copy/point `frontend/dist`.
- Write files with `encoding="utf-8"` in Python. Use the Write tool for multi-line files.
- The compare harness kills its process trees now, but check for leaked `run_original.py`/`ai_stub.py`
  processes when you finish (`Get-CimInstance Win32_Process`), and kill your own.
- You work in your own git worktree on your own branch (`port/<topic>`). Commit there. Do NOT merge, rebase
  onto, or push anything; the coordinator merges.
- Unique scratch names (the scratchpad is shared between agents).
