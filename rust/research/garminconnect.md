# `garminconnect` 0.3.2 Integration & Local HTTP Sidecar Specification

## Primary Sources Consulted

- Application source:
  - `app/garmin_sync.py` (lines 1–1702)
  - `app/main.py` (lines 101–352, 536–578, 648–684, 770–772)
  - `app/crypto.py` (lines 1–38)
  - `app/config.py` (lines 18–66)
  - `app/models.py` (lines 41–177, 218–290)
  - `app/workout_translator.py` (lines 1–299)
  - `app/routers/settings.py` (lines 89–160, 219–276)
  - `app/routers/activities.py` (lines 94–117)
  - `app/routers/daily.py` (lines 476–491, 529–544)
  - `app/routers/plan.py` (lines 406–434)
  - `app/routers/races.py` (lines 181–245)
  - Downstream JSON payload readers: `app/streams.py` (lines 71–170), `app/utils.py` (lines 60–228), `app/adherence.py` (lines 148–374), `app/intensity.py` (lines 80–99), `app/threshold.py` (lines 290–306), `app/weather.py` (lines 67–87), `app/coach/context.py` (lines 184–265)
  - `requirements.txt` (line 7: `garminconnect==0.3.2`; line 17: `cryptography>=42.0.0`)
- Installed `garminconnect` 0.3.2 package source (`.venv/Lib/site-packages/garminconnect`):
  - `.venv/Lib/site-packages/garminconnect-0.3.2.dist-info/METADATA` (lines 1–65)
  - `.venv/Lib/site-packages/garminconnect-0.3.2.dist-info/RECORD` (lines 1–12)
  - `.venv/Lib/site-packages/garminconnect/__init__.py` (lines 1–2957)
  - `.venv/Lib/site-packages/garminconnect/client.py` (lines 1–1194)
  - `.venv/Lib/site-packages/garminconnect/exceptions.py` (lines 1–14)
  - `.venv/Lib/site-packages/garminconnect/workout.py` (lines 1–200)
  - **Note on `garth`**: **`garth` is NOT installed in `.venv`** (`.venv/Lib/site-packages/garth` does not exist). Per `garminconnect-0.3.2.dist-info/METADATA:22-24,58-64`, `garminconnect` 0.3.2 replaced `garth` with its own native auth/HTTP engine (`garminconnect/client.py`) backed by `curl_cffi>=0.6`, `requests>=2.28`, and `ua-generator>=1.0`. References to `getattr(garmin, "garth", None)` in `app/garmin_sync.py:197,1546` are legacy fallback branches.
- Rust documentation (`docs.rs`):
  - `reqwest`: <https://docs.rs/reqwest/latest/reqwest/struct.Client.html>, <https://docs.rs/reqwest/latest/reqwest/struct.ClientBuilder.html>, <https://docs.rs/reqwest/latest/reqwest/struct.StatusCode.html>

---

## 1. Every `garminconnect` Call, Argument Shape & Return Shape As Used

### 1.1 Constructor, Session & Auth Calls

