-- Season plan with no A-priority race (nearest upcoming wins), stated peak, a stale stored plan.
DELETE FROM garmin_calendar_events WHERE id = 76;
UPDATE athlete_profiles SET target_weekly_km = 90, weekly_mileage_km = NULL, training_volume = 'gradual';
INSERT INTO season_plans (id, user_id, generated_at, start_date, goal_race_title, goal_race_date, goal_race_distance_m, goal_race_source, peak_weekly_km) VALUES (50, 1, '2026-05-01 10:00:00.000000', '2026-05-04', 'Old goal', '2026-06-01', 10000, 'garmin_calendar', 60);
INSERT INTO season_plan_weeks (user_id, season_plan_id, week_number, week_start, phase, target_weekly_km, notes) VALUES (1, 50, 1, '2026-05-04', 'base', 50, 'old');
