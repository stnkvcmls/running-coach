# `pytz` / `zoneinfo` / `datetime` → Rust `chrono` & `chrono-tz` Research

## Primary Sources Consulted

- Application source (all 45 `.py` files under `app/` inspected; every timezone/datetime site cited below):
  - `app/config.py`, `app/utils.py`, `app/main.py`, `app/models.py`, `app/garmin_sync.py`, `app/training_load.py`, `app/season_plan.py`, `app/threshold.py`, `app/intensity.py`, `app/records.py`, `app/coach/jobs.py`, `app/coach/context.py`, `app/coach/plans.py`, `app/coach/chat.py`, `app/routers/_shared.py`, `app/routers/activities.py`, `app/routers/calendar.py`, `app/routers/daily.py`, `app/routers/plan.py`, `app/routers/races.py`, `app/routers/settings.py`, `app/routers/trends.py`
  - `requirements.txt` (line 15: `pytz==2024.2`; note `tzdata` is **not** listed)
- Installed `pytz` 2024.2 & APScheduler 3.10.4 package source:
  - `.venv/Lib/site-packages/pytz/__init__.py` (lines 1–517)
  - `.venv/Lib/site-packages/pytz/tzinfo.py` (lines 1–580)
  - `.venv/Lib/site-packages/pytz/tzfile.py` (lines 1–133)
  - `.venv/Lib/site-packages/pytz/exceptions.py` (lines 1–59)
  - `.venv/Lib/site-packages/pytz-2024.2.dist-info/METADATA` (lines 1–80)
  - `.venv/Lib/site-packages/apscheduler/util.py` (lines 75–156, 403–411)
  - `.venv/Lib/site-packages/apscheduler/triggers/cron/__init__.py` (lines 146–172)
- Rust documentation (`docs.rs`):
  - `chrono`: <https://docs.rs/chrono/latest/chrono/>, <https://docs.rs/chrono/latest/chrono/offset/trait.TimeZone.html>, <https://docs.rs/chrono/latest/chrono/offset/enum.MappedLocalTime.html>, <https://docs.rs/chrono/latest/chrono/struct.DateTime.html>, <https://docs.rs/chrono/latest/chrono/struct.NaiveDateTime.html>, <https://docs.rs/chrono/latest/chrono/struct.Days.html>, <https://docs.rs/chrono/latest/chrono/struct.TimeDelta.html>
  - `chrono-tz`: <https://docs.rs/chrono-tz/latest/chrono_tz/>, <https://docs.rs/chrono-tz/latest/chrono_tz/enum.Tz.html>, <https://docs.rs/chrono-tz/latest/chrono_tz/constant.IANA_TZDB_VERSION.html>
- IANA Time Zone Database documentation:
  - Theory and pragmatics of the `tz` database: <https://data.iana.org/time-zones/theory.html>
  - IANA `tzdb` releases archive: <https://data.iana.org/time-zones/releases/> and <https://www.iana.org/time-zones>

---

## 1. Inventory of Timezone, `pytz`, `ZoneInfo`, and `datetime` Usage Across `app/`

### 1.1 `TIMEZONE` Config, `pytz`, and `ZoneInfo` Usages

**Direct `.localize()` / `.normalize()` calls in `app/`**: **None** (0 occurrences in `app/**/*.py`). However, APScheduler invokes `pytz`'s `.localize(dt)` internally when `app/main.py` passes a `pytz` timezone into `CronTrigger` (`.venv/Lib/site-packages/apscheduler/triggers/cron/__init__.py:160`; `apscheduler/util.py:407-410`).