| Call Site (`file:line`) | Package Definition (`garminconnect`) | Arguments Passed | Return Shape & Attributes Used |
| --- | --- | --- | --- |
| `Garmin(email, password)` (`app/garmin_sync.py:71`)<br>`Garmin(email, password, return_on_mfa=True)` (`app/garmin_sync.py:163`) | `Garmin.__init__(self, email: str \| None = None, password: str \| None = None, is_cn: bool = False, prompt_mfa: Callable[[], str] \| None = None, return_on_mfa: bool = False)` (`__init__.py:104-323`) | `email: str`, `password: str`, optional `return_on_mfa=True` | `Garmin` instance holding `self.client = client.Client(domain="garmin.com", pool_connections=20, pool_maxsize=20)` (`__init__.py:314-318`), `self.display_name = None`, `self.full_name = None`, `self.unit_system = None` (`__init__.py:320-322`). |
| `client.login(token_dir)` (`app/garmin_sync.py:72`)<br>`result, _ = garmin.login()` (`app/garmin_sync.py:165`) | `Garmin.login(self, /, tokenstore: str \| None = None) -> tuple[str \| None, str \| None]` (`__init__.py:411-580`) | Positional-only `tokenstore`: `token_dir: str` (non-interactive) or `None` (interactive credential connect, `garmin_sync.py:165`) | Returns `("needs_mfa", None)` when `return_on_mfa=True` and SSO requires MFA (`__init__.py:470-476`, `client.py:257-258`); returns `(None, None)` on clean login (`__init__.py:534`). Populates `self.display_name`, `self.full_name` from `/userprofile-service/socialProfile` (`__init__.py:494-508`) and `self.unit_system` from `/userprofile-service/userprofile/user-settings` (`__init__.py:513-532`). Return value ignored at `garmin_sync.py:72`; `result == "needs_mfa"` checked at `garmin_sync.py:167`. |
| `garmin.resume_login(None, code)` (`app/garmin_sync.py:186`) | `Garmin.resume_login(self, client_state: dict[str, Any], mfa_code: str) -> tuple[Any, Any]` (`__init__.py:582-622`); `Client.resume_login(_client_state, mfa_code)` (`client.py:1118-1121`) | `client_state=None` (ignored by `client.py:1118`; MFA state lives on `garmin.client`), `mfa_code: str` | Returns `(None, None)` (ignored by caller). Populates `self.display_name`, `self.full_name`, `self.unit_system` (`__init__.py:588-620`). |
| `token_client.dump(token_dir)` via `getattr(garmin, "client", None)` (`app/garmin_sync.py:197-198`) | `Client.dump(self, path: str) -> None` (`client.py:1057-1063`) | `token_dir: str` (`{garmin_token_dir}/{user_id}`) | Writes `{token_dir}/garmin_tokens.json` with `{"di_token": str\|None, "di_refresh_token": str\|None, "di_client_id": str\|None}` (`client.py:1048-1063`). Returns `None`. |
| `client.get_full_name()` (`app/garmin_sync.py:73, 83, 896`) | `Garmin.get_full_name(self) -> str \| None` (`__init__.py:640-642`) | `()` | Returns `self.full_name` (`str \| None`) cached in memory during `login()`/`resume_login()`. Used for logging (`73`), broken liveness check (`83`, see Trap #1), and `AthleteProfile.name` (`896-898`). |

### 1.2 Data Sync & Write Calls (with Exact Keys Read Across `app/`)

| Method & Call Sites (`app/`) | Package Source (`garminconnect/__init__.py`) & Garmin Endpoint | Argument Shapes Passed | Return Shape & Exact Keys Read in `app/` |
| --- | --- | --- | --- |
| `client.get_activities(start, limit)`<br>`garmin_sync.py:643` `(0, 20)`<br>`garmin_sync.py:994` `(page * 100, 100)` | `1831-1863`: `GET /activitylist-service/activities/search/activities?start={start}&limit={limit}` (`limit <= 1000`, returns `[]` if `None`) | `start: int` (`>= 0`), `limit: int` (`20` or `100`) | `list[dict]`. Canary contract (`garmin_sync.py:346-357`): `activityId`, `activityType`, `activityName`, `startTimeLocal`, `duration`, `distance`, `averageHR`, `maxHR`, `calories`, `elevationGain`.<br>**Keys read** (`garmin_sync.py:434-482,623`; `routers/activities.py:101`; `threshold.py:301-305`): `activityId`, `activityType.typeKey` (default `"unknown"`), `activityName`, `startTimeLocal`, `duration`, `distance`, `averageHR`, `maxHR`, `calories`, `elevationGain`, `elevationLoss`, `averageRunningCadenceInStepsPerMinute`, `avgStrideLength` (`/ 100` → m), `aerobicTrainingEffect`, `anaerobicTrainingEffect`, `vO2MaxValue`, `avgPower`, fallback keys `avgGroundContactTime`, `avgVerticalOscillation`, `avgVerticalRatio`, `normPower`, `trainingStressScore`, `intensityFactor`, `avgRespirationRate`, `maxRespirationRate`, `averageSpeed`, `maxSpeed`, `minHR`, `maxElevation`, `minElevation`, `maxRunningCadenceInStepsPerMinute`; persisted in `Activity.raw_json` where `hasPolyline` (`routers/activities.py:101`) and keys matching `*lactatethreshold*` + `*heart*`/`*bpm*` (`threshold.py:301-305`) are later read. |
| `client.get_activity(activity_id)`<br>`garmin_sync.py:502` | `2387-2393`: `GET /activity-service/activity/{activity_id}` (`int(activity_id) > 0` validated) | `activity_id: int` (`summary["activityId"]`) | `dict` stored in `details["activity_summary"]`.<br>**Keys read** (`garmin_sync.py:464-482,577-578`): `avgGroundContactTime`, `avgVerticalOscillation`, `avgVerticalRatio`, `normPower`, `trainingStressScore`, `intensityFactor`, `avgRespirationRate`, `maxRespirationRate`, `averageSpeed`, `maxSpeed`, `minHR`, `maxElevation`, `minElevation`, `maxRunningCadenceInStepsPerMinute`, and `powerZoneSummaries` (stored into `Activity.power_zones_json`, where `intensity.py:93-98` and `coach/context.py:188-191` read list items' `zoneNumber` and `secsInZone`). |
| `client.get_activity_splits(activity_id)`<br>`garmin_sync.py:507` | `2329-2335`: `GET /activity-service/activity/{activity_id}/splits` | `activity_id: int` | `dict` (or `list`) serialized into `Activity.splits_json` (`garmin_sync.py:615`).<br>**Keys read downstream** (`adherence.py:287-305,349-363`; `coach/context.py:249-260`): `lapDTOs` (`list[dict]`), and per lap: `distance`, `intensityType`, `duration`, `movingDuration`, `elapsedDuration`, `averageHR`. |
| `client.get_activity_hr_in_timezones(activity_id)`<br>`garmin_sync.py:512` | `2363-2369`: `GET /activity-service/activity/{activity_id}/hrTimeInZones` (type-annotated `dict`, actually returns JSON `list[dict]`) | `activity_id: int` | `list[dict]` serialized into `Activity.hr_zones_json` (`garmin_sync.py:616`).<br>**Keys read downstream** (`intensity.py:88-98`; `coach/context.py:229-238`): per item `zoneNumber`, `secsInZone`. |
| `client.get_activity_weather(activity_id)`<br>`garmin_sync.py:517` | `2355-2361`: `GET /activity-service/activity/{activity_id}/weather` | `activity_id: int` | `dict` serialized into `Activity.weather_json` (`garmin_sync.py:617`).<br>**Keys read downstream** (`weather.py:77-78` — values in °F converted to °C): `temp` / `temperature` / `apparentTemperature`, `dewPoint` / `dew_point`. |
| `client.get_activity_split_summaries(activity_id)`<br>`garmin_sync.py:522` | `2347-2353`: `GET /activity-service/activity/{activity_id}/split_summaries` | `activity_id: int` | `dict` stored in `details["split_summaries"]` (`522`) and **never read or persisted** anywhere in `_store_activity` (`garmin_sync.py:534-631`). |
| `client.get_activity_typed_splits(activity_id)`<br>`garmin_sync.py:527` | `2337-2345`: `GET /activity-service/activity/{activity_id}/typedsplits` | `activity_id: int` | Checked as `isinstance(typed_splits, list)` (`garmin_sync.py:561`), persisted to `Activity.typed_splits_json` (`618`).<br>**Keys read** (`garmin_sync.py:564-570`): per element `splitType` (checks `"RUNNING"`, `"WALKING"`, `"WALK"`), `totalElapsedDuration`. |
| `client.get_activity_details(garmin_id, maxchart=10000, maxpoly=10000)`<br>`garmin_sync.py:588`<br>`routers/activities.py:106-108` | `2395-2406`: `GET /activity-service/activity/{activity_id}/details?maxChartSize={maxchart}&maxPolylineSize={maxpoly}` | `activity_id: int`, `maxchart=10000`, `maxpoly=10000` | `dict` persisted to `Activity.laps_json` (`garmin_sync.py:614`; `routers/activities.py:111`). Canary contract (`garmin_sync.py:375-378`): `metricDescriptors`, `activityDetailMetrics`.<br>**Keys read** (`streams.py:71-140`, `utils.py:65-103,166-215`): `metricDescriptors` (`list[dict]` with `key`, `metricsIndex` matching `directTimestamp`, `*elapsedduration*`, `*sumduration*`, `*power*` / `directPower`, `*speed*` / `directSpeed`, `*heartrate*` / `directHeartRate`, `*elevation*` / `*altitude*` / `directElevation`, `*sumdistance*` / `distance`, `directRunCadence`, `directGroundContactTime`, `directVerticalOscillation`, `directVerticalRatio`, `directStrideLength`, `directPerformanceCondition`, `directCurrentStamina`, `directLatitude`, `directLongitude`), and `activityDetailMetrics` (`list[dict]` with `metrics: list[float\|None]`). *(Note: `adherence.py:657` also checks `isinstance(laps_data, list)` for legacy `laps_json` rows.)* |
| `client.get_stats(date_str)`<br>`garmin_sync.py:772, 921` | `648-654`: validates `YYYY-MM-DD` and calls `self.get_user_summary(cdate)` (`654`) | `cdate: str` (`"YYYY-MM-DD"`) | `dict`. Canary contract (`garmin_sync.py:360-366`): `totalSteps`, `totalKilocalories`, `restingHeartRate`, `moderateIntensityMinutes`, `vigorousIntensityMinutes`.<br>**Keys read** (`garmin_sync.py:732-746,805-806,922`): `totalSteps`, `totalKilocalories`, `activeKilocalories`, `restingHeartRate`, `maxHeartRate`, `bodyBatteryHighestValue`, `bodyBatteryLowestValue`, `moderateIntensityMinutes`, `vigorousIntensityMinutes`, `floorsAscended`, `averageStressLevel`. |
| `client.get_user_summary(date_str)`<br>`garmin_sync.py:774` | `656-673`: `GET /usersummary-service/usersummary/daily/{display_name}?calendarDate={cdate}` (raises `GarminConnectConnectionError` if falsy, `GarminConnectAuthenticationError` if `privacyProtected is True`) | `cdate: str` (`"YYYY-MM-DD"`) | `dict` (identical endpoint to `get_stats`!). Stored only inside `DailySummary.raw_json` under `raw["user_summary"]` (`garmin_sync.py:776`); no keys read. |
| `client.get_heart_rates(date_str)`<br>`garmin_sync.py:780` | `835-862`: `GET /wellness-service/wellness/dailyHeartRate/{display_name}?date={cdate}` | `cdate: str` (`"YYYY-MM-DD"`) | `dict` stored only in `raw["heart_rates"]` (`780`); exceptions swallowed; no keys read. |
| `client.get_sleep_data(date_str)`<br>`garmin_sync.py:784` | `1499-1506`: `GET /wellness-service/wellness/dailySleepData/{display_name}?date={cdate}&nonSleepBufferMinutes=60` | `cdate: str` (`"YYYY-MM-DD"`) | `dict` stored in `raw["sleep"]`. Canary contract (`garmin_sync.py:369`): `dailySleepDTO`.<br>**Keys read** (`garmin_sync.py:801-802`): `dailySleepDTO.sleepTimeSeconds`, `dailySleepDTO.sleepScores.overall.value`. |
| `client.get_all_day_stress(date_str)`<br>`garmin_sync.py:788` | `1375-1381`: `GET /wellness-service/wellness/dailyStress/{cdate}` | `cdate: str` (`"YYYY-MM-DD"`) | `dict` stored only in `raw["stress"]` (`788`); exceptions swallowed; no keys read (`stress_avg` comes from `stats["averageStressLevel"]`, `805-806`). |
| `client.get_hrv_data(date_str)`<br>`garmin_sync.py:792` | `1537-1543`: `GET /hrv-service/hrv/{cdate}` (`dict \| None`) | `cdate: str` (`"YYYY-MM-DD"`) | `dict \| None` stored in `raw["hrv"]`. Canary contract (`garmin_sync.py:372`): `hrvSummary`.<br>**Keys read** (`garmin_sync.py:706-715,815-819`): `hrvSummary.lastNightAvg`, `hrvSummary.weeklyAvg`, `hrvSummary.status`, `hrvSummary.baseline.balancedLow`, `hrvSummary.baseline.balancedUpper`. |
| `client.get_body_composition(start, end)`<br>`garmin_sync.py:879` | `875-894`: `GET /weight-service/weight/dateRange?startDate={startdate}&endDate={enddate}` | `startdate: str` (`today - 30d`), `enddate: str` (`today`), `"YYYY-MM-DD"` | `dict`.<br>**Keys read** (`garmin_sync.py:881-885`): `dateWeightList` (`list[dict]`), per item `weight` (in **grams**, divided by `1000` at `garmin_sync.py:915`). |
| `client.get_user_profile()`<br>`garmin_sync.py:904` | `2514-2519`: `GET /userprofile-service/userprofile/user-settings` | `()` | `dict`.<br>**Keys read** (`garmin_sync.py:905-915`): `userData.birthDate` (parsed as date), `userData.weight` (in **grams**, `/ 1000` → `weight_kg`). |
| `client.connectapi(path)`<br>1) `garmin_sync.py:1388`<br>2) `garmin_sync.py:1278`<br>3) `garmin_sync.py:1297` | `324-355`: `GET` via `self.client.connectapi(path)` (`client.py:1090-1091`) | 1) `f"/calendar-service/year/{year}/month/{month - 1}"` (**0-indexed month `0..11`**)<br>2) `f"/workout-service/workout/{workout_id}"`<br>3) `f"/calendar-service/event/{uuid}/shareable"` | 1) **Month calendar `dict`** — Canary (`garmin_sync.py:381`): `calendarItems` (`list[dict]`). Keys read (`garmin_sync.py:1143-1255,1409-1433`): `itemType` (`"race"`, `"event"`, `"workout"`), `date` / `startDate` / `startTimestampLocal`, `title`; for races: `eventId` / `id`, `distance` / `raceDistance`, `completionTarget.{value, unit}`, `goalTimeInSeconds` / `raceGoalTime` / `duration`, `priority` / `racePriority` / `eventPriority`, `primaryEvent`, `eventName`, `shareableEventUuid` / `eventUuid`; for workouts: `workoutId` / `id`, `workoutType` / `sportType`, `workoutDescription`, `workoutName`, `distance`, `workoutSteps` / `steps` (`stepName` / `type`, `endConditionValue`).<br>2) **Workout detail `dict`** — replaces `GarminCalendarEvent.raw_json` (`garmin_sync.py:1424`); keys read (`garmin_sync.py:1333,1413`; `adherence.py:90-164`): `workoutSteps` / `steps`, `workoutSegments[].workoutSteps` / `steps`, and per step: `stepType` / `type`, `endCondition` / `conditionType`, `endConditionValue` / `conditionValue`, `targetType`, `targetValueOne` / `targetValue`, `targetValueTwo`, `zoneNumber`, `description` / `stepDescription`, `repeatCount` / `numberOfIterations`.<br>3) **Shareable race detail `dict`** — attached as `raw["_eventDetail"]` (`garmin_sync.py:1477`); keys read (`garmin_sync.py:1312-1326,1455-1474`): `eventCustomization.customGoal.{value, unitType, unit}`, `eventCustomization.isPrimaryEvent`, `eventCustomization.projectedRaceTimeDurationSeconds`, `eventCustomization.predictedRaceTimeDurationSeconds`, top-level fallbacks `goalTimeInSeconds`, `raceGoalTime`, `goalTime`, `targetTime`. |
| `client.upload_workout(workout_payload)`<br>`garmin_sync.py:1607, 1668` | `2568-2586`: `POST /workout-service/workout` (`self.client.post("connectapi", url, json=payload, api=True)`) | `workout_json: dict` built by `workout_translator.py:250-299` (`workoutName`, `description`, `sportType`, `estimatedDurationInSecs`, `estimatedDistanceInMeters`, `author`, `workoutSegments` with `ExecutableStepDTO`/`RepeatGroupDTO`) | `dict`.<br>**Keys read** (`garmin_sync.py:1615, 1676`): `workoutId` (`int \| str`, required; raises `RuntimeError` if missing/falsy). |
| `client.schedule_workout(garmin_workout_id, scheduled_date)`<br>`garmin_sync.py:1627, 1687` | `2760-2773`: `POST /workout-service/schedule/{workout_id}` with JSON `{"date": date_str}` (`api=True`) | `workout_id: int \| str`, `date_str: str` (`"YYYY-MM-DD"`) | `dict` (return value ignored; exceptions caught and logged as warning — non-fatal once workout is uploaded, `garmin_sync.py:1628-1634, 1688-1692`). |
| `_garth_post(client, path, json_body)` (`garmin_sync.py:1538-1560`) | Calls `client.client.post("connectapi", path, json=json_body)` (`client.py:1097-1102`) | *(Dead helper — never called in `app/`)* | Superseded by `upload_workout` / `schedule_workout`. |

