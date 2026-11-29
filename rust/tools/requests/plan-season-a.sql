-- Season plan from the profile's own goal: no calendar races, stated mileage, progressive volume.
DELETE FROM garmin_calendar_events WHERE event_type = 'race';
UPDATE athlete_profiles SET weekly_mileage_km = 55, training_volume = 'progressive', target_weekly_km = NULL, goal_race = 'Home 10K', goal_race_date = '2026-08-16';
