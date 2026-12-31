//! Supervision for long-lived server and device processes. When a worker
//! fails or panics, that is logged, its [`SupervisionPolicy`] (from Milestone
//! 47) restarts it with backoff, and its history can be read afterwards.

use std::future::Future;

use rustnative_core::panic::{catch_async, is_cancellation, panic_message};
use rustnative_core::{AppError, SupervisionPolicy};

/// What happened to a supervised worker.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorkerEvent {
    /// It started (how many times by now, this one included).
    Started(u32),
    /// It failed, with the worker's own error, or what its panic said.
    Failed(AppError),
    /// It finished on its own.
    Finished,
    /// The policy gave up.
    GaveUp,
}

fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic".to_owned())
}

/// Why work that unwound with `payload` failed: `panicked`, or, when it was
/// cancelled because its offloaded work was dropped, that.
pub(crate) fn unwound(payload: &(dyn std::any::Any + Send), panicked: &str) -> String {
    if is_cancellation(payload) { panic_message(payload) } else { panicked.to_owned() }
}

/// How much of a worker's history is kept: its last events.
const HISTORY: usize = 64;

fn note(history: &mut Vec<WorkerEvent>, event: WorkerEvent) {
    // Bounded: a worker that is meant to run for ever may fail for ever.
    if history.len() == HISTORY {
        history.remove(0);
    }
    history.push(event);
}

/// Runs the worker that `make()` returns, under `policy`. A failure (an
/// `Err` or a panic) is logged, and restarts it after the policy's delay,
/// until the policy gives up: only failures close together count, and are
/// forgotten once it ran for longer than [`SupervisionPolicy::steady_after`].
/// Returns the worker's history, its last 64 events.
pub async fn supervise<F, Fut>(policy: SupervisionPolicy, make: F) -> Vec<WorkerEvent>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<(), AppError>> + Send,
{
    let mut history = Vec::new();
    // The failures close together, which the policy counts, and all runs.
    let (mut attempt, mut runs) = (0_u32, 0_u32);
    loop {
        runs = runs.saturating_add(1);
        note(&mut history, WorkerEvent::Started(runs));
        let began = tokio::time::Instant::now();
        let error = match catch_async(make()).await {
            Ok(Ok(())) => {
                note(&mut history, WorkerEvent::Finished);
                break;
            }
            Ok(Err(error)) => error,
            Err(panic) => unwound(&*panic, &panic_text(&*panic)).into(),
        };
        if began.elapsed() > policy.steady_after() {
            attempt = 0;
        }
        attempt = attempt.saturating_add(1);
        let delay = policy.restart_delay(attempt);
        let next = delay.map_or_else(
            || "it is not started again".to_owned(),
            |delay| format!("it starts again in {delay:?}"),
        );
        rustnative_core::log::error(&format!(
            "rustnative-durable: a supervised worker failed in run {runs}: {error}; {next}"
        ));
        note(&mut history, WorkerEvent::Failed(error));
        let Some(delay) = delay else {
            note(&mut history, WorkerEvent::GaveUp);
            break;
        };
        tokio::time::sleep(delay).await;
    }
    history
}
