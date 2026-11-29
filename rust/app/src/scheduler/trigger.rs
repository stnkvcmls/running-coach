//! APScheduler 3.10.4 triggers, ported function for function from `apscheduler/triggers/{cron,interval}`
//! (`.venv2/Lib/site-packages`), together with the datetime behaviour they sit on:
//!
//! * `CronTrigger` runs on a `pytz` zone (`pytz.timezone(settings.timezone)` in `app/main.py`). pytz datetimes carry a
//!   FIXED offset (`Aware`: wall clock + offset + dst flag), `datetime + timedelta` moves the wall clock and keeps the
//!   offset, `normalize` re-derives the offset from the instant, and `localize(naive)` (always `is_dst=False` here) picks
//!   the standard-time side of an ambiguous wall time and, for a wall time that does not exist, keeps the offset from
//!   BEFORE the gap. So a job at a wall time inside a spring-forward gap fires at that wall time read with the old
//!   offset (one real hour later on the wall clock), and in a fall-back overlap on the second occurrence.
//! * `IntervalTrigger` has no `timezone` argument in `main.py`, so it runs on `tzlocal.get_localzone()` (a
//!   `zoneinfo` zone): `previous + interval` is WALL-clock arithmetic, then `normalize` resolves the (possibly
//!   non-existent or repeated) wall time with `fold=0`. In UTC (the Docker default) that is plain instant arithmetic;
//!   in a zone with DST an interval job stalls across the fall-back hour (a 30 s grid jumps from the first 02:59:30 to
//!   03:00:00, one real hour later). The port keeps that behaviour (`local_tz`), it does not "fix" it.
//!
//! All instants are naive UTC with microsecond precision (what `datetime.now(utc)` has).
//!
//! `get_next_fire_time` is checked against the real triggers by `rust/app/tests/fixtures/cron_fixtures.jsonl`
//! (`rust/tools/gen_cron_fixtures.py`): the next 200 fire times from many start instants and zones, month/year ends and
//! DST transitions included.

use std::sync::OnceLock;

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, Timelike, TimeZone};
use chrono_tz::{OffsetComponents, Tz};
use regex::Regex;

/// A `pytz`-style aware datetime: wall clock, the offset this object carries, and whether that offset is DST.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Aware {
    pub wall: NaiveDateTime,
    /// Seconds east of UTC.
    pub offset: i64,
    pub dst: bool,
}

impl Aware {
    /// The instant (naive UTC).
    pub fn utc(&self) -> NaiveDateTime {
        self.wall - Duration::seconds(self.offset)
    }

    /// `dt + timedelta`: the wall clock moves, the offset stays.
    fn plus(&self, d: Duration) -> Aware {
        Aware { wall: self.wall + d, ..*self }
    }
}

/// `tz.fromutc(...)` / `datetime.astimezone(tz)`.
pub fn from_utc(tz: Tz, utc: NaiveDateTime) -> Aware {
    let o = tz.offset_from_utc_datetime(&utc);
    let offset = i64::from(chrono::Offset::fix(&o).local_minus_utc());
    Aware { wall: utc + Duration::seconds(offset), offset, dst: !o.dst_offset().is_zero() }
}

/// `tz.localize(naive, is_dst=False)` (pytz `DstTzInfo.localize`).
pub fn localize(tz: Tz, naive: NaiveDateTime) -> Aware {
    use chrono::LocalResult;
    let make = |o: chrono_tz::TzOffset| Aware {
        wall: naive,
        offset: i64::from(chrono::Offset::fix(&o).local_minus_utc()),
        dst: !o.dst_offset().is_zero(),
    };
    match tz.offset_from_local_datetime(&naive) {
        LocalResult::Single(o) => make(o),
        LocalResult::Ambiguous(a, b) => {
            let (a, b) = (make(a), make(b));
            // Keep the candidates that are not DST; if that leaves exactly one it wins, otherwise (none or both) the later instant.
            let standard: Vec<Aware> = [a, b].into_iter().filter(|c| !c.dst).collect();
            if standard.len() == 1 {
                return standard[0];
            }
            let pool = if standard.is_empty() { vec![a, b] } else { standard };
            pool.into_iter().max_by_key(Aware::utc).unwrap_or(a)
        }
        // A time that never happened: `localize(dt - 6h, is_dst=False) + 6h`, the pre-transition tzinfo.
        LocalResult::None => {
            let before = localize(tz, naive - Duration::hours(6));
            Aware { wall: naive, ..before }
        }
    }
}

