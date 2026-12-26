//! Request scopes: work tied to a request's lifetime, as a component's
//! tasks are tied to its (Milestone 18). When the response is sent, or the
//! client goes away, everything spawned in the scope is cancelled.

use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use rustnative_core::panic::catch_async;
use tokio::sync::Notify;
use tokio::task::AbortHandle;

/// A request's task scope; cloning shares it.
#[derive(Debug, Clone)]
pub struct RequestScope {
    /// What was spawned; `None` once the request has ended.
    tasks: Arc<Mutex<Option<Vec<AbortHandle>>>>,
    ended: Arc<Notify>,
}

impl Default for RequestScope {
    fn default() -> Self {
        Self { tasks: Arc::new(Mutex::new(Some(Vec::new()))), ended: Arc::default() }
    }
}

impl RequestScope {
    /// Spawns `work` on the runtime, cancelled when the request ends; when
    /// it has already ended, `work` is dropped unstarted (`L9-F25`).
    pub fn spawn<F>(&self, work: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        // One lock over both, so a cancel cannot come between them.
        if let Some(tasks) = &mut *self.tasks.lock().unwrap_or_else(PoisonError::into_inner) {
            tasks.push(tokio::spawn(catch_async(work)).abort_handle());
        }
    }

    /// Whether the request has ended.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner).is_none()
    }

    /// Waits until the request has ended.
    #[cfg(feature = "db")]
    pub(crate) async fn cancelled(&self) {
        // Made before the look, so it hears an end that comes in between.
        let ended = self.ended.notified();
        if !self.is_cancelled() {
            ended.await;
        }
    }

    /// Ends the scope: cancels everything spawned in it, and a
    /// transaction tied to it rolls back. The server does this when the
    /// response is sent.
    pub fn cancel(&self) {
        let tasks = self.tasks.lock().unwrap_or_else(PoisonError::into_inner).take();
        for task in tasks.into_iter().flatten() {
            task.abort();
        }
        self.ended.notify_waiters();
    }
}

/// Cancels the scope when dropped: when the response has been produced, or
/// the future answering the request was dropped because the client left.
pub(crate) struct ScopeGuard(pub(crate) RequestScope);

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        self.0.cancel();
    }
}
