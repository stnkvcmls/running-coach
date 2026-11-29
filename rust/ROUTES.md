# Porting a route group (conventions)

Read first: `MAP.md`, `DECISIONS.md` (ADR-003, ADR-010, ADR-011), `RULES.md`, and one finished group
for the pattern: `rust/app/src/routes/account.rs`.

## Where things live
- Handlers: `rust/app/src/routes/<group>.rs`, registered in `routes/mod.rs` (`pub mod <group>;` plus one
  `group(router, "<group>", <group>::routes())` line). Wrap every route in `or_original(...)` so methods
  you have not ported keep going to the Python original instead of answering 405.
- Shared: `AppState` (`db`: sqlx SQLite pool, `settings`), `CurrentUser` extractor (resolves the dev
  user, or with `AUTH_ENABLED=true` the user of the verified Cloudflare Access JWT, see `auth.rs`), `ApiError` (FastAPI-shaped `{"detail": ...}`),
  `fmt::iso_datetime`, `clock::utc_now()` / `clock::db_timestamp`, `config::Settings`.
- Kill switch: `RC_ORIGINAL_<GROUP>=1` sends the group back to Python. Never remove it.
- Add dependencies to `rust/app/Cargo.toml` only when needed; no ORM; plain `sqlx::query*` with bound
  parameters. The schema is whatever `alembic/` produces; since ADR-015 the Rust startup applies the migrations (`startup/migrations.sql`, GENERATED from `alembic/versions/` by `rust/tools/gen_migrations.py`: a new migration means regenerate it, `--check` tells if it is stale, and `rust/tools/compare_schema.py` proves Rust and Python leave the same database).
- The eight `rust/*-rs` crates are PyO3 libraries for the old Python-callers path: do NOT depend on them
  from `rust/app` yet. If a route needs one of their functions, port the function privately inside the
  route group's module (cite the Python source line) and keep it covered by a unit test.

## The contract is the Python app's exact HTTP output (ADR-003)
- Same status codes, same JSON text. FastAPI prints compact JSON; serde_json does too. **Key order is
  the pydantic model's field order**: use structs with fields in that order, or `serde_json::json!`
  (preserve_order is on) with keys in that order.
- Datetimes: `fmt::iso_datetime` (ISO with `T`, microseconds only if non-zero). Dates `YYYY-MM-DD`.
- Numbers: a pydantic `float` field serialises as `68.0` (Rust f64 does too), an `int` as `68`.
  Columns SQLite holds as REAL/INTEGER can come back as the other type: read the column per the model's
  declared type (`f64` vs `i64`) and convert, as pydantic would. NaN/inf cannot occur in responses.
- Validation errors are 422 with FastAPI's body shape; when the original would answer 422 for a bad
  path/query/body value, reproduce it (`{"detail":[{"type","loc","msg","input"[, "ctx","url"]}]}`; copy
  the exact bodies from the recorded cases and from running the original).
- HTTPException -> `ApiError::Http(status, detail)`. Unexpected errors -> bare 500.
- Every query is scoped by `user_id = CurrentUser.id`, like the original.

## Proof (all required before you say a group is done)
1. `rust/tools/replay.sh` stays 100% and the fallback rate drops by exactly the cases you ported
   (`--case NAME` replays one case). Do NOT re-record or edit `rust/app-cases/` (shared; another agent or
   the coordinator owns it). If the recorded cases are too thin for a route, say so in your report.
2. `rust/tools/compare_routes.py requests.txt` starts the Python original and the Rust build on separate
   copies of the seed DB and diffs status, content-type and body bytes for each request in the file, and
   tells you which requests Rust answered itself. Write a requests file covering your routes widely: every
   id range, every query parameter, empty/odd/invalid values, 404s, and for state-changing routes
   sequences (POST, then GET) in order. Keep the file at `rust/tools/requests/<group>.txt` and commit it.
   Goal: 0 differences, and every request of yours answered by Rust.