/// `normalize(dt)`: the same instant with the offset that is right for it.
pub fn normalize(tz: Tz, dt: Aware) -> Aware {
    from_utc(tz, dt.utc())
}

/// The instant of a wall time of a `zoneinfo` zone read with `fold=0` (the first of two, the pre-transition offset in a gap).
pub fn utc_of_wall_fold0(tz: Tz, wall: NaiveDateTime) -> NaiveDateTime {
    use chrono::LocalResult;
    let offset = |o: chrono_tz::TzOffset| Duration::seconds(i64::from(chrono::Offset::fix(&o).local_minus_utc()));
    match tz.offset_from_local_datetime(&wall) {
        LocalResult::Single(o) => wall - offset(o),
        LocalResult::Ambiguous(first, _) => wall - offset(first),
        LocalResult::None => localize(tz, wall).utc(),
    }
}

/// `tzlocal.get_localzone()`: the `TZ` environment variable when it names a zone, else the system zone, else UTC.
/// (tzlocal on Windows ignores `TZ` and reads the registry; `iana-time-zone` does the same.)
pub fn local_tz() -> Tz {
    static LOCAL: OnceLock<Tz> = OnceLock::new();
    *LOCAL.get_or_init(|| {
        let from_env = std::env::var("TZ")
            .ok()
            .map(|v| v.trim_start_matches(':').to_string())
            .filter(|_| !cfg!(windows))
            .and_then(|v| v.parse::<Tz>().ok());
        from_env
            .or_else(|| iana_time_zone::get_timezone().ok().and_then(|n| n.parse::<Tz>().ok()))
            .unwrap_or(Tz::UTC)
    })
}

/// `BaseTrigger`.
pub trait Trigger: Send + Sync + 'static {
    /// `get_next_fire_time(previous_fire_time, now)`.
    fn next_fire_time(&self, previous: Option<Aware>, now: NaiveDateTime) -> Option<Aware>;
}

// ---- IntervalTrigger ---------------------------------------------------------------------------------------------

/// `IntervalTrigger(weeks, days, hours, minutes, seconds)` with the default `start_date` (`now + interval`) in the local zone.
pub struct IntervalTrigger {
    tz: Tz,
    interval: Duration,
    /// `datetime.now(tz) + interval` at construction: a wall time, read with fold 0.
    start_wall: NaiveDateTime,
}

impl IntervalTrigger {
    /// Built at `created` (naive UTC) in zone `tz`. A zero interval becomes one second, as in APScheduler.
    pub fn new(tz: Tz, interval: Duration, created: NaiveDateTime) -> Self {
        let interval = if interval.is_zero() { Duration::seconds(1) } else { interval };
        Self { tz, interval, start_wall: from_utc(tz, created).wall + interval }
    }
}

impl Trigger for IntervalTrigger {
    fn next_fire_time(&self, previous: Option<Aware>, now: NaiveDateTime) -> Option<Aware> {
        let start_utc = utc_of_wall_fold0(self.tz, self.start_wall);
        let next_wall = if let Some(prev) = previous {
            prev.wall + self.interval
        } else if start_utc > now {
            self.start_wall
        } else {
            let diff = (now - start_utc).num_microseconds().unwrap_or(i64::MAX) as f64 / 1e6;
            let length = self.interval.num_microseconds().unwrap_or(i64::MAX) as f64 / 1e6;
            let n = (diff / length).ceil() as i32;
            self.start_wall + self.interval * n
        };
        Some(from_utc(self.tz, utc_of_wall_fold0(self.tz, next_wall)))
    }
}

// ---- CronTrigger -------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Name {
    Year,
    Month,
    Day,
    Week,
    DayOfWeek,
    Hour,
    Minute,
    Second,
}

const NAMES: [Name; 8] = [Name::Year, Name::Month, Name::Day, Name::Week, Name::DayOfWeek, Name::Hour, Name::Minute, Name::Second];

