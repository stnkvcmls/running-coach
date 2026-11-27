-- Extra data for rust/tools/compare_plan.py --setup-sql: activities, calendar workouts and plan
-- day variants the seed does not have, so the training-plan match/adherence/hydration branches
-- are all reached. Run with the clock pinned after the plan (2026-07-20) so every day is past.
-- Applied to both servers' database copies.

-- 06-22 easy: a plain run, no laps -> activity totals; calendar workout 60 (9 km, open target)
INSERT INTO activities (garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_pace_min_km, user_id)
VALUES (9000001, 'running', 'easy', '2026-06-22 07:00:00.000000', 3300, 9300, 5.7, 1);
-- 06-24 easy: three runs, the nearest to the 9.5 km target wins (9600 at 18:00); 3 km is too short
INSERT INTO activities (garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_pace_min_km, user_id) VALUES
 (9000002, 'running', 'short', '2026-06-24 06:00:00.000000', 1000, 3000, 5.5, 1),
 (9000003, 'running', 'am', '2026-06-24 07:00:00.000000', 3000, 9000, 5.6, 1),
 (9000004, 'running', 'pm', '2026-06-24 18:00:00.000000', 3100, 9600, 5.6, 1);
-- 06-25 tempo: laps with a warmup, a work lap and a cooldown; calendar workout 63 (pace target 3.7 m/s)
INSERT INTO activities (garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_pace_min_km, splits_json, user_id)
VALUES (9000005, 'running', 'tempo', '2026-06-25 06:30:00.000000', 3700, 11800, 5.2,
 '{"lapDTOs": [{"distance": 2000, "duration": 660, "intensityType": "WARMUP"}, {"distance": 4000, "duration": 1080, "intensityType": "ACTIVE"}, {"distance": 4000, "duration": 1100, "intensityType": "INTERVAL"}, {"distance": 1800, "duration": 600, "intensityType": "COOLDOWN"}]}', 1);
-- 06-27 easy: a treadmill run
INSERT INTO activities (garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_pace_min_km, user_id)
VALUES (9000006, 'treadmill_running', 'treadmill', '2026-06-27 17:00:00.000000', 3400, 9500, 6.0, 1);
-- 06-28 long: a long run (calendar workout 65 has a single paced step)
INSERT INTO activities (garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_pace_min_km, user_id)
VALUES (9000007, 'running', 'long', '2026-06-28 07:00:00.000000', 8300, 24500, 5.65, 1);
-- 06-29 easy: only a bike ride -> no match
INSERT INTO activities (garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_pace_min_km, user_id)
VALUES (9000008, 'cycling', 'ride', '2026-06-29 07:00:00.000000', 3600, 25000, NULL, 1);
-- 06-30 interval: laps that line up with calendar workout 67 (6 x 800 with 400 recoveries)
INSERT INTO activities (garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_pace_min_km, splits_json, user_id)
VALUES (9000009, 'running', 'intervals', '2026-06-30 18:00:00.000000', 4300, 11800, 5.0,
 '{"lapDTOs": [{"distance": 1500, "duration": 520, "intensityType": "WARMUP"},
 {"distance": 800, "duration": 200, "intensityType": "ACTIVE"}, {"distance": 400, "duration": 150, "intensityType": "REST"},
 {"distance": 800, "duration": 203, "intensityType": "ACTIVE"}, {"distance": 400, "duration": 150, "intensityType": "REST"},
 {"distance": 800, "duration": 190, "intensityType": "ACTIVE"}, {"distance": 400, "duration": 150, "intensityType": "REST"},
 {"distance": 800, "duration": 205, "intensityType": "ACTIVE"}, {"distance": 400, "duration": 150, "intensityType": "RECOVERY"},
 {"distance": 800, "duration": 210, "intensityType": "ACTIVE"},
 {"distance": 1300, "duration": 450, "intensityType": "COOLDOWN"}]}', 1);
-- 07-01 easy: a run with a corrupt splits document -> activity totals
INSERT INTO activities (garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_pace_min_km, splits_json, user_id)
VALUES (9000010, 'running', 'bad splits', '2026-07-01 07:00:00.000000', 3000, 8000, 5.9, 'not json', 1);
-- 07-02 tempo: a run too short for the 11.5 km target (below half) -> no match
INSERT INTO activities (garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_pace_min_km, user_id)
VALUES (9000011, 'running', 'too short', '2026-07-02 07:00:00.000000', 1500, 5000, 5.0, 1);
-- 07-04 easy: two runs at the same distance and start: the first row wins
INSERT INTO activities (garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_pace_min_km, user_id) VALUES
 (9000012, 'running', 'twin a', '2026-07-04 07:00:00.000000', 3000, 9500, 5.5, 1),
 (9000013, 'running', 'twin b', '2026-07-04 07:00:00.000000', 3000, 9500, 5.6, 1);
