# APScheduler 3.10.4 → Rust Scheduling Research (`tokio-cron-scheduler` & `tokio::time`)

## Primary Sources Consulted

- Application source:
  - `app/main.py` (lines 1–823)
  - `app/config.py` (lines 1–66)
  - `app/coach/jobs.py` (lines 1–273)
  - `app/routers/daily.py` (lines 474–544)
  - `requirements.txt` (line 10: `apscheduler==3.10.4`)
- Installed APScheduler 3.10.4 package source (`.venv/Lib/site-packages/apscheduler`):
  - `.venv/Lib/site-packages/apscheduler-3.10.4.dist-info/METADATA` (lines 1–26)
  - `.venv/Lib/site-packages/apscheduler/schedulers/base.py` (lines 1–1037)
  - `.venv/Lib/site-packages/apscheduler/schedulers/background.py` (lines 1–43)
  - `.venv/Lib/site-packages/apscheduler/schedulers/blocking.py` (lines 1–35)
  - `.venv/Lib/site-packages/apscheduler/triggers/base.py` (lines 1–37)
  - `.venv/Lib/site-packages/apscheduler/triggers/interval.py` (lines 1–108)
  - `.venv/Lib/site-packages/apscheduler/triggers/cron/__init__.py` (lines 1–239)
  - `.venv/Lib/site-packages/apscheduler/triggers/cron/fields.py` (lines 1–111)
  - `.venv/Lib/site-packages/apscheduler/triggers/cron/expressions.py` (lines 1–251)
  - `.venv/Lib/site-packages/apscheduler/executors/base.py` (lines 1–146)
  - `.venv/Lib/site-packages/apscheduler/executors/pool.py` (lines 1–71)
  - `.venv/Lib/site-packages/apscheduler/job.py` (lines 1–302)
  - `.venv/Lib/site-packages/apscheduler/jobstores/memory.py` (lines 1–108)
  - `.venv/Lib/site-packages/apscheduler/events.py` (lines 1–94)
  - `.venv/Lib/site-packages/apscheduler/util.py` (lines 1–411)
- Installed `pytz` 2024.2 source:
  - `.venv/Lib/site-packages/pytz/tzinfo.py` (lines 196–398)
- Rust documentation (`docs.rs`):
  - `tokio-cron-scheduler`: <https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/>, <https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/struct.JobScheduler.html>, <https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/type.Job.html>, <https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/job/index.html>
  - `tokio::time`: <https://docs.rs/tokio/latest/tokio/time/struct.Interval.html>, <https://docs.rs/tokio/latest/tokio/time/enum.MissedTickBehavior.html>
  - `chrono-tz`: <https://docs.rs/chrono-tz/latest/chrono_tz/enum.Tz.html>
  - `croner` / `cron` day-of-week syntax: <https://docs.rs/croner/latest/croner/>, <https://docs.rs/cron/latest/cron/>

---

## 1. Scheduler Architecture, Defaults, Startup & Shutdown in `app/main.py`

### 1.1 Module-Level Instances (`app/main.py:32-40`)

1. **APScheduler instance**: `scheduler = BackgroundScheduler()` is instantiated at import time with **zero arguments** (`app/main.py:32`).
2. **Dedicated AI worker pool**: `_job_executor = concurrent.futures.ThreadPoolExecutor(max_workers=_JOB_POOL_SIZE, thread_name_prefix="ai-job-worker")` with `_JOB_POOL_SIZE = 5` (`app/main.py:37-40`). This pool is **separate** from APScheduler's own executor pool; `_worker_run_pending_jobs` (`app/main.py:609-646`) runs on APScheduler's pool and fans out claimed `AIJob` rows onto `_job_executor`.

### 1.2 Effective Scheduler Configuration & APScheduler Source Defaults

Because `BackgroundScheduler()` is called with no `gconfig` or keyword options (`app/main.py:32`), every scheduler-level setting falls back to APScheduler 3.10.4's internal defaults:

| Setting | App Value | Effective Default | Source Citation |
| --- | --- | --- | --- |
| Scheduler class | `BackgroundScheduler` | Subclasses `BlockingScheduler` → `BaseScheduler`; runs `_main_loop` on a dedicated Python thread named `'APScheduler'` | `app/main.py:32`; `.venv/Lib/site-packages/apscheduler/schedulers/background.py:10,36`; `.venv/Lib/site-packages/apscheduler/schedulers/blocking.py:10,27-33` |
| `daemon` | *(unset)* | `True` (`_thread.daemon = True`) | `.venv/Lib/site-packages/apscheduler/schedulers/background.py:28,37` |
| `scheduler.timezone` | *(unset)* | `tzlocal.get_localzone()` (host OS local timezone, **not** `settings.timezone`) | `.venv/Lib/site-packages/apscheduler/schedulers/base.py:10,711` |
| `jobstore_retry_interval` | *(unset)* | `10.0` seconds | `.venv/Lib/site-packages/apscheduler/schedulers/base.py:712` |
| `job_defaults['misfire_grace_time']` | *(unset)* | `1` second (positive `int`; `None` would mean unlimited, but default is `1`) | `.venv/Lib/site-packages/apscheduler/schedulers/base.py:717` |
| `job_defaults['coalesce']` | *(unset)* | `True` | `.venv/Lib/site-packages/apscheduler/schedulers/base.py:718` |
| `job_defaults['max_instances']` | *(unset)* | `1` | `.venv/Lib/site-packages/apscheduler/schedulers/base.py:719` |
| Default executor (`'default'`) | *(unset)* | `apscheduler.executors.pool.ThreadPoolExecutor(max_workers=10)` wrapping `concurrent.futures.ThreadPoolExecutor(10)` | `.venv/Lib/site-packages/apscheduler/schedulers/base.py:159-160,770-772`; `.venv/Lib/site-packages/apscheduler/executors/pool.py:50-54` |
| Default jobstore (`'default'`) | *(unset)* | `MemoryJobStore()` (in-RAM sorted list + dict; zero persistence across restarts) | `.venv/Lib/site-packages/apscheduler/schedulers/base.py:168-169,774-776`; `.venv/Lib/site-packages/apscheduler/jobstores/memory.py:7-19` |
| Event listener | `_trim_after_job` | Mask `EVENT_JOB_EXECUTED \| EVENT_JOB_ERROR` (`2**12 \| 2**13`), calls `ctypes.CDLL("libc.so.6").malloc_trim(0)` (no-op on non-glibc) | `app/main.py:79-98,759`; `.venv/Lib/site-packages/apscheduler/events.py:21-22` |

### 1.3 Startup Sequence in `lifespan()` (`app/main.py:671-774`)

Before yielding to FastAPI to serve requests, `lifespan()` runs synchronously in order:

1. **`_check_security_config()`** (`app/main.py:674`, defined `45-74`): raises `RuntimeError` if `not settings.auth_enabled` (`False` default, `app/config.py:43`) and `settings.bind_host not in {"127.0.0.1", "::1", "localhost"}` (`app/main.py:42,56`) unless `settings.allow_insecure_bind` is `True` (`app/main.py:69`).
2. **`init_db()`** (`app/main.py:675`): runs Alembic `upgrade head` (stamping `head` on pre-Alembic DBs) and seeds `metric_zones` and `zone_configs` (`app/database.py:156-174`).
3. **Token root directory**: `os.makedirs(settings.garmin_token_dir, exist_ok=True)` (`app/main.py:676`; default `"/data/garmin_tokens"`, `app/config.py:25`).
4. **`seed_bootstrap_user()`** (`app/main.py:679-683`): idempotently seeds User #1 when `settings.garmin_email` is set, optionally Fernet-encrypting `settings.garmin_password`, and moves flat `oauth1_token.json` / `oauth2_token.json` / `garmin_tokens.json` into `{garmin_token_dir}/{user_id}/` (`app/garmin_sync.py:258-311`). Exceptions are logged and swallowed (`app/main.py:682-683`).
5. **`reap_stuck_jobs(older_than_minutes=0)`** (`app/main.py:688-692`): resets **all** `AIJob` rows left in `status == "running"` from a previous process back to `"pending"` (when `attempts < max_attempts`) or `"failed"` (`app/coach/jobs.py:206-239`).
6. **Timezone resolution**: `tz = pytz.timezone(settings.timezone)` (`app/main.py:694`; `settings.timezone` defaults to `"UTC"`, `app/config.py:23`). Uncaught if invalid (`UnknownTimeZoneError` aborts startup).
7. **Tentative job registration**: seven `scheduler.add_job(...)` calls (`app/main.py:697-757`). Because `scheduler.state == STATE_STOPPED` (`0`), `BaseScheduler.add_job` queues all 7 tuples in `self._pending_jobs` without computing `next_run_time` yet (`.venv/Lib/site-packages/apscheduler/schedulers/base.py:96,451-455`).
8. **Listener registration**: `scheduler.add_listener(_trim_after_job, EVENT_JOB_EXECUTED | EVENT_JOB_ERROR)` (`app/main.py:759`).
9. **`scheduler.start()`** (`app/main.py:760`):
   - Instantiates and starts `'default'` `ThreadPoolExecutor(max_workers=10)` and `'default'` `MemoryJobStore()` (`.venv/Lib/site-packages/apscheduler/schedulers/base.py:157-174`).
   - Flushes `_pending_jobs` through `_real_add_job`, applying `_job_defaults` (`misfire_grace_time=1`, `coalesce=True`, `max_instances=1`) and setting `next_run_time = job.trigger.get_next_fire_time(None, datetime.now(self.timezone))` (`.venv/Lib/site-packages/apscheduler/schedulers/base.py:176-178,865-876`).
   - Starts daemon thread `'APScheduler'` running `_main_loop` (`.venv/Lib/site-packages/apscheduler/schedulers/background.py:36-38`).
