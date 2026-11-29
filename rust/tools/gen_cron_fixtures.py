"""Fixtures for the trigger tests of rust/app/src/scheduler/trigger.rs (written to rust/app/tests/fixtures/cron_fixtures.jsonl).

The REAL APScheduler 3.10.4 triggers of .venv2 are driven the way its scheduler drives them (`Job._get_run_times` and
`BaseScheduler._process_jobs`): the first fire time is `get_next_fire_time(None, now)`, every following one is
`get_next_fire_time(previous_fire_time, now)` with `now` slightly after the previous fire time (the scheduler wakes a
little late: 0, 5 ms, 999999 us, 2.5 s, cycled; the 0 case makes `now == previous`). Each line holds one chain of up
to N fire times as integer microseconds since the epoch (UTC).

Cron chains: the app's own triggers (`CronTrigger(hour=H, minute=0, timezone=tz)`, `CronTrigger(day_of_week="sun",
hour=8|9, minute=0, timezone=tz)`, app/main.py) plus a gap/fold-sensitive hour and a set of general expressions, in
several zones (Europe/Belgrade, America/New_York, Australia/Lord_Howe, UTC, Asia/Kolkata, America/St_Johns,
Pacific/Auckland, Europe/London), from start instants around every DST transition of 2025-2027, at month and year ends,
and at random instants.

Interval chains: `IntervalTrigger(minutes=5)`, `(hours=6)`, `(seconds=30)`, `(minutes=10)` on a `zoneinfo` zone (what
`tzlocal.get_localzone()` returns; the app passes no timezone) created at a given instant (`start_date = now +
interval`, computed here exactly as `IntervalTrigger.__init__` does).

Run: .venv2/Scripts/python rust/tools/gen_cron_fixtures.py
"""
from __future__ import annotations

import json
import random
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path
from zoneinfo import ZoneInfo

import pytz
from apscheduler.triggers.cron import CronTrigger
from apscheduler.triggers.interval import IntervalTrigger

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "rust" / "app" / "tests" / "fixtures" / "cron_fixtures.jsonl"
UTC = timezone.utc
EPOCH = datetime(1970, 1, 1, tzinfo=UTC)
LATENESS = [timedelta(0), timedelta(milliseconds=5), timedelta(microseconds=999_999), timedelta(seconds=2, milliseconds=500)]


def us(dt: datetime) -> int:
    return (dt - EPOCH) // timedelta(microseconds=1)


def from_us(n: int) -> datetime:
    return EPOCH + timedelta(microseconds=n)


def chain(trigger, start: datetime, n: int) -> list[int]:
    fire = trigger.get_next_fire_time(None, start)
    out: list[int] = []
    i = 0
    while fire is not None and len(out) < n:
        out.append(us(fire))
        now = fire.astimezone(UTC) + LATENESS[i % len(LATENESS)]
        fire = trigger.get_next_fire_time(fire, now)
        i += 1
    return out


ZONES = ["Europe/Belgrade", "America/New_York", "Australia/Lord_Howe", "UTC", "Asia/Kolkata", "America/St_Johns", "Pacific/Auckland", "Europe/London"]

# (name, kwargs, fires) - the first four are the app's own triggers (main.py:697-731 with settings defaults / variants)
APP_SPECS = [
    ("daily7", {"hour": 7, "minute": 0}, 200),
    ("daily8", {"hour": 8, "minute": 0}, 200),
    ("sun8", {"day_of_week": "sun", "hour": 8, "minute": 0}, 120),
    ("sun9", {"day_of_week": "sun", "hour": 9, "minute": 0}, 120),
    ("hour2", {"hour": 2, "minute": 0}, 200),
    ("hour230", {"hour": 2, "minute": 30}, 120),
    ("hour3", {"hour": 3, "minute": 0}, 120),
    ("hour0", {"hour": 0, "minute": 0}, 120),
    ("sun2", {"day_of_week": "sun", "hour": 2, "minute": 0}, 120),
    ("sun1", {"day_of_week": "sun", "hour": 1, "minute": 0}, 120),
]
GENERAL_SPECS = [
    ("every15", {"minute": "*/15"}, 60),
    ("secs30", {"second": "*/30"}, 60),
    ("last-day", {"day": "last", "hour": 23}, 40),
    ("2nd-fri", {"day": "2nd fri", "hour": 1, "minute": 30}, 40),
    ("last-sun", {"day": "last sun", "hour": 2}, 40),
    ("feb-mar", {"month": "feb-mar", "day": "28-31", "hour": 4}, 40),
    ("hours135", {"hour": "1,3,5", "minute": "10"}, 60),
    ("every-other-week", {"week": "*/2", "day_of_week": "mon", "hour": 6}, 40),
    ("weekdays", {"day_of_week": "mon-fri", "hour": 9, "minute": 15}, 60),
    ("yearly", {"month": 12, "day": 31, "hour": 23, "minute": 59, "second": 59}, 10),
    ("day31", {"day": 31, "hour": 0}, 40),
    ("feb29", {"month": 2, "day": 29, "hour": 12}, 4),
    ("range-step", {"hour": "0-23/5", "minute": "7-30/9"}, 60),
]

