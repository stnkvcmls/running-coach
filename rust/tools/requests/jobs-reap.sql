-- Jobs left 'running' by a previous process (rust/tools/compare_jobs.py --setup-sql): both servers reap them at startup
-- (older_than_minutes=0): retry-eligible ones go back to pending (and are then run), exhausted ones fail, one with no
-- started_at is reaped too, and one claimed "in the future" is NOT (started_at >= cutoff).
-- The seed has no ai_jobs table (the app's alembic upgrade creates it at startup, and skips it when it exists), so create it the
-- way migration h1i2j3k4l5m6 does, to have rows in it BEFORE the first startup reap.
CREATE TABLE ai_jobs (
  id INTEGER NOT NULL, user_id INTEGER NOT NULL, task_type VARCHAR(50) NOT NULL, payload_json TEXT, status VARCHAR(20) NOT NULL,
  attempts INTEGER NOT NULL, max_attempts INTEGER NOT NULL, error_message TEXT, created_at DATETIME, updated_at DATETIME,
  started_at DATETIME, completed_at DATETIME, PRIMARY KEY (id));
CREATE INDEX ix_ai_jobs_user_id ON ai_jobs (user_id);
CREATE INDEX ix_ai_jobs_status ON ai_jobs (status);
CREATE INDEX ix_ai_jobs_created_at ON ai_jobs (created_at);
INSERT INTO ai_jobs (id, user_id, task_type, payload_json, status, attempts, max_attempts, created_at, updated_at, started_at) VALUES
  (1, 1, 'analyze_activity', '{"activity_id": 877}', 'running', 1, 3, '2026-06-23 17:00:00.000000', '2026-06-23 17:00:00.000000', '2026-06-23 17:00:01.000000'),
  (2, 1, 'analyze_activity', '{"activity_id": 876}', 'running', 3, 3, '2026-06-23 17:00:02.000000', '2026-06-23 17:00:02.000000', '2026-06-23 17:00:03.000000'),
  (3, 1, 'mystery', '{}', 'running', 2, 3, '2026-06-23 17:00:04.000000', '2026-06-23 17:00:04.000000', NULL),
  (4, 1, 'analyze_activity', '{"activity_id": 875}', 'running', 1, 3, '2026-06-23 17:00:05.000000', '2026-06-23 17:00:05.000000', '2030-01-01 00:00:00.000000'),
  (5, 1, 'analyze_feedback', '{"activity_id": 874}', 'done', 1, 3, '2026-06-23 17:00:06.000000', '2026-06-23 17:00:06.000000', '2026-06-23 17:00:07.000000'),
  (6, 1, 'analyze_activity', '{"activity_id": 873}', 'failed', 3, 3, '2026-06-23 17:00:08.000000', '2026-06-23 17:00:08.000000', '2026-06-23 17:00:09.000000');
