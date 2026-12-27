//! Native OS-service integrations: clipboard, shell/system, file dialogs,
//! and tray notifications. Each lives in its own module but shares the two
//! async execution helpers below.

pub mod clipboard;
#[cfg(test)]
#[cfg(windows)]
mod conformance;
#[cfg(windows)]
pub mod data;
pub mod dialogs;
#[cfg(windows)]
pub mod http;
#[cfg(windows)]
pub mod industrial;
#[cfg(windows)]
pub mod locale;
#[cfg(windows)]
pub(crate) mod notifications;
#[cfg(windows)]
pub mod permissions;
#[cfg(windows)]
pub mod product;
#[cfg(windows)]
pub mod secure_storage;
#[cfg(windows)]
pub mod state_store;
pub mod system;

/// Runs `f` on tokio's dedicated blocking-task pool rather than a scheduler
/// worker thread. Every `f` here wraps a synchronous Win32 call (there is no
/// async I/O on this side of the FFI boundary at all) — running it inline in
/// an `async fn` body would still block whichever worker thread executes it
/// to completion, and with only a couple of shared workers backing the whole
/// framework (see `rustnative_core`'s scheduler), one open file-picker or
/// blocked `ShellExecuteW` call could stall every other component's pending
/// task in the process. `spawn_blocking` moves the call to a pool sized for
/// exactly this.
#[cfg(windows)]
pub(crate) async fn run_blocking<T, F>(f: F) -> Result<T, rustnative_core::ServiceError>
where
    F: FnOnce() -> Result<T, rustnative_core::ServiceError> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|error| {
        Err(rustnative_core::ServiceError::new("blocking task panicked").with_source(error))
    })
}

/// Runs a shell-dialog request on a newly-created STA thread. Tokio's
/// blocking pool deliberately reuses worker threads and therefore cannot
/// establish an apartment-model invariant for COM UI APIs.
#[cfg(windows)]
pub(crate) async fn run_sta<T, F>(f: F) -> Result<T, rustnative_core::ServiceError>
where
    F: FnOnce() -> Result<T, rustnative_core::ServiceError> + Send + 'static,
    T: Send + 'static,
{
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("rustnative-dialog-sta".to_owned())
        .spawn(move || {
            let result = match crate::ffi::Apartment::single_threaded() {
                // Left once `f`, the thread's only COM activity, is done.
                Ok(_apartment) => f(),
                Err(code) => Err(rustnative_core::ServiceError::new(format!(
                    "failed to initialize the dialog STA (HRESULT 0x{code:08X})"
                ))),
            };
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the receiver may have hung up, and then no one is waiting for the answer"
            )]
            let _ = sender.send(result);
        })
        .map_err(|error| {
            rustnative_core::ServiceError::new(format!("failed to start dialog STA: {error}"))
                .with_source(error)
        })?;
    receiver.await.map_err(|_| {
        rustnative_core::ServiceError::new("dialog STA terminated before returning a result")
    })?
}
