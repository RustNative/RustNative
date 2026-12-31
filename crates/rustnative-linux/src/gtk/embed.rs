//! Running inside someone else's GTK program (`PLAN.md` Milestone 40):
//!
//! - **guest-runtime mode** ([`ExternalLoop`]): the application's windows
//!   exist and work, but the main loop is the host's — a GTK application
//!   already iterating GLib's default main context, which is all the
//!   framework's work needs;
//! - **embedding inward** ([`EmbeddedRoot`]): the same, with the primary
//!   window realized as a widget the host places in its own widget tree
//!   ([`EmbeddedRoot::widget`]), sized by the host's layout like any other
//!   child; its end removes the framework's widgets and nothing of the
//!   host's.
//!
//! Both are **closure-scoped**: the host's loop runs inside a closure that
//! is lent the guest (`LinuxPlatform::with_external`,
//! `LinuxPlatform::embed`), and everything of the framework's is released
//! when the closure returns or unwinds. The guest is never the host's to
//! keep, so it cannot be leaked with `mem::forget` and leave widgets
//! pointing at an `Application` whose borrow has ended (L6-F54).
//!
//! Where the framework would end its own loop (its primary window closing,
//! a failure, the system shutting down), it records that instead of
//! quitting a loop that is not its own: see [`ExternalLoop::finished`] and
//! [`ExternalLoop::take_error`].

use std::marker::PhantomData;

use gtk::prelude::*;
use rustnative_core::{Application, ServiceError, WindowId};

use super::backend::{Backend, Running};
use crate::Error;

/// What fails, and what that means, where only the log can say so.
const SAVING: &str = "saving the embedded application's final state";
const LOST: &str = "its last changes are lost";

/// The application running under the host's main loop. Lent to the closure
/// given to [`crate::LinuxPlatform::with_external`] for as long as it runs.
pub struct ExternalLoop<'a> {
    backend: Running,
    /// Keeps the system from sleeping or shutting down before the final
    /// flush (`super::lifecycle`).
    inhibitor: super::lifecycle::Inhibitor,
    closed: bool,
    /// Whether the host took the panic that ended the application
    /// ([`Self::take_error`]).
    panicked: bool,
    _application: PhantomData<&'a mut Application>,
}

impl std::fmt::Debug for ExternalLoop<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalLoop").field("finished", &self.finished()).finish_non_exhaustive()
    }
}

impl<'a> ExternalLoop<'a> {
    /// Brings `application`'s windows up, lends them to `run`, and closes
    /// them when `run` returns or unwinds.
    pub(crate) fn run<R>(
        application: &'a mut Application,
        run: impl FnOnce(&mut Self) -> R,
    ) -> Result<R, Error> {
        let mut guest = Self::start(application, false)?;
        let answer = run(&mut guest);
        guest.finish()?;
        Ok(answer)
    }

    fn start(application: &'a mut Application, embedded: bool) -> Result<Self, Error> {
        // A host that already initialized GTK is fine: `init` is idempotent.
        super::app::init()?;
        super::app::refuse_nested()?;
        // SAFETY: `application` is borrowed for `'a`. The value returned
        // lives only in `run`'s stack frame, which that borrow outlives,
        // and is dropped there, which detaches the backend: nothing outside
        // `run` can own it, and so nothing can forget it. Until it is made,
        // `backend` detaches itself, a panic of the application's included.
        let backend = unsafe { Backend::attach(application, embedded) };
        let started = backend.enter(|registry| {
            registry.refresh_host_traits()?;
            registry.sync()
        });
        // Dropping the guest on failure detaches it.
        let inhibitor = backend.enter(|registry| registry.lifecycle_watchers().inhibitor());
        let guest =
            Self { backend, inhibitor, closed: false, panicked: false, _application: PhantomData };
        started?;
        guest.backend.drain();
        Ok(guest)
    }

    /// Whether the application has ended (its primary window closed, a
    /// failure, or the system is shutting down): the host should return from
    /// its closure and carry on, or exit.
    #[must_use]
    pub fn finished(&self) -> bool {
        self.backend.is_finished()
    }

    /// The failure that ended the application, if one did.
    pub fn take_error(&mut self) -> Option<Error> {
        let error = self.backend.take_error();
        self.panicked |= matches!(error, Some(Error::ComponentPanicked { .. }));
        error
    }

