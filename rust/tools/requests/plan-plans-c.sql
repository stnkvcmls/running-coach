-- plan_weeks is NULL on the newest plan: the original cannot validate its own response (500).
INSERT INTO training_plans (id, user_id, generated_at, week_start, plan_weeks, phase, overview, raw_json) VALUES
 (5, 1, '2026-06-23 17:30:00.000000', '2026-06-29', NULL, 'x', NULL, NULL);
