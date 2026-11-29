-- Setup for plans-adapt.txt (no niggle): wellness for the seed plan days so that every readiness band occurs.
-- Plan day ids: 1 = 06-22 (Mon easy), 2 interval, 3 easy, 4 tempo, 5 rest, 6 easy, 7 = 06-28 long, then weekly.
DELETE FROM daily_summaries WHERE date BETWEEN '2026-06-24' AND '2026-07-12';
INSERT INTO daily_summaries (date, steps, resting_hr, stress_avg, sleep_seconds, sleep_score, body_battery_high, hrv_avg, hrv_weekly_avg, hrv_status, user_id) VALUES
 ('2026-06-24', 9000, 42, 10, 30000, 98, 100, 100, 70, 'BALANCED', 1),   -- easy day, excellent: upgrade
 ('2026-06-25', 3000, 70, 95, 12000, 10, 5, 10, 80, 'LOW', 1),           -- tempo day, very low: rest
 ('2026-06-26', 9000, 49, 25, 27000, 80, 80, 70, 70, 'BALANCED', 1),     -- rest day
 ('2026-06-27', 9000, 42, 10, 30000, 98, 100, 100, 70, 'BALANCED', 1),   -- easy day, excellent
 ('2026-06-28', 9000, 49, 25, 27000, 80, 80, 70, 70, 'BALANCED', 1),     -- long day, good
 ('2026-06-30', 7000, 55, 60, 21600, 45, 45, 50, 70, 'UNBALANCED', 1),   -- interval day, fair
 ('2026-07-01', 9000, 49, 25, 27000, 80, 80, 70, 70, 'BALANCED', 1),     -- easy day, good: no upgrade
 ('2026-07-02', 9000, 49, 25, 27000, 80, 80, 70, 70, 'BALANCED', 1),     -- tempo day, good (check-in below)
 ('2026-07-04', 9000, 42, 10, 30000, 98, 100, 100, 70, 'BALANCED', 1),   -- easy day, excellent
 ('2026-07-05', 9000, 49, 25, 27000, 80, 80, 70, 70, 'BALANCED', 1),     -- long day, good
 ('2026-07-07', 7000, 55, 60, 21600, 45, 45, 50, 70, 'UNBALANCED', 1),   -- interval day, fair
 ('2026-07-09', 3000, 70, 95, 12000, 10, 5, 10, 80, 'LOW', 1);           -- tempo day, very low
INSERT INTO daily_checkins (user_id, date, soreness, energy, mood, created_at) VALUES
 (1, '2026-07-02', 1, 4, 4, '2026-07-02 06:00:00.000000'),
 (1, '2026-07-05', 4, 2, 4, '2026-07-05 06:00:00.000000'),
 (1, '2026-07-04', 5, 5, 5, '2026-07-04 06:00:00.000000');
INSERT INTO sync_status (user_id, key, value, updated_at) VALUES (1, 'plan_adaptation_dismissed:6', '1', '2026-06-23 00:00:00.000000');