impl Name {
    fn text(self) -> &'static str {
        match self {
            Name::Year => "year",
            Name::Month => "month",
            Name::Day => "day",
            Name::Week => "week",
            Name::DayOfWeek => "day_of_week",
            Name::Hour => "hour",
            Name::Minute => "minute",
            Name::Second => "second",
        }
    }
    fn min(self) -> i64 {
        match self {
            Name::Year => 1970,
            Name::Month | Name::Day | Name::Week => 1,
            _ => 0,
        }
    }
    fn max(self) -> i64 {
        match self {
            Name::Year => 9999,
            Name::Month => 12,
            Name::Day => 31,
            Name::Week => 53,
            Name::DayOfWeek => 6,
            Name::Hour => 23,
            Name::Minute | Name::Second => 59,
        }
    }
    /// `REAL`: the field maps onto a `datetime` field (week and day_of_week do not).
    fn real(self) -> bool {
        !matches!(self, Name::Week | Name::DayOfWeek)
    }
}

fn days_in_month(year: i32, month: u32) -> i64 {
    let first = NaiveDate::from_ymd_opt(year, month, 1).unwrap_or(NaiveDate::MIN);
    let next = if month == 12 { NaiveDate::from_ymd_opt(year + 1, 1, 1) } else { NaiveDate::from_ymd_opt(year, month + 1, 1) };
    next.map_or(31, |n| (n - first).num_days())
}

#[derive(Clone, Debug)]
enum Expr {
    /// `*` or `*/step`.
    All { step: Option<i64> },
    /// `first`, `first-last`, with an optional `/step` (month and weekday names are converted to numbers).
    Range { first: i64, last: Option<i64>, step: Option<i64> },
    /// `1st mon` ... `last fri`: `option_num` 0..=5, weekday 0 = monday.
    WeekdayPosition { option_num: i64, weekday: i64 },
    /// `last`: the last day of the month.
    LastDay,
}

const WEEKDAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const POSITIONS: [&str; 6] = ["1st", "2nd", "3rd", "4th", "5th", "last"];

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("a valid pattern"))
}

impl Expr {
    /// `compile_expression`: the compilers of the field in order, the first whose regex matches (at the start only, as
    /// `re.match`) wins.
    fn compile(name: Name, expr: &str) -> Result<Expr, String> {
        static ALL: OnceLock<Regex> = OnceLock::new();
        static RANGE: OnceLock<Regex> = OnceLock::new();
        static NAMED: OnceLock<Regex> = OnceLock::new();
        static POSITION: OnceLock<Regex> = OnceLock::new();
        static LAST: OnceLock<Regex> = OnceLock::new();
        let int = |s: &str| s.parse::<i64>().map_err(|e| e.to_string());
        let opt = |m: Option<regex::Match<'_>>| -> Result<Option<i64>, String> { m.map(|m| int(m.as_str())).transpose() };
        let compiled = if let Some(c) = re(&ALL, r"^\*(?:/(\d+))?\n?$").captures(expr) {
            let step = opt(c.get(1))?;
            if step == Some(0) {
                return Err(format!("Error validating expression {expr:?}: Increment must be higher than 0"));
            }
            Some(Expr::All { step })
        } else if let Some(c) = re(&RANGE, r"^(\d+)(?:-(\d+))?(?:/(\d+))?\n?$").captures(expr) {
            let (first, last, step) = (int(&c[1])?, opt(c.get(2))?, opt(c.get(3))?);
            if step == Some(0) {
                return Err(format!("Error validating expression {expr:?}: Increment must be higher than 0"));
            }
            let last = if last.is_none() && step.is_none() { Some(first) } else { last };
            if last.is_some_and(|l| first > l) {
                return Err(format!("Error validating expression {expr:?}: The minimum value in a range must not be higher than the maximum"));
            }
            Some(Expr::Range { first, last, step })
        } else if name == Name::Day && let Some(c) = re(&POSITION, r"(?i)^(1st|2nd|3rd|4th|5th|last) +(\d+|\w+)").captures(expr) {
            let option_num = POSITIONS.iter().position(|p| p.eq_ignore_ascii_case(&c[1])).unwrap_or(0) as i64;
            let weekday = WEEKDAYS
                .iter()
                .position(|w| w.eq_ignore_ascii_case(&c[2]))
                .ok_or_else(|| format!("Invalid weekday name \"{}\"", &c[2]))? as i64;
            Some(Expr::WeekdayPosition { option_num, weekday })
        } else if name == Name::Day && re(&LAST, r"(?i)^last").is_match(expr) {
            Some(Expr::LastDay)
        } else if matches!(name, Name::Month | Name::DayOfWeek) && let Some(c) = re(&NAMED, r"(?i)^([a-z]+)(?:-([a-z]+))?").captures(expr) {
            let (table, base, what): (&[&str], i64, &str) =
                if name == Name::Month { (&MONTHS, 1, "month") } else { (&WEEKDAYS, 0, "weekday") };
            let find = |s: &str| {
                table.iter().position(|t| t.eq_ignore_ascii_case(s)).map(|i| i as i64 + base).ok_or_else(|| format!("Invalid {what} name \"{s}\""))
            };
            let first = find(&c[1])?;
            let last = c.get(2).map(|m| find(m.as_str())).transpose()?;
            let last = if last.is_none() { Some(first) } else { last };
            if last.is_some_and(|l| first > l) {
                return Err(format!("Error validating expression {expr:?}: The minimum value in a range must not be higher than the maximum"));
            }
            Some(Expr::Range { first, last, step: None })
        } else {
            None
        };
        let compiled = compiled.ok_or_else(|| format!("Unrecognized expression \"{expr}\" for field \"{}\"", name.text()))?;
        compiled.validate(name).map_err(|e| format!("Error validating expression {expr:?}: {e}"))?;
        Ok(compiled)
    }

