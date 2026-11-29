# Garmin: sidecar contract, port map, fake Garmin, proof

Owner decision (ADR-002): Garmin stays a SMALL Python SIDECAR around `garminconnect` (pinned 0.3.2); everything
else is Rust. This file is the design of that split. Facts below were checked against the installed library
(`.venv2/Lib/site-packages/garminconnect/{__init__,client,exceptions}.py`) and `app/garmin_sync.py`; the Gemini
note `research/garminconnect.md` is right on the call inventory and wrong on three points, listed in section 7.

## 1. What is where

| Concern | Owner | Notes |
| --- | --- | --- |
| SSO login, MFA state, token refresh, the `Garmin` client objects, token files | **sidecar** | `garminconnect` only. No DB, no crypto, no mapping. |
| One HTTP call per `garminconnect` method, result returned as RAW JSON, exception class + text returned verbatim | **sidecar** | Generic method-call RPC (section 3), not one endpoint per use case. |
| Decrypting the stored password (Fernet), which user/email/password/token dir to use | Rust | `crypto.rs` (ported). The password travels Rust -> sidecar on loopback, once per client build. |
| JSON -> DB rows (activities, daily summaries, calendar events, profile), windows, dedupe, backfill, upsert/merge, stale-event cleanup, PR detection, `sync_status` | Rust | `rust/app/src/garmin/` |
| Which detail endpoints to call, in which order, with which sleeps; which errors are swallowed | Rust | Same order and arguments as `garmin_sync.py` (proved by the call log, section 6). |
| 429 cooldown (30 min doubling to 4 h), re-auth flagging, canary state + alarms | Rust (process state, like Python's module globals) | |
| Structured-workout building (`workout_translator`) | Rust (`routes/plan/translate.rs`, race pacing translator added here) | The sidecar only uploads the finished JSON. |
| Scheduler (APScheduler jobs, startup backfill) | NOT this port | Exposes `garmin::sync::*` functions for it. |

The sidecar can NOT reuse the original's Python process: the original is the whole FastAPI app (scheduler,
SQLAlchemy, AI clients) and disappears at `app lift`. The sidecar is a separate stdlib-only process
(`rust/sidecar/garmin_sidecar.py`, `http.server`, no FastAPI/pydantic/SQLAlchemy; it imports `garminconnect` and
nothing from `app/`). During the transition both processes may hold a `Garmin` client for the same user and
share the token dir `{garmin_token_dir}/{user_id}/garmin_tokens.json`; that is already how Python's own threads
behave (the library re-dumps refreshed tokens to the path it loaded them from).

Supervision (`garmin/sidecar.rs`, modelled on `original.rs`): the front door starts the sidecar lazily on first
use (so `replay.sh`, which never touches Garmin, does not pay for a Python process), on a free loopback port,
`RC_SIDECAR_PYTHON`/`RC_VENV` for the interpreter; respawns it when it died (state is lost: clients rebuild on
the next `POST /v1/client`, a pending MFA login must be restarted by the user, which Python also needs after a
restart); kills it at shutdown. `GARMIN_SIDECAR_URL=http://host:port` uses an external sidecar instead
(docker-compose sidecar service, ADR-009) and never spawns. Optional shared secret `GARMIN_SIDECAR_SECRET`
(header `X-Sidecar-Secret`), loopback-only bind.

## 2. Inventory: every Garmin call the app makes (all in `app/garmin_sync.py` unless noted)