---

## 2. Token Storage, Credentials, Encryption, Login/MFA Flow & Error Classes

### 2.1 Token Storage & Per-User Credential Encryption
- **Token directory layout**: Root `settings.garmin_token_dir` (default `"/data/garmin_tokens"`, `app/config.py:25`), created at startup (`app/main.py:676`). Per-user tokens live at `{garmin_token_dir}/{user_id}/garmin_tokens.json` (`app/garmin_sync.py:48-50`, `.venv/Lib/site-packages/garminconnect/client.py:1057-1071`). User ID `0` uses the flat root dir only when no bootstrap `User` row exists (`app/garmin_sync.py:122`).
- **Token file contents (`garmin_tokens.json`)**: JSON object `{"di_token": "<JWT>", "di_refresh_token": "<token>", "di_client_id": "GARMIN_CONNECT_MOBILE_..."}` (`client.py:1048-1055`). `Client._token_expires_soon()` decodes the unverified `di_token` JWT `exp` claim and refreshes via `https://diauth.garmin.com/di-oauth2-service/oauth/token` when `< 900` seconds remain (`client.py:110, 933-995`), re-dumping to `_tokenstore_path` (`client.py:1002-1004`).
- **Bootstrap migration**: `seed_bootstrap_user()` (`app/garmin_sync.py:258-311`) moves legacy flat files `("oauth1_token.json", "oauth2_token.json", "garmin_tokens.json")` from `{garmin_token_dir}/` into `{garmin_token_dir}/{user_id}/` if the user dir is empty (`261-278`).
- **DB credentials & Fernet encryption**: `User.garmin_email` (`String(255)`) and `User.garmin_password_encrypted` (`Text`) (`app/models.py:52-53`). Encrypted/decrypted with `cryptography.fernet.Fernet` (AES-128-CBC + HMAC-SHA256, URL-safe base64 token) keyed by `settings.encryption_key` (`ENCRYPTION_KEY`, `app/crypto.py:20-38`). If `user.garmin_password_encrypted` is `None`, `_user_credentials(user)` falls back to plaintext `settings.garmin_password` (`app/garmin_sync.py:53-65`). `POST /api/v1/garmin-credentials` refuses interactive connect with HTTP `400` if `ENCRYPTION_KEY` is unset (`app/routers/settings.py:234-238`).

