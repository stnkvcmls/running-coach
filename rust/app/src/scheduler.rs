//! The background scheduler: the part of `app/main.py`'s APScheduler (`BackgroundScheduler`) that lives in this
//! process. Everything runs as tokio tasks on the server's runtime.
//!
//! Only INTERVAL jobs exist so far (`spawn_interval`); the cron jobs of `lifespan()` (daily sync, weekly review,
//! plan generation) are added later next to `start`, with their own helper. `spawn_interval` copies what the
//! original's `add_job(..., IntervalTrigger(...))` does with its defaults:
//! * the first run is one `period` after start (not at start);
//! * at most one run of a job at a time (`max_instances=1`): a tick that falls while the previous run is still
//!   going is dropped, and the next run is on the original grid;
//! * a job that fails (error or panic) is logged and runs again at its next tick.
//!
//! WHO RUNS THE AI JOB WORKER (ADR-012). Exactly one of the two processes:
//! * Rust (default): `start` registers the worker (30 s) and the reaper (10 min) and reaps at startup;
//!   `original.rs` starts the Python child with `RC_PYTHON_JOBS=0`, which makes `app/main.py` skip its own.
//! * Python: `RC_ORIGINAL_JOBS=1` (kill switch), or VAPID keys are configured (web push is not ported, so
//!   only Python can notify). The child is then started with `RC_PYTHON_JOBS=1`, whatever the environment says.
//!
//! `rust_worker_enabled()` is the single decision both sides read.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use sqlx::SqlitePool;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::coach::jobs::JobWorker;
use crate::config::Settings;

fn truthy(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

fn vapid_configured() -> bool {
    let set = |name: &str| std::env::var(name).is_ok_and(|v| !v.is_empty());
    set("VAPID_PUBLIC_KEY") && set("VAPID_PRIVATE_KEY")
}

/// Does THIS process run the AI job worker? See the module doc: the answer decides the child's `RC_PYTHON_JOBS` too.
pub fn rust_worker_enabled() -> bool {
    !truthy("RC_ORIGINAL_JOBS") && !vapid_configured()
}

/// Run `job` every `period` on its own task, with APScheduler's interval semantics (module doc). `job` returns
/// `Err(text)` for a failure to log. The handle can be aborted to stop the schedule.
pub fn spawn_interval<F, Fut>(name: &'static str, period: Duration, job: F) -> JoinHandle<()>
where
    F: Fn() -> Fut + Send + 'static,
    Fut: Future<Output = Result<(), String>> + Send + 'static,
{
    tokio::spawn(async move {
        let mut next = Instant::now() + period;
        loop {
            tokio::time::sleep_until(next).await;
            // A separate task so a panic costs one run, not the schedule.
            match tokio::spawn(job()).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => eprintln!("Job \"{name}\" raised an exception: {e}"),
                Err(e) => eprintln!("Job \"{name}\" panicked: {e}"),
            }
            // The grid is fixed at start. A tick that fell due while the run was going is gone (APScheduler logs "maximum
            // number of running instances reached"), even one that was a millisecond before its end: the next run is the
            // first grid point after the end of this run. (Tokio's own `MissedTickBehavior::Skip` would run once more at
            // once for the first dropped tick.)
            next += period;
            while next <= Instant::now() {
                next += period;
            }
        }
    })
}

/// Start the jobs this process owns. Call once, after the Python original is up (it creates and migrates the
/// database before it listens).
pub async fn start(db: &SqlitePool, settings: &Arc<Settings>) {
    if !rust_worker_enabled() {
        eprintln!("AI job worker: Python (RC_ORIGINAL_JOBS or VAPID keys set)");
        return;
    }
    eprintln!("AI job worker: Rust");
    let worker = JobWorker::new(db.clone(), settings.clone());
    // Nothing can legitimately be running before the worker starts: every `running` job is a leftover.
    worker.reap_all_at_startup().await;
    let w = worker.clone();
    // main.py:742 / :751: every 30 seconds / every 10 minutes.
    spawn_interval("AI Job Worker", Duration::from_secs(30), move || {
        let w = w.clone();
        async move { w.poll().await }
    });
    spawn_interval("AI Job Reaper", Duration::from_secs(10 * 60), move || {
        let w = worker.clone();
        async move { w.reap().await }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn interval_first_run_after_one_period_and_skips_missed_ticks() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = runs.clone();
        let handle = spawn_interval("t", Duration::from_secs(10), move || {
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
        let handle = spawn_interval("t", Duration::from_secs(10), move || {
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
        let handle = spawn_interval("t", Duration::from_secs(1), move || {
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
}