| garminconnect call | Call site | Arguments | Result keys the app reads |
| --- | --- | --- | --- |
| `Garmin(email, password)`, `.login(token_dir)` | `_build_client` :68 (after `os.makedirs`) | token dir `{root}/{uid}`; uid 0 = flat `{root}` (no User row) | none |
| `.get_full_name()` | `_get_client_for` :83 (liveness probe; LOCAL, cached from login, never raises in practice), `_build_client` :73, `_fetch_garmin_profile_fields` :896 | - | str or None |
| `Garmin(email, password, return_on_mfa=True)`, `.login()` | `connect_garmin_start` :163 (no tokenstore, forces credential login) | - | `("needs_mfa", None)` or `(None, None)` |
| `.resume_login(None, code)` | `connect_garmin_mfa` :186 | one-time code | - |
| `.client.dump(token_dir)` | `_finalize_connect` :198 | per-user dir | writes `garmin_tokens.json` |
| `get_activities(start, limit)` | `sync_activities` :643 `(0, 20)`; `backfill_activities` :994 `(page*100, 100)` | | list; per item `activityId, activityType.typeKey, activityName, startTimeLocal, duration, distance, averageHR, maxHR, calories, elevationGain, elevationLoss, averageRunningCadenceInStepsPerMinute, avgStrideLength, aerobicTrainingEffect, anaerobicTrainingEffect, vO2MaxValue, avgPower, hasPolyline` (+ whole item stored as `raw_json`) |
| `get_activity(id)` | `_fetch_activity_details` :502 | int id | `avgGroundContactTime, avgVerticalOscillation, avgVerticalRatio, normPower, trainingStressScore, intensityFactor, avgRespirationRate, maxRespirationRate, averageSpeed, maxSpeed, minHR, maxElevation, minElevation, maxRunningCadenceInStepsPerMinute, powerZoneSummaries` |
| `get_activity_splits / get_activity_hr_in_timezones / get_activity_weather / get_activity_split_summaries / get_activity_typed_splits (id)` | :507-529, each in its own try/except | int id | stored verbatim; typed splits also `splitType, totalElapsedDuration` |
| `get_activity_details(id, maxchart=10000, maxpoly=10000)` | `_store_activity` :588; `routers/activities.py:106` (on-demand GPS backfill, bootstrap client) | | `metricDescriptors, activityDetailMetrics` (stream math in Rust already: `routes/activities/streams.rs`) |
| `get_stats(date)` AND `get_user_summary(date)` | `sync_daily_summary` :772/:774 | `"YYYY-MM-DD"` | stats: `totalSteps totalKilocalories activeKilocalories restingHeartRate maxHeartRate averageStressLevel bodyBatteryHighestValue bodyBatteryLowestValue moderateIntensityMinutes vigorousIntensityMinutes floorsAscended`. Both hit the SAME endpoint (`get_stats` = `get_user_summary`), so a daily sync makes two identical HTTP requests; the port must too (call log). |
| `get_heart_rates / get_sleep_data / get_all_day_stress / get_hrv_data (date)` | :780-794, each swallowed | | sleep: `dailySleepDTO.sleepTimeSeconds`, `.sleepScores.overall.value`; hrv: `hrvSummary.lastNightAvg/weeklyAvg/status/baseline.balancedLow/balancedUpper`; others stored in `raw_json` |
| `get_body_composition(start, end)` | `_fetch_latest_garmin_weight` :879 (last 30 days, ISO dates) | | `dateWeightList[].weight` (grams) |
| `get_user_profile()` | :904 | | `userData.birthDate, userData.weight` |
| `connectapi("/calendar-service/year/{y}/month/{m-1}")` | `sync_calendar` :1388 (6 months, month 0-indexed) | | `calendarItems[]` (see `_parse_calendar_response`) |
| `connectapi("/workout-service/workout/{id}")` | :1278 | | whole dict stored |
| `connectapi("/calendar-service/event/{uuid}/shareable")` | :1297 | | `eventCustomization.*`, goal-time fields |
| `upload_workout(payload)`, `schedule_workout(id, "YYYY-MM-DD")` | `push_workout_to_garmin` :1607/:1627, `push_race_pacing_to_garmin` :1668/:1687 | translator JSON | `workoutId` |

Not called (dead code): `_garth_post` :1538. Python-side only, not Garmin: `crypto.*`, `records.*`, `streams.*`,
`notifications.notify`, `workout_translator.*`.

Callers of the above: `routers/settings.py` (credentials x4, health-detail), `routers/daily.py` (`POST /sync/{type}`
threads), `routers/plan.py` + `routers/races.py` (push), `routers/activities.py` (on-demand GPS), `main.py`
(`run_activity_sync_for_user`, `run_daily_sync_for_user`, scheduled jobs, `_authenticate_or_flag`, cooldown,
`_run_backfill`, `seed_bootstrap_user`).

## 3. The sidecar contract (`rust/sidecar/garmin_sidecar.py`)

Loopback HTTP/1.1, JSON bodies. Outcome of a Garmin operation is always HTTP 200 with `ok` true/false;
non-200 means a sidecar-level problem (400 malformed request / unknown method, 401 bad secret, 404 unknown
route, 500 sidecar bug), which Rust treats like a transport failure (a generic `Exception` to the callers, same as
a flaky network in Python).

