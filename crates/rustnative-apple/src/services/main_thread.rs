//! The main thread as the place a service does what only that thread may.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Wake, Waker};

use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use rustnative_core::ServiceError;
use tokio::sync::oneshot;

/// Where the answer to an [`ask_main`] goes. Nobody waits for it any more
/// once it is closed.
pub type Reply<R> = oneshot::Sender<Result<R, ServiceError>>;

/// Runs `ask` on the main thread and awaits what it replies, then or later.
/// If the caller is gone by the time the thread gets to it, it does not run.
///
/// # Errors
///
/// What `ask` replied; or it let go of the reply without one, as when it
/// panicked.
pub async fn ask_main<R: Send + 'static>(
    ask: impl FnOnce(MainThreadMarker, Reply<R>) + Send + 'static,
) -> Result<R, ServiceError> {
    let (reply, answer) = oneshot::channel();
    DispatchQueue::main().exec_async(move || {
        let Some(main) = MainThreadMarker::new().filter(|_| !reply.is_closed()) else { return };
        // A panic drops the reply, and is in the log.
        drop(rustnative_core::panic::guarded("a service", true, || ask(main, reply)));
    });
    answer.await.map_err(|_| ServiceError::new("the service ended without an answer"))?
}

/// [`ask_main`], for what is answered at once.
///
/// # Errors
///
/// What `work` answered, or it panicked.
pub async fn on_main<R: Send + 'static>(
    work: impl FnOnce(MainThreadMarker) -> Result<R, ServiceError> + Send + 'static,
) -> Result<R, ServiceError> {
    // Refused only when nobody waits any more.
    ask_main(move |main, reply| drop(reply.send(work(main)))).await
}

/// What [`detach`] runs, until it is done.
struct Detached(Mutex<Option<Pin<Box<dyn Future<Output = ()> + Send>>>>);

impl Wake for Detached {
    fn wake(self: Arc<Self>) {
        DispatchQueue::main().exec_async(move || {
            let waker = Waker::from(Arc::clone(&self));
            let mut work = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(running) = work.as_mut() else { return };
            let mut context = Context::from_waker(&waker);
            let polled = rustnative_core::panic::guarded("work of a service", true, || {
                running.as_mut().poll(&mut context)
            });
            // One that panicked is over too.
            if polled.is_ok_and(|polled| polled.is_pending()) {
                return;
            }
            *work = None;
        });
    }
}

/// Runs `work` on the main thread, for whoever cannot await it.
pub fn detach(work: impl Future<Output = ()> + Send + 'static) {
    Arc::new(Detached(Mutex::new(Some(Box::pin(work))))).wake();
}
