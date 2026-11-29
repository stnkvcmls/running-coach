"""Generate rust/tools/inputs.jsonl: HTTP request cases for `rust-anything app record --http`.

Ids come from the seeded DB (perf/perf.db, clock pinned 2026-06-23). Cases share one server
run and one DB, and replay runs them in name order, so the name prefix fixes the order:
a- reads, then b- writes (and reads of what they changed).
"""
import json
import sqlite3
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
con = sqlite3.connect(ROOT / "perf" / "perf.db")


def ids(sql):
    return [r[0] for r in con.execute(sql)]


act = ids("select id from activities order by id")
act_ids = [act[0], act[len(act) // 2], act[-1]]
day_all = ids("select id from daily_summaries order by id")
day_ids = [day_all[0], day_all[500], day_all[-1]]
events = ids("select id from garmin_calendar_events order by id")[:2]

cases = []
PREFIX = "a-"
_n = [0]


def add(name, method, path, body=None):
    _n[0] += 1
    c = {"name": f"{PREFIX}{_n[0]:03d}-{name}", "method": method, "path": path}
    if body is not None:
        c["headers"] = {"content-type": "application/json"}
        c["body"] = json.dumps(body, ensure_ascii=True)
    cases.append(c)


A = "/api/v1"
# --- reads: defaults + parameter variants + error paths ---
for p in ["/me", "/settings", "/ai-config", "/athlete-profile", "/zones", "/today", "/training-plan",
          "/training-plan/realignment-status", "/training-load", "/threshold-estimate", "/season-plan",
          "/strength-routines", "/coach-memory", "/chat", "/insights", "/health-detail", "/aerobic-trends",
          "/intensity-trends", "/wellness-trends", "/performance-curve", "/personal-records", "/calendar",
          "/calendar/week", "/activities", "/daily-summaries", "/notification-preferences",
          "/push/vapid-public-key", "/garmin-credentials/status", "/export/activities", "/export/insights"]:
    add("get" + p.replace("/", "-"), "GET", A + p)


def slug(q):
    return q.replace("&", "-").replace("=", "_")


for q in ["page=2&limit=5", "type=running", "type=nope", "limit=0", "page=-1", "limit=abc"]:
    add("get-activities-" + slug(q), "GET", f"{A}/activities?{q}")
for q in ["page=3&limit=10", "limit=1000"]:
    add("get-daily-summaries-" + slug(q), "GET", f"{A}/daily-summaries?{q}")
for q in ["days=30", "days=365", "date=2026-06-01", "date=bad", "date=2026-06-23&days=14"]:
    add("get-training-load-" + slug(q), "GET", f"{A}/training-load?{q}")
for q in ["date=2026-06-10", "date=2026-06-24", "date=garbage"]:
    add("get-today-" + slug(q), "GET", f"{A}/today?{q}")
for q in ["month=2026-06", "month=2026-07", "month=bad"]:
    add("get-calendar-" + slug(q), "GET", f"{A}/calendar?{q}")
add("get-calendar-week-date", "GET", f"{A}/calendar/week?date=2026-06-17")
for d in (7, 30, 180):
    for r in ("aerobic-trends", "wellness-trends", "intensity-trends", "personal-records", "performance-curve"):
        add(f"get-{r}-days_{d}", "GET", f"{A}/{r}?days={d}")
add("get-intensity-trends-power", "GET", f"{A}/intensity-trends?zone_type=power")
add("get-performance-curve-compare", "GET", f"{A}/performance-curve?days=90&compare=prev")
add("get-insights-limit", "GET", f"{A}/insights?limit=5")
add("get-insights-category", "GET", f"{A}/insights?category=weekly_review")
add("get-chat-limit", "GET", f"{A}/chat?limit=5")
add("get-export-activities-json", "GET", f"{A}/export/activities?format=json")
add("get-export-insights-json", "GET", f"{A}/export/insights?format=json")
for i in act_ids:
    add(f"get-activity-{i}", "GET", f"{A}/activities/{i}")
add("get-activity-missing", "GET", f"{A}/activities/999999")
add("get-activity-bad-id", "GET", f"{A}/activities/abc")
for i in day_ids:
    add(f"get-daily-summary-{i}", "GET", f"{A}/daily-summaries/{i}")
add("get-daily-summary-missing", "GET", f"{A}/daily-summaries/999999")
for i in events:
    add(f"get-calendar-event-{i}", "GET", f"{A}/calendar-events/{i}")
add("get-calendar-event-missing", "GET", f"{A}/calendar-events/999999")
add("get-job-missing", "GET", f"{A}/jobs/999999")
add("get-pacing-missing-race", "GET", f"{A}/races/999999/pacing")
# non-ASCII / emoji on REAL routes (the semantic traps that matter for the port)
add("get-activities-type-nonascii", "GET", f"{A}/activities?type=%C3%BCber")
add("get-insights-category-emoji", "GET", f"{A}/insights?category=%F0%9F%8F%83")
add("get-today-date-emoji", "GET", f"{A}/today?date=2026-06-%F0%9F%8F%83")
add("get-calendar-month-nonascii", "GET", f"{A}/calendar?month=%D0%B8%D1%8E%D0%BD")
add("get-unknown-api-route", "GET", f"{A}/does-not-exist")
add("get-sw-js", "GET", "/sw.js")
add("get-spa-fallback", "GET", "/some/client/route")

# --- writes (side effects; later reads see them) ---
PREFIX = "b-"
add("patch-rpe-ok", "PATCH", f"{A}/activities/{act_ids[-1]}/rpe", {"rpe": 7})
add("patch-rpe-out-of-range", "PATCH", f"{A}/activities/{act_ids[-1]}/rpe", {"rpe": 11})
add("patch-rpe-missing-activity", "PATCH", f"{A}/activities/999999/rpe", {"rpe": 5})
add("post-daily-checkin", "POST", f"{A}/daily-checkin",
    {"soreness": 2, "energy": 4, "mood": 3, "soreness_note": "calves tight"})
add("post-daily-checkin-invalid", "POST", f"{A}/daily-checkin", {"soreness": 9})
add("post-athlete-profile", "POST", f"{A}/athlete-profile",
    {"name": "Alex Marathoner", "weight_kg": 68.5, "max_hr": 186, "resting_hr": 48, "runs_per_week": 5})
add("post-athlete-profile-empty", "POST", f"{A}/athlete-profile", {})
add("post-ai-config-bad-provider", "POST", f"{A}/ai-config", {"provider": "nope", "model": "x"})
add("post-ai-config-gemini", "POST", f"{A}/ai-config", {"provider": "gemini", "model": "gemini-2.5-flash"})
add("post-coach-memory-nonascii", "POST", f"{A}/coach-memory",
    {"category": "note", "tag": "Achilles éè", "note": "calf \U0001F3C3 tight — déjà vu"})
add("post-coach-memory", "POST", f"{A}/coach-memory",
    {"category": "niggle", "tag": "left achilles", "note": "tight after long runs"})
add("get-coach-memory-after", "GET", f"{A}/coach-memory?after=writes")
add("put-coach-memory-missing", "PUT", f"{A}/coach-memory/999999", {"note": "x"})
add("delete-coach-memory-missing", "DELETE", f"{A}/coach-memory/999999")
add("put-notification-preferences", "PUT", f"{A}/notification-preferences", {"categories": {"daily_briefing": False}})
add("put-notification-preferences-empty", "PUT", f"{A}/notification-preferences", {"categories": {}})
add("post-push-subscription-invalid", "POST", f"{A}/push-subscriptions", {})
add("delete-chat", "DELETE", f"{A}/chat")
add("post-chat-no-ai-key", "POST", f"{A}/chat", {"message": "How was my week?"})
add("post-training-plan-adapt-no-key", "POST", f"{A}/training-plan/adapt-day", {})
add("post-threshold-apply-empty", "POST", f"{A}/threshold-estimate/apply", {})
add("post-sync-unknown-type", "POST", f"{A}/sync/unknown")
add("post-garmin-credentials-empty", "POST", f"{A}/garmin-credentials", {})
add("delete-garmin-credentials", "DELETE", f"{A}/garmin-credentials")
add("get-settings-after-writes", "GET", f"{A}/settings?after=writes")
add("get-activity-after-rpe", "GET", f"{A}/activities/{act_ids[-1]}?after=rpe")
add("get-today-after-checkin", "GET", f"{A}/today?after=checkin")

out = ROOT / "rust" / "tools" / "inputs.jsonl"
out.write_text("\n".join(json.dumps(c) for c in cases) + "\n", encoding="utf-8")
print(len(cases), "cases ->", out)
