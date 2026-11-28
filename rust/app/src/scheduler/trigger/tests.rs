//! Trigger tests: the fixture chains of the real APScheduler (`rust/tools/gen_cron_fixtures.py`) plus a few hand-written
//! cases that pin the DST behaviour the fixtures also cover.

use chrono::{DateTime, NaiveDate};
use serde_json::Value;

use super::*;

const FIXTURES: &str = include_str!("../../../tests/fixtures/cron_fixtures.jsonl");

fn at_us(us: i64) -> NaiveDateTime {
    DateTime::from_timestamp_micros(us).expect("a valid instant").naive_utc()
}

fn us_of(t: NaiveDateTime) -> i64 {
    t.and_utc().timestamp_micros()
}

const LATENESS_US: [i64; 4] = [0, 5_000, 999_999, 2_500_000];

/// Drive a trigger the way `Job._get_run_times` does (see the generator): `now` is a little after the fire time.
fn chain(trigger: &dyn Trigger, now0: NaiveDateTime, first_now: NaiveDateTime, n: usize) -> Vec<i64> {
    let mut out = Vec::new();
    let mut fire = trigger.next_fire_time(None, first_now);
    let mut i = 0;
    while let Some(f) = fire {
        if out.len() >= n {
            break;
        }
        out.push(us_of(f.utc()));
        let now = now0.max(f.utc()) + Duration::microseconds(LATENESS_US[i % 4]);
        fire = trigger.next_fire_time(Some(f), now);
        i += 1;
    }
    out
}

fn spec_of(map: &serde_json::Map<String, Value>) -> CronSpec<'_> {
    let get = |k: &str| map.get(k).and_then(Value::as_str);
    CronSpec {
        year: get("year"),
        month: get("month"),
        day: get("day"),
        week: get("week"),
        day_of_week: get("day_of_week"),
        hour: get("hour"),
        minute: get("minute"),
        second: get("second"),
    }
}

#[test]
fn chains_match_apscheduler() {
    let (mut cron, mut interval, mut fires) = (0, 0, 0);
    for line in FIXTURES.lines() {
        let v: Value = serde_json::from_str(line).expect("a json line");
        let tz: Tz = v["tz"].as_str().unwrap_or("UTC").parse().expect("a zone");
        let want: Vec<i64> = v["fires_us"].as_array().expect("fires").iter().filter_map(Value::as_i64).collect();
        let got = if v["kind"] == "cron" {
            cron += 1;
            let spec = v["spec"].as_object().expect("a spec");
            let trigger = CronTrigger::new(tz, &spec_of(spec)).expect("a valid trigger");
            let start = at_us(v["start_us"].as_i64().unwrap_or(0));
            chain(&trigger, start, start, want.len())
        } else {
            interval += 1;
            let created = at_us(v["created_us"].as_i64().unwrap_or(0));
            let now = at_us(v["now_us"].as_i64().unwrap_or(0));
            let seconds = v["interval_s"].as_i64().unwrap_or(1);
            let trigger = IntervalTrigger::new(tz, Duration::seconds(seconds), created);
            chain(&trigger, now, now, want.len())
        };
        fires += want.len();
        assert_eq!(got.len(), want.len(), "chain length of {}", line.chars().take(160).collect::<String>());
        if let Some(i) = (0..want.len()).find(|&i| got[i] != want[i]) {
            panic!(
                "{} {} {:?} differs at fire {i}: rust {} python {} (start {})",
                v["kind"],
                v["tz"],
                v.get("spec").or(v.get("interval_s")),
                at_us(got[i]),
                at_us(want[i]),
                at_us(v["start_us"].as_i64().or(v["created_us"].as_i64()).unwrap_or(0))
            );
        }
    }
    assert!(cron > 1500 && interval > 300 && fires > 250_000, "fixtures were read: {cron} cron, {interval} interval, {fires} fire times");
}

fn utc(y: i32, m: u32, d: u32, h: u32, mi: u32, s: u32) -> NaiveDateTime {
    NaiveDate::from_ymd_opt(y, m, d).and_then(|d| d.and_hms_opt(h, mi, s)).expect("a date")
}

fn cron(tz: &str, spec: CronSpec<'_>) -> CronTrigger {
    CronTrigger::new(tz.parse().expect("a zone"), &spec).expect("a trigger")
}

