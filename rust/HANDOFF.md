# Handoff (2026-11-27) — load the `rust-anything` skill, read MAP.md first

**Where the port stands:** setup done, no unit ported. Front door (`rust/app`, axum proxy to the Python original) replays 120/120; fallback rate 100%.

**Next:** claim a first router group in MAP.md and port it (suggested order: pure-logic modules `training_load`, `pacing`, `intensity`, `threshold`, `adherence`, `nutrition`, `records`, `streams`, `plan_days`, `utils`, then persistence/models, then routers).

**Open / blocked**
- Research written by Gemini 2026-11-27: `fernet.md`, `jwt-cloudflare-access.md`, `web-push.md`. Repo facts and crate versions verified; crate feature/API-behaviour claims are not. Verify the ones you rely on before auth, Garmin-credential and push routes.
- Written by Gemini, UNVERIFIED beyond a spot-check of the scheduler table: `anthropic.md`, `gemini.md`, `apscheduler.md`, `pytz.md`, `garminconnect.md`. Read the one you depend on and check its citations; docs.rs claims (tokio-cron-scheduler weekday numbering, chrono-tz `case-insensitive`, MissedTickBehavior) were not verified.
- Gemini (agy) works only in `--mode accept-edits` with no shell; `--yolo` was refused by the permission classifier. Use it for file-writing tasks, not for anything that needs commands.
- Garmin/AI/push/weather paths are not exercised by the recording (no creds; ADR-010).

**How to run things**
- Original for recording/replay: `.venv2/Scripts/python.exe rust/tools/run_original.py` (clock pinned, throwaway DB).
- Re-record: `rust/tools/record.sh` ONLY (never bare `app record .`).
- Replay: `rust-anything app replay .` (original: 120/120 stable).
- Decisions: `rust/DECISIONS.md` ADR-001..010. Plan: `tasks/todo.md` (bottom).
