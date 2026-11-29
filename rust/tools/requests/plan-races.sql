-- Race pacing scenarios for rust/tools/compare_plan.py --setup-sql (clock pinned 2026-06-23 and later).
-- The seed's mean-max curves stop at 60 s, so the CV model never fits; this gives the last runs
-- real gap-speed frontiers, a treadmill run, junk keys, and races with no goal time.

-- Frontiers (the five most recent runs; a different curve each, so recency weights matter)
UPDATE activities SET mean_max_json = json_set(mean_max_json, '$.gap_speed', json('{"120": 4.95, "300": 4.62, "600": 4.47, "1200": 4.31, "1800": 4.26, "2400": 4.21}'))
 WHERE id IN (SELECT id FROM activities WHERE activity_type LIKE '%run%' ORDER BY started_at DESC LIMIT 1 OFFSET 0);
UPDATE activities SET mean_max_json = json_set(mean_max_json, '$.gap_speed', json('{"120": 4.90, "300": 4.70, "600": 4.40, "1200": 4.35, "1800": 4.20}'))
 WHERE id IN (SELECT id FROM activities WHERE activity_type LIKE '%run%' ORDER BY started_at DESC LIMIT 1 OFFSET 3);
UPDATE activities SET mean_max_json = json_set(mean_max_json, '$.gap_speed', json('{"abc": 9, "3_00": 4.68, "600": null, "900": "4.4", " 1500 ": 4.28, "60": 9.9, "5000": 9.9, "2400": [1]}'))
 WHERE id IN (SELECT id FROM activities WHERE activity_type LIKE '%run%' ORDER BY started_at DESC LIMIT 1 OFFSET 7);
-- a treadmill run with a faster (but excluded) pace frontier
UPDATE activities SET activity_type = 'treadmill_running', mean_max_json = json_set(mean_max_json, '$.is_treadmill', json('true'), '$.gap_speed', json('{"120": 6.0, "600": 5.9, "1800": 5.8}'))
 WHERE id IN (SELECT id FROM activities WHERE activity_type LIKE '%run%' ORDER BY started_at DESC LIMIT 1 OFFSET 11);
-- an older, slower run and a non-run with a great curve (ignored)
UPDATE activities SET mean_max_json = json_set(mean_max_json, '$.gap_speed', json('{"120": 4.4, "600": 4.0, "2400": 3.8}'))
 WHERE id IN (SELECT id FROM activities WHERE activity_type LIKE '%run%' ORDER BY started_at DESC LIMIT 1 OFFSET 30);
INSERT INTO activities (garmin_id, activity_type, name, started_at, distance_m, mean_max_json, user_id)
VALUES (9100001, 'cycling', 'ride', '2026-06-20 07:00:00.000000', 40000, '{"gap_speed": {"120": 9.0, "600": 9.0}}', 1);

-- Weather for the "estimated conditions" prefill (last 14 days, newest five rows count)
INSERT INTO activities (garmin_id, activity_type, name, started_at, distance_m, avg_pace_min_km, weather_json, user_id) VALUES
 (9100002, 'running', 'w1', '2026-06-23 06:00:00.000000', 8000, 5.0, '{"temp": 77, "dewPoint": 59}', 1),
 (9100003, 'running', 'w2', '2026-06-22 06:00:00.000000', 8000, 5.0, '{"temperature": "86", "dew_point": 64.4}', 1),
 (9100004, 'running', 'w3', '2026-06-21 06:00:00.000000', 8000, 5.0, '{"temp": "abc", "dewPoint": 50}', 1),
 (9100005, 'running', 'w4', '2026-06-20 06:00:00.000000', 8000, 5.0, '{"dew_point": 50}', 1),
 (9100006, 'running', 'w5', '2026-06-19 06:00:00.000000', 8000, 5.0, 'not json', 1),
 (9100007, 'running', 'w6', '2026-06-18 06:00:00.000000', 8000, 5.0, '{"apparentTemperature": 41, "temp": null}', 1),
 (9100008, 'running', 'w7', '2026-06-10 06:00:00.000000', 8000, 5.0, '{"temp": 100}', 1);

-- Races: no goal time (-> predicted), goal 0, no distance, no title, a workout id
UPDATE garmin_calendar_events SET goal_time_sec = NULL WHERE id IN (75, 76);
INSERT INTO garmin_calendar_events (id, garmin_id, event_type, date, title, distance_m, distance_label, goal_time_sec, priority, user_id) VALUES
 (90, 'race-90', 'race', '2026-10-01', 'No distance', 0, 'None', 3000, 'C', 1),
 (91, 'race-91', 'race', '2026-10-02', NULL, 5000, NULL, NULL, NULL, 1),
 (92, 'race-92', 'race', '2026-10-03', 'Half, goal 0', 21097.5, 'Half', 0, 'B', 1),
 (93, 'race-93', 'race', '2026-10-04', 'Odd distance', 15000, '15K', NULL, 'B', 1),
 (94, 'race-94', 'race', '2026-10-05', 'Null distance', NULL, '?', 4000, 'B', 1),
 (95, 'race-95', 'race', '2026-10-06', 'Other user', 10000, '10K', 2400, 'B', 2),
 (96, 'race-96', 'race', '2026-10-07', 'Marathon 2', 42195, 'Marathon', NULL, 'B', 1);