3. `cargo test` and `cargo clippy -- -D warnings` clean in `rust/app`, with real unit tests for the pure
   logic (rounding, formatting, validation).
4. Behaviour you could not reproduce or could not reach is written down in your report and in a comment
   next to the code. Never edit a case or request to make a difference go away.

## Out of scope for the first pass (stay proxied to Python)
Anything that calls an AI provider (chat POST, analyze, plan generate/adapt/realign, briefings), Garmin
(sync, push-to-garmin, credentials), web push sending, and the scheduler. (The JWT auth path is ported: `auth.rs`, proven by `rust/tools/compare_auth.py`.)

## Traps found by the first route groups (2026-11-27)
1. **GET handlers can write.** `/today` and the trends routes extend `daily_load_series`, the
   `training_load_watermark`, backfill aerobic metrics / distance efforts / personal records and memo rows
   (`perfcurve_range`). Grep for `db.commit()` reachable from every GET and reproduce the writes exactly (formats,
   rounding, `computed_at`), or Python reads wrong rows afterwards.
2. **pydantic lax parsing for query/path ints**: trim whitespace, optional sign, single underscores between digits,
   optional `.0+` fraction; no exponents, no non-ASCII digits. The last duplicate query key wins; a bare `?page` is "".
   The 422 echoes the raw string. `strptime("%Y-%m-%d")` accepts `2026-6-3` and rejects year 0.
3. **Body validation**: a non-JSON Content-Type is validated as a string (`model_attributes_type`); a JSON `null` or
   empty body counts as missing; 422 bodies, "There was an error parsing the body" and JSON error positions come from
   Python's `json` module: ONE decoder, `routes/pyval.rs` (`decode_json`, `parse_with_depth`; the profile, daily,
   activities and coach groups all use it), with `src/pyquery.rs` (lax int, percent decoding, `parse_qsl`) and
   `src/pyfloat.rs` (`repr(float)`) beside it. Floats in bodies print with Python `repr` (`1e+22`, `1e-05`), not Rust's.
   Not on the shared decoder: `plan/pyparse.rs` and `garmin/pyval.rs` (small value helpers, no JSON scanner) and the
   response writers (`dumps`, `json_dumps`, `dumps_py`, different separators per use).
4. **FastAPI resolves dependencies (user upsert) before reporting a 422**: take `CurrentUser` first.
5. **CPython 3.12 `sum()` over floats is compensated (Neumaier)**: plain `+=` differs in the last bits. Use the shared
   `py_sum`.
6. **SQLAlchemy only writes (and bumps `updated_at`) when a value actually changed**: a no-op PUT/POST must not touch it.
7. **axum 0.8 panics at startup** if two groups register the same path and both wrap it in `or_original` (two fallbacks
   cannot merge). Only one group may wrap a shared path.
8. **Inputs a port cannot reproduce** (lone surrogates, UTF-16/32 bodies, `%2F` in ids, NaN in bodies) are handed to the
   original from inside the handler (`pyval::serve` / `Fail::Delegate`) instead of answering wrongly. Do not follow a
   delegated write with an order-sensitive read: the original child uses its own clock.
9. **HEAD on a GET route**: axum answers it, FastAPI answers 405 (`allow` = the route's method; on every unknown path
   too, because the SPA catch-all is an APIRoute). Handled once for all groups by `routes/head.rs` over the generated
   route table `head_table.rs` (`rust/tools/gen_route_table.py`: regenerate when the original gains a route); proof
   `requests/head.txt` with `compare_routes.py --headers allow,content-length`. The docs routes and the `/static`,
   `/assets` mounts answer HEAD in Starlette: since trap 23 Rust serves those (GET and HEAD) itself.
10. **Timestamps from "now"**: the two servers' pinned clocks tick from different start moments, so output derived from
    `utcnow()` can never byte-match. `compare_routes.py --mask-now` masks timestamps within an hour of the pin;
    `rust/tools/trends_inject_check.py` masks only the window fields of `/performance-curve` and also injects synthetic
    streams (the seed streams are too short to exercise decoupling, distance efforts and PR rebuilds).
