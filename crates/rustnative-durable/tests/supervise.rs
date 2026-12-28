//! A supervised worker over a long life (one test: the log is the process's).

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rustnative_core::SupervisionPolicy;
use rustnative_durable::{WorkerEvent, supervise};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn write(line: &str) {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).push(line.to_owned());
}

/// A worker allowed one restart, whose every run but the last lasts so many
/// seconds; its history.
async fn worker(seconds: u64, runs: u32) -> Vec<WorkerEvent> {
    let policy = SupervisionPolicy::RestartWithBackoff {
        initial: Duration::from_secs(1),
        max: Duration::from_secs(90),
        attempts: 1,
    };
    let run = AtomicU32::new(0);
    supervise(policy, || {
        let run = run.fetch_add(1, Ordering::SeqCst) + 1;
        async move {
            tokio::time::sleep(Duration::from_secs(if run < runs { seconds } else { 0 })).await;
            // As many as there were lines before it: a failure is said when
            // it happens, not once the worker is given up.
            let said = LINES.lock().unwrap_or_else(PoisonError::into_inner).len();
            Err(format!("failure {run} after {said}").into())
        }
    })
    .await
}

// Durable review D2: failures were counted over the worker's whole life, so
// a worker that failed twice in a year was dead for good, unsaid until then.
#[tokio::test(start_paused = true)]
async fn a_workers_failures_are_forgotten_after_a_healthy_run() {
    rustnative_core::log::set_error_log(write);
    let failed = |run: u32| WorkerEvent::Failed(format!("failure {run} after {}", run - 1).into());
    // Not longer than the longest delay: these are failures close together.
    let history = worker(89, 100).await;
    let events = [
        WorkerEvent::Started(1),
        failed(1),
        WorkerEvent::Started(2),
        failed(2),
        WorkerEvent::GaveUp,
    ];
    assert_eq!(history, events);

    LINES.lock().unwrap_or_else(PoisonError::into_inner).clear();
    let history = worker(91, 100).await;
    let end = [failed(99), WorkerEvent::Started(100), failed(100), WorkerEvent::GaveUp];
    assert_eq!(history[history.len() - 4..], end, "given up after two at once");
    assert_eq!(history.len(), 64, "its last events");
    let lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(lines.len(), 100, "{lines:?}");
    assert!(lines[0].contains("failure 1 after 0; it starts again in 1s"), "{lines:?}");
    assert!(lines[98].contains("starts again in 1s"), "{lines:?}");
    assert!(lines[99].contains("not started again"), "{lines:?}");
}
