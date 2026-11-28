//! The background scheduler: everything `app/main.py`'s `lifespan()` does with APScheduler (`BackgroundScheduler`) and
//! at startup, as tokio tasks on the server's runtime. The jobs themselves are in `scheduler/jobs.rs`, the triggers
//! (`CronTrigger`, `IntervalTrigger`, ported from the installed APScheduler 3.10.4) in `scheduler/trigger.rs`.
//!
//! `spawn_scheduled` is `BaseScheduler._process_jobs` for one job with the scheduler's defaults, which `main.py` never
//! overrides (`BackgroundScheduler()`, `add_job(func, trigger, id, name, replace_existing)`):
//! * `max_instances=1`: a fire time that falls while the previous run is still going is dropped ("maximum number of
//!   running instances reached") and the schedule moves on to the following fire time;
//! * `coalesce=True`: when the loop wakes after several fire times (a suspended machine), only the last of them runs;
//! * `misfire_grace_time=1`: a run that starts more than one second after its scheduled time is skipped ("was missed
//!   by ..."), the next fire time is computed from it all the same;
//! * a job that raises (error or panic) is logged and runs again at its next fire time;
//! * the first fire time of an interval job is `construction + period` (not "at start"); a cron job's is
//!   `get_next_fire_time(None, now)`.
//!
//! Time is `clock::utc_now()` (so `RC_FAKE_NOW` pins it like freezegun pins the original).
//!
//! WHO RUNS WHAT (ADR-012 for the AI job worker, ADR-013 for the rest). Two independent switches, each decided once here
//! and passed to the Python child by `original.rs` (`RC_PYTHON_JOBS`, `RC_PYTHON_SCHEDULER`: `0` = Rust runs it):
//! * the AI job worker (30 s poll, 10 min reaper, startup reap): Rust unless `RC_ORIGINAL_JOBS=1`;
//! * everything else (activity / calendar / daily sync, weekly review, plan generation, `seed_bootstrap_user`, the startup
//!   backfill): Rust unless `RC_ORIGINAL_SCHEDULER=1`.
//!
//! Exactly one process runs each group, never both, never neither.
//!
//! Not ported on purpose: `_trim_after_job` (`malloc_trim` after each job: glibc arenas keep freed memory in Python's
//! allocator pattern; Rust frees to the system allocator and has no such high-water-mark problem).

mod jobs;
pub mod trigger;

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use chrono::NaiveDateTime;
use tokio::task::JoinHandle;

use crate::clock;
use crate::state::AppState;
use trigger::{IntervalTrigger, Trigger, local_tz};