```
GET  /healthz                      -> {"ok":true,"lib":"0.3.2","fake":false}
POST /v1/client                    {user_id, email, password, token_dir}
     = get_garmin_client/_get_client_for: reuse the cached client if get_full_name() works, else
       makedirs(token_dir); Garmin(email,password).login(token_dir); cache under user_id (one global lock, like
       _garmin_lock).                                   -> {"ok":true,"result":{"cached":bool,"full_name":str|null}}
POST /v1/call                      {user_id, method, args:[...], kwargs:{...}}
     = getattr(cached_client, method)(*args, **kwargs); `method` must be in the allow-list (section 2 methods:
       get_full_name get_activities get_activity get_activity_splits get_activity_hr_in_timezones
       get_activity_weather get_activity_split_summaries get_activity_typed_splits get_activity_details get_stats
       get_user_summary get_heart_rates get_sleep_data get_all_day_stress get_hrv_data get_body_composition
       get_user_profile connectapi upload_workout schedule_workout).   -> {"ok":true,"result":<raw JSON>}
       No cached client for user_id -> {"ok":false,"error":{"type":"NoClient",...}} (Rust re-issues /v1/client).
POST /v1/connect/start             {user_id, email, password, token_dir}
     = connect_garmin_start + _finalize_connect's token half. Purges MFA sessions older than 300 s, then
       Garmin(email,password,return_on_mfa=True).login(). needs_mfa: stash the client under user_id.
       connected: client.dump(token_dir), drop the cached client for user_id.
                                                        -> {"ok":true,"result":{"status":"connected"|"mfa_required"}}
POST /v1/connect/mfa               {user_id, code, token_dir}
     = connect_garmin_mfa: pop the stash (missing -> ValueError "No pending Garmin MFA login; restart the connect
       flow."; older than 300 s -> ValueError "MFA session expired; restart the connect flow."),
       resume_login(None, code), dump, drop cached client. Returns the email/password the first step stashed
       (Python stores them from the stash: `_finalize_connect(db, user, garmin, email, password)`).
                                    -> {"ok":true,"result":{"status":"connected","email":str,"password":str}}
GET  /v1/connect/pending?user_id=N -> {"ok":true,"result":{"mfa_pending":bool}}   (membership only, no purge, like Python)
POST /v1/client/drop               {user_id} = pop the cached client AND the MFA stash (disconnect_garmin)
```

Error object (inside `{"ok":false,"error":...}`), exactly what Python code branches on:

```
{"type":"GarminConnectTooManyRequestsError","module":"garminconnect.exceptions","message":"<str(exc)>","status":null}
```

`type` is the exception class `__name__` (`GarminConnectTooManyRequestsError`, `GarminConnectAuthenticationError`,
`GarminConnectConnectionError`, `GarminConnectInvalidFileFormatError`, or whatever else escaped: `ValueError`,
`RuntimeError`, `ConnectionError`, `HTTPError`, `FileNotFoundError`, `KeyError`, ...). `message` is `str(exc)`
UNMODIFIED: the HTTP details users see are built from it (`"Garmin login failed: {exc}"`, `"Garmin MFA failed: {exc}"`,
`"Failed to create workout on Garmin: {exc}"`, `"Garmin error: {exc}"`). The sidecar never maps, retries, sleeps,
swallows or "fixes" anything (so the library's own 429/401 quirks, section 7, stay visible to Rust and the port keeps
the original's behaviour). Results are `json`-serialisable library return values passed through (`NaN`/`Infinity`
are emitted as Python's `json` does and Rust's parser tolerates them like `json.loads`).