| Location (`file:line`) | Python Code | Behavior & Edge Cases | Rust (`chrono` / `chrono-tz`) Equivalent |
| --- | --- | --- | --- |
| `app/config.py:23` | `timezone: str = "UTC"` | `Settings` field loaded from `TIMEZONE` env var / `.env` (`app/config.py:63`). | `pub timezone: String` (default `"UTC"`), parsed once at startup into `chrono_tz::Tz` via `tz_str.parse::<chrono_tz::Tz>()` (<https://docs.rs/chrono-tz/latest/chrono_tz/enum.Tz.html>). |
| `app/main.py:18, 694` | `import pytz` / `tz = pytz.timezone(settings.timezone)` | Resolves `settings.timezone` via `pytz` (`pytz/__init__.py:130-190`). Raises `pytz.exceptions.UnknownTimeZoneError` (`KeyError` subclass, `pytz/exceptions.py:15`) if invalid — **uncaught**, aborting startup. | `let tz: chrono_tz::Tz = settings.timezone.parse()?;` (enable `chrono-tz` feature `"case-insensitive"` if preserving `pytz`'s case-insensitive lookup at `pytz/__init__.py:179,201-206`; <https://docs.rs/chrono-tz/latest/chrono_tz/>). |
| `app/main.py:717, 726, 735` | `CronTrigger(..., timezone=tz)` | Schedules `daily_sync` (`hour=daily_sync_hour, minute=0`), `weekly_review` (`sun 08:00`), and `plan_generation` (`sun 09:00`) in `tz`. | `tokio_cron_scheduler::Job::new_async_tz(expr, tz, ...)` (<https://docs.rs/tokio-cron-scheduler/latest/tokio_cron_scheduler/type.Job.html>). |
| `app/main.py:766` | `logger.info(..., settings.timezone)` | Logs configured timezone string on startup. | `tracing::info!(timezone = %tz, ...)` (`Tz` implements `Display`, <https://docs.rs/chrono-tz/latest/chrono_tz/enum.Tz.html>). |
| `app/utils.py:4, 13-25` | `ZoneInfo(tz_name)` with fallback to `pytz.timezone(tz_name)` | `_resolve_timezone(tz_name)` tries stdlib `zoneinfo.ZoneInfo` (`17`); on `(ZoneInfoNotFoundError, KeyError, ValueError)` (`18`, e.g., Windows without `tzdata` package), falls back to `pytz.timezone(tz_name)` (`20-22`); returns `None` if both fail (`23-24`). | Single static source: `tz_name.parse::<chrono_tz::Tz>().ok()` — `chrono-tz` embeds compiled IANA tzdb directly in the binary, eliminating OS/`tzdata` wheel discrepancies (<https://docs.rs/chrono-tz/latest/chrono_tz/>). |
| `app/utils.py:27-39` | `local_today() -> date`: `datetime.now(tz).date()`, fallback `date.today()` | Computes current calendar `date` in `settings.timezone`. Logs a one-time warning (`_warned_invalid_tz`) and falls back to host `date.today()` if `_resolve_timezone` returns `None` (`31-37`). Called at **31 sites** across `app/` (`main.py:318,368,428,459,485`; `garmin_sync.py:763,877,920,1061,1370`; `utils.py:45`; `training_load.py:318,469,481`; `season_plan.py:87,176,293`; `intensity.py:130`; `coach/context.py:324,536,753`; `coach/plans.py:782,894`; `coach/chat.py:69`; `routers/_shared.py:25,29,66`; `routers/calendar.py:29,31,90,164`; `routers/daily.py:59,368`; `routers/plan.py:133,340,351,376`; `routers/races.py:32`; `routers/trends.py:46,61`). | `pub fn local_today(tz: Option<chrono_tz::Tz>) -> NaiveDate { match tz { Some(t) => Utc::now().with_timezone(&t).date_naive(), None => Local::now().date_naive() } }` (<https://docs.rs/chrono/latest/chrono/struct.DateTime.html>). |

### 1.2 Every `datetime.now`, `datetime.utcnow`, `astimezone`, Timestamp Parse & Naive/Aware Comparison

| Location (`file:line`) | Python Expression | Awareness & Purpose | Rust (`chrono`) Equivalent & Notes |
| --- | --- | --- | --- |
| `app/models.py:19-20` (used at `47, 92, 175, 201-202, 210, 237, 264, 305-306, 345, 367, 409-410, 424, 446-447, 475, 501, 523`) | `def _utcnow(): return datetime.now(timezone.utc)` | Aware UTC in Python, **stored into SQLAlchemy `Column(DateTime)` (`timezone=False` default)** — SQLite strips `tzinfo` and reads rows back as **naive UTC** `datetime`! | `Utc::now().naive_utc()` (`NaiveDateTime`) when binding to existing SQLite `DATETIME` columns (`YYYY-MM-DD HH:MM:SS.ffffff`), or `DateTime<Utc>` if standardized (<https://docs.rs/chrono/latest/chrono/struct.DateTime.html>). |
| `app/main.py:210-225` | `cutoff_utc = datetime.now(timezone.utc) - timedelta(hours=48)`<br>`cutoff_naive = cutoff_utc.replace(tzinfo=None)` | Dual aware/naive check against `a.started_at` (`221-225`). **Trap**: `Activity.started_at` is naive **local** wall time (`garmin_sync.py:446`), yet `cutoff_naive` is naive **UTC**! | `Utc::now() - TimeDelta::hours(48)` (or compare against `local_now_naive - TimeDelta::hours(48)` if keeping `started_at` as local `NaiveDateTime`; see §3.4). |
| `app/garmin_sync.py:330, 333, 624, 753, 1493, 1495` | `datetime.now(timezone.utc)` | Sets `SyncStatus.updated_at`, `Activity.synced_at`, `DailySummary.synced_at`, `GarminCalendarEvent.synced_at`. | `Utc::now().naive_utc()` (matching SQLite naive UTC storage). |
| `app/garmin_sync.py:416, 427, 687, 858, 960, 1522` | `datetime.now(timezone.utc).isoformat()` | Persists ISO-8601 UTC string (`"...+00:00"`) into `_canary_status["checked_at"]` and `SyncStatus.value` (`last_*_sync`). | `Utc::now().to_rfc3339()` (note Python `.isoformat()` emits `+00:00` rather than `Z`; use `SecondsFormat::Micros, false` if strict `+00:00` string parity is required, <https://docs.rs/chrono/latest/chrono/struct.DateTime.html>). |
| `app/garmin_sync.py:446, 487-495` | `_parse_garmin_ts(summary.get("startTimeLocal"))` via `datetime.strptime` (`"%Y-%m-%d %H:%M:%S"`, `"%Y-%m-%dT%H:%M:%S.%f"`, `"%Y-%m-%dT%H:%M:%S"`) | Parses Garmin's local timestamp into a **naive local `datetime`** stored in `Activity.started_at`. | `NaiveDateTime::parse_from_str(s, fmt)` trying `"%Y-%m-%d %H:%M:%S"`, `"%Y-%m-%dT%H:%M:%S%.f"`, `"%Y-%m-%dT%H:%M:%S"` (<https://docs.rs/chrono/latest/chrono/struct.NaiveDateTime.html>). |
| `app/garmin_sync.py:1103` | `datetime.fromtimestamp(value / 1000, tz=timezone.utc).date()` | Converts Garmin calendar epoch-ms timestamp into a **UTC** `date` (`_parse_calendar_date`). | `DateTime::<Utc>::from_timestamp_millis(ms).map(|dt| dt.date_naive())` (<https://docs.rs/chrono/latest/chrono/struct.DateTime.html>). |
| `app/routers/settings.py:125, 136-139` | `stuck_cutoff = datetime.now(timezone.utc).replace(tzinfo=None) - timedelta(minutes=STUCK_JOB_MINUTES)`<br>`started_at.astimezone(timezone.utc).replace(tzinfo=None)` | Normalizes `AIJob.started_at` (whether aware or SQLite-loaded naive UTC) to naive UTC before `< stuck_cutoff`. One of only **two** `.astimezone()` calls in `app/`. | `let stuck_cutoff = Utc::now().naive_utc() - TimeDelta::minutes(STUCK_JOB_MINUTES);` (with `AIJob.started_at` typed consistently as `NaiveDateTime` in UTC). |
| `app/coach/jobs.py:88, 123, 170, 200-203, 215-216, 315, 375, 445, 537` | `datetime.now(timezone.utc)` + `_as_utc_naive(dt)` (`dt.astimezone(timezone.utc).replace(tzinfo=None)`) | Marks `AIJob.started_at`/`completed_at` and `Insight.created_at`; `_as_utc_naive` (`200-203`, second `.astimezone()` call in `app/`) normalizes `job.started_at` in `reap_stuck_jobs`. | `Utc::now().naive_utc()`. |
| `app/coach/jobs.py:466` | `cutoff = datetime.now(timezone.utc) - timedelta(days=7)` | Bound in SQLAlchemy query `Activity.started_at >= cutoff` (`473`). **Trap**: aware UTC bound against naive local column! | `local_today(tz).and_hms_opt(0, 0, 0).unwrap() - TimeDelta::days(7)` (or `Utc::now().naive_utc() - TimeDelta::days(7)`). |
| `app/coach/context.py:451, 537, 611` & `app/routers/races.py:31-33` | `datetime.combine(d, datetime.min.time(), tzinfo=timezone.utc)` | Aware UTC midnight bound in SQLite `Activity.started_at >= cutoff` (`context.py:451,614`; `races.py:39`), while `context.py:657-658` in the **same file** uses **naive** `datetime.combine(week_start, datetime.min.time())`! | Use `d.and_hms_opt(0, 0, 0).unwrap()` (`NaiveDateTime`) consistently for `Activity.started_at` range queries (see §3.4). |
| `app/coach/plans.py:609, 741, 927, 1053` & `app/coach/chat.py:249` & `app/season_plan.py:258` | `datetime.now(timezone.utc)` (and `plan.generated_at.date()` at `plans.py:741`) | Sets `TrainingPlan.generated_at`, `SeasonPlan.generated_at`, `Insight.created_at`. Note `plans.py:741` compares `GarminCalendarEvent.date >= plan.generated_at.date()` (UTC date vs local race date!). | `Utc::now().naive_utc()`. |
| `app/training_load.py:157, 172, 178, 208, 391` | `datetime.fromisoformat(row.value)` (`157`); `datetime.now(timezone.utc)` | Reads/writes `training_load_watermark` (`max(Activity.synced_at).isoformat()`). | `NaiveDateTime::parse_from_str` / RFC3339 fallback when reading `SyncStatus.value` written by Python. |
| `app/threshold.py:551, 554, 591, 708, 1098, 1100, 1143` | `now = datetime.utcnow()` (`708, 1143`) vs `datetime.now(timezone.utc)` (`551, 554, 1098, 1100`) | Uses deprecated **naive** `datetime.utcnow()` specifically so `(now - a.started_at).total_seconds()` (`618, 738`) doesn't raise `TypeError` against naive `a.started_at`! | `let now = Utc::now().naive_utc();` (`(now - started_at).num_seconds() as f64 / 86400.0`). |
| `app/records.py:283, 287, 315` & `app/routers/trends.py:214` | `cutoff = datetime.utcnow() - timedelta(days=days)` (`records.py:315`; `trends.py:214`) | Deprecated naive UTC `datetime.utcnow()` for SQLite `PersonalRecord.achieved_at >= cutoff` and `Activity.started_at >= cutoff`. | `Utc::now().naive_utc() - TimeDelta::days(days)` (<https://docs.rs/chrono/latest/chrono/struct.TimeDelta.html>). |
| `app/routers/activities.py:175`, `calendar.py:42-43,99-100`, `daily.py:63-64,90,441-442`, `plan.py:72`, `coach/plans.py:287,530,714,900`, `training_load.py:262-263`, `season_plan.py:148-149`, `intensity.py:131-132` | `datetime.combine(d, datetime.min.time())` | Naive local day boundaries `[00:00:00, next_day 00:00:00)` querying `Activity.started_at`. | `d.and_hms_opt(0, 0, 0).unwrap()` (`NaiveDateTime`, <https://docs.rs/chrono/latest/chrono/struct.NaiveDate.html>). |

---

## 2. Deep-Dive Comparison: `pytz` vs `chrono` + `chrono-tz`

### 2.1 DST Gaps & Folds: `pytz.localize(is_dst=...)` vs `chrono::MappedLocalTime`

- **How `pytz` works (`.venv/Lib/site-packages/pytz/tzinfo.py:261-398`, `pytz/exceptions.py:38-59`)**:
  - `DstTzInfo.localize(self, dt, is_dst=False)` defaults `is_dst` to **`False`** (`tzinfo.py:261`), **not** `None`!
  - **Spring-forward gap (non-existent local time)** (`len(possible_loc_dt) == 0`, `tzinfo.py:341-359`):
    - `is_dst=None`: raises `NonExistentTimeError(dt)` (`InvalidTimeError` subclass, `tzinfo.py:343-344`, `exceptions.py:53-59`).
    - `is_dst=False` (**default!**): computes `self.localize(dt - timedelta(hours=6), is_dst=False) + timedelta(hours=6)` (`tzinfo.py:356-358`), which keeps the **pre-transition standard offset** (meaning when normalized to UTC/DST, `02:30` jumps forward to `03:30` DST).
    - `is_dst=True`: computes `self.localize(dt + timedelta(hours=6), is_dst=True) - timedelta(hours=6)` (`tzinfo.py:349-351`), applying the **post-transition DST offset** (equivalent to `01:30` standard time).
  - **Fall-back fold (ambiguous local time)** (`len(possible_loc_dt) > 1`, `tzinfo.py:360-397`):
    - `is_dst=None`: raises `AmbiguousTimeError(dt)` (`tzinfo.py:365-366`, `exceptions.py:42-50`).
    - `is_dst=True`: selects the **earliest** UTC instant (DST side, `tzinfo.py:370-397`).
    - `is_dst=False` (**default!**): selects the **latest** UTC instant (standard-time side, `tzinfo.py:370-397`).
  - *(Contrast with Python's `zoneinfo.ZoneInfo` used in `app/utils.py:17`: PEP 495 `ZoneInfo` has no `localize()`, never raises on gaps or folds, and resolves folds via `dt.fold` defaulting to `0` = **earliest**/DST — the **opposite** of `pytz.localize`'s default `is_dst=False` = **latest**/STD!)*
- **How `chrono` + `chrono-tz` works (<https://docs.rs/chrono/latest/chrono/offset/enum.MappedLocalTime.html>, <https://docs.rs/chrono/latest/chrono/offset/trait.TimeZone.html>)**:
  - `tz.from_local_datetime(&naive_dt)` (and `naive_dt.and_local_timezone(tz)` / `tz.with_ymd_and_hms(...)`) returns `MappedLocalTime<DateTime<Tz>>` (type alias for `LocalResult<DateTime<Tz>>`), forcing compile-time handling of all three cases:
    - `MappedLocalTime::Single(dt)`: unique valid instant.
    - `MappedLocalTime::Ambiguous(earliest, latest)`: DST fold (`earliest` corresponds to `is_dst=True` / `fold=0`; `latest` corresponds to `is_dst=False` / `fold=1`). Helpers: `.earliest()`, `.latest()`, `.single()`.
    - `MappedLocalTime::None`: DST gap (non-existent wall time). Both `.earliest()` and `.latest()` return `Option::None`, and `.unwrap()` **panics**! To emulate `pytz.localize(dt, is_dst=False)` on a gap without panicking, shift or probe around the gap explicitly rather than calling `.unwrap()`.

### 2.2 The Infamous `datetime(..., tzinfo=pytz_tz)` Constructor Pitfall

- **Why `datetime(2026, 3, 1, tzinfo=pytz.timezone("America/New_York"))` is broken in Python**:
  - In `pytz.tzfile.build_tzinfo` (`.venv/Lib/site-packages/pytz/tzfile.py:75-116`) and `DstTzInfo.__init__` (`pytz/tzinfo.py:182-195`), the root `DstTzInfo` object sets `self._utcoffset, self._dst, self._tzname = self._transition_info[0]` — the **first non-DST entry in the historical IANA `TZif` file**, which for most zones is 19th-century **Local Mean Time (LMT)** rounded to the nearest minute (`utcoffset = int((utcoffset + 30) // 60) * 60` at `tzfile.py:114`, e.g., `-04:56` for `America/New_York` or `+00:09` for `Europe/Paris`)!
  - Python's `datetime(..., tzinfo=tz)` constructor simply attaches `tz` without calling `localize()`, leaving the `datetime` permanently stuck with that 1880s LMT offset (`pytz-2024.2.dist-info/METADATA:68-77`).
  - Note: `datetime.now(tz)` in `app/utils.py:38` is **safe** even when `_resolve_timezone` falls back to `pytz`, because Python's `datetime.now(tz)` calls `tz.fromutc(...)` (`pytz/tzinfo.py:196-204`), which binary-searches `self._utc_transition_times` via `bisect_right` and attaches the correct `_tzinfos[inf]` instance!
- **Why `chrono-tz` is immune**:
  - `DateTime<Tz>` has private fields and can only be constructed via `TimeZone` trait methods (`Utc::now().with_timezone(&tz)`, `tz.from_utc_datetime(...)`, `tz.from_local_datetime(...)`), all of which resolve the exact transition rule for that timestamp (<https://docs.rs/chrono/latest/chrono/offset/trait.TimeZone.html>).

### 2.3 Date & Time Arithmetic Across DST (`normalize()` vs `TimeDelta` vs `Days`)

- **In `pytz` (`pytz/tzinfo.py:206-260`)**:
  - Each localized `datetime` holds a **frozen** single-offset `DstTzInfo` instance from `tz._tzinfos[inf]` (`tzinfo.py:204`). Adding `dt + timedelta(hours=2)` across a DST transition keeps the **old** `_utcoffset`, producing an invalid wall-clock hour until `tz.normalize(dt2)` converts `dt2` to UTC (`dt - offset`) and back through `self.fromutc(dt)` (`tzinfo.py:254-259`).
- **In `chrono` (<https://docs.rs/chrono/latest/chrono/struct.DateTime.html>, <https://docs.rs/chrono/latest/chrono/struct.Days.html>)**:
  - `DateTime<Tz>` stores the **UTC `NaiveDateTime`** internally and recomputes the local `Tz::Offset` automatically on every arithmetic operation — **there is no `normalize()` method because `DateTime<Tz>` can never hold a stale offset**.
  - **Critical distinction between physical vs calendar addition**:
    1. `dt + TimeDelta::days(1)` / `dt.checked_add_signed(TimeDelta::days(1))`: adds **exact 86,400 physical UTC seconds**. Across a 23-hour spring-forward day, `00:00` + `TimeDelta::days(1)` lands at **`01:00`** the next day; across a 25-hour fall-back day, `00:00` + `TimeDelta::days(1)` lands at **`23:00` the same day**!
    2. `dt.checked_add_days(Days::new(1))` / `checked_sub_days(Days::new(1))`: shifts the **calendar date** while keeping the local wall-clock `HH:MM:SS`, returning `None` if the resulting local wall time falls in a DST gap or is ambiguous (`dt + Days::new(1)` **panics** on gap/ambiguity!).
    3. `naive_date + Days::new(1)` / `naive_date - TimeDelta::days(offset)` on `chrono::NaiveDate`: pure calendar date arithmetic with no time-of-day, **never panics on DST** and matches Python's `local_today() - timedelta(days=offset)` (`app/main.py:321`, `app/garmin_sync.py:1063`, etc.) 1-for-1.

### 2.4 TZ Database Version & Lookup Differences

- **Current Python app has a split tzdb**:
  - `pytz==2024.2` bundles IANA **`OLSON_VERSION = '2024b'`** inside `.venv/Lib/site-packages/pytz/zoneinfo/` (`.venv/Lib/site-packages/pytz/__init__.py:25-26, 95-96`, overridden only if `PYTZ_TZDATADIR` env var is set, line 91).
  - `app/utils.py:17` (`local_today()`) calls `zoneinfo.ZoneInfo(tz_name)` **first**, which reads `/usr/share/zoneinfo` on Linux (whatever OS `tzdata` apt package is in the container) and only falls back to `pytz` (`2024b`) on hosts lacking OS tzdata (such as Windows without `pip install tzdata`, `app/utils.py:14-22`). Meanwhile, `app/main.py:694` (`CronTrigger`) **always** uses `pytz` (`2024b`). Thus, if a region changes DST rules after `2024b` (see IANA `tzdb` theory/releases at <https://data.iana.org/time-zones/theory.html> and <https://data.iana.org/time-zones/releases/>), `local_today()` and `CronTrigger` can disagree on Linux!
- **Rust `chrono-tz`**:
  - Embeds a single compile-time IANA tzdb exposed via `chrono_tz::IANA_TZDB_VERSION` (<https://docs.rs/chrono-tz/latest/chrono_tz/constant.IANA_TZDB_VERSION.html>; `chrono-tz` 0.10 ships `2024b` or newer depending on `chrono-tz-build` lockfile version). Updating tzdb rules requires `cargo update -p chrono-tz` and recompiling.

---

## 3. Semantic Traps for the Rust Port

1. **SQLite `Activity.started_at` is Naive LOCAL Time, While Every Other Timestamp Column is Naive UTC**:
   - `Activity.started_at` (`app/models.py:72`) is parsed from Garmin's `startTimeLocal` (`app/garmin_sync.py:446, 487-495`) with **no timezone offset** — it represents the athlete's local watch wall-clock time.
   - Every other `DateTime` column (`created_at`, `updated_at`, `synced_at`, `generated_at`, `AIJob.started_at`/`completed_at`) is populated via `datetime.now(timezone.utc)` (`app/models.py:19-20`) and stored by SQLAlchemy into SQLite `DATETIME` as **naive UTC** (`PersonalRecord.achieved_at` copies `activity.started_at` at `app/records.py:147,160`, so `achieved_at` is also **naive local**!).
   - Several Python queries accidentally compare `Activity.started_at` against UTC cutoffs (`app/main.py:210-225`, `app/coach/jobs.py:466`, `app/coach/context.py:451,537,611`, `app/routers/races.py:31-33`, `app/threshold.py:708,1143`, `app/routers/trends.py:214`). Even worse, in SQLite, binding an aware Python `datetime(..., tzinfo=timezone.utc)` (`races.py:31-33`, `context.py:451,611`) formats an ISO string with `+00:00` while SQLite stores naive `YYYY-MM-DD HH:MM:SS.ffffff` (space separator, no offset), creating subtle lexicographical boundary mismatches on the boundary date (`"2026-11-13 10:00:00" < "2026-11-13T00:00:00+00:00"` because `' ' < 'T'`!).
   - **Rust rule**: Bind `NaiveDateTime` formatted with space separator (`"%Y-%m-%d %H:%M:%S%.f"`, SQLx's default for SQLite `NaiveDateTime`) rather than RFC3339 `'T'`/`'+00:00'` strings when querying existing SQLite tables.
2. **Invalid `TIMEZONE` Crashes `lifespan()` Today, Despite Graceful Fallback in `local_today()`**:
   - `app/utils.py:27-38` catches invalid `TIMEZONE` and falls back to `date.today()`, but `app/main.py:694` (`pytz.timezone(settings.timezone)`) does **not** catch `UnknownTimeZoneError`. Decide explicitly in Rust whether an invalid `TIMEZONE` env var should fail fast at startup or fall back to `chrono_tz::UTC` with a warning (mirroring `local_today()`).
3. **Case Sensitivity & Legacy Alias Differences in `chrono_tz::Tz::from_str`**:
   - `pytz.timezone("utc")` or `pytz.timezone("europe/berlin")` succeeds because `pytz.timezone` special-cases `zone.upper() == 'UTC'` and runs `_case_insensitive_zone_lookup` + `_unmunge_zone` (`.venv/Lib/site-packages/pytz/__init__.py:170-179, 193-206`). Default `chrono_tz::Tz::from_str` is **case-sensitive** (`"utc"` fails; `"UTC"` succeeds). Enable `chrono-tz = { version = "0.10", features = ["case-insensitive", "serde"] }` (<https://docs.rs/chrono-tz/latest/chrono_tz/>) so lowercase env configs like `TIMEZONE=utc` continue to work.
4. **Never Use `DateTime<Tz> + Days::new(n)` or `.unwrap()` on `from_local_datetime`**:
   - Both panic if a local time lands in a spring-forward gap or fall-back fold (<https://docs.rs/chrono/latest/chrono/offset/enum.MappedLocalTime.html>, <https://docs.rs/chrono/latest/chrono/struct.DateTime.html#method.checked_add_days>). Perform day-window math on `chrono::NaiveDate` (`NaiveDate` + `TimeDelta::days(n)` or `checked_add_days`) and convert to `NaiveDateTime` via `.and_hms_opt(0, 0, 0).unwrap()` only at the query boundary.
5. **Dual-Format Timestamp Strings in `SyncStatus.value`**:
   - Python writes `datetime.now(timezone.utc).isoformat()` (`"2026-11-27T18:00:00.123456+00:00"`) for `last_*_sync` (`app/garmin_sync.py:687,858,960,1522`), while `training_load_watermark` (`app/training_load.py:164,453`) and `threshold_estimate` (`app/threshold.py:477`) write `max_sync.isoformat()` where `max_sync` was loaded from SQLite as **naive** (`"2026-11-27T18:00:00.123456"`, no offset!). In Rust, parse `SyncStatus` timestamps with a helper that accepts **both** RFC3339 (`DateTime::parse_from_rfc3339`) and offset-less ISO (`NaiveDateTime::parse_from_str(..., "%Y-%m-%dT%H:%M:%S%.f")`).