    /// Closes the application now: its windows go, it hears
    /// `Lifecycle::Terminating`, and its state is written. Returning from
    /// the closure does the same, but can only log a write that failed; a
    /// host that must know (to say so, or to keep its own document open)
    /// calls this. Closing again does nothing.
    ///
    /// # Errors
    ///
    /// The store refused the application's last state; or a component panicked
    /// as it heard of the end, which [`Self::take_error`] says too unless
    /// something had failed before.
    pub fn close(&mut self) -> Result<(), ServiceError> {
        if std::mem::replace(&mut self.closed, true) {
            return Ok(());
        }
        self.backend.detach();
        // State is on disk before the borrow of the application ends, and
        // before the system may go on.
        let panicked = self.panicked
            || self.backend.failed(|error| matches!(error, Error::ComponentPanicked { .. }));
        let contains = panicked || std::thread::panicking();
        let told = rustnative_core::panic::guarded("the end of the run", contains, || {
            self.backend.enter(|registry| {
                registry.with_application(|application| {
                    application.lifecycle(rustnative_core::Lifecycle::Terminating)
                })
            })
        });
        // Its host may carry on for as long as it likes (re-review R2).
        drop(self.inhibitor.hand_over());
        told.unwrap_or_else(|again| {
            let said = format!("a component panicked as it heard of the end: {again}");
            if !panicked {
                self.backend.finish(Some(Error::ComponentPanicked { message: again.message }));
            }
            Err(ServiceError::new(said))
        })
    }

    /// Closes it as the host's closure returns, unless the host has.
    ///
    /// # Errors
    ///
    /// A component panicked as it heard of the end, and nothing had failed
    /// before, which the host could ask for.
    fn finish(&mut self) -> Result<(), Error> {
        if self.closed {
            return Ok(());
        }
        let known = self.panicked || self.backend.failed(|_| true);
        let saved = self.close();
        match self.backend.take_error() {
            Some(error) if !known => Err(error),
            _ => {
                super::best_effort(saved, SAVING, LOST);
                Ok(())
            }
        }
    }
}

impl Drop for ExternalLoop<'_> {
    fn drop(&mut self) {
        super::best_effort(self.close(), SAVING, LOST);
    }
}

/// The application's primary window as a widget in the host's tree. Lent to
/// the closure given to [`crate::LinuxPlatform::embed`] for as long as it
/// runs.
#[derive(Debug)]
pub struct EmbeddedRoot<'a> {
    guest: ExternalLoop<'a>,
    widget: gtk::Widget,
}

impl<'a> EmbeddedRoot<'a> {
    /// Realizes `application`'s primary window as a widget, lends it to
    /// `run`, and releases it when `run` returns or unwinds.
    pub(crate) fn run<R>(
        application: &'a mut Application,
        run: impl FnOnce(&mut Self) -> R,
    ) -> Result<R, Error> {
        let mut root = Self::start(application)?;
        let answer = run(&mut root);
        root.unparent();
        root.guest.finish()?;
        Ok(answer)
    }

    fn start(application: &'a mut Application) -> Result<Self, Error> {
        let guest = ExternalLoop::start(application, true)?;
        let widget = guest
            .backend
            .enter(|registry| {
                registry
                    .windows
                    .get(&WindowId::PRIMARY)
                    .map(|runtime| runtime.root.clone().upcast::<gtk::Widget>())
            })
            .ok_or(Error::NoDisplay {
                detail: "the application has no primary window to embed".to_owned(),
            })?;
        Ok(Self { guest, widget })
    }

    /// The widget the host places (in a box, a grid, a pane): it takes
    /// whatever size the host's layout gives it, and the application's
    /// tree is laid out at that size.
    #[must_use]
    pub fn widget(&self) -> &gtk::Widget {
        &self.widget
    }

    /// Whether the application has ended.
    #[must_use]
    pub fn finished(&self) -> bool {
        self.guest.finished()
    }

    /// The failure that ended the application, if one did.
    pub fn take_error(&mut self) -> Option<Error> {
        self.guest.take_error()
    }

    /// Takes the widget out of the host's box and closes the application,
    /// as [`ExternalLoop::close`] does.
    ///
    /// # Errors
    ///
    /// As there.
    pub fn close(&mut self) -> Result<(), ServiceError> {
        self.unparent();
        self.guest.close()
    }

    fn unparent(&self) {
        // A box gives the widget up here; in any other container the host
        // removes it (GTK has no container-independent removal). The
        // guest's drop then releases everything the framework created.
        if let Some(container) = self.widget.parent().and_downcast::<gtk::Box>() {
            container.remove(&self.widget);
        }
    }
}

impl Drop for EmbeddedRoot<'_> {
    fn drop(&mut self) {
        // The guest's own drop, next, closes the application.
        self.unparent();
    }
}
