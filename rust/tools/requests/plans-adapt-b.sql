-- Same wellness as plans-adapt-a.sql plus an ACTIVE soreness niggle (hard days take the "risk" cut-back) and a
-- resolved one that must not count.
DELETE FROM daily_summaries WHERE date BETWEEN '2026-06-24' AND '2026-07-12';
INSERT INTO daily_summaries (date, steps, resting_hr, stress_avg, sleep_seconds, sleep_score, body_battery_high, hrv_avg, hrv_weekly_avg, hrv_status, user_id) VALUES
 ('2026-06-24', 9000, 42, 10, 30000, 98, 100, 100, 70, 'BALANCED', 1),
 ('2026-06-25', 3000, 70, 95, 12000, 10, 5, 10, 80, 'LOW', 1),
 ('2026-06-28', 9000, 49, 25, 27000, 80, 80, 70, 70, 'BALANCED', 1),
 ('2026-06-30', 7000, 55, 60, 21600, 45, 45, 50, 70, 'UNBALANCED', 1),
 ('2026-07-01', 9000, 49, 25, 27000, 80, 80, 70, 70, 'BALANCED', 1),
 ('2026-07-02', 9000, 49, 25, 27000, 80, 80, 70, 70, 'BALANCED', 1),
 ('2026-07-04', 9000, 42, 10, 30000, 98, 100, 100, 70, 'BALANCED', 1);
INSERT INTO coach_memories (user_id, category, tag, note, active, created_at, updated_at) VALUES
 (1, 'niggle', 'left calf', 'tight since the long run', 1, '2026-06-20 08:00:00.000000', '2026-06-20 08:00:00.000000'),
 (1, 'niggle', 'old knee', 'resolved', 0, '2026-06-22 08:00:00.000000', '2026-06-22 08:00:00.000000');