### 2.2 Interactive Connect / MFA Flow vs Background Auth Flow
1. **Interactive Start** (`POST /api/v1/garmin-credentials` → `connect_garmin_start`, `app/routers/settings.py:227-249`, `app/garmin_sync.py:155-174`):
   - Purges entries in `_mfa_sessions` older than `_MFA_TTL = 300` seconds (`garmin_sync.py:40, 140-145`).
   - Instantiates `Garmin(email, password, return_on_mfa=True)` and calls `garmin.login()` **with no tokenstore**, forcing fresh SSO login (`garmin_sync.py:163-165`).
   - Inside `Client.login` (`client.py:232-275`), 5 cascading strategies are tried in order: `mobile+cffi` (iOS SSO + `curl_cffi` TLS impersonation), `mobile+requests`, `widget+cffi` (3–8s anti-WAF sleep), `portal+cffi` (10–20s anti-WAF sleep), `portal+requests`.
   - If `"needs_mfa"` is returned, stashes `(garmin, email, password, time.time())` in `_mfa_sessions[user.id]` (holding the live `curl_cffi`/`requests` cookie jar and `_mfa_flow` on `garmin.client`, `client.py:373-382,497-503,686-695`) and returns `{"status": "mfa_required"}`.
   - Otherwise calls `_finalize_connect`: dumps `garmin_tokens.json`, stores encrypted password, sets `user.garmin_needs_reauth = False`, evicts cached `_garmin_clients[user.id]`, returns `{"status": "connected"}` (`garmin_sync.py:191-206`).
2. **Interactive MFA Verify** (`POST /api/v1/garmin-credentials/mfa` → `connect_garmin_mfa`, `app/routers/settings.py:251-266`, `app/garmin_sync.py:176-189`):
   - Pops `_mfa_sessions[user.id]`; raises `ValueError` (HTTP `400`) if missing or `time.time() - started > 300`.
   - Calls `garmin.resume_login(None, code)` → `_finalize_connect(...)` → returns `{"status": "connected"}`.
3. **Background / Cached Auth & Cooldown** (`_authenticate_or_flag`, `app/main.py:163-194`; `_get_client_for`, `app/garmin_sync.py:68-92`):
   - `_build_client` runs `Garmin(email, password).login(token_dir)`. If `garmin_tokens.json` loads, no SSO login occurs; if missing/corrupt and the account has MFA enabled, `prompt_mfa` is `None`, so `Client.login` immediately raises `GarminConnectAuthenticationError("MFA Required but no prompt_mfa mechanism supplied")` (`client.py:263-265`).
   - `_authenticate_or_flag` catches `(GarminConnectAuthenticationError, InvalidToken)` → sets `user.garmin_needs_reauth = True` and sends a `"reauth"` Web Push notification once (`app/main.py:181-184`, `app/garmin_sync.py:235-254`); catches `GarminConnectTooManyRequestsError` → starts exponential per-user cooldown (`30m` → `1h` → `2h` → `4h` cap, `app/main.py:127-161, 185-187`); logs and skips other transient exceptions without setting `needs_reauth` (`app/main.py:188-193`).

### 2.3 Package Exception Classes (`garminconnect/exceptions.py:1-14`)
All 4 exception classes are direct subclasses of `builtins.Exception` (re-exported in `garminconnect/__init__.py:2952-2957`):

| Exception Class (`garminconnect/exceptions.py`) | Line | How `app/` Handles It |
| --- | --- | --- |
| `GarminConnectConnectionError(Exception)` | `1-2` | Caught only via generic `except Exception:` (logged as transient error in `main.py:188-193`, swallowed in detail sub-calls `garmin_sync.py:503-530`, wrapped in `RuntimeError` → HTTP `502` on workout push `garmin_sync.py:1608-1609`, `routers/plan.py:428-430`). |
| `GarminConnectTooManyRequestsError(Exception)` | `5-6` | Explicitly caught in `main.py:185,261,273,303,311,324,574`, `garmin_sync.py:690,863,964,1281,1302,1393,1418,1439`, `routers/daily.py:543` to trigger `_start_garmin_cooldown(user_id)`. |
| `GarminConnectAuthenticationError(Exception)` | `9-10` | Explicitly caught in `main.py:181` (`_authenticate_or_flag`) to set `garmin_needs_reauth = True`; mapped to HTTP `400` during interactive connect (`routers/settings.py:245-247,262-264`). |
| `GarminConnectInvalidFileFormatError(Exception)` | `13-14` | Never raised in `app/` (only raised by `upload_activity`/`import_activity` at `garminconnect/__init__.py:1978,2000,2043,2050`, which `app/` never calls). |

---

## 3. Minimal Local HTTP JSON Sidecar Interface