Token layout on disk (written/read only by the library inside the sidecar, plus Rust's startup migration):
`{garmin_token_dir}/{user_id}/garmin_tokens.json` = `{"di_token","di_refresh_token","di_client_id"}`; uid 0 (no User row
yet) uses the flat `{garmin_token_dir}/`; legacy names `oauth1_token.json oauth2_token.json garmin_tokens.json`
are moved into the per-user dir once (`_migrate_flat_token_dir`, ported to Rust, plain file moves). `disconnect`
= `POST /v1/client/drop` then Rust removes the directory (`shutil.rmtree(..., ignore_errors=True)`).

## 4. Rust side (`rust/app/src/garmin/`)

| Module | Contents | Python source |
| --- | --- | --- |
| `sidecar.rs` | supervisor + typed client: `GarminError {TooManyRequests, Authentication, Connection, Other{type,message}, Sidecar(String)}` mapped from the error `type`; `ensure_client`, `call`, `connect_start/mfa`, `drop_client`, `mfa_pending` | - |
| `canary.rs` | `check_payload_fields`, `get_canary_status` (process-wide `Mutex<BTreeMap<..>>` in first-insert order), the contracts | :343-428 |
| `cooldown.rs` | `_start/_in/_clear_garmin_cooldown` (monotonic clock, 30 min x 2^step capped 4 h) | main.py:123-160 |
| `account.rs` | credentials (`_user_credentials`, env fallback), `connection_status`, `connect_start/mfa`, `disconnect`, `mark_needs_reauth`, `authenticate_or_flag`, `seed_bootstrap_user`, token dir helpers | :43-336, main.py:163 |
| `parse.rs` | `extract_activity_fields`, `parse_garmin_ts`, `parse_calendar_date`, `parse_calendar_response`, `race_distance_label`, race priority, goal-time extraction, `_merge_calendar_event`, HRV baseline, Python-style `json.dumps` of the raw payloads (`", "`/`": "` separators, ASCII escapes, `default=str`) | :431-495, 698-756, 1094-1363 |
| `sync.rs` | `sync_activities`, `sync_daily_summary`, `sync_athlete_profile`, `sync_calendar`, `backfill_activities`, `backfill_daily_summaries`, `fetch_activity_details`, `store_activity` (+ `detect_new_records_for_activity`, `rebuild_personal_records` reuse), the `run_*_for_user` wrappers | :498-1000, 1366-1531, main.py:246-345 |
| `push.rs` | `push_workout_to_garmin`, `push_race_pacing_to_garmin` (+ `translate_race_pacing`) | :1563-1702 |
| `routes/garmin.rs` | `GET/POST/DELETE /garmin-credentials*`, `GET /health-detail`, `POST .../push-to-garmin`, `POST /races/{id}/pacing/push`, `POST /sync/{type}` | settings.py, plan.py, races.py, daily.py |

Public entry points for the scheduler port (all `async`, take `&AppState`/pool + settings): `sync_activities(user)`,
`sync_daily_summary(date, user)`, `sync_athlete_profile(user)`, `sync_calendar(user)`, `backfill_*`,
`run_activity_sync_for_user`, `run_daily_sync_for_user`, `authenticate_or_flag`, `cooldown::{start,in_cooldown,clear}`,
`iter_garmin_users`. `GarminError::TooManyRequests` plays the role of `GarminConnectTooManyRequestsError` exactly
(propagated where Python re-raises, swallowed where it does not).

Behaviour that must be reproduced, not "improved": the swallow/raise structure of every `try/except`; the sleeps
(0.3 s per new activity and per calendar month/detail, 0.5 s in backfills); `get_stats` + `get_user_summary` both
called; `sync_activities` swallows non-429 failures and still returns the activities stored so far (and does NOT
set `last_activity_sync` when the list call itself failed); calendar sync's partial-month semantics and
"a None never replaces a stored value"; notifications are Web Push (ADR-013: `push.rs`, a no-op without VAPID keys; the
sync routes no longer delegate to the original when `VAPID_PUBLIC_KEY`/`VAPID_PRIVATE_KEY` are configured).

## 5. The fake Garmin (`rust/tools/garmin_fake/`)

Goal: the original (in-process `garminconnect`) and Rust+sidecar see identical Garmin answers, and everything each
side asked is logged for comparison. The fake sits at the HTTP layer UNDER the real library, not at the `Garmin`
class: `fake_garmin.install()` replaces `garminconnect.client.Client` by `FakeClient`, a subclass of the real
`Client` that keeps `dump/load/loads/_run_request` (real token files, real `API Error {status} - {message}`
exception texts, real 204 handling) and replaces only the network edges: `_fresh_api_session()` (returns a session
whose `request()` serves the scenario) and `login/resume_login/_refresh_session/_token_expires_soon`. So the real
`Garmin` methods run for real (URL building, date validation, `get_user_summary`'s "No data received from server",
the `connectapi` wrapper that turns status codes into exception classes), and fixtures are keyed the way Garmin
answers: by method + path + query.

* Scenario file (JSON, `RC_FAKE_GARMIN=path`): `{"accounts": {email: {password, mfa_code, login_error, full_name}},
  "routes": [{"method","path"|"path_re","params":{...},"times":n,"respond":{"status","json"|"$file","vary":{...}}}|
  {"sequence":[...]}]}`; first matching rule wins; a rule with `times` is consumed; `sequence` answers successive
  matching calls in turn; no rule -> 404 `{"message":"Not Found"}` (what Garmin returns for an activity without
  weather, etc.). `vary` perturbs numeric fields deterministically from a seed taken from the request (the date), so
  daily stats are realistic but different per day.
* Log (`RC_FAKE_GARMIN_LOG`, JSONL): one line per login attempt / token load / token dump / HTTP request
  (`method`, `path`, `params`, `json` body for POST) in call order, token paths relativised to `$TOKENS`.
* Fixtures are generated by `gen_scenarios.py` from repo data: stored `laps_json/splits_json/hr_zones_json/
  weather_json/typed_splits_json/power_zones_json` of `perf/perf.db` activities become the detail payloads of new
  activity ids, `tests/fixtures/garmin_*.json` give the daily/sleep/HRV/calendar/workout shapes; error scenarios
  (429, 401, empty day, partial fields, strings where numbers belong, `null` payloads) are written explicitly.
* Original: `rust/tools/run_original.py` calls `fake_garmin.install()` when `RC_FAKE_GARMIN` is set (before
  `app.main` imports `garminconnect.Garmin`), and mounts test-only routes `/__rc/garmin/*` (env-gated) that call
  the sync functions with explicit dates so they can be compared without the scheduler. App code is untouched.
* Sidecar: `garmin_sidecar.py` calls the same `install()` when `RC_FAKE_GARMIN` is set.

## 6. Proof (`rust/tools/compare_garmin.py`)

Per scenario it creates two seed DB copies, a user with a Fernet-encrypted password (throwaway key), starts the
original (fake Garmin in-process) and the Rust build (fake Garmin in the sidecar), runs a requests file against
both (same format as `compare_routes.py`, plus `SLEEP`), and diffs (1) HTTP answers (status, content type, body,
`--mask-now` for clock-derived values), (2) DB tables table by table after the run (rows sorted by id, timestamps
within an hour of the pin masked, Fernet ciphertext compared by decrypting), (3) the fake's call logs (identical
sequence of login events and HTTP requests incl. query params and bodies), (4) the token directory listing.
Scenarios x clock pins (`RC_FAKE_NOW`).

