//! The portable service contracts (`rustnative_core::Services`) on Linux.
//!
//! | Service | Linux |
//! |---|---|
//! | [`LinuxClipboard`] | the display's `GdkClipboard` |
//! | [`LinuxFileDialogs`] | `GtkFileDialog` — the FileChooser portal where the desktop provides one, GTK's own dialog otherwise |
//! | [`LinuxSystem`] | the OpenURI portal or GIO's default handler; notifications through the notification server or portal |
//! | [`SoupHttp`] | libsoup 3, with certificate pins checked at the TLS handshake |
//! | [`LinuxPrinting`] | GTK's print operation: CUPS's printers, or a PDF file |
//! | [`LinuxSerial`] | termios on `/dev/tty*` |
//! | [`LinuxLocale`] | glibc's locales: `printf`, `strfmon`, `strftime`, `strcoll`, `towupper` |
//! | [`LinuxSecureStorage`] | the desktop's keyring, through the Secret Service |
//! | [`LinuxPermissions`] | ungated unsandboxed; the Camera and Location portals in a sandbox |
//! | [`LinuxPush`], [`LinuxStore`] | unavailable, saying why: no desktop push service or in-app billing |
//! | [`LinuxConditions`] | GIO's network monitor and UPower |
//! | [`PixbufDecoder`] | gdk-pixbuf's loaders |
//! | [`FileStateStore`] | crash-safe files under `$XDG_STATE_HOME/<app-id>/state` |
//!
//! A service is `Send + Sync` and may be called from any thread; the ones
//! that touch GTK run their GTK half on the GTK thread ([`on_gtk`]) and
//! await it.

pub(crate) mod clipboard;
mod data;
mod dialogs;
mod http;
mod industrial;
mod locale;
mod permissions;
mod product;
mod secure_storage;
mod state_store;
mod system;

use std::future::Future;

pub use clipboard::LinuxClipboard;
pub use data::{LinuxConditions, PixbufDecoder};
pub use dialogs::LinuxFileDialogs;
pub use http::SoupHttp;
pub use industrial::{LinuxPrinting, LinuxSerial};
pub use locale::LinuxLocale;
pub use permissions::LinuxPermissions;
pub use product::{LinuxPush, LinuxStore};
use rustnative_core::ServiceError;
pub use secure_storage::LinuxSecureStorage;
pub use state_store::FileStateStore;
pub use system::LinuxSystem;

/// Runs `work` for whoever holds the other end of `reply`, and drops it as
/// soon as nobody does: a caller that gave up on a dialog or a request
/// (dropped its future) takes it back rather than leaving it to run.
pub(crate) async fn answer<R>(
    mut reply: tokio::sync::oneshot::Sender<R>,
    work: impl Future<Output = R>,
) {
    let mut work = std::pin::pin!(work);
    let outcome = std::future::poll_fn(|context| {
        if reply.poll_closed(context).is_ready() {
            return std::task::Poll::Ready(None);
        }
        work.as_mut().poll(context).map(Some)
    })
    .await;
    if let Some(outcome) = outcome {
        // Refused only when the caller went this moment.
        drop(reply.send(outcome));
    }
}

/// Runs `work` on the GTK thread — the default main context's owner — and
/// awaits its result from wherever the caller is.
pub(crate) async fn on_gtk<R, F, W>(work: W) -> Result<R, ServiceError>
where
    W: FnOnce() -> F + Send + 'static,
    F: Future<Output = Result<R, ServiceError>> + 'static,
    R: Send + 'static,
{
    let (reply, answered) = tokio::sync::oneshot::channel();
    gtk::glib::MainContext::default().invoke(crate::gtk::callbacks::callback!(
        @unbound "service invoke",
        None,
        || (),
        move || {
            gtk::glib::MainContext::default().spawn_local(async move {
                answer(reply, work()).await;
            });
        }
    ));
    answered.await.map_err(|_| ServiceError::new("the GTK main loop ended before answering"))?
}

/// Runs `work` on the GTK thread and waits for it — directly when this is
/// the GTK thread — for the synchronous service contracts.
pub(crate) fn on_gtk_blocking<R, W>(work: W) -> Result<R, ServiceError>
where
    W: FnOnce() -> Result<R, ServiceError> + Send + 'static,
    R: Send + 'static,
{
    let context = gtk::glib::MainContext::default();
    if context.is_owner() {
        return work();
    }
    let (reply, answer) = std::sync::mpsc::channel();
    context.invoke(crate::gtk::callbacks::callback!(
        @unbound "blocking service invoke",
        None,
        || (),
        move || {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the receiver may have hung up, and then no one is waiting for the answer"
            )]
            let _ = reply.send(work());
        }
    ));
    answer
        .recv_timeout(std::time::Duration::from_secs(60))
        .map_err(|_| ServiceError::new("the GTK main loop is not running, or did not answer"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gtk::testing;

    #[test]
    fn work_nobody_waits_for_is_dropped() {
        struct Dropped(std::rc::Rc<std::cell::Cell<bool>>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        let (reply, waiting) = tokio::sync::oneshot::channel::<()>();
        let gone = std::rc::Rc::new(std::cell::Cell::new(false));
        let held = Dropped(std::rc::Rc::clone(&gone));
        drop(waiting);
        gtk::glib::MainContext::new().block_on(answer(reply, async move {
            let _held = held;
            std::future::pending::<()>().await;
        }));
        assert!(gone.get());
    }

    /// Checklist row 7: service work asked for from any thread runs on the
    /// GTK thread, the default main context's owner, and its answer comes
    /// back to the thread that asked.
    #[test]
    fn service_work_asked_for_from_another_thread_runs_on_the_gtk_thread() {
        testing::on_gtk(|| {
            let gtk_thread = std::thread::current().id();
            let on_gtk_thread = || {
                let context = gtk::glib::MainContext::default();
                Ok((context.is_owner(), std::thread::current().id()))
            };
            let asker = std::thread::spawn(move || {
                let blocking = on_gtk_blocking(on_gtk_thread);
                let asynchronous = gtk::glib::MainContext::new()
                    .block_on(on_gtk(move || async move { on_gtk_thread() }));
                (blocking, asynchronous)
            });
            while !asker.is_finished() {
                testing::pump_for(std::time::Duration::from_millis(5));
            }
            let (blocking, asynchronous) = asker.join().expect("the asking thread finishes");
            for answer in [blocking, asynchronous] {
                let (owner, thread) = answer.expect("the GTK thread answers");
                assert!(owner, "the work ran with the default main context held");
                assert_eq!(thread, gtk_thread, "the work ran on the GTK thread");
            }
        });
    }
}