    /// `validate_range`.
    fn validate(&self, name: Name) -> Result<(), String> {
        let range = name.max() - name.min();
        match self {
            Expr::All { step } => match step {
                Some(s) if *s > range => Err(format!("the step value ({s}) is higher than the total range of the expression ({range})")),
                _ => Ok(()),
            },
            Expr::Range { first, last, step } => {
                if let Some(s) = step.filter(|s| *s > range) {
                    return Err(format!("the step value ({s}) is higher than the total range of the expression ({range})"));
                }
                if *first < name.min() {
                    return Err(format!("the first value ({first}) is lower than the minimum value ({})", name.min()));
                }
                if let Some(l) = last.filter(|l| *l > name.max()) {
                    return Err(format!("the last value ({l}) is higher than the maximum value ({})", name.max()));
                }
                // `(self.last or MAX) - self.first`: a last of 0 counts as unset.
                let value_range = last.filter(|l| *l != 0).unwrap_or(name.max()) - first;
                match step {
                    Some(s) if *s > value_range => {
                        Err(format!("the step value ({s}) is higher than the total range of the expression ({value_range})"))
                    }
                    _ => Ok(()),
                }
            }
            Expr::WeekdayPosition { .. } | Expr::LastDay => Ok(()),
        }
    }

    fn next_value(&self, name: Name, date: &Aware) -> Option<i64> {
        let start = value(name, date);
        let (minval, maxval) = (name.min(), max_of(name, date));
        match self {
            Expr::All { step } => {
                let start = start.max(minval);
                let next = match step {
                    None => start,
                    Some(s) => start + (s - (start - minval)).rem_euclid(*s),
                };
                (next <= maxval).then_some(next)
            }
            Expr::Range { first, last, step } => {
                let minval = minval.max(*first);
                let maxval = last.map_or(maxval, |l| maxval.min(l));
                let mut nextval = minval.max(start);
                if let Some(s) = step {
                    nextval += (s - (nextval - minval)).rem_euclid(*s);
                }
                (nextval <= maxval).then_some(nextval)
            }
            Expr::WeekdayPosition { option_num, weekday } => {
                let (y, m) = (date.wall.year(), date.wall.month());
                let first_day_wday = i64::from(NaiveDate::from_ymd_opt(y, m, 1).map_or(0, |d| d.weekday().num_days_from_monday()));
                let last_day = days_in_month(y, m);
                let mut first_hit_day = weekday - first_day_wday + 1;
                if first_hit_day <= 0 {
                    first_hit_day += 7;
                }
                let target = if *option_num < 5 { first_hit_day + option_num * 7 } else { first_hit_day + ((last_day - first_hit_day) / 7) * 7 };
                (target <= last_day && target >= i64::from(date.wall.day())).then_some(target)
            }
            Expr::LastDay => Some(days_in_month(date.wall.year(), date.wall.month())),
        }
    }
}