## 7. Findings (library and app facts that change the port)

1. **Garmin data-call 429s are NOT `GarminConnectTooManyRequestsError` with garminconnect 0.3.2.** `Client._run_request`
   raises `GarminConnectConnectionError("API Error 429 - ...")` without a `.response`, and `Garmin.connectapi`
   decides the class from `.response.status_code`, which is therefore always `None`: the user sees
   `GarminConnectConnectionError("HTTP error: API Error 429 - ...")`. `TooManyRequestsError` only comes out of the
   LOGIN path (`"429" in error_str`) and out of unit-test mocks. Consequence in the original: the 429 cooldown and the
   calendar "stop on 429" branch never fire for real data-call 429s (they are swallowed as ordinary failures and
   the sync keeps hammering). The port reproduces this exactly (same class strings), the fake has scenarios for BOTH
   shapes (the class the app expects, and the shape the library really produces). Owner decision needed whether
   Rust should additionally treat "API Error 429" text as rate limiting; not done here (behaviour-preserving port).
2. `get_full_name()` is a local attribute read: `_get_client_for`'s "liveness probe" never talks to Garmin, so a dead
   session is only noticed by the first real call. Reproduced as-is (`/v1/call get_full_name`).
3. Research note corrections: (a) the bundled "daily"/"bundle" endpoints it proposes would move the per-call
   try/except semantics into Python: rejected, the sidecar is a method-call RPC; (b) `get_stats` and `get_user_summary`
   are two identical requests, not one; (c) `garth` does not exist in 0.3.2 (`.client` is the native `Client`).
4. `GET /garmin-credentials/status` has no PUT; the connect flow is `POST /garmin-credentials` (+ `/mfa`), `DELETE`.
5. `sync_daily_summary` called from `backfill_daily_summaries` uses the BOOTSTRAP client (`get_garmin_client()`
   without a user) while it scopes DB rows to uid; reproduced.

## 8. Known approximations / transition rules