-- 07-06 easy .. 07-19: no calendar workout from 07-08 on, so the plan day itself is translated
-- 07-08 easy, 07-09 tempo (pace target), 07-12 long, 07-14 interval (laps), 07-16 tempo: all with runs
INSERT INTO activities (garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_pace_min_km, splits_json, user_id) VALUES
 (9000014, 'running', 'easy', '2026-07-08 07:00:00.000000', 3300, 9400, 5.75, NULL, 1),
 (9000015, 'running', 'tempo', '2026-07-09 07:00:00.000000', 3200, 11700, 4.7,
  '{"lapDTOs": [{"distance": 2000, "duration": 640, "intensityType": "WARMUP"}, {"distance": 7100, "duration": 1900, "intensityType": "ACTIVE"}, {"distance": 2600, "duration": 800, "intensityType": "COOLDOWN"}]}', 1),
 (9000016, 'running', 'long', '2026-07-12 07:00:00.000000', 8000, 23000, 5.8, NULL, 1),
 (9000017, 'running', 'intervals', '2026-07-14 07:00:00.000000', 3900, 9800, 4.9,
  '{"lapDTOs": [{"distance": 1800, "duration": 600, "intensityType": "WARMUP"},
  {"distance": 1000, "duration": 255, "intensityType": "ACTIVE"}, {"distance": 150, "duration": 90, "intensityType": "REST"},
  {"distance": 1000, "duration": 250, "intensityType": "ACTIVE"}, {"distance": 150, "duration": 90, "intensityType": "REST"},
  {"distance": 1000, "duration": 262, "intensityType": "ACTIVE"}, {"distance": 150, "duration": 90, "intensityType": "REST"},
  {"distance": 1000, "duration": 270, "intensityType": "ACTIVE"}, {"distance": 150, "duration": 90, "intensityType": "REST"},
  {"distance": 1000, "duration": 280, "intensityType": "ACTIVE"}, {"distance": 1800, "duration": 620, "intensityType": "COOLDOWN"}]}', 1),
 (9000018, 'running', 'tempo2', '2026-07-16 07:00:00.000000', 3300, 11000, 4.7, '{"lapDTOs": []}', 1);
-- 07-07 interval: strings that Python's float() accepts in a hand-made calendar workout
UPDATE garmin_calendar_events SET raw_json = '{"steps": [{"stepType": "interval", "endCondition": "time", "endConditionValue": "600", "targetType": "pace", "targetValueOne": 3.0, "targetValueTwo": 3.4}]}' WHERE id = 73;
INSERT INTO activities (garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_pace_min_km, user_id)
VALUES (9000019, 'running', 'hand made', '2026-07-07 07:00:00.000000', 3000, 9000, 5.0, 1);
-- 06-23 (the seed's matched interval day): leave it. 07-05 long has a calendar event with garbage
UPDATE garmin_calendar_events SET raw_json = 'garbage' WHERE date = '2026-07-05' AND event_type = 'workout';
INSERT INTO activities (garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_pace_min_km, user_id)
VALUES (9000020, 'running', 'long2', '2026-07-05 07:00:00.000000', 8000, 23500, 5.7, 1);

-- Day variants: strength with routines (progressive sets by week), cross, race, unknown routine
UPDATE training_plan_days SET workout_type = 'strength', routine_id = 'core-stability', target_distance_m = NULL, target_pace_min_km = NULL WHERE id = 5;
UPDATE training_plan_days SET workout_type = 'strength', routine_id = 'hip-glute', target_distance_m = NULL, target_pace_min_km = NULL WHERE id = 12;
UPDATE training_plan_days SET workout_type = 'cross', routine_id = 'bogus-routine', target_distance_m = NULL, target_pace_min_km = NULL WHERE id = 19;
UPDATE training_plan_days SET workout_type = 'strength', routine_id = 'full-body', target_distance_m = NULL, target_pace_min_km = NULL WHERE id = 26;
UPDATE training_plan_days SET workout_type = 'race', target_distance_m = 10000, target_pace_min_km = 4.0, description = 'Spring 10K Tune-up. Go.' WHERE id = 20;
UPDATE training_plan_days SET routine_id = 'mobility-recovery', week_theme = 'Recovery week' WHERE id = 22;
UPDATE training_plan_days SET target_pace_min_km = NULL WHERE id = 25;
UPDATE training_plan_days SET target_distance_m = 0 WHERE id = 17;
UPDATE training_plan_days SET target_distance_m = 30000, target_pace_min_km = 6.5, notes = NULL WHERE id = 28;
INSERT INTO activities (garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_pace_min_km, user_id) VALUES
 (9000021, 'strength_training', 'gym', '2026-06-26 18:00:00.000000', 2400, NULL, NULL, 1),
 (9000022, 'strength_training', 'gym', '2026-07-03 18:00:00.000000', 2400, NULL, NULL, 1),
 (9000023, 'lap_swimming', 'swim', '2026-07-10 18:00:00.000000', 2400, 1500, NULL, 1),
 (9000024, 'running', 'race', '2026-07-11 09:00:00.000000', 2450, 10050, 4.05, 1),
 (9000025, 'running', 'easy', '2026-07-17 09:00:00.000000', 2450, 10050, 4.05, 1),
 (9000026, 'running', 'long', '2026-07-19 07:00:00.000000', 9000, 29000, 6.2, 1);
-- A hot run in the week before the pin: heat stress raises the fluid advice on long days
INSERT INTO activities (garmin_id, activity_type, name, started_at, duration_sec, distance_m, avg_pace_min_km, weather_json, user_id)
VALUES (9000027, 'running', 'hot', '2026-07-18 08:00:00.000000', 3000, 10000, 5.0, '{"temp": 95, "dewPoint": 70}', 1);
UPDATE athlete_profiles SET weight_kg = 82.5;