10. **Conditional historical backfill thread** (`app/main.py:770-772`): if `settings.garmin_email and settings.garmin_password` are both non-empty, starts a raw Python daemon thread `threading.Thread(target=_run_backfill, daemon=True).start()` outside APScheduler. `_run_backfill` (`app/main.py:648-669`) runs `sync_athlete_profile()`, `backfill_activities()`, `backfill_daily_summaries()`, `weekly_review()`, and finally `_trim_memory()`.
11. **Out-of-band manual sync threads** (not startup, but part of concurrency surface): `POST /api/v1/sync/{sync_type}` spawns fire-and-forget `threading.Thread(..., daemon=True).start()` for `"activities"`, `"daily"`, or `"calendar"` (`app/routers/daily.py:476-491`), which can run concurrently with scheduled APScheduler syncs.

### 1.4 Shutdown Sequence (`app/main.py:776-780`)

On FastAPI lifespan exit:
1. `scheduler.shutdown(wait=False)` (`app/main.py:777`): sets `state = STATE_STOPPED`, calls `self._pool.shutdown(wait=False)` on the 10-worker APScheduler pool, clears `MemoryJobStore`, wakes `_event`, and `join()`s only the `'APScheduler'` scheduler-loop thread — **in-flight job threads are not awaited** (`.venv/Lib/site-packages/apscheduler/schedulers/base.py:188-213`; `blocking.py:23-25`; `background.py:40-43`; `executors/pool.py:36-37`).
2. `_job_executor.shutdown(wait=False)` (`app/main.py:778`): does not wait for running AI provider calls on the 5-worker `ai-job-worker` pool. Any interrupted `"running"` `AIJob` row is recovered on next startup by step 5 above (`app/main.py:686-690`).

### 1.5 Two-Tier AI Job Runner (`_worker_run_pending_jobs`, `app/main.py:609-646`)

- Every 30s (`app/main.py:744`), `_worker_run_pending_jobs` claims up to `_JOB_POOL_SIZE` (`5`) rows with `status == "pending"` and `attempts < max_attempts` in a single SQLite transaction, flipping them to `status = "running"`, `started_at = datetime.now(timezone.utc)`, `attempts += 1` (`app/main.py:627`; `app/coach/jobs.py:101-139`).
- Each claimed dict is submitted to `_job_executor` (`max_workers=5`) via `_job_executor.submit(_run_claimed_job, claimed)` (`app/main.py:630-633`).
- The APScheduler job waits up to `_JOB_TIMEOUT_SECONDS = 120` (`app/main.py:634`; `app/coach/jobs.py:66`) via `concurrent.futures.wait(futures, timeout=120)`.
- Any future still in `not_done` after 120s logs a warning and continues running in the background on `_job_executor` (`app/main.py:640-645`), allowing `_worker_run_pending_jobs` to return so APScheduler's `max_instances=1` lock on `ai_job_worker` releases before future polls (`.venv/Lib/site-packages/apscheduler/executors/base.py:78-88`).

---

## 2. Complete Scheduled Jobs Table

All 7 jobs are registered in `app/main.py:697-757`. Columns below include both explicit arguments in `app/main.py` and inherited APScheduler 3.10.4 defaults verified from `.venv/Lib/site-packages/apscheduler`:

