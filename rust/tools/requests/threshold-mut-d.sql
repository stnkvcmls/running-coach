-- Hard efforts and no stream data anywhere: the heart-rate estimate falls to sustained efforts / percent of max HR.
UPDATE activities SET laps_json = NULL;
UPDATE activities SET avg_hr = 172, duration_sec = 3600 WHERE id % 3 = 0;
UPDATE activities SET avg_hr = NULL WHERE id % 7 = 0;
UPDATE activities SET duration_sec = NULL WHERE id % 19 = 0;
