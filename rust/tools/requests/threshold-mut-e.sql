-- A stored curve that is valid JSON but not a dict: the original raises (500) in the estimate.
UPDATE activities SET mean_max_json = '[1, 2]' WHERE id IN (SELECT id FROM activities ORDER BY started_at DESC LIMIT 1);
