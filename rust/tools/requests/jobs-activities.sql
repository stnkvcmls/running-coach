-- Extra activities for the job comparisons (rust/tools/compare_jobs.py --setup-sql): the seed holds only runs of user 1.
-- Each is a copy of a seed run with another id/type/owner/name; the names ("ZZ ...") are what the stub rules match on.
INSERT OR IGNORE INTO users (id, email, full_name) VALUES (2, 'other@localhost', 'Other Runner');

CREATE TEMP TABLE t AS SELECT * FROM activities WHERE id = 877;
UPDATE t SET id = 9001, garmin_id = 900001, activity_type = 'cycling', name = 'ZZ cycling', ai_analyzed = 0;
INSERT INTO activities SELECT * FROM t;
DROP TABLE t;

CREATE TEMP TABLE t AS SELECT * FROM activities WHERE id = 876;
UPDATE t SET id = 9002, garmin_id = 900002, user_id = 2, name = 'ZZ other-user', ai_analyzed = 0;
INSERT INTO activities SELECT * FROM t;
DROP TABLE t;

CREATE TEMP TABLE t AS SELECT * FROM activities WHERE id = 875;
UPDATE t SET id = 9003, garmin_id = 900003, name = 'ZZ bare', ai_analyzed = 0, splits_json = NULL, laps_json = NULL,
  hr_zones_json = NULL, distance_m = NULL, avg_hr = NULL, avg_pace_min_km = NULL, weather_json = NULL, raw_json = NULL;
INSERT INTO activities SELECT * FROM t;
DROP TABLE t;

CREATE TEMP TABLE t AS SELECT * FROM activities WHERE id = 874;
UPDATE t SET id = 9004, garmin_id = 900004, activity_type = 'trail_running', name = 'ZZ trail', ai_analyzed = 0;
INSERT INTO activities SELECT * FROM t;
DROP TABLE t;

-- activities for the error scenarios: one per provider failure, matched by name in the prompt
CREATE TEMP TABLE t AS SELECT * FROM activities WHERE id = 873;
UPDATE t SET id = 9101, garmin_id = 910001, name = 'ZZ429', ai_analyzed = 0;
INSERT INTO activities SELECT * FROM t;
UPDATE t SET id = 9102, garmin_id = 910002, name = 'ZZ500';
INSERT INTO activities SELECT * FROM t;
UPDATE t SET id = 9103, garmin_id = 910003, name = 'ZZ401';
INSERT INTO activities SELECT * FROM t;
UPDATE t SET id = 9104, garmin_id = 910004, name = 'ZZ400';
INSERT INTO activities SELECT * FROM t;
UPDATE t SET id = 9105, garmin_id = 910005, name = 'ZZ529';
INSERT INTO activities SELECT * FROM t;
UPDATE t SET id = 9106, garmin_id = 910006, name = 'ZZ429-once';
INSERT INTO activities SELECT * FROM t;
UPDATE t SET id = 9107, garmin_id = 910007, name = 'ZZ-empty';
INSERT INTO activities SELECT * FROM t;
UPDATE t SET id = 9108, garmin_id = 910008, name = 'ZZ413';
INSERT INTO activities SELECT * FROM t;
UPDATE t SET id = 9109, garmin_id = 910009, name = 'ZZ-slow';
INSERT INTO activities SELECT * FROM t;
DROP TABLE t;

-- feedback on three activities
UPDATE activities SET feedback_rating = 'bad', feedback_tags = '["too hot", "cramps"]', feedback_text = 'Legs were "dead" after 5 km' WHERE id = 872;
UPDATE activities SET feedback_rating = 'good' WHERE id = 871;
UPDATE activities SET feedback_rating = 'bad', feedback_tags = 'not json', feedback_text = '' WHERE id = 870;
UPDATE activities SET feedback_rating = 'bad', feedback_tags = '[]' , feedback_text = 'only a comment' WHERE id = 869;
UPDATE activities SET feedback_rating = 'meh', feedback_text = 'ignored' WHERE id = 868;
