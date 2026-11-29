-- Season plan reuse: a stored plan whose goal is the current one is returned as is; baseline from the last 4 weeks of runs, gradual volume.
UPDATE athlete_profiles SET weekly_mileage_km = NULL, target_weekly_km = NULL, training_volume = 'gradual';
INSERT INTO season_plans (id, user_id, generated_at, start_date, goal_race_title, goal_race_date, goal_race_distance_m, goal_race_source, peak_weekly_km) VALUES (51, 1, '2026-06-01 10:00:00.000000', '2026-06-08', 'Berlin Marathon', '2026-09-21', 42195, 'garmin_calendar', 70);
INSERT INTO season_plan_weeks (user_id, season_plan_id, week_number, week_start, phase, target_weekly_km, notes) VALUES (1, 51, 2, '2026-06-15', 'base', NULL, NULL), (1, 51, 1, '2026-06-08', 'base', 55.5, 'first');