11. **Worktree runs**: `frontend/dist` and `.venv2` are untracked, so copy/point to the main checkout's (`RC_VENV`);
    `replay.sh` rewrites the tracked `rust/app-cases/replay-report.md` (revert before committing); do not set
    `PYTHONIOENCODING` during replay (recorded effects expect the cp1250 failure on emoji); a leftover Python server
    holding `rust/.record/running_coach.db` makes `reset_db.py` fail with PermissionError; the shared scratchpad folder
    is shared between agents, use unique names.
12. **Python's json dump prints floats as `1e-05` and `1e+16`**, serde_json as `1e-5` and `1e16`: serialize responses that can hold such floats through a Python-style writer (`activities::pyval::dumps`), not axum's `Json`. serde_json needs the `float_roundtrip` feature or it can parse a float one ulp off from Python.
13. **Read numeric DB columns with `try_get_unchecked`**: sqlx's checked path rejects an INTEGER stored in a REAL column (SQLite is dynamically typed, SQLAlchemy does not care).
14. **Plain seed data does not reach many branches** (no GPS routes, hot weather, usable aerobic streams, plan-day matches, personal records): prove them with a differential run on a mutated copy of the seed (rust/tools/compare_activities_mutated.py, rust/tools/trends_inject_check.py).
15. Invalid JSON bodies answer 422 before any path/query error; an int outside i64 reaching a SQLite bind is a 500.
16. **sqlx needs `CAST(col AS TEXT)` for DATE/DATETIME columns** when decoding to `String`, and every query must keep SQLAlchemy's bind formats (`YYYY-MM-DD 00:00:00.000000` for day starts).
17. **Run `compare_routes` at several `RC_FAKE_NOW` pins** (plan start, mid-plan, after the plan, a later month): one pin exercises one branch of every date comparison. `rust/tools/compare_plan.py` adds `--setup-sql FILE` (applies SQL to both DB copies) and masks `/season-plan`'s `generated_at`.
18. **Do not use `json!` for floats that might be non-finite** (it silently makes `null`) and do not use axum's `Json` where a float can print with an exponent (see 12).
19. **Auth on: every ported route must take `CurrentUser` (Python has `get_current_user` on every /api route, even static ones such as /strength-routines), and a route with a body parameter must be listed in `auth::takes_json_body`**: FastAPI parses the JSON body BEFORE it resolves dependencies, so an unparsable body answers 422/400 even without a valid token. `rust/tools/compare_auth.py` diffs both servers with `AUTH_ENABLED=true`; add your routes to its READS/WRITES lists.
20. **Background jobs (ADR-012, ADR-013)**: ADR-013 moved the sync / review / plan jobs, `seed_bootstrap_user`, the startup backfill and Web Push sending to Rust too (`RC_ORIGINAL_SCHEDULER=1` gives all of them back to Python; `rust/tools/compare_scheduler.py` is the proof). the AI job worker is a tokio task in the Rust process (`scheduler.rs`, `coach/jobs.rs`), the Python child is started with `RC_PYTHON_JOBS=0`. `RC_ORIGINAL_JOBS=1` gives the worker back to Python. A route that only enqueues (`POST /activities/{id}/analyze`) is ported like any other (`enqueue_job`); the job itself runs 30 s later at the earliest, in whichever process owns the worker. `rust/tools/compare_jobs.py` proves the worker side (ai_jobs / insights tables, state timeline, stub log; see its docstring and `rust/tools/requests/jobs-*.txt`).
21. **The original's job worker is nondeterministic under concurrency; compare accordingly.** (a) A prompt lists the last three insights ("Recent Insights"), so two jobs running at once see different lists depending on which finished first (also between two runs of Python alone), and insight ids follow the same race: compare serial jobs byte for byte, concurrent batches with `compare_jobs.py --mask-recent-insights` and without ids. (b) Several jobs on a cold database extend `daily_load_series` / the threshold cache at once and collide on a UNIQUE constraint in the ORIGINAL (the job fails and is retried): warm the caches first (`GET /api/v1/today` plus one analysis). (c) A job of the original holds an open write transaction (its uncommitted insight DELETE) across the whole model call unless the context build committed meanwhile (cold caches do, warm ones do not): every other writer, jobs AND API requests such as `POST /analyze`, then fails after 5 s with "database is locked" (HTTP 500), and a job whose outcome cannot be written stays `running` until the reaper. The Rust worker never holds a lock across a call, so those failures do not happen there; scenarios must not depend on them (`jobs-slowfail.txt` runs ONE slow failing job per server, `jobs-slow.txt` starts cold).
22. **sqlx and SQLite write locks**: a transaction that READS first and then writes fails at once with SQLITE_BUSY_SNAPSHOT when another writer committed in between (the busy timeout does not apply). Open such transactions with `pool.begin_with("BEGIN IMMEDIATE")` (see `finish_claimed_job`, `reap_stuck_jobs`).
23. **Static files, the SPA, `/sw.js` and the docs are Rust now** (`routes/statics.rs`, the router's FALLBACK; ADR-014). The
    fallback replays Starlette's router over the route table (`head::walk`, decoded path, regexes with their newline
    quirks): docs routes, `/static` and `/assets` mounts, `/sw.js`, the catch-all; a path the table gives to an API route
    that Rust has not ported still goes to the original. Things the original does that a new reader would not guess:
    `/static` (no slash), `/docs/`, `/docs/x`, `/api` are SPA routes (only `api/`, `static/`, `assets/` PREFIXES 404, with
    `{"detail":"Not found"}`; the mounts answer `{"detail":"Not Found"}`, capital F, JSON, not plain text); the 304
    handling exists for the MOUNTS only (`sw.js` and `index.html` are plain `FileResponse`s: validators are ignored,
    ranges are honoured); `/static/a/../sw.js` and `/static/../static/sw.js` ARE served (`..` is normalised lexically, only
    an escape is a 404); `%00` in a file path is a 500 (`ValueError` in `realpath`), a newline at the end of a mount path
    a 404; HEAD on `/sw.js` and `/` is a 405 (APIRoute), on the docs and the mounts it is served. The `Allow` of a
    405 on a plain `Route` joins a Python set (`HEAD, GET` or `GET, HEAD`): compared as a set. A multi-range request
    gets the Starlette 0.41.3 + uvicorn answer, which is BROKEN (declared `content-length` is one byte short, uvicorn
    cuts the last chunk and the connection): reproduced on purpose (`files.rs` module doc), the client sees
    `IncompleteRead` either way. Proof: `requests/static.txt` (GENERATED by `gen_static_requests.py` from the real file
    names, 956 requests) through `compare_routes.py --mask-multipart --headers
    content-length,last-modified,etag,accept-ranges,cache-control,service-worker-allowed,content-range,location,allow`
    (`{etag:/path}` / `{last-modified:/path}` in a `HEADER` line stand for the header of that path; the original runs
    with the Linux path rules and the builtin mime table, `tools/linux_static.py`). Mime types are a fixed table (the
    CPython builtin one: Docker's slim image has no `/etc/mime.types`): `.js` is `text/javascript`, `.woff2` and `.map`
    `text/plain`. The OpenAPI document and the docs HTML are SNAPSHOTS (`routes/docs/`, `rust/tools/gen_openapi.py`):
    regenerate after any endpoint or model change; `cargo test` and `tests/test_rust_docs_snapshot.py` fail when stale.
    Settings `STATIC_DIR` / `FRONTEND_DIST` (default `<cwd>/static`, `<cwd>/frontend/dist`); `/assets` is mounted only
    when `<FRONTEND_DIST>/assets` exists at startup. Kill switch `RC_ORIGINAL_STATICS=1`.
