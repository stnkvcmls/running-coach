-- No athlete profile (apply creates one), no cache row, and runs whose curves are missing (the full recompute heals
-- them from their stored details first).
DELETE FROM athlete_profiles;
DELETE FROM sync_status WHERE key = 'threshold_estimate';
UPDATE activities SET mean_max_json = NULL WHERE laps_json IS NOT NULL;