/// `field.get_value(dateval)`.
fn value(name: Name, d: &Aware) -> i64 {
    match name {
        Name::Year => i64::from(d.wall.year()),
        Name::Month => i64::from(d.wall.month()),
        Name::Day => i64::from(d.wall.day()),
        Name::Week => i64::from(d.wall.iso_week().week()),
        Name::DayOfWeek => i64::from(d.wall.weekday().num_days_from_monday()),
        Name::Hour => i64::from(d.wall.hour()),
        Name::Minute => i64::from(d.wall.minute()),
        Name::Second => i64::from(d.wall.second()),
    }
}

/// `field.get_max(dateval)` (the day field depends on the month).
fn max_of(name: Name, d: &Aware) -> i64 {
    if name == Name::Day { days_in_month(d.wall.year(), d.wall.month()) } else { name.max() }
}

#[derive(Clone, Debug)]
struct Field {
    name: Name,
    exprs: Vec<Expr>,
    /// Only `__str__`/`__repr__` of the Python field read this; kept for parity.
    #[allow(dead_code)]
    is_default: bool,
}

impl Field {
    fn new(name: Name, exprs: &str, is_default: bool) -> Result<Field, String> {
        static SEPARATOR: OnceLock<Regex> = OnceLock::new();
        let compiled = re(&SEPARATOR, r" *, *")
            .split(exprs.trim())
            .map(|e| Expr::compile(name, e))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Field { name, exprs: compiled, is_default })
    }

    /// `get_next_value`: the smallest value any expression offers.
    fn next_value(&self, d: &Aware) -> Option<i64> {
        self.exprs.iter().filter_map(|e| e.next_value(self.name, d)).min()
    }
}

/// The keyword arguments of `CronTrigger(...)`, each as the text `str(value)` gives.
#[derive(Default, Clone, Debug)]
pub struct CronSpec<'a> {
    pub year: Option<&'a str>,
    pub month: Option<&'a str>,
    pub day: Option<&'a str>,
    pub week: Option<&'a str>,
    pub day_of_week: Option<&'a str>,
    pub hour: Option<&'a str>,
    pub minute: Option<&'a str>,
    pub second: Option<&'a str>,
}

pub struct CronTrigger {
    tz: Tz,
    fields: Vec<Field>,
}

impl CronTrigger {
    /// `CronTrigger(**spec, timezone=tz)` (no `start_date`, `end_date` or `jitter`: `main.py` uses none).
    pub fn new(tz: Tz, spec: &CronSpec<'_>) -> Result<Self, String> {
        let given = [spec.year, spec.month, spec.day, spec.week, spec.day_of_week, spec.hour, spec.minute, spec.second];
        let mut remaining = given.iter().filter(|g| g.is_some()).count();
        let mut assign_defaults = false;
        let mut fields = Vec::with_capacity(8);
        for (name, g) in NAMES.iter().zip(given) {
            let (exprs, is_default) = match g {
                Some(text) => {
                    remaining -= 1;
                    assign_defaults = remaining == 0;
                    (text.to_string(), false)
                }
                None if assign_defaults => {
                    // DEFAULT_VALUES: month 1, day 1, hour/minute/second 0, the rest '*'.
                    let d = match name {
                        Name::Month | Name::Day => "1",
                        Name::Hour | Name::Minute | Name::Second => "0",
                        _ => "*",
                    };
                    (d.to_string(), true)
                }
                None => ("*".to_string(), true),
            };
            fields.push(Field::new(*name, &exprs, is_default)?);
        }
        Ok(Self { tz, fields })
    }