| Job ID & Name (`app/main.py`) | Callable | Trigger Type | Interval / Cron Fields (including Trigger Defaults) | Trigger `timezone` | `misfire_grace_time` | `coalesce` | `max_instances` | `jitter` | `replace_existing` | First Fire After `start()` |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `id="activity_sync"`<br>`name="Activity Sync"`<br>(`697-703`) | `_scheduled_activity_sync`<br>(`536-545`) | `IntervalTrigger`<br>(`699`) | `minutes=settings.activity_poll_minutes` (default `5`, `app/config.py:26`); `weeks=0, days=0, hours=0, seconds=0`, `end_date=None` (`interval.py:30-35`) | `tzlocal.get_localzone()` (omitted → host OS tz, `interval.py:46`) | `1` s (default, `base.py:717`) | `True` (default, `base.py:718`) | `1` (default, `base.py:719`) | `None` (default, `interval.py:31`) | `True` (explicit, `702`) | `now + 5m` (`start_date` omitted → `datetime.now(tz) + interval`, `interval.py:48`) |
| `id="calendar_sync"`<br>`name="Calendar Sync"`<br>(`706-712`) | `_scheduled_calendar_sync`<br>(`560-577`) | `IntervalTrigger`<br>(`708`) | `hours=settings.calendar_sync_hours` (default `6`, `app/config.py:29`); `weeks=0, days=0, minutes=0, seconds=0`, `end_date=None` (`interval.py:30-35`) | `tzlocal.get_localzone()` (omitted → host OS tz, `interval.py:46`) | `1` s (default, `base.py:717`) | `True` (default, `base.py:718`) | `1` (default, `base.py:719`) | `None` (default, `interval.py:31`) | `True` (explicit, `711`) | `now + 6h` (`interval.py:48`) |
| `id="daily_sync"`<br>`name="Daily Summary Sync"`<br>(`715-721`) | `_scheduled_daily_sync`<br>(`548-557`) | `CronTrigger`<br>(`717`) | `hour=settings.daily_sync_hour` (default `7`, `app/config.py:30`), `minute=0`; defaults: `year='*'`, `month='*'`, `day='*'`, `week='*'`, `day_of_week='*'`, `second=0`, `start_date=None`, `end_date=None` (`cron/__init__.py:49-84`, `cron/fields.py:21-22`) | `pytz.timezone(settings.timezone)` (explicit `tz`, default `"UTC"`, `main.py:694,717`, `config.py:23`) | `1` s (default, `base.py:717`) | `True` (default, `base.py:718`) | `1` (default, `base.py:719`) | `None` (default, `cron/__init__.py:51`) | `True` (explicit, `720`) | Next `07:00:00` in `tz` (`cron/__init__.py:162-197`) |
| `id="weekly_review"`<br>`name="Weekly Review"`<br>(`724-730`) | `_scheduled_weekly_review`<br>(`580-588`) | `CronTrigger`<br>(`726`) | `day_of_week="sun"` (weekday index `6`, `cron/expressions.py:12,165`), `hour=8`, `minute=0`; defaults: `year='*'`, `month='*'`, `day='*'`, `week='*'`, `second=0` (`cron/__init__.py:69-84`, `cron/fields.py:21-22`) | `pytz.timezone(settings.timezone)` (explicit `tz`, `main.py:694,726`) | `1` s (default, `base.py:717`) | `True` (default, `base.py:718`) | `1` (default, `base.py:719`) | `None` (default, `cron/__init__.py:51`) | `True` (explicit, `729`) | Next Sunday `08:00:00` in `tz` |
| `id="plan_generation"`<br>`name="Training Plan Generation"`<br>(`733-739`) | `_scheduled_plan_generation`<br>(`591-599`) | `CronTrigger`<br>(`735`) | `day_of_week="sun"`, `hour=9`, `minute=0`; defaults: `year='*'`, `month='*'`, `day='*'`, `week='*'`, `second=0` (`cron/__init__.py:69-84`, `cron/fields.py:21-22`) | `pytz.timezone(settings.timezone)` (explicit `tz`, `main.py:694,735`) | `1` s (default, `base.py:717`) | `True` (default, `base.py:718`) | `1` (default, `base.py:719`) | `None` (default, `cron/__init__.py:51`) | `True` (explicit, `738`) | Next Sunday `09:00:00` in `tz` |
| `id="ai_job_worker"`<br>`name="AI Job Worker"`<br>(`742-748`) | `_worker_run_pending_jobs`<br>(`609-646`) | `IntervalTrigger`<br>(`744`) | `seconds=30`; `weeks=0, days=0, hours=0, minutes=0`, `end_date=None` (`interval.py:30-35`) | `tzlocal.get_localzone()` (omitted → host OS tz, `interval.py:46`) | `1` s (default, `base.py:717`) | `True` (default, `base.py:718`) | `1` (default, `base.py:719`) | `None` (default, `interval.py:31`) | `True` (explicit, `747`) | `now + 30s` (`interval.py:48`) |
| `id="ai_job_reaper"`<br>`name="AI Job Reaper"`<br>(`751-757`) | `_reap_stuck_jobs`<br>(`602-606`, `STUCK_JOB_MINUTES=30` at `coach/jobs.py:71`) | `IntervalTrigger`<br>(`753`) | `minutes=10`; `weeks=0, days=0, hours=0, seconds=0`, `end_date=None` (`interval.py:30-35`) | `tzlocal.get_localzone()` (omitted → host OS tz, `interval.py:46`) | `1` s (default, `base.py:717`) | `True` (default, `base.py:718`) | `1` (default, `base.py:719`) | `None` (default, `interval.py:31`) | `True` (explicit, `756`) | `now + 10m` (`interval.py:48`) |

---

## 3. Mapping Each Job to Rust (`tokio::time` vs `tokio-cron-scheduler`)

### 3.1 Recommended Mapping Table