fn truthy(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

/// Does THIS process run the AI job worker? See the module doc: the answer decides the child's `RC_PYTHON_JOBS` too.
/// (Web push is ported since ADR-013, so VAPID keys no longer keep the worker with Python.)
pub fn rust_worker_enabled() -> bool {
    !truthy("RC_ORIGINAL_JOBS")
}

/// Does THIS process run the sync / review / plan jobs and the startup work? The child's `RC_PYTHON_SCHEDULER` is the inverse.
pub fn rust_scheduler_enabled() -> bool {
    !truthy("RC_ORIGINAL_SCHEDULER")
}

/// The clock the scheduler reads.
type Now = fn() -> NaiveDateTime;

/// `misfire_grace_time` (the APScheduler default).
const MISFIRE_GRACE: chrono::Duration = chrono::Duration::seconds(1);

/// Run `job` on `trigger` (see the module doc for the semantics). `job` returns `Err(text)` for a failure to log. The
/// handle can be aborted to stop the schedule (a run that is going keeps going, like `shutdown(wait=False)`).
pub fn spawn_scheduled<T, F, Fut>(name: &'static str, trigger: T, now: Now, job: F) -> JoinHandle<()>
where
    T: Trigger,
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), String>> + Send + 'static,
{
    let job = Arc::new(job);
    let running = Arc::new(AtomicBool::new(false));
    tokio::spawn(async move {
        let mut next = trigger.next_fire_time(None, now());
        while let Some(fire) = next {
            // Wait for the fire time (re-checking the clock: a sleep may end a hair early, and the pinned clock is not tokio's).
            loop {
                let remaining = fire.utc() - now();
                if remaining <= chrono::Duration::zero() {
                    break;
                }
                tokio::time::sleep(remaining.to_std().unwrap_or(Duration::from_millis(1)).min(Duration::from_secs(3600))).await;
            }
            // `_process_jobs`: `Job._get_run_times(now)` collects every fire time up to now; coalescing keeps the last.
            let at = now();
            let mut last = fire;
            let mut cursor = Some(fire);
            while let Some(c) = cursor.filter(|c| c.utc() <= at) {
                last = c;
                cursor = trigger.next_fire_time(Some(c), at);
            }
            next = cursor;
            if running.swap(true, Ordering::SeqCst) {
                eprintln!("Execution of job \"{name}\" skipped: maximum number of running instances reached (1)");
                continue;
            }
            let (job, running, scheduled) = (job.clone(), running.clone(), last.utc());
            tokio::spawn(async move {
                // `run_job` (executors/base.py): the grace time is checked when the run starts.
                let late = now() - scheduled;
                if late > MISFIRE_GRACE {
                    eprintln!("Run time of job \"{name}\" was missed by {late}");
                } else {
                    eprintln!("Running job \"{name}\" (scheduled at {scheduled} UTC)");
                    // A separate task so a panic costs one run, not the schedule.
                    match tokio::spawn(job()).await {
                        Ok(Ok(())) => eprintln!("Job \"{name}\" executed successfully"),
                        Ok(Err(e)) => eprintln!("Job \"{name}\" raised an exception: {e}"),
                        Err(e) => eprintln!("Job \"{name}\" raised an exception: panic: {e}"),
                    }
                }
                running.store(false, Ordering::SeqCst);
            });
        }
    })
}

/// `add_job(func, IntervalTrigger(...))` in the local zone, on the app's clock.
pub fn spawn_interval<F, Fut>(name: &'static str, period: Duration, job: F) -> JoinHandle<()>
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), String>> + Send + 'static,
{
    let interval = chrono::Duration::from_std(period).unwrap_or(chrono::Duration::seconds(1));
    spawn_scheduled(name, IntervalTrigger::new(local_tz(), interval, clock::utc_now()), clock::utc_now, job)
}

/// The tasks of the jobs this process owns, so shutdown can stop them (`scheduler.shutdown(wait=False)`).
#[derive(Default)]
pub struct Scheduler {
    handles: Vec<JoinHandle<()>>,
}

impl Scheduler {
    /// Stop scheduling; runs that are going are not waited for.
    pub fn shutdown(&self) {
        for h in &self.handles {
            h.abort();
        }
        if !self.handles.is_empty() {
            eprintln!("Scheduler stopped");
        }
    }
}

/// Start what this process owns. Call once, after the Python original is up (it creates and migrates the database
/// before it listens).
pub async fn start(state: &AppState) -> Scheduler {
    let mut scheduler = Scheduler::default();
    jobs::start_job_worker(state, &mut scheduler.handles).await;
    if rust_scheduler_enabled() {
        jobs::start_scheduler(state, &mut scheduler.handles).await;
    } else {
        eprintln!("Scheduler: Python (RC_ORIGINAL_SCHEDULER)");
    }
    scheduler
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::atomic::AtomicUsize;

    use chrono::NaiveDate;

    use super::*;

    thread_local! {
        static BEGAN: Cell<Option<tokio::time::Instant>> = const { Cell::new(None) };
        /// Milliseconds the test clock has jumped ahead of tokio's (a suspended machine).
        static JUMP_MS: Cell<i64> = const { Cell::new(0) };
    }

    /// The test clock: tokio's paused time on top of a fixed instant (the tests run on a current-thread runtime).
    fn test_now() -> NaiveDateTime {
        let began = BEGAN.with(|b| {
            b.get().unwrap_or_else(|| {
                let t = tokio::time::Instant::now();
                b.set(Some(t));
                t
            })
        });
        let base = NaiveDate::from_ymd_opt(2026, 6, 23).and_then(|d| d.and_hms_opt(0, 0, 0)).unwrap_or_default();
        base + chrono::Duration::from_std(tokio::time::Instant::now() - began).unwrap_or_default() + chrono::Duration::milliseconds(JUMP_MS.with(Cell::get))
    }

    fn spawn_test<F, Fut>(period: Duration, job: F) -> JoinHandle<()>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), String>> + Send + 'static,
    {
        let _ = test_now(); // start the clock now
        let interval = chrono::Duration::from_std(period).unwrap_or_default();
        spawn_scheduled("t", IntervalTrigger::new(chrono_tz::Tz::UTC, interval, test_now()), test_now, job)
    }

    #[tokio::test(start_paused = true)]
    async fn interval_first_run_after_one_period_and_skips_missed_ticks() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = runs.clone();
        let handle = spawn_test(Duration::from_secs(10), move || {
            let counter = counter.clone();
            async move {
                // The first run takes 25 s: the ticks at 20 s and 30 s fall inside it or just after.
                if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_secs(25)).await;
                }
                Ok(())
            }
        });
        tokio::time::sleep(Duration::from_secs(9)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 0, "no run before one period");
        tokio::time::sleep(Duration::from_secs(2)).await; // t = 11
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        tokio::time::sleep(Duration::from_secs(20)).await; // t = 31: the first run is still going (until 35)
        assert_eq!(runs.load(Ordering::SeqCst), 1, "no overlapping run while the first is going");
        tokio::time::sleep(Duration::from_secs(10)).await; // t = 41: it ended at 35; the ticks at 20 and 30 are gone, the one at 40 ran
        assert_eq!(runs.load(Ordering::SeqCst), 2, "the dropped ticks are not made up, the next grid tick runs");
        handle.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_tick_that_fell_due_a_moment_before_the_end_of_the_run_is_still_dropped() {
        // The slow-poll case of the job worker: a 120 s wait on a 30 s grid ends a few ms after the tick at 120 s.
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = runs.clone();
        let handle = spawn_test(Duration::from_secs(10), move || {
            let counter = counter.clone();
            async move {
                if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                    // runs from 10 s to 30.005 s: the tick at 30 s falls inside it
                    tokio::time::sleep(Duration::from_millis(20_005)).await;
                }
                Ok(())
            }
        });
        tokio::time::sleep(Duration::from_secs(35)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1, "the tick at 30 s is not run late at 30.005 s");
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 2, "the next one is the grid point at 40 s");
        handle.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_panicking_run_does_not_stop_the_schedule() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = runs.clone();
        let handle = spawn_test(Duration::from_secs(1), move || {
            let counter = counter.clone();
            async move {
                assert!(counter.fetch_add(1, Ordering::SeqCst) != 0, "first run panics");
                Err("second run fails".to_string())
            }
        });
        tokio::time::sleep(Duration::from_millis(3500)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 3);
        handle.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_wakeup_coalesces_and_a_missed_run_is_skipped() {
        // The wall clock jumps ahead while the loop sleeps (a suspended machine). Fire times 5, 10, 15 are due.
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = runs.clone();
        let handle = spawn_test(Duration::from_secs(5), move || {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });
        tokio::time::sleep(Duration::from_millis(4900)).await;
        JUMP_MS.with(|j| j.set(10_200)); // the clock reads 15.1 s when the loop wakes at 5 s
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1, "5, 10 and 15 are coalesced into one run (15 is within the grace time)");
        handle.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_started_more_than_the_grace_time_late_is_skipped() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = runs.clone();
        let handle = spawn_test(Duration::from_secs(5), move || {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        });
        tokio::time::sleep(Duration::from_millis(4900)).await;
        JUMP_MS.with(|j| j.set(7_600)); // the clock reads 12.5 s at the wake-up: 5 and 10 are due, 10 is 2.5 s old
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 0, "missed by more than misfire_grace_time (1 s): skipped");
        // The schedule goes on with the first fire time after now (15 s on the jumped clock = 7.4 s of tokio time).
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        handle.abort();
    }
}
