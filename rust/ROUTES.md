# Porting a route group (conventions)

Read first: `MAP.md`, `DECISIONS.md` (ADR-003, ADR-010, ADR-011), `RULES.md`, and one finished group
for the pattern: `rust/app/src/routes/account.rs`.

## Where things live
- Handlers: `rust/app/src/routes/<group>.rs`, registered in `routes/mod.rs` (`pub mod <group>;` plus one
  `group(router, "<group>", <group>::routes())` line). Wrap every route in `or_original(...)` so methods
  you have not ported keep going to the Python original instead of answering 405.
- Shared: `AppState` (`db`: sqlx SQLite pool, `settings`), `CurrentUser` extractor (resolves the dev
  user; routes are only mounted when auth is off), `ApiError` (FastAPI-shaped `{"detail": ...}`),
  `fmt::iso_datetime`, `clock::utc_now()` / `clock::db_timestamp`, `config::Settings`.
- Kill switch: `RC_ORIGINAL_<GROUP>=1` sends the group back to Python. Never remove it.
- Add dependencies to `rust/app/Cargo.toml` only when needed; no ORM; plain `sqlx::query*` with bound
  parameters. The schema is whatever `alembic/` produces; the Python app owns migrations.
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
(sync, push-to-garmin, credentials), web push sending, the JWT auth path, and the scheduler.