### 3.1 Architecture & Security Boundary
- **Ownership split**:
  - **Rust server** owns SQLite (`users`, `activities`, `daily_summaries`, `athlete_profiles`, `garmin_calendar_events`, `sync_status`), Fernet password encryption/decryption (`ENCRYPTION_KEY`), schema-drift canary evaluation, stream/GAP/CP-CV math, workout JSON translation (`workout_translator.py`), per-user 429 cooldown timers, and all public `/api/v1/*` routes.
  - **Python sidecar** owns **only** `garminconnect` (`curl_cffi` TLS fingerprint impersonation, SSO/MFA state `_mfa_sessions`, cached `Garmin` clients `_garmin_clients`, and `{GARMIN_TOKEN_DIR}/{user_id}/garmin_tokens.json`). It has **zero database dependencies**.
- **Transport & Auth between Rust and Sidecar**:
  - Binds exclusively to `127.0.0.1:{SIDECAR_PORT}` (default `8001`, or Unix domain socket on Linux).
  - Every request (except `/v1/health`) must carry header `X-Sidecar-Secret: <32-byte-hex-secret>` generated by the parent supervisor / shared via env `GARMIN_SIDECAR_SECRET` and verified in sidecar middleware with `hmac.compare_digest` (`403 Forbidden` on mismatch).
- **Credential passing for non-interactive calls**:
  - Rust passes user fallback credentials in a `POST /v1/users/{user_id}/ensure-session` call (`{"email": "...", "password": "..."}`) at the start of a sync/push (mirroring `_authenticate_or_flag` / `get_garmin_client(user)`), or sidecar loads from `{GARMIN_TOKEN_DIR}/{user_id}/garmin_tokens.json` when already cached.

### 3.2 Endpoints & Request/Response JSON Schemas

| Method & Path | Request JSON / Query | `200 OK` Response JSON | Replaces in Python App |
| --- | --- | --- | --- |
| `GET /v1/health` | — | `{"ok": true}` | Sidecar readiness probe |
| `POST /v1/auth/bootstrap-migrate` | `{"user_id": 1}` | `{"migrated_files": 1}` | `_migrate_flat_token_dir(user_id)` (`garmin_sync.py:261-278`) |
| `GET /v1/auth/status/{user_id}` | — | `{"mfa_pending": false, "has_token_file": true}` | `mfa_pending` in `garmin_connection_status` (`garmin_sync.py:225-226`) |
| `POST /v1/auth/connect` | `{"user_id": 1, "email": "a@b.com", "password": "..."}` | `{"status": "connected" \| "mfa_required", "full_name": "..." \| null}` | `connect_garmin_start` (`garmin_sync.py:155-174`) |
| `POST /v1/auth/mfa` | `{"user_id": 1, "code": "123456"}` | `{"status": "connected", "full_name": "..." \| null}` | `connect_garmin_mfa` (`garmin_sync.py:176-189`) |
| `DELETE /v1/auth/session/{user_id}` | — | `{"disconnected": true}` | Cache/MFA eviction + `rmtree(token_dir)` in `disconnect_garmin` (`garmin_sync.py:215-220`) |
| `POST /v1/users/{user_id}/ensure-session` | `{"email": "a@b.com", "password": "..."}` | `{"authenticated": true, "full_name": "..." \| null}` | `get_garmin_client(user)` / `_authenticate_or_flag` (`main.py:163-194`, `garmin_sync.py:68-92`) |
| `GET /v1/users/{user_id}/activities` | `?start=0&limit=20` | `{"activities": [ ... ]}` (raw Garmin list) | `client.get_activities(start, limit)` (`garmin_sync.py:643, 994`) |
| `GET /v1/users/{user_id}/activities/{activity_id}/bundle` | `?maxchart=10000&maxpoly=10000&details_only=false` | `{"activity_summary": {...}\|null, "splits": {...}\|null, "hr_zones": [...]\|null, "weather": {...}\|null, "typed_splits": [...]\|null, "details": {...}\|null}` | `_fetch_activity_details` + `get_activity_details` (`garmin_sync.py:498-531, 588`; `details_only=true` serves `routers/activities.py:106-108`) |
| `GET /v1/users/{user_id}/daily/{date}` | Path `date` = `YYYY-MM-DD` | `{"stats": {...}, "heart_rates": {...}\|null, "sleep": {...}\|null, "stress": {...}\|null, "hrv": {...}\|null}` | `sync_daily_summary` Garmin fetches (`garmin_sync.py:772-795`) |
| `GET /v1/users/{user_id}/profile` | `?today=YYYY-MM-DD` | `{"full_name": "..."\|null, "user_profile": {...}\|null, "body_composition": {...}\|null, "resting_hr": 48\|null}` | `_fetch_garmin_profile_fields` (`garmin_sync.py:874-929`) |
| `GET /v1/users/{user_id}/calendar/{year}/{month}` | Path `month` = `1..12` (1-indexed; sidecar passes `month - 1`) | `{"calendar": {...}}` (raw `calendarItems` dict) | `connectapi("/calendar-service/year/...")` (`garmin_sync.py:1388`) |
| `GET /v1/users/{user_id}/workouts/{workout_id}` | — | `{"workout": {...}\|null}` | `_fetch_workout_details` (`garmin_sync.py:1275-1285`) |
| `GET /v1/users/{user_id}/events/{uuid}/shareable` | — | `{"event_detail": {...}\|null}` | `_fetch_race_event_details` (`garmin_sync.py:1288-1306`) |
| `POST /v1/users/{user_id}/workouts/push` | `{"workout_payload": {...}, "scheduled_date": "YYYY-MM-DD"}` | `{"garmin_workout_id": 12345, "scheduled": true, "schedule_error": null}` | `upload_workout` + `schedule_workout` (`garmin_sync.py:1604-1702`) |

### 3.3 Error Mapping & HTTP Status Codes
Every non-2xx sidecar response returns `{"error_code": "<CODE>", "detail": "<message>"}`:

