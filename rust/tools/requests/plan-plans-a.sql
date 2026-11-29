-- A newer plan with awkward days: out-of-order rows, a missing week number, two days on one date,
-- a day owned by another user, strength routines late in the plan, long runs around the 1 h
-- fuelling threshold, a long run without pace, and activities to match some of them.
INSERT INTO training_plans (id, user_id, generated_at, week_start, plan_weeks, phase, overview, raw_json) VALUES
 (3, 1, '2026-06-23 16:00:00.000000', '2026-06-22', 5, 'peak', NULL, NULL);
INSERT INTO training_plan_days (id, plan_id, day_date, day_of_week, week_number, workout_type, target_distance_m, target_pace_min_km, target_pace_display, description, notes, week_theme, user_id, routine_id) VALUES
 (103, 3, '2026-06-24', 'Wednesday', 1, 'easy', 8000, 5.0, '5:00/km', 'Easy. Relaxed.', NULL, 'Second', 1, NULL),
 (101, 3, '2026-06-22', 'Monday', 1, 'tempo', 12000, 4.5, '4:30/km', NULL, 'Warm up well', 'First', 1, NULL),
 (102, 3, '2026-06-23', 'Tuesday', 1, 'rest', NULL, NULL, NULL, NULL, NULL, 'Third', 1, NULL),
 (105, 3, '2026-06-30', 'Tuesday', 3, 'interval', 9000, 4.9, '4:54/km', 'Hills', NULL, 'Build', 1, NULL),
 (106, 3, '2026-06-30', 'Tuesday', 3, 'easy', 5000, 5.5, '5:30/km', 'Double day', NULL, NULL, 1, NULL),
 (107, 3, '2026-07-01', 'Wednesday', 3, 'long', 12000, 5.0, '5:00/km', 'Exactly one hour', NULL, 'Build', 1, NULL),
 (108, 3, '2026-07-02', 'Thursday', 3, 'long', 8000, 5.0, '5:00/km', 'Under an hour', NULL, 'Build', 1, NULL),
 (109, 3, '2026-07-03', 'Friday', 3, 'long', 25000, NULL, NULL, 'No pace', NULL, 'Build', 1, NULL),
 (110, 3, '2026-07-04', 'Saturday', 3, 'long', 21097.5, 6.0, '6:00/km', 'Half-ish', NULL, 'Build', 1, NULL),
 (111, 3, '2026-07-06', 'Monday', 5, 'strength', NULL, NULL, NULL, 'Gym', NULL, 'Late', 1, 'running-base'),
 (112, 3, '2026-07-07', 'Tuesday', 5, 'strength', NULL, NULL, NULL, NULL, NULL, 'Late', 1, 'lower-leg'),
 (113, 3, '2026-07-08', 'Wednesday', 6, 'cross', NULL, NULL, NULL, 'Bike', NULL, NULL, 1, 'core-stability'),
 (114, 3, '2026-07-09', 'Thursday', 9, 'strength', NULL, NULL, NULL, NULL, NULL, NULL, 1, 'mobility-recovery'),
 (115, 3, '2026-07-10', 'Friday', 4, 'rest', NULL, NULL, NULL, NULL, NULL, 'Elsewhere', 2, NULL);
INSERT INTO activities (garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_pace_min_km, user_id) VALUES
 (9200001, 'running', 'tempo too short', '2026-06-22 07:00:00.000000', 2000, 5000, 5.0, 1),
 (9200002, 'trail_running', 'easy', '2026-06-24 07:00:00.000000', 2400, 8000, 5.0, 1),
 (9200003, 'running', 'a', '2026-06-30 07:00:00.000000', 2400, 9000, 4.9, 1),
 (9200004, 'running', 'b', '2026-06-30 17:00:00.000000', 1700, 5000, 5.4, 1),
 (9200005, 'running', 'long hour', '2026-07-01 07:00:00.000000', 3600, 12000, 5.0, 1),
 (9200006, 'hiking', 'walk', '2026-07-08 07:00:00.000000', 3600, 5000, NULL, 1),
 (9200007, 'strength_training', 'gym', '2026-07-06 18:00:00.000000', 3000, NULL, NULL, 1),
 (9200008, 'indoor_cycling', 'bike', '2026-07-08 18:00:00.000000', 3000, 20000, NULL, 1);