    /// `_increment_field_value`: bump field `fieldnum` and reset the less significant ones; returns the new date and the
    /// field that was really incremented (a field at its maximum carries into the one before).
    fn increment_field_value(&self, dateval: &Aware, mut fieldnum: isize) -> Option<(Aware, isize)> {
        let mut values: [i64; 8] = [0; 8];
        let mut i: isize = 0;
        while (i as usize) < self.fields.len() {
            if i < 0 {
                return None; // Python would index fields[-1] here: only reachable by incrementing past year 9999
            }
            let field = &self.fields[i as usize];
            if !field.name.real() {
                if i == fieldnum {
                    fieldnum -= 1;
                    i -= 1;
                } else {
                    i += 1;
                }
                continue;
            }
            match i.cmp(&fieldnum) {
                std::cmp::Ordering::Less => {
                    values[i as usize] = value(field.name, dateval);
                    i += 1;
                }
                std::cmp::Ordering::Greater => {
                    values[i as usize] = field.name.min();
                    i += 1;
                }
                std::cmp::Ordering::Equal => {
                    let v = value(field.name, dateval);
                    if v == max_of(field.name, dateval) {
                        fieldnum -= 1;
                        i -= 1;
                    } else {
                        values[i as usize] = v + 1;
                        i += 1;
                    }
                }
            }
        }
        let target = self.datetime_of(&values)?;
        let difference = target - dateval.wall;
        Some((normalize(self.tz, dateval.plus(difference)), fieldnum))
    }

    /// `datetime(**values)` over the real fields.
    fn datetime_of(&self, v: &[i64; 8]) -> Option<NaiveDateTime> {
        let idx = |n: Name| NAMES.iter().position(|x| *x == n).unwrap_or(0);
        NaiveDate::from_ymd_opt(i32::try_from(v[idx(Name::Year)]).ok()?, u32::try_from(v[idx(Name::Month)]).ok()?, u32::try_from(v[idx(Name::Day)]).ok()?)?
            .and_hms_opt(u32::try_from(v[idx(Name::Hour)]).ok()?, u32::try_from(v[idx(Name::Minute)]).ok()?, u32::try_from(v[idx(Name::Second)]).ok()?)
    }

    /// `_set_field_value`.
    fn set_field_value(&self, dateval: &Aware, fieldnum: usize, new_value: i64) -> Option<Aware> {
        let mut values: [i64; 8] = [0; 8];
        for (i, field) in self.fields.iter().enumerate() {
            if field.name.real() {
                values[i] = match i.cmp(&fieldnum) {
                    std::cmp::Ordering::Less => value(field.name, dateval),
                    std::cmp::Ordering::Greater => field.name.min(),
                    std::cmp::Ordering::Equal => new_value,
                };
            }
        }
        Some(localize(self.tz, self.datetime_of(&values)?))
    }
}

/// Microsecond resolution, like Python's `datetime`.
fn micros(t: NaiveDateTime) -> NaiveDateTime {
    t.with_nanosecond(t.nanosecond() / 1000 * 1000).unwrap_or(t)
}

impl Trigger for CronTrigger {
    fn next_fire_time(&self, previous: Option<Aware>, now: NaiveDateTime) -> Option<Aware> {
        let now = micros(now);
        let one_us = Duration::microseconds(1);
        let start_utc = match previous {
            Some(prev) => {
                let mut s = now.min(prev.utc() + one_us);
                if s == prev.utc() {
                    s += one_us;
                }
                s
            }
            None => now,
        };
        // `datetime_ceil(start_date).astimezone(tz)`
        let ceil = if start_utc.nanosecond() > 0 { start_utc + Duration::seconds(1) - Duration::nanoseconds(i64::from(start_utc.nanosecond())) } else { start_utc };
        let mut next_date = from_utc(self.tz, ceil);
        let mut fieldnum: isize = 0;
        while 0 <= fieldnum && (fieldnum as usize) < self.fields.len() {
            let field = &self.fields[fieldnum as usize];
            let curr = value(field.name, &next_date);
            match field.next_value(&next_date) {
                None => (next_date, fieldnum) = self.increment_field_value(&next_date, fieldnum - 1)?,
                Some(next) if next > curr => {
                    if field.name.real() {
                        next_date = self.set_field_value(&next_date, fieldnum as usize, next)?;
                        fieldnum += 1;
                    } else {
                        (next_date, fieldnum) = self.increment_field_value(&next_date, fieldnum)?;
                    }
                }
                Some(_) => fieldnum += 1,
            }
        }
        (fieldnum >= 0).then_some(next_date)
    }
}

#[cfg(test)]
mod tests;