| Sidecar Condition / Python Exception | HTTP Status | `error_code` | Rust Client Action |
| --- | --- | --- | --- |
| Missing/invalid `X-Sidecar-Secret` | `403` | `forbidden` | Config error (`SidecarError::Internal`) |
| Missing/expired MFA session (`ValueError`) | `400` | `mfa_session_invalid` | Return `400` to Settings UI (`routers/settings.py:260-261`) |
| `GarminConnectAuthenticationError` **or** `GarminConnectConnectionError` containing `"API Error 401"` (see Trap #2) | `401` | `garmin_auth` | Evict session; in cron mark `garmin_needs_reauth = true` (`main.py:181-184`); in UI return `400` |
| `GarminConnectTooManyRequestsError` **or** `GarminConnectConnectionError` containing `"API Error 429"` (see Trap #2) | `429` | `garmin_rate_limited` | Trigger `start_garmin_cooldown(user_id)` (`30m -> 4h`, `main.py:133-143`) |
| `GarminConnectConnectionError` / network timeout / missing `workoutId` | `502` | `garmin_upstream` | Log transient warning in cron (`main.py:188-193`); return `502` on workout push (`routers/plan.py:428-430`) |

---

## 4. Thin FastAPI Sidecar Sketch

```python
"""Thin DB-free Garmin sidecar wrapping garminconnect==0.3.2 on loopback."""
import hmac, os, shutil, threading, time
from datetime import date, timedelta
from fastapi import Depends, FastAPI, Header, HTTPException, Query
from fastapi.responses import JSONResponse
from garminconnect import Garmin
from garminconnect.exceptions import (
    GarminConnectAuthenticationError,
    GarminConnectConnectionError,
    GarminConnectTooManyRequestsError,
)
from pydantic import BaseModel

TOKEN_ROOT = os.environ.get("GARMIN_TOKEN_DIR", "/data/garmin_tokens")
SIDECAR_SECRET = os.environ["GARMIN_SIDECAR_SECRET"]
MFA_TTL = 300

_clients: dict[int, Garmin] = {}
_clients_lock = threading.Lock()
_mfa_sessions: dict[int, tuple[Garmin, float]] = {}
_mfa_lock = threading.Lock()


def _verify_secret(x_sidecar_secret: str = Header(default="")) -> None:
    if not hmac.compare_digest(x_sidecar_secret, SIDECAR_SECRET):
        raise HTTPException(status_code=403, detail="Forbidden")


app = FastAPI(dependencies=[Depends(_verify_secret)])


def _token_dir(user_id: int) -> str:
    return os.path.join(TOKEN_ROOT, str(user_id))


def _map_garmin_exc(exc: Exception) -> JSONResponse:
    msg = str(exc)
    # Work around garminconnect 0.3.2 connectapi()/post() wrapping 401/429 in GarminConnectConnectionError
    if isinstance(exc, GarminConnectTooManyRequestsError) or "API Error 429" in msg:
        return JSONResponse(status_code=429, content={"error_code": "garmin_rate_limited", "detail": msg})
    if isinstance(exc, GarminConnectAuthenticationError) or "API Error 401" in msg:
        return JSONResponse(status_code=401, content={"error_code": "garmin_auth", "detail": msg})
    return JSONResponse(status_code=502, content={"error_code": "garmin_upstream", "detail": msg})


for _exc_cls in (GarminConnectAuthenticationError, GarminConnectTooManyRequestsError, GarminConnectConnectionError):
    app.add_exception_handler(_exc_cls, lambda _req, exc: _map_garmin_exc(exc))


def _require_client(user_id: int) -> Garmin:
    with _clients_lock:
        client = _clients.get(user_id)
    if client is not None:
        return client
    tdir = _token_dir(user_id)
    if not os.path.isfile(os.path.join(tdir, "garmin_tokens.json")):
        raise GarminConnectAuthenticationError("No cached Garmin session or token file")
    client = Garmin()
    client.login(tdir)
    with _clients_lock:
        _clients[user_id] = client
    return client


class CredentialsBody(BaseModel):
    email: str = ""
    password: str = ""


class ConnectBody(CredentialsBody):
    user_id: int


class MfaBody(BaseModel):
    user_id: int
    code: str


class PushWorkoutBody(BaseModel):
    workout_payload: dict
    scheduled_date: str


@app.get("/v1/health", dependencies=[])
def health():
    return {"ok": True}


@app.get("/v1/auth/status/{user_id}")
def auth_status(user_id: int):
    now = time.time()
    with _mfa_lock:
        entry = _mfa_sessions.get(user_id)
        if entry and now - entry[1] > MFA_TTL:
            _mfa_sessions.pop(user_id, None)
            entry = None
    has_tokens = os.path.isfile(os.path.join(_token_dir(user_id), "garmin_tokens.json"))
    return {"mfa_pending": entry is not None, "has_token_file": has_tokens}


@app.post("/v1/auth/connect")
def auth_connect(body: ConnectBody):
    garmin = Garmin(body.email, body.password, return_on_mfa=True)
    result, _ = garmin.login()
    if result == "needs_mfa":
        with _mfa_lock:
            _mfa_sessions[body.user_id] = (garmin, time.time())
        return {"status": "mfa_required", "full_name": None}
    tdir = _token_dir(body.user_id)
    os.makedirs(tdir, exist_ok=True)
    garmin.client.dump(tdir)
    with _clients_lock:
        _clients[body.user_id] = garmin
    return {"status": "connected", "full_name": garmin.get_full_name()}


@app.post("/v1/auth/mfa")
def auth_mfa(body: MfaBody):
    with _mfa_lock:
        entry = _mfa_sessions.pop(body.user_id, None)
    if entry is None or time.time() - entry[1] > MFA_TTL:
        return JSONResponse(status_code=400, content={"error_code": "mfa_session_invalid", "detail": "MFA session missing or expired"})
    garmin, _ = entry
    garmin.resume_login(None, body.code)
    tdir = _token_dir(body.user_id)
    os.makedirs(tdir, exist_ok=True)
    garmin.client.dump(tdir)
    with _clients_lock:
        _clients[body.user_id] = garmin
    return {"status": "connected", "full_name": garmin.get_full_name()}


@app.delete("/v1/auth/session/{user_id}")
def auth_disconnect(user_id: int):
    with _mfa_lock:
        _mfa_sessions.pop(user_id, None)
    with _clients_lock:
        _clients.pop(user_id, None)
    shutil.rmtree(_token_dir(user_id), ignore_errors=True)
    return {"disconnected": True}


@app.post("/v1/users/{user_id}/ensure-session")
def ensure_session(user_id: int, body: CredentialsBody):
    with _clients_lock:
        cached = _clients.get(user_id)
    if cached is not None and cached.client.is_authenticated:
        return {"authenticated": True, "full_name": cached.get_full_name()}
    tdir = _token_dir(user_id)
    os.makedirs(tdir, exist_ok=True)
    client = Garmin(body.email or None, body.password or None)
    client.login(tdir)
    with _clients_lock:
        _clients[user_id] = client
    return {"authenticated": True, "full_name": client.get_full_name()}


@app.get("/v1/users/{user_id}/activities")
def list_activities(user_id: int, start: int = Query(0, ge=0), limit: int = Query(20, ge=1, le=1000)):
    return {"activities": _require_client(user_id).get_activities(start, limit)}


@app.get("/v1/users/{user_id}/activities/{activity_id}/bundle")
def activity_bundle(user_id: int, activity_id: int, maxchart: int = 10000, maxpoly: int = 10000, details_only: bool = False):
    c = _require_client(user_id)
    def _opt(fn):
        try:
            return fn()
        except (GarminConnectTooManyRequestsError, GarminConnectAuthenticationError):
            raise
        except Exception as exc:
            if "API Error 429" in str(exc) or "API Error 401" in str(exc):
                raise
            return None
    if details_only:
        return {"activity_summary": None, "splits": None, "hr_zones": None, "weather": None, "typed_splits": None,
                "details": _opt(lambda: c.get_activity_details(str(activity_id), maxchart=maxchart, maxpoly=maxpoly))}
    return {
        "activity_summary": _opt(lambda: c.get_activity(str(activity_id))),
        "splits": _opt(lambda: c.get_activity_splits(str(activity_id))),
        "hr_zones": _opt(lambda: c.get_activity_hr_in_timezones(str(activity_id))),
        "weather": _opt(lambda: c.get_activity_weather(str(activity_id))),
        "typed_splits": _opt(lambda: c.get_activity_typed_splits(str(activity_id))),
        "details": _opt(lambda: c.get_activity_details(str(activity_id), maxchart=maxchart, maxpoly=maxpoly)),
    }


@app.get("/v1/users/{user_id}/daily/{cdate}")
def daily_bundle(user_id: int, cdate: str):
    c = _require_client(user_id)
    stats = c.get_stats(cdate)
    def _opt(fn):
        try:
            return fn()
        except Exception:
            return None
    return {
        "stats": stats,
        "heart_rates": _opt(lambda: c.get_heart_rates(cdate)),
        "sleep": _opt(lambda: c.get_sleep_data(cdate)),
        "stress": _opt(lambda: c.get_all_day_stress(cdate)),
        "hrv": _opt(lambda: c.get_hrv_data(cdate)),
    }


@app.get("/v1/users/{user_id}/profile")
def profile_bundle(user_id: int, today: date):
    c = _require_client(user_id)
    start = (today - timedelta(days=30)).isoformat()
    rhr = None
    for delta in (0, 1):
        try:
            s = c.get_stats((today - timedelta(days=delta)).isoformat()) or {}
            if s.get("restingHeartRate"):
                rhr = s["restingHeartRate"]
                break
        except Exception:
            pass
    return {
        "full_name": c.get_full_name(),
        "user_profile": c.get_user_profile(),
        "body_composition": c.get_body_composition(start, today.isoformat()),
        "resting_hr": rhr,
    }


@app.get("/v1/users/{user_id}/calendar/{year}/{month}")
def calendar_month(user_id: int, year: int, month: int):
    return {"calendar": _require_client(user_id).connectapi(f"/calendar-service/year/{year}/month/{month - 1}")}


@app.get("/v1/users/{user_id}/workouts/{workout_id}")
def workout_detail(user_id: int, workout_id: int):
    return {"workout": _require_client(user_id).connectapi(f"/workout-service/workout/{workout_id}")}


@app.get("/v1/users/{user_id}/events/{uuid}/shareable")
def shareable_event(user_id: int, uuid: str):
    return {"event_detail": _require_client(user_id).connectapi(f"/calendar-service/event/{uuid}/shareable")}


@app.post("/v1/users/{user_id}/workouts/push")
def push_workout(user_id: int, body: PushWorkoutBody):
    c = _require_client(user_id)
    resp = c.upload_workout(body.workout_payload)
    workout_id = resp.get("workoutId") if isinstance(resp, dict) else None
    if not workout_id:
        return JSONResponse(status_code=502, content={"error_code": "garmin_upstream", "detail": f"Missing workoutId: {resp!r}"})
    sched_err = None
    try:
        c.schedule_workout(workout_id, body.scheduled_date)
    except Exception as exc:
        sched_err = str(exc)
    return {"garmin_workout_id": workout_id, "scheduled": sched_err is None, "schedule_error": sched_err}
```

---

## 5. Rust `reqwest` Client Sketch

Uses `reqwest::Client` (`Arc`-backed connection pool, <https://docs.rs/reqwest/latest/reqwest/struct.Client.html>), `ClientBuilder` (<https://docs.rs/reqwest/latest/reqwest/struct.ClientBuilder.html>), and `StatusCode` (<https://docs.rs/reqwest/latest/reqwest/struct.StatusCode.html>):

```rust
use reqwest::{header, Client, Response, StatusCode};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum GarminSidecarError {
    #[error("Garmin authentication required: {0}")]
    AuthRequired(String),
    #[error("Garmin rate limited (429): {0}")]
    RateLimited(String),
    #[error("MFA session invalid or expired: {0}")]
    InvalidMfaSession(String),
    #[error("Garmin upstream error: {0}")]
    Upstream(String),
    #[error("Sidecar transport error: {0}")]
    Transport(#[from] reqwest::Error),
}

#[derive(Deserialize)]
struct ErrorEnvelope {
    error_code: Option<String>,
    detail: String,
}

#[derive(Serialize)]
pub struct EnsureSessionReq<'a> {
    pub email: &'a str,
    pub password: &'a str,
}

#[derive(Serialize)]
pub struct ConnectReq<'a> {
    pub user_id: i64,
    pub email: &'a str,
    pub password: &'a str,
}

#[derive(Deserialize)]
pub struct ConnectResp {
    pub status: String, // "connected" | "mfa_required"
    pub full_name: Option<String>,
}

#[derive(Deserialize)]
pub struct ActivityBundleResp {
    pub activity_summary: Option<Value>,
    pub splits: Option<Value>,
    pub hr_zones: Option<Value>,
    pub weather: Option<Value>,
    pub typed_splits: Option<Value>,
    pub details: Option<Value>,
}

#[derive(Deserialize)]
pub struct DailyBundleResp {
    pub stats: Value,
    pub heart_rates: Option<Value>,
    pub sleep: Option<Value>,
    pub stress: Option<Value>,
    pub hrv: Option<Value>,
}

#[derive(Serialize)]
pub struct PushWorkoutReq<'a> {
    pub workout_payload: &'a Value,
    pub scheduled_date: &'a str,
}

#[derive(Deserialize)]
pub struct PushWorkoutResp {
    pub garmin_workout_id: Value,
    pub scheduled: bool,
    pub schedule_error: Option<String>,
}

#[derive(Clone)]
pub struct GarminSidecarClient {
    http: Client,
    base_url: String,
}

impl GarminSidecarClient {
    pub fn new(base_url: impl Into<String>, secret: &str) -> Result<Self, reqwest::Error> {
        let mut headers = header::HeaderMap::new();
        let mut secret_val = header::HeaderValue::from_str(secret).expect("valid ASCII secret");
        secret_val.set_sensitive(true);
        headers.insert("X-Sidecar-Secret", secret_val);

        let http = Client::builder()
            .default_headers(headers)
            // Portal anti-WAF fallback inside garminconnect/client.py sleeps 10-20s x 5 profiles
            .timeout(Duration::from_secs(120))
            .no_proxy()
            .build()?;

        Ok(Self { http, base_url: base_url.into() })
    }

    async fn decode<T: DeserializeOwned>(resp: Response) -> Result<T, GarminSidecarError> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp.json::<T>().await?);
        }
        let detail = resp
            .json::<ErrorEnvelope>()
            .await
            .map(|e| e.detail)
            .unwrap_or_else(|_| format!("HTTP {status}"));
        Err(match status {
            StatusCode::UNAUTHORIZED => GarminSidecarError::AuthRequired(detail),
            StatusCode::TOO_MANY_REQUESTS => GarminSidecarError::RateLimited(detail),
            StatusCode::BAD_REQUEST => GarminSidecarError::InvalidMfaSession(detail),
            _ => GarminSidecarError::Upstream(detail),
        })
    }

    pub async fn connect(&self, user_id: i64, email: &str, password: &str) -> Result<ConnectResp, GarminSidecarError> {
        let resp = self.http
            .post(format!("{}/v1/auth/connect", self.base_url))
            .json(&ConnectReq { user_id, email, password })
            .send()
            .await?;
        Self::decode(resp).await
    }

    pub async fn ensure_session(&self, user_id: i64, email: &str, password: &str) -> Result<(), GarminSidecarError> {
        let resp = self.http
            .post(format!("{}/v1/users/{user_id}/ensure-session", self.base_url))
            .json(&EnsureSessionReq { email, password })
            .send()
            .await?;
        let _: Value = Self::decode(resp).await?;
        Ok(())
    }

    pub async fn get_activities(&self, user_id: i64, start: u32, limit: u32) -> Result<Vec<Value>, GarminSidecarError> {
        #[derive(Deserialize)]
        struct Wrapper { activities: Vec<Value> }
        let resp = self.http
            .get(format!("{}/v1/users/{user_id}/activities", self.base_url))
            .query(&[("start", start), ("limit", limit)])
            .send()
            .await?;
        Ok(Self::decode::<Wrapper>(resp).await?.activities)
    }

    pub async fn get_activity_bundle(&self, user_id: i64, activity_id: i64, details_only: bool) -> Result<ActivityBundleResp, GarminSidecarError> {
        let resp = self.http
            .get(format!("{}/v1/users/{user_id}/activities/{activity_id}/bundle", self.base_url))
            .query(&[("maxchart", "10000"), ("maxpoly", "10000"), ("details_only", if details_only { "true" } else { "false" })])
            .send()
            .await?;
        Self::decode(resp).await
    }

    pub async fn get_daily_bundle(&self, user_id: i64, date: &str) -> Result<DailyBundleResp, GarminSidecarError> {
        let resp = self.http
            .get(format!("{}/v1/users/{user_id}/daily/{date}", self.base_url))
            .send()
            .await?;
        Self::decode(resp).await
    }

    pub async fn push_workout(&self, user_id: i64, workout_payload: &Value, scheduled_date: &str) -> Result<PushWorkoutResp, GarminSidecarError> {
        let resp = self.http
            .post(format!("{}/v1/users/{user_id}/workouts/push", self.base_url))
            .json(&PushWorkoutReq { workout_payload, scheduled_date })
            .send()
            .await?;
        Self::decode(resp).await
    }
}
```

---

## 6. Semantic Traps for the Rust Port

1. **`client.get_full_name()` is a Pure In-Memory Getter, NOT a Network Liveness Check**:
   - `app/garmin_sync.py:81-87` calls `client.get_full_name()` inside `try ... except` assuming it pings Garmin to verify session liveness. In `.venv/Lib/site-packages/garminconnect/__init__.py:640-642`, `get_full_name()` simply executes `return self.full_name` — zero HTTP I/O, never raises! Actual token expiry/401 refresh happens lazily inside `Client._run_request` (`garminconnect/client.py:1137-1138, 1152-1154`).
2. **`garminconnect` 0.3.2 Drops HTTP 401/429 Status Codes in `connectapi()` & `client.post()`**:
   - `Client._run_request` (`garminconnect/client.py:1173-1192`) raises `GarminConnectConnectionError(f"API Error {resp.status_code} ...")` **without** attaching `.response` (`garminconnect/exceptions.py:1-2`). `Garmin.connectapi` (`__init__.py:331-352`) then inspects `getattr(e, "response", None)` — which is always `None` — so post-login `429` and `401` errors on `connectapi()`, `upload_workout()`, and `schedule_workout()` are raised as **`GarminConnectConnectionError("HTTP error: API Error 429 ...")`** rather than `GarminConnectTooManyRequestsError` or `GarminConnectAuthenticationError`! The sidecar **must** match `"API Error 429"` and `"API Error 401"` in the exception message (as shown in `_map_garmin_exc` above), otherwise Rust's 429 cooldown and `garmin_needs_reauth` logic will never fire on post-login API calls.
3. **Anti-WAF `time.sleep` Inside `garminconnect/client.py` Blocks for up to 100+ Seconds**:
   - Strategies 3 & 4 in `Client.login` sleep `3–8s` (`WIDGET_DELAY_MIN_S`/`MAX_S`, `client.py:76-77,450-452`) and `10–20s` per TLS impersonation × 5 profiles (`LOGIN_DELAY_MIN_S`/`MAX_S`, `client.py:73-74,80-87,634-639`). Use `def` (threadpool) routes rather than `async def` in the FastAPI sidecar so synchronous `requests`/`curl_cffi` + `time.sleep` calls never block the sidecar's event loop, and set `reqwest` client timeout to `>= 120s` (`no_proxy()` on loopback).
4. **MFA State is Pinned to a Single In-Memory Python Process**:
   - `_mfa_sessions` holds a live `Garmin` object with unserializable `curl_cffi`/`requests` cookies and `_mfa_flow` (`garmin_sync.py:35-40`, `client.py:373-382,498-503`). Run the sidecar with `--workers 1` (`uvicorn --workers 1`), never multi-worker, or `POST /v1/auth/mfa` will hit a worker missing the stashed session.
5. **`JWT_WEB` Fallback Auth Writes Empty `garmin_tokens.json`**:
   - If DI OAuth token exchange fails during `_establish_session` (`client.py:832-860`), `Client` falls back to `self.jwt_web` cookie auth, leaving `self.di_token = None`. `Client.dump()` (`client.py:1048-1055`) only serializes `di_token`, `di_refresh_token`, and `di_client_id`, writing all `null`s; a subsequent `Client.load()` then fails `if not self.is_authenticated` (`client.py:1083-1084`).
6. **Multi-User Bug in `app/routers/activities.py:105` On-Demand GPS Route Backfill**:
   - `api_activity_detail` calls `get_garmin_client()` **without passing `current_user`** (`app/routers/activities.py:105`), authenticating as the bootstrap user instead of `current_user`! In Rust, pass `current_user.id` to `get_activity_bundle(current_user.id, garmin_id, true)`.
7. **Duplicate & Unused Upstream Calls Worth Pruning**:
   - `sync_daily_summary` calls both `get_stats(date_str)` and `get_user_summary(date_str)` (`garmin_sync.py:772,774`), hitting `/usersummary-service/usersummary/daily/...` twice because `get_stats` is a 1-line alias for `get_user_summary` (`garminconnect/__init__.py:654`). Likewise, `get_activity_split_summaries` (`garmin_sync.py:522`) is fetched for every new activity and discarded. The sidecar's `/daily/{cdate}` and `/bundle` endpoints eliminate both redundant round-trips automatically.
8. **Unit Quirks in Garmin Payloads**:
   - Weight in `user_profile.userData.weight` and `body_composition.dateWeightList[].weight` is in **grams** (`garmin_sync.py:882,913-915`); stride in `avgStrideLength` is in **centimeters** (`/ 100` → m, `garmin_sync.py:456`); running `directRunCadence` in detail streams is **half-cadence** (`* 2` → spm, `utils.py:116-120`); activity weather `temp`/`dewPoint` is always **Fahrenheit** (`weather.py:70-85`); calendar month path is **0-indexed (`0..11`)** (`garmin_sync.py:1388`); race `goalTime` / `completionTarget` may be in **milliseconds** (`> 86400` heuristic at `garmin_sync.py:1191,1324`).
