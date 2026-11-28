-- Other shapes of run data: Garmin lactate-threshold values (and junk raw_json), treadmill curves, other activity
-- types, activities without a start time / max HR, curves that are not JSON.
UPDATE activities SET raw_json = '{"lactateThresholdBpmValue": 168, "other": 1}'
 WHERE id IN (SELECT id FROM activities ORDER BY started_at DESC LIMIT 1 OFFSET 3);
UPDATE activities SET raw_json = '[1, 2]' WHERE id IN (SELECT id FROM activities ORDER BY started_at DESC LIMIT 1 OFFSET 5);
UPDATE activities SET raw_json = '{bad json' WHERE id IN (SELECT id FROM activities ORDER BY started_at DESC LIMIT 1 OFFSET 7);
UPDATE activities SET raw_json = '{"lactateThresholdHeartRate": 300.5, "x": null}'
 WHERE id IN (SELECT id FROM activities ORDER BY started_at DESC LIMIT 1 OFFSET 9);
UPDATE activities SET mean_max_json = json_set(mean_max_json, '$.is_treadmill', json('true')) WHERE id % 5 = 0;
UPDATE activities SET activity_type = 'treadmill_running' WHERE id % 11 = 0;
UPDATE activities SET activity_type = 'cycling' WHERE id % 13 = 0;
UPDATE activities SET activity_type = NULL WHERE id % 53 = 0;
UPDATE activities SET started_at = NULL WHERE id % 97 = 0;
UPDATE activities SET max_hr = NULL WHERE id % 17 = 0;
UPDATE activities SET mean_max_json = 'not json' WHERE id % 29 = 0;
UPDATE activities SET mean_max_json = '' WHERE id % 37 = 0;