* Canary state and cooldown state are per process. Since ADR-013 the Rust scheduler runs the syncs, so one process holds them
  (and since the lift, ADR-016, the Rust process is the only one: the old `RC_ORIGINAL_SCHEDULER=1` split, where the original's
  syncs were invisible to the Rust `health-detail`, no longer exists).
* Launch (ADR-016): the process starts the sidecar lazily on the first Garmin call with `RC_SIDECAR_PYTHON` (else the venv of
  `RC_VENV`, else `python3`; `python` on Windows) and `GARMIN_SIDECAR_SCRIPT` (else `<cwd>/rust/sidecar/garmin_sidecar.py`, else
  `/app/sidecar/garmin_sidecar.py`), on a free loopback port, with `GARMIN_SIDECAR_SECRET` if set. A sidecar that died is started
  again by the next call (its in-memory clients are gone; callers re-ensure them); shutdown kills it. `GARMIN_SIDECAR_URL` uses an
  externally run one instead (nothing is started or stopped).
* `notifications.notify` is `push.rs` (ADR-013); the scheduler is `scheduler.rs` / `scheduler/jobs.rs`.
* `POST /sync/{type}` replies `{"status":"accepted"}` immediately and runs the sync on a spawned task, like Python's
  daemon thread. The route proof therefore uses `SLEEP` before the state checks.

## 9. Status (what is built, proof results, what remains)

Built: sidecar (`rust/sidecar/garmin_sidecar.py`), fake Garmin (`rust/tools/garmin_fake/`, 12 scenarios), Rust port in
`rust/app/src/garmin/` (account, canary, cooldown, parse, push, pyval, sidecar, sync, tail, translator) and
`routes/garmin.rs`: `GET /garmin-credentials/status`, `POST /garmin-credentials`, `POST /garmin-credentials/mfa`,
`DELETE /garmin-credentials`, `GET /health-detail`, `POST /training-plan/days/{id}/push-to-garmin`,
`POST /races/{id}/pacing/push`, `POST /sync/{activities,daily,calendar}` (spawned task), plus the callable
`sync_activities`, `sync_daily_summary`, `sync_athlete_profile`, `sync_calendar`, `backfill_*`,
`run_activity_sync_for_user`, `run_daily_sync_for_user` (with the morning tail: plan-adaptation, race-week reminder,
briefing job, canary alarm), `authenticate_or_flag`, `seed_bootstrap_user`, cooldown. Test-only `POST /__rc/garmin/call`
(`RC_GARMIN_TEST_HOOKS=1`, twin of `original_hooks.py`).

Proof: `rust/tools/compare_garmin_all.sh` (16 runs: hooks x 4 clock pins, errors/empty/drift/weird, errors at a second
pin, login failures x3, push failures x4, routes x 2 pins) plus `requests/garmin_backfill.txt`: 0 differences in HTTP
answers, DB tables, fake-Garmin call logs (same order and arguments) and token dirs. Noise masked on purpose
(compare_garmin.py): the `threshold_estimate` cache and the execution fields of `ai_jobs` (the original's job worker
runs queued jobs, Rust only enqueues them), and clock-derived timestamps (`--mask-now`).

Remains / not covered:
* (done) `GET /activities/{id}` on-demand GPS re-fetch (`routers/activities.py:98`, bootstrap client) is
  `routes/activities/detail.rs::refetch_route`; proof `requests/garmin_gps.txt` x scenarios `gps`, `auth_fail`,
  `login_conn`, `--no-user` (in `compare_garmin_all.sh`).
* Scheduler/startup wiring (`seed_bootstrap_user`, scheduled loops, `_run_backfill`) is `scheduler/jobs.rs` (ADR-013, proof `compare_scheduler.py`).
* Web Push: ported (ADR-013); `account::notify` carries title, body and url, and an exception from it propagates like the original.
* (done in the lift, ADR-016) Request bodies that are not plainly valid and non-integer path ids used to be delegated to the
  original; `push-to-garmin` and `pacing/push` now answer pydantic's 422 themselves (path and body errors together, path first).
* Python's `time.sleep` pacing is reproduced with real sleeps, so `/sync/*` takes as long as the original.
* No real Garmin account was contacted; a real-login smoke test of the sidecar needs the owner's account.
* `cargo test`: `tests/context.rs` needs `RC_TEST_DB` and a venv at `.venv2/bin` (environment, not touched here).