# DST transitions (UTC) of the zones above for 2025-2027, found with zoneinfo.
def transitions(name: str) -> list[datetime]:
    tz = ZoneInfo(name)
    out = []
    t = datetime(2025, 1, 1, tzinfo=UTC)
    end = datetime(2028, 1, 1, tzinfo=UTC)
    prev = t.astimezone(tz).utcoffset()
    while t < end:
        t += timedelta(hours=6)
        off = t.astimezone(tz).utcoffset()
        if off != prev:
            out.append(t)
            prev = off
    return out


def starts_for(name: str, rnd: random.Random, count: int) -> list[datetime]:
    base = [datetime(2025, 12, 31, 23, 59, 59, 500_000, tzinfo=UTC), datetime(2026, 1, 31, 23, 59, 59, tzinfo=UTC),
            datetime(2026, 2, 28, 23, 59, 59, 999_999, tzinfo=UTC), datetime(2026, 6, 23, 18, 30, tzinfo=UTC),
            datetime(2027, 12, 31, 23, 59, 59, tzinfo=UTC)]
    for t in transitions(name):
        for d in (timedelta(hours=-30), timedelta(hours=-3), timedelta(minutes=-1, seconds=-0.5), timedelta(minutes=5), timedelta(hours=1, minutes=30)):
            base.append(t + d)
    rnd.shuffle(base)
    out = base[:count]
    for _ in range(max(0, count - len(out)) + 3):
        out.append(datetime(2025, 6, 1, tzinfo=UTC) + timedelta(seconds=rnd.randrange(0, 3 * 365 * 86400), microseconds=rnd.randrange(0, 1_000_000)))
    return out


def main() -> None:
    rnd = random.Random(20261128)
    lines: list[dict] = []
    for zone in ZONES:
        tz = pytz.timezone(zone)
        starts = starts_for(zone, rnd, 14)
        for name, kwargs, n in APP_SPECS:
            trig = CronTrigger(timezone=tz, **kwargs)
            for start in starts:
                lines.append({"kind": "cron", "tz": zone, "spec": {k: str(v) for k, v in kwargs.items()}, "name": name,
                              "start_us": us(start), "fires_us": chain(trig, start, n)})
    for zone in ("Europe/Belgrade", "America/New_York", "Australia/Lord_Howe", "UTC"):
        tz = pytz.timezone(zone)
        starts = starts_for(zone, rnd, 6)
        for name, kwargs, n in GENERAL_SPECS:
            trig = CronTrigger(timezone=tz, **kwargs)
            for start in starts:
                lines.append({"kind": "cron", "tz": zone, "spec": {k: str(v) for k, v in kwargs.items()}, "name": name,
                              "start_us": us(start), "fires_us": chain(trig, start, n)})

    # interval chains, zoneinfo zones
    for zone in ("UTC", "Europe/Belgrade", "America/New_York", "Australia/Lord_Howe", "Europe/London"):
        zi = ZoneInfo(zone)
        trans = transitions(zone)
        created_list = [datetime(2026, 6, 23, 18, 30, 0, 123_456, tzinfo=UTC)]
        for t in trans[:6]:
            created_list += [t - timedelta(hours=7), t - timedelta(hours=2, minutes=1), t - timedelta(minutes=12), t - timedelta(seconds=40), t - timedelta(minutes=2)]
        for seconds in (30, 300, 600, 6 * 3600):
            for created in created_list:
                local = created.astimezone(zi)
                interval = timedelta(seconds=seconds)
                trig = IntervalTrigger(seconds=seconds, start_date=local + interval, timezone=zi)
                n = 120 if seconds >= 600 else 200
                lines.append({"kind": "interval", "tz": zone, "interval_s": seconds, "created_us": us(created), "now_us": us(created),
                              "fires_us": chain(trig, created, n)})
        # a first run computed when the start_date is already in the past (the scheduler started late)
        created = datetime(2026, 6, 23, 18, 30, tzinfo=UTC)
        local = created.astimezone(zi)
        for late in (timedelta(seconds=1), timedelta(minutes=7, seconds=3), timedelta(hours=13, milliseconds=1)):
            for seconds in (300, 21600):
                interval = timedelta(seconds=seconds)
                trig = IntervalTrigger(seconds=seconds, start_date=local + interval, timezone=zi)
                now = created + interval + late
                fire = trig.get_next_fire_time(None, now)
                lines.append({"kind": "interval", "tz": zone, "interval_s": seconds, "created_us": us(created), "now_us": us(now),
                              "fires_us": chain_from(trig, fire, now)})

    OUT.write_text("".join(json.dumps(line) + "\n" for line in lines), encoding="utf-8")
    total = sum(len(line["fires_us"]) for line in lines)
    print(f"wrote {len(lines)} chains ({total} fire times) to {OUT} ({OUT.stat().st_size // 1024} KiB)")


def chain_from(trigger, fire, now0, n=40) -> list[int]:
    out = []
    i = 0
    while fire is not None and len(out) < n:
        out.append(us(fire))
        now = max(now0, fire.astimezone(UTC)) + LATENESS[i % len(LATENESS)]
        fire = trigger.get_next_fire_time(fire, now)
        i += 1
    return out


if __name__ == "__main__":
    sys.exit(main())
