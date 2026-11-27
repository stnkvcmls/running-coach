"""Print the state that write requests can change, as stable ordered text.

Only small mutable tables (not the 3-year activity/summary history) so each recorded
case stays small.
"""
import sqlite3
from pathlib import Path

db = Path(__file__).resolve().parents[1] / ".record" / "running_coach.db"
con = sqlite3.connect(db)
TABLES = ["users", "athlete_profiles", "coach_memories", "daily_checkins", "chat_messages",
          "push_subscriptions", "sync_status", "zone_configs", "metric_zones", "ai_jobs"]
existing = {r[0] for r in con.execute("select name from sqlite_master where type='table'")}
for t in TABLES:
    if t not in existing:
        print(f"## {t} (absent)")
        continue
    cols = [r[1] for r in con.execute(f"pragma table_info({t})")]
    rows = con.execute(f"select * from {t} order by 1").fetchall()
    print(f"## {t} ({len(rows)} rows) {cols}")
    for r in rows:
        print(r)
print("## activities.rpe")
for r in con.execute("select id, rpe from activities where rpe is not null order by id"):
    print(r)
print("## counts")
for t in ("activities", "daily_summaries", "insights", "training_plans", "training_plan_days"):
    print(t, con.execute(f"select count(*) from {t}").fetchone()[0])