| Job ID | Recommended Rust Primitive | Exact Rust Configuration | Why This Primitive |
| --- | --- | --- | --- |
| `activity_sync` | Plain Tokio task + `tokio::time::interval_at` | `let p = Duration::from_secs(cfg.activity_poll_minutes * 60);`<br>`let mut iv = tokio::time::interval_at(Instant::now() + p, p);`<br>`iv.set_missed_tick_behavior(MissedTickBehavior::Skip);` | Fixed monotonic cadence (no wall-clock/timezone dependency); awaiting `sync_activities().await` inline naturally enforces `max_instances = 1` without locks (<https://docs.rs/tokio/latest/tokio/time/struct.Interval.html>, <https://docs.rs/tokio/latest/tokio/time/enum.MissedTickBehavior.html>). |
| `calendar_sync` | Plain Tokio task + `tokio::time::interval_at` | `let p = Duration::from_secs(cfg.calendar_sync_hours * 3600);`<br>`let mut iv = tokio::time::interval_at(Instant::now() + p, p);`<br>`iv.set_missed_tick_behavior(MissedTickBehavior::Skip);` | Fixed 6h monotonic period; inline `.await` prevents overlap and `interval_at(now + p, p)` avoids firing at `t = 0` alongside startup backfill (<https://docs.rs/tokio/latest/tokio/time/struct.Interval.html>). |
| `ai_job_worker` | Plain Tokio task + `tokio::time::interval_at` + `Arc<Semaphore>` (`5` permits) | `let p = Duration::from_secs(30);`<br>`let mut iv = tokio::time::interval_at(Instant::now() + p, p);`<br>`iv.set_missed_tick_behavior(MissedTickBehavior::Skip);` | Replaces `_job_executor` (`max_workers=5`, `app/main.py:37-40`) cleanly: acquire up to `sem.available_permits()` (`<= 5`), claim that many `AIJob` rows, and `tokio::spawn` each with an `OwnedSemaphorePermit` (eliminates unbounded executor queue accumulation when jobs exceed 120s). |
| `ai_job_reaper` | Plain Tokio task + `tokio::time::interval_at` | `let p = Duration::from_secs(600);`<br>`let mut iv = tokio::time::interval_at(Instant::now() + p, p);`<br>`iv.set_missed_tick_behavior(MissedTickBehavior::Skip);` | Simple 10-minute monotonic DB sweep (`reap_stuck_jobs(30)`) after initial synchronous startup `reap_stuck_jobs(0)` (`app/main.py:690,751-757`). |
| `daily_sync` | `tokio_cron_scheduler::JobScheduler` + `Job::new_async_tz` | `let tz: chrono_tz::Tz = cfg.timezone.parse()?;`<br>`let expr = format!("0 0 {} * * *", cfg.daily_sync_hour);`<br>`Job::new_async_tz(expr.as_str(), tz, ...)` + `Arc<AtomicBool>` overlap guard | Wall-clock hour in a regional IANA timezone (`settings.timezone`) must track local DST shifts (`07:00` winter and `07:00` summer) (<https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/type.Job.html>, <https://docs.rs/chrono-tz/latest/chrono_tz/enum.Tz.html>). |
| `weekly_review` | `tokio_cron_scheduler::JobScheduler` + `Job::new_async_tz` | `Job::new_async_tz("0 0 8 * * Sun", tz, ...)` + `Arc<AtomicBool>` overlap guard | Must fire Sundays at `08:00:00` local time in `tz` (<https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/type.Job.html>). Fast DB enqueue (`enqueue_job("weekly_review")`, `app/main.py:586`). |
| `plan_generation` | `tokio_cron_scheduler::JobScheduler` + `Job::new_async_tz` | `Job::new_async_tz("0 0 9 * * Sun", tz, ...)` + `Arc<AtomicBool>` overlap guard | Must fire Sundays at `09:00:00` local time in `tz` (1h after `weekly_review`, `app/main.py:732-739`). Fast DB enqueue (`enqueue_job("generate_plan")`, `app/main.py:597`). |
| Startup `_run_backfill` | `tokio::spawn` (one-shot background task) | Spawned after DB migrations, `seed_bootstrap_user`, `reap_stuck_jobs(0)`, and scheduler start when `!cfg.garmin_email.is_empty() && !cfg.garmin_password.is_empty()` | Matches `threading.Thread(target=_run_backfill, daemon=True)` (`app/main.py:770-772`). |

*(Alternative: `tokio-cron-scheduler` also offers `Job::new_repeated_async(Duration, ...)` (<https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/type.Job.html>), which could host the 4 interval jobs inside `JobScheduler`, but `Job::new_repeated_async` spawns concurrent tasks on overlap rather than enforcing `max_instances = 1`; plain `tokio::time::Interval` tasks are simpler and safer.)*

---

## 4. Semantic Differences: APScheduler 3.10.4 vs `tokio-cron-scheduler` & `tokio::time`

### 4.1 Misfire Handling (`misfire_grace_time=1`)
- **APScheduler**: `_process_jobs` collects all due fire times `<= now` via `job._get_run_times(now)` (`.venv/Lib/site-packages/apscheduler/job.py:123-137`; `schedulers/base.py:984`). Then, **inside the worker thread** in `run_job()`, APScheduler checks `datetime.now(utc) - run_time > timedelta(seconds=job.misfire_grace_time)` (`.venv/Lib/site-packages/apscheduler/executors/base.py:114-121`). With the default `misfire_grace_time = 1` (`schedulers/base.py:717`), if thread-pool contention, GIL stalls, or OS sleep delays execution by **more than 1.0 second**, APScheduler **skips the run entirely**, logs `"Run time of job ... was missed by ..."`, and emits `EVENT_JOB_MISSED`.
- **Rust (`tokio::time::Interval` / `tokio-cron-scheduler`)**: Neither drops an already-dispatched tick because of a 1-second executor delay. `tokio::time::Interval` always executes the next `.tick().await` once the task polls it (<https://docs.rs/tokio/latest/tokio/time/struct.Interval.html>). `tokio-cron-scheduler` spawns the task via `tokio::spawn` when its poll loop observes the due timestamp (<https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/struct.JobScheduler.html>); it has no `misfire_grace_time` parameter.

### 4.2 Coalescing (`coalesce=True`)
- **APScheduler**: If the scheduler wakes late and `job._get_run_times(now)` returns multiple missed fire times `[t1, t2, t3]`, `coalesce=True` slices `run_times = run_times[-1:]` (`schedulers/base.py:985`), running the job at most once using `t3` (which then still has to pass the 1s `misfire_grace_time` check against `t3`!).
- **Rust `tokio::time::Interval`**: **Defaults to `MissedTickBehavior::Burst`** — the exact opposite of `coalesce=True` (<https://docs.rs/tokio/latest/tokio/time/enum.MissedTickBehavior.html>)! Under `Burst`, if an `activity_sync` run takes 12 minutes on a 5-minute interval, the next two `.tick().await` calls return immediately back-to-back. You **must** explicitly set `MissedTickBehavior::Skip` (to stay phase-aligned to multiples of `period`, matching `IntervalTrigger` at `triggers/interval.py:60-62`) or `MissedTickBehavior::Delay` (to wait a full `period` after completion).
- **Rust `tokio-cron-scheduler`**: Computes future `upcoming` instants from current time rather than replaying a backlog of missed cron timestamps across process freezes (<https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/struct.JobScheduler.html>).

### 4.3 Concurrency & `max_instances=1`
- **APScheduler**: `BaseExecutor.submit_job` tracks `self._instances[job.id]` under `_lock` and raises `MaxInstancesReachedError` when `self._instances[job.id] >= job.max_instances` (`1` default) (`.venv/Lib/site-packages/apscheduler/executors/base.py:67-72`). `_process_jobs` catches `MaxInstancesReachedError`, logs a warning, emits `EVENT_JOB_MAX_INSTANCES`, and **still advances `job.next_run_time`** to the next future fire time (`schedulers/base.py:989-1009`).
- **Rust `tokio-cron-scheduler`**: Spawns every due firing in a fresh `tokio::spawn` task — **overlapping executions ARE permitted by default** (`max_instances = unbounded`) (<https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/struct.JobScheduler.html>). Every `Job::new_async_tz` job must wrap its body in an `Arc<AtomicBool>` (`compare_exchange` / `swap`) or `Arc<tokio::sync::Mutex<()>>::try_lock()` guard to match `max_instances=1`.
- **Rust `tokio::time::Interval` loop**: A single task running `loop { iv.tick().await; run().await; }` cannot overlap with itself (`max_instances = 1` by construction), provided `MissedTickBehavior::Skip` (or `Delay`) is configured (<https://docs.rs/tokio/latest/tokio/time/enum.MissedTickBehavior.html>).

### 4.4 Wall-Clock vs Monotonic Intervals & DST Transitions
- **Intervals across DST / NTP jumps**:
  - APScheduler's `IntervalTrigger` uses wall-clock `datetime` arithmetic (`previous_fire_time + self.interval`) normalized via `datetime.fromtimestamp(dt.timestamp(), dt.tzinfo)` (`.venv/Lib/site-packages/apscheduler/triggers/interval.py:55-68`; `util.py:403-404`), and the main loop sleeps using `datetime.now(self.timezone)` (`schedulers/base.py:1032-1033`). Because `pytz` offsets are converted through POSIX timestamps, elapsed interval durations stay invariant across DST transitions, **but** backward/forward NTP system-clock steps stretch or compress wait times (and can trigger `misfire_grace_time` skips).
  - `tokio::time::Interval` uses `tokio::time::Instant` (OS monotonic clock), making it immune to both DST transitions and NTP wall-clock jumps (<https://docs.rs/tokio/latest/tokio/time/struct.Interval.html>).
- **Cron jobs across DST (`daily_sync` at 07:00, Sunday 08:00 / 09:00)**:
  - APScheduler's `CronTrigger._set_field_value` calls `apscheduler.util.localize(datetime(**values), self.timezone)` (`.venv/Lib/site-packages/apscheduler/triggers/cron/__init__.py:160`; `util.py:407-410`), which invokes `pytz`'s `DstTzInfo.localize(dt, is_dst=False)` (`pytz/tzinfo.py:261`).
    - On a **spring-forward gap** (e.g., if `DAILY_SYNC_HOUR=2` in `America/New_York` when `02:00` jumps to `03:00`), `pytz.localize(dt, is_dst=False)` winds back 6h and adds 6h, shifting a non-existent `02:00` to `03:00` EDT (`pytz/tzinfo.py:354-358`).
    - On a **fall-back fold** (e.g., `01:30` occurring twice), `is_dst=False` selects the **second** (standard-time) occurrence (`pytz/tzinfo.py:389-397`), firing once.
  - `tokio-cron-scheduler` (`Job::new_async_tz`) delegates timezone-aware schedule evaluation to `chrono-tz` (`Tz`) and its cron parser (<https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/type.Job.html>). Note: historical issues with DST transition offsets until next re-evaluation have been reported upstream [UNSOURCED: exact behavior of the specific `tokio-cron-scheduler` minor version's internal sleep loop across a live DST transition without inspecting its crate source]. Default hours (`07:00`, `08:00`, `09:00`) avoid 01:00–03:00 DST transition windows in standard IANA zones, though `DAILY_SYNC_HOUR` is user-configurable (`app/config.py:30`).

### 4.5 Timezone Handling (`chrono-tz` vs `pytz`) & Cron Syntax
- **Cron field count**: APScheduler `CronTrigger.from_crontab` uses 5 fields (`min hour dom month dow`, `triggers/cron/__init__.py:87-104`), while `CronTrigger(...)` keyword args include `second=0` (`fields.py:21-22`). `tokio-cron-scheduler` requires **6 fields** (or 7 with year): `sec min hour day_of_month month day_of_week [year]` (<https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/type.Job.html>).
- **Weekday numbering divergence**: In APScheduler, numeric `day_of_week` is **ISO/Python `weekday()` order: `0 = Monday ... 6 = Sunday`** (`.venv/Lib/site-packages/apscheduler/triggers/cron/fields.py:17-20,106-107`; `expressions.py:12`). In standard Vixie cron and Rust's `cron` / `croner` crates, **`0` (or `7`) = Sunday** and `6` = Saturday (<https://docs.rs/croner/latest/croner/>, <https://docs.rs/cron/latest/cron/>)! Always write `"Sun"` / `"SUN"` rather than numeric weekday literals.

### 4.6 Jitter
- **APScheduler**: `IntervalTrigger` and `CronTrigger` accept `jitter: int | None` and add `random.uniform(0, jitter)` seconds in `BaseTrigger._apply_jitter` (`.venv/Lib/site-packages/apscheduler/triggers/base.py:23-37`). None of the 7 jobs in `app/main.py` set `jitter`.
- **Rust**: Neither `tokio::time::Interval` nor `tokio_cron_scheduler::JobBuilder` provides a built-in jitter option (<https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/job/index.html>). If needed later, add `tokio::time::sleep` with a random duration at the start of the task closure.

### 4.7 `replace_existing` & Job Identity
- **APScheduler**: Jobs have caller-supplied string IDs (`id="activity_sync"`, etc.); `replace_existing=True` catches `ConflictingIdError` in `_real_add_job` and calls `store.update_job(job)` (`.venv/Lib/site-packages/apscheduler/schedulers/base.py:880-886`; `jobstores/memory.py:39-64`). Because `app/main.py` uses `MemoryJobStore` (which wipes all jobs in `shutdown()`, `memory.py:79-80`), `replace_existing=True` only prevents `ConflictingIdError` if `lifespan()` is entered multiple times on the same module-global `scheduler` without a clean shutdown (e.g., in-process test harnesses).
- **Rust `tokio-cron-scheduler`**: `JobScheduler::new().await?` creates a fresh per-lifespan scheduler instance; `sched.add(job).await?` returns an auto-generated `Uuid` (`sched.remove(&uuid).await?`), with no string-ID `replace_existing` upsert (<https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/struct.JobScheduler.html>). Instantiating `JobScheduler` inside the server startup function (instead of a global static) eliminates cross-run ID collisions entirely.

### 4.8 Job Store Persistence
- **APScheduler**: Uses ephemeral `MemoryJobStore` (`schedulers/base.py:774-776`); no APScheduler SQLAlchemy jobstore is configured despite `sqlalchemy` being installed. Instead, durable task persistence lives in the app's own SQLite `ai_jobs` table (`AIJob`, `app/models.py:391-413`, `app/coach/jobs.py:35-240`).
- **Rust**: `tokio-cron-scheduler` defaults to in-memory `SimpleMetadataStore` (`MetaDataStorage` trait, <https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/>), which matches `MemoryJobStore` directly. The Rust port must keep the SQLite `ai_jobs` ledger (`pending` → `running` → `done`/`failed` + startup/10-min reaper) as the sole persistent job store.

---

## 5. Semantic Traps for the Rust Port

1. **Immediate first tick on `tokio::time::interval` vs delayed first tick on `IntervalTrigger`**:
   - `IntervalTrigger` defaults `start_date` to `datetime.now(self.timezone) + self.interval` (`.venv/Lib/site-packages/apscheduler/triggers/interval.py:48`), so `activity_sync` waits 5m and `calendar_sync` waits 6h after startup. `tokio::time::interval(period)` fires its first tick **immediately at `t = 0`** (<https://docs.rs/tokio/latest/tokio/time/struct.Interval.html>). If Rust uses `interval(period)` instead of `interval_at(Instant::now() + period, period)`, all 4 interval loops will fire immediately on boot and collide with `_run_backfill` (`app/main.py:770-772`), triggering Garmin HTTP 429 rate limits.
2. **Default `MissedTickBehavior::Burst` in Tokio vs `coalesce=True` in APScheduler**:
   - Leaving `tokio::time::Interval` at its default `Burst` causes rapid-fire catch-up executions whenever a Garmin sync or DB lock exceeds the poll period (<https://docs.rs/tokio/latest/tokio/time/enum.MissedTickBehavior.html>), violating APScheduler's `coalesce=True` (`schedulers/base.py:718,985`). Always configure `MissedTickBehavior::Skip`.
3. **Unbounded overlap in `tokio-cron-scheduler` (`tokio::spawn` per firing)**:
   - Despite `Job` being a type alias for `JobLocked` (<https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/type.Job.html>), `JobLocked` only synchronizes internal metadata access — `tokio-cron-scheduler` still spawns concurrent executions if a previous run of the same job has not finished (<https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/struct.JobScheduler.html>). Guard cron handlers (`daily_sync`, etc.) with `AtomicBool` / `Mutex::try_lock`.
4. **Hidden dual-timezone setup in `app/main.py`**:
   - `BackgroundScheduler()` (`app/main.py:32`) and all four `IntervalTrigger`s (`app/main.py:699,708,744,753`) default to `tzlocal.get_localzone()` (host OS timezone, `schedulers/base.py:711`, `triggers/interval.py:46`), while only the three `CronTrigger`s receive `pytz.timezone(settings.timezone)` (`app/main.py:694,717,726,735`). Using monotonic `tokio::time::Instant` for intervals and `chrono_tz::Tz` (`settings.timezone`) for cron jobs cleanly resolves this split.
5. **Hidden queue buildup in `_worker_run_pending_jobs` after 120s timeout**:
   - In Python (`app/main.py:627-645`), if 5 AI jobs hang for 10 minutes (under `STUCK_JOB_MINUTES = 30`, `app/coach/jobs.py:71`), `_worker_run_pending_jobs` stops waiting after 120s and returns; 30s later the next tick claims **another** 5 jobs and submits them to `_job_executor`, where they sit queued behind the 5 hung threads while already marked `status = "running"` with ticking `started_at` timestamps (`app/coach/jobs.py:123-128`). In Rust, bounding `claim_limit = semaphore.available_permits()` fixes this bug by never claiming DB jobs when all 5 worker permits are occupied.
6. **Manual sync routes bypass `max_instances=1` and Garmin 429 cooldown**:
   - `POST /api/v1/sync/{sync_type}` spawns raw daemon threads (`app/routers/daily.py:483-489`) that neither check `_garmin_in_cooldown(user_id)` (`app/main.py:125-126,539`) nor share APScheduler's `max_instances=1` lock, and `_garmin_cooldown_until` / `_garmin_cooldown_step` (`app/main.py:129-161`) are mutated across threads without a lock. In Rust, wrap per-user cooldown state in `DashMap` or `Mutex<HashMap<i64, CooldownState>>` and consider per-user sync locks so manual + scheduled syncs for the same user cannot double-hit Garmin.
7. **`_trim_after_job` (`malloc_trim(0)`) is a glibc-specific workaround**:
   - `app/main.py:79-98,759` calls `libc.so.6`'s `malloc_trim(0)` after every job (`EVENT_JOB_EXECUTED | EVENT_JOB_ERROR`) to release Python/glibc arena high-water marks after bursty stream JSON parsing. Rust frees deterministic allocations immediately on drop; if targeting Linux gnu with large bursty `serde_json` allocations, prefer `jemalloc` (`tikv-jemallocator`) or `mimalloc` over porting a post-job `ctypes`/`ffi` `malloc_trim` hook.
8. **Weekday index trap (`0 = Mon` vs `0 = Sun`)**:
   - Never translate APScheduler's weekday numbers (`0=Mon .. 6=Sun`, `triggers/cron/fields.py:17-20,107`) into numeric cron strings (`0 0 8 * * 6` in standard cron / `tokio-cron-scheduler` runs on **Saturday**, not Sunday!). Always use `"Sun"` / `"SUN"` (<https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/type.Job.html>).
