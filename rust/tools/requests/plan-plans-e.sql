-- The only plan has no generated_at (NULL), and a realignment snooze stored in compact form.
DELETE FROM training_plan_days WHERE plan_id = 1 AND id > 14;
UPDATE training_plans SET generated_at = NULL WHERE id = 1;
INSERT INTO sync_status (key, value, user_id) VALUES ('plan_realignment_dismissed_until', '20260901', 1);
