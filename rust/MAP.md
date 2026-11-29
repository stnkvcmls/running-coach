# Port map: running-coach -> Rust

Goal: Rust app (axum + sqlx) with the same DB, routes and JSON as the FastAPI app; Garmin stays a Python sidecar. See DECISIONS.md (ADR-001..009). The lift is done (ADR-016, 2026-11-29): the Rust process is the whole application and the Python original stays in the repository as the reference the harnesses compare against; it is not started, proxied to or needed at run time. The only Python the server ever runs is the Garmin sidecar, on demand.

States: open | claimed by <session> <date> | done

## Setup
- [x] Branch feat/rust-rewrite, DECISIONS.md, GLOSSARY.md, MAP.md (2026-11-27)
- [~] Research (rust/research/*.md): anthropic, gemini, apscheduler, pytz, garminconnect written by Gemini (UNVERIFIED, read before porting units that depend on them); fernet, jwt-cloudflare-access, web-push written 2026-11-27 (repo-usage facts and crate versions checked against the code and crates.io; feature-flag/API-behaviour claims such as jsonwebtoken `rust_crypto` and the web-push error mapping NOT yet verified - check before the auth/push units)
- [x] app record + replay original: 120/120, stable (2026-11-27); see ADR-010, rust/tools/record.sh
- [x] app front-door: `rust/app` axum proxy, replay 120/120, fallback 100% (2026-11-27)

## Units (from analyze --whole-app; refine after record)
| Wave | Unit | State |
| --- | --- | --- |
| 0 | alembic/versions/ (schema -> sqlx migrations, schema-diff proof) | open |
| 0 | app/ + app/coach/ + app/routers/ (tangled, 13.7k lines, split into router groups by claim) | open |
| 1 | alembic/ (env.py) | open (likely dropped) |
| 1 | perf/ (seed_perf_db, summary CLIs) | open |
| - | Garmin sidecar interface | open |

## Pure-logic modules (bridged one file at a time: `rust-anything bridge . app/<file>.py --force`)
Proof = record/diff/gate on the crate; consumed later by the Rust route handlers (no route of their own).
| Module | Lines | State |
| --- | ---: | --- |
| app/nutrition.py -> rust/nutrition-rs | 100 | done: gate passed, 251/251 (2026-11-27) |
| app/plan_days.py | 25 | open |
| app/pacing.py -> rust/pacing-rs | 174 | done: gate passed, 984/984 (2026-11-27); ported by Claude directly (agy quota exhausted). Private copy of weather.heat_pace_adjustment inside (move to a weather crate later). Explicit `split_unit=None` is not representable by the bindings (see RULES) and is not in the recording; real callers always pass a str |
| app/intensity.py -> rust/intensity-rs | 210 | done: gate passed, 447/447 (2026-11-27); draft by agy (claude-sonnet-5-5-medium), fixed by Claude. CAVEAT: the zone-classification loop (`distribute`) is unreachable from recorded cases (ZoneConfig is an ORM object, arrives as a dict) so it is covered only by unit tests; re-prove it through app replay when the routes that use it are ported. `aggregate_weekly_intensity` (DB) stays in Python |
| app/utils.py -> rust/utils-rs | 228 | done (pure parts): gate passed, 378/378 (2026-11-27); hand-written json.loads-compatible parser. Fuzzed (4000 laps docs, 30000 JSON strings) against the original; known approximations: lone surrogates, a few junk-argument error texts, fixed recursion cap 2998 (see agent notes in the commit). Size check has almost no headroom. calculate_age and local_today stay in Python (dates/clock) |
| app/records.py | 459 | NO crate: every export takes a PersonalRecord ORM object or DB session (not expressible in a JSONL recording). Ported with the routes, proven by app replay |
| app/streams.py -> rust/streams-rs | 760 | done: gate passed, 1558/1558 (2026-11-27); 3 backfill_* kept in Python (DB). Port written by a Claude subagent: Gemini quota exhausted |
| app/training_load.py -> rust/training-load-rs | 767 | done (pure parts): gate passed, 475/475 (2026-11-27); sport_category/is_run proven by recorded cases; the two format_* functions' real logic (`format_load_point`, `format_readiness`, pub(crate)) proven by 830 differential fixtures generated from the original (rust/tools/gen_training_load_fixtures.py) because TrainingLoadPoint/TrainingReadiness are Pydantic (harness dict quirk). estimate_tss, mark_activity_load_dirty, compute_load_series, current_load, compute_readiness stay in Python (ORM/dates) |
| app/adherence.py -> rust/adherence-rs | 827 | done: gate passed, 250/250 (2026-11-27); draft by agy (claude-sonnet-5-5-medium). parse_workout_steps proven by 238 recorded cases; format_adherence_context's real logic (`format_adherence`, pub(crate)) proven by 503 differential fixtures from the original on real Pydantic objects (every recorded call hits the harness dict quirk, see RULES). compute_adherence / adherence_for_activity (ORM) stay in Python |
| app/threshold.py -> rust/threshold-rs | 1251 | done (pure parts): gate passed, 411/411 (2026-11-27); every recorded apply_estimate_to_profile/format call only reaches the harness dict quirk (AthleteProfile is an ORM object), so the real logic is proven by 720 differential fixtures from the original (rust/tools/gen_threshold_fixtures.py); the success path of apply_estimate_to_profile is covered by fixtures/unit tests only. estimate_thresholds, get_performance_curve_data, resolve_comparison_window stay in Python (ORM/datetimes) |

## Open questions
- Noise (`order`/`lines`) cases from recording: ask owner each.
## Out of scope
- Frontend changes; API/schema redesign.

## Functions kept out of the crates (not provable at function level)
JSONL recordings cannot express `date`/`datetime` values or ORM/dataclass objects, so these are ported with the route groups and proven by `app replay`: `utils.calculate_age`, `utils.local_today` (clock), `training_load.compute_readiness`, `threshold.resolve_comparison_window`, all of `records.py`, and every function taking a DB session (see above).

## Route groups (rust/app/src/routes, ADR-011; proof = replay + rust/tools/requests/<group>.txt via compare_routes.py)
| Group | Routes | State |
| --- | --- | --- |
| account | GET me, settings, ai-config | done (merged) |
| daily + calendar | GET today, daily-summaries(+id), insights, jobs(+retry), calendar, calendar/week, calendar-events/{id}; POST daily-checkin | done (merged): 504 compare requests identical. POST /sync/* stays proxied (Garmin) |
| trends | GET training-load, wellness-trends, intensity-trends, aerobic-trends, performance-curve, personal-records | done (merged): 346 requests + 40 injected streams identical (compare-window start/end masked to the day: ticking clocks) |
| coach + notifications | chat GET/DELETE, coach-memory CRUD, notification-preferences, push-subscriptions, push/vapid-public-key | done (merged): 282 requests identical; POST /chat stays proxied (AI) |
| profile | POST ai-config, athlete-profile GET/POST, zones GET/PUT | done (merged): 146 requests identical. health-detail stays proxied (reads Garmin sync canary state held in the Python process) |
| activities + export | GET activities, activities/{id} (incl. its two on-read writes), PATCH rpe, export activities/insights | done (merged): 1123 requests identical + 3 mutated-seed runs of 915 (synthetic GPS/weather/streams/plan matches; rust/tools/compare_activities_mutated.py). Garmin GPS download on detail is handed to the original; POST analyze stays proxied (AI) |
| plan + races | GET training-plan, realignment-status, season-plan (writes on read), strength-routines, races/{id}/pacing | done (merged): 167 requests at 7 clock pins + scenario runs on modified data (rust/tools/compare_plan.py, requests/plan-*.sql); the six POSTs (generate/adapt-day/realign/briefing/push-to-garmin/pacing push) stay proxied (AI/Garmin) |
| plans (AI) | `coach/plans.rs` (+ `coach/plans/`): generate_training_plan, weekly_review, generate_briefing, detect_plan_realignment; routes POST training-plan/generate, days/{id}/briefing, adapt-day, realign (`routes/plan/actions.rs`) | done (merged): proof = `rust/tools/plans_proof.py` (original vs port: upstream bytes + every DB table, many scenarios) + `requests/plans*.txt`; Web Push delivery not ported yet (scheduler agent) |
| chat POST + providers | `coach/providers.rs`, `coach/chat.rs`, POST /chat (SSE + tools) | done (merged): `rust/tools/provider_proof.py` 121 scenarios / 193 upstream requests byte-identical; `requests/chat.txt` 105 requests identical at 3 clock pins, 75 upstream requests identical (concurrent job order aside) |
| context (prompt text) | `coach/context.rs` (+ `coach/context/`) | done (merged): 24 scenarios, 3745 differential operations from the original (`rust/tools/gen_context_fixtures.py`, `tests/context.rs`) |
| auth + Fernet | `auth.rs`, `user.rs`, `crypto.rs`, `pyb64.rs` | done (merged): `compare_auth.py` all identical (514 requests x 2 pins, JWKS failure modes, 12-way race), 1206 fixture cases from PyJWT/Fernet |
| jobs | `coach/jobs.rs`, `scheduler.rs`: queue, worker, reaper, analyze_* + POST analyze | done (merged), ADR-012: `rust/tools/compare_jobs.py` (jobs-analyze/batch/errors/slowfail/gemini/feedback/reap/poison/slow/plans-serial) 0 differences except documented Python concurrency failures |
| Garmin | `garmin/` + `routes/garmin.rs` + `rust/sidecar/garmin_sidecar.py`: garmin-credentials*, health-detail, push-to-garmin, pacing push, sync/*, all sync functions | done (merged), `rust/GARMIN.md`: `compare_garmin_all.sh` 0 differences (DB, call logs, token dirs) against the fake Garmin; never run against a real account |
| routes final | threshold-estimate*, GPS re-fetch on activity detail, HEAD parity, one shared Python-JSON validation module | done (merged): audit `rust/tools/audit_routes.py`: 58 of 69 routes always answered by Rust, 3 input-dependent, 8 proxied (docs, static, SPA) |
| scheduler + web push | `scheduler.rs`, `scheduler/{trigger,jobs}.rs`, `push.rs` | done (merged) (ADR-013): proof = cron/interval fixtures from the real APScheduler, push fixtures from the real pywebpush, `rust/tools/compare_scheduler.py` end to end |
| static files + SPA + docs | `routes/statics.rs` (the router's fallback), `routes/files.rs` (Starlette `FileResponse` / `StaticFiles`), `routes/pyhttp.rs`, `routes/mime.rs`, `routes/docs.rs` + `routes/docs/*` (snapshots of `/openapi.json`, `/docs`, `/redoc`, `/docs/oauth2-redirect`) | done (ADR-014): `requests/static.txt` 956 requests 0 differences all answered by Rust; fixtures from the real Python functions; `compare_auth.py` covers the open paths; docs snapshots checked by `cargo test` and `tests/test_rust_docs_snapshot.py`; audit `rust/tools/audit_routes.py` afterwards: 66 of 69 routes always answered by Rust, 3 input-dependent delegations (the 422/405 texts), 0 unported |
| startup (database.py + lifespan startup) | `startup/{mod,migrate,seed}.rs`, `startup/migrations.sql` (generated by `rust/tools/gen_migrations.py` from the real alembic migrations): directory + engine options, security guard, baseline stamp, 21 migrations, the two seeds, token dir | done (ADR-015): `rust/tools/compare_schema.py` identical to Python's `init_db` on every alembic revision, empty / baseline / seed DBs, idempotence, interop both ways, 14 guard cases; kill switch `RC_ORIGINAL_STARTUP=1` |
| lift (ADR-016) | `main.rs`, `units/mod.rs`, `routes/{mod,head,statics}.rs`, `config.rs`, `garmin/sidecar.rs`; REMOVED `original.rs`, the proxy fallback, the fallback log, `or_original`, every `RC_ORIGINAL_*` / `RC_PYTHON_*` switch, every delegation to the original | done (ADR-016): the process listens on `PORT` (8000) / `BIND_HOST` (127.0.0.1), answers 405 / 404 from Starlette's route table, routes escapes like Starlette, starts the Garmin sidecar (`RC_SIDECAR_PYTHON`, `GARMIN_SIDECAR_SCRIPT`) lazily and stops it with the scheduler on shutdown; what each delegated input answers now: ROUTES.md "Lift: inputs that no longer match the original" |

Note (ADR-016): every "proxied", "stays proxied", "handed to the original" and "kill switch" in the rows above was true when the row was written (the history of the cutover); since the lift nothing is proxied and there are no switches. `rust/tools/audit_routes.py` now checks that every route of the original has a Rust handler.

Branch port/routes-final: `GET /threshold-estimate` and `POST /threshold-estimate/apply` (routes/profile/threshold.rs, proof `threshold_proof.sh`), the activity-detail GPS re-fetch (proof `requests/garmin_gps.txt`), HEAD parity (routes/head.rs), one JSON/int/query/float-repr module (routes/pyval.rs, src/pyquery.rs, src/pyfloat.rs), and `rust/tools/audit_routes.py` (which (method, path) still fall through to the original: only the docs, static files and SPA, plus the deliberate input delegations).

Debt: `plan/pyparse.rs` and `garmin/pyval.rs` keep small Python-value helpers of their own; `compare_routes.make_db` migrates the default DB path (harmless).

State after merging all six groups (2026-11-28): replay 120/120, fallback rate 9.2% (11/120), 154 unit tests, clippy clean. The remaining fallbacks are the AI/Garmin/health-detail/POST-chat style cases.
