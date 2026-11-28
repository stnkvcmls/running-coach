-- cache value is not JSON
DELETE FROM sync_status WHERE key = 'threshold_estimate';
INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (1, 'threshold_estimate', 'not json at all', '2026-06-01 00:00:00.000000');