#[test]
fn daily_7_in_belgrade_follows_the_wall_clock_across_dst() {
    let t = cron("Europe/Belgrade", CronSpec { hour: Some("7"), minute: Some("0"), ..CronSpec::default() });
    // 2026-03-28 07:00 CET = 06:00 UTC; 2026-03-29 (spring forward at 02:00) 07:00 CEST = 05:00 UTC.
    let first = t.next_fire_time(None, utc(2026, 3, 28, 6, 0, 1)).expect("fire").utc();
    assert_eq!(first, utc(2026, 3, 29, 5, 0, 0));
    let next = t.next_fire_time(Some(from_utc(Tz::Europe__Belgrade, first)), first).expect("fire").utc();
    assert_eq!(next, utc(2026, 3, 30, 5, 0, 0));
}

#[test]
fn a_wall_time_in_the_spring_gap_fires_with_the_old_offset() {
    // 02:30 on 2026-03-29 does not exist in Belgrade (02:00 -> 03:00). pytz localize(is_dst=False) keeps +01:00: 01:30 UTC.
    let t = cron("Europe/Belgrade", CronSpec { hour: Some("2"), minute: Some("30"), ..CronSpec::default() });
    let fire = t.next_fire_time(None, utc(2026, 3, 28, 12, 0, 0)).expect("fire");
    assert_eq!((fire.wall, fire.offset), (utc(2026, 3, 29, 2, 30, 0), 3600));
    assert_eq!(fire.utc(), utc(2026, 3, 29, 1, 30, 0));
}

#[test]
fn a_wall_time_in_the_autumn_overlap_fires_on_the_second_occurrence() {
    // 02:30 on 2026-10-25 happens twice in Belgrade (CEST then CET); is_dst=False picks CET (the later: 01:30 UTC).
    let t = cron("Europe/Belgrade", CronSpec { hour: Some("2"), minute: Some("30"), ..CronSpec::default() });
    let fire = t.next_fire_time(None, utc(2026, 10, 24, 12, 0, 0)).expect("fire");
    assert_eq!(fire.utc(), utc(2026, 10, 25, 1, 30, 0));
}

#[test]
fn sunday_8_in_new_york() {
    let t = cron("America/New_York", CronSpec { day_of_week: Some("sun"), hour: Some("8"), minute: Some("0"), ..CronSpec::default() });
    // From Wednesday 2026-03-04: Sunday 03-08 is the day DST starts (02:00 -> 03:00 EDT), 08:00 EDT = 12:00 UTC.
    let fire = t.next_fire_time(None, utc(2026, 3, 4, 12, 0, 0)).expect("fire");
    assert_eq!(fire.utc(), utc(2026, 3, 8, 12, 0, 0));
    let again = t.next_fire_time(Some(fire), fire.utc()).expect("fire");
    assert_eq!(again.utc(), utc(2026, 3, 15, 12, 0, 0));
}

#[test]
fn interval_in_a_dst_zone_stalls_over_the_fall_back_hour() {
    // zoneinfo wall-clock arithmetic: Belgrade 2026-10-25 02:59:30 CEST (00:59:30 UTC, first pass) + 30 s = 03:00:00 CET
    // (02:00:00 UTC): one real hour later, not 30 s.
    let tz = Tz::Europe__Belgrade;
    let t = IntervalTrigger::new(tz, Duration::seconds(30), utc(2026, 10, 25, 0, 59, 0));
    let first = t.next_fire_time(None, utc(2026, 10, 25, 0, 59, 0)).expect("fire");
    assert_eq!(first.utc(), utc(2026, 10, 25, 0, 59, 30));
    let second = t.next_fire_time(Some(first), first.utc()).expect("fire");
    assert_eq!(second.utc(), utc(2026, 10, 25, 2, 0, 0));
}

#[test]
fn interval_in_utc_is_plain_arithmetic() {
    let t = IntervalTrigger::new(Tz::UTC, Duration::minutes(5), utc(2026, 6, 23, 18, 30, 0));
    let first = t.next_fire_time(None, utc(2026, 6, 23, 18, 30, 0)).expect("fire");
    assert_eq!(first.utc(), utc(2026, 6, 23, 18, 35, 0));
    assert_eq!(t.next_fire_time(Some(first), first.utc()).expect("fire").utc(), utc(2026, 6, 23, 18, 40, 0));
}

#[test]
fn invalid_expressions_are_rejected_like_apscheduler() {
    for bad in [
        CronSpec { hour: Some("24"), ..CronSpec::default() },
        CronSpec { minute: Some("*/0"), ..CronSpec::default() },
        CronSpec { day_of_week: Some("funday"), ..CronSpec::default() },
        CronSpec { month: Some("13"), ..CronSpec::default() },
        CronSpec { hour: Some("5-3"), ..CronSpec::default() },
        CronSpec { hour: Some("x"), ..CronSpec::default() },
    ] {
        assert!(CronTrigger::new(Tz::UTC, &bad).is_err(), "{bad:?}");
    }
}
