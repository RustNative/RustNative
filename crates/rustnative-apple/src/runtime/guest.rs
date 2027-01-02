//! An application that runs inside another program, under that program's
//! run loop.
//!
//! The framework's work goes through the main run loop, whoever runs it, so a
//! guest needs nothing of its host but that. Where the framework would end its
//! own loop (its primary window closes, or something failed), it notes that
//! and leaves the host's alone.

use std::marker::PhantomData;
use std::rc::Rc;

use rustnative_core::{Application, Lifecycle, ServiceError};

use super::{Backend, Running, Toolkit, best_effort};
use crate::Error;

const SAVING: &str = "saving the final state of an application in another program";
const LOST: &str = "its last changes are lost";

/// An application that runs in another program.
pub struct Guest<'a, T: Toolkit> {
    backend: Running<T>,
    closed: bool,
    /// Whether the host took the panic that ended the application
    /// ([`Self::take_error`]).
    panicked: bool,
    _application: PhantomData<&'a mut Application>,
}

impl<T: Toolkit> std::fmt::Debug for Guest<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Guest").field("finished", &self.is_finished()).finish_non_exhaustive()
    }
}

impl<'a, T: Toolkit> Guest<'a, T> {
    /// Brings up `application`'s windows, the primary one in `embedded` if
    /// the host gives a container for it.
    ///
    /// # Errors
    ///
    /// A window could not be realized.
    ///
    /// # Safety
    ///
    /// The value is dropped before `'a` ends, and so not forgotten: nobody
    /// but the caller may own it.
    pub unsafe fn start(
        application: &'a mut Application,
        toolkit: Rc<T>,
        embedded: Option<T::Container>,
    ) -> Result<Self, Error> {
        // SAFETY: this function's own contract: the value made below holds
        // what is returned here, and lets go of it. Until it is made, the
        // backend detaches itself, also as a panic of the application's
        // unwinds.
        let backend = unsafe { Backend::attach(application, toolkit, embedded) };
        backend.enter(|registry| {
            registry.refresh_host_traits()?;
            registry.sync()
        })?;
        backend.drain();
        Ok(Self { backend, closed: false, panicked: false, _application: PhantomData })
    }

    /// Whether the application has ended: its primary window closed, or
    /// something failed.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.backend.is_finished()
    }

    /// The failure that ended it, if one did.
    pub fn take_error(&mut self) -> Option<Error> {
        let error = self.backend.take_error();
        self.panicked |= matches!(error, Some(Error::ComponentPanicked { .. }));
        error
    }

    /// Ends the application: its windows go, it hears
    /// `Lifecycle::Terminating`, and its state is saved. Once it has ended,
    /// this does nothing.
    ///
    /// # Errors
    ///
    /// The store refused its last state, or a component panicked as it heard
    /// of the end, which [`Self::take_error`] says too unless something had
    /// failed before.
    pub fn close(&mut self) -> Result<(), ServiceError> {
        if std::mem::replace(&mut self.closed, true) {
            return Ok(());
        }
        self.backend.detach();
        let panicked = self.panicked
            || self.backend.failed(|error| matches!(error, Error::ComponentPanicked { .. }));
        let contains = panicked || std::thread::panicking();
        let told = rustnative_core::panic::guarded("the end of the run", contains, || {
            self.backend.enter(|registry| {
                registry
                    .with_application(|application| application.lifecycle(Lifecycle::Terminating))
            })
        });
        told.unwrap_or_else(|again| {
            let said = format!("a component panicked as it heard of the end: {again}");
            if !panicked {
                self.backend.finish(Some(Error::ComponentPanicked { message: again.message }));
            }
            Err(ServiceError::new(said))
        })
    }

    /// Ends the application as the host is done with it, unless the host
    /// did.
    ///
    /// # Errors
    ///
    /// A component panicked as it heard of the end, and nothing had failed
    /// before that the host could have asked for.
    pub fn finish(&mut self) -> Result<(), Error> {
        if self.closed {
            return Ok(());
        }
        let known = self.panicked || self.backend.failed(|_| true);
        let saved = self.close();
        match self.backend.take_error() {
            Some(error) if !known => Err(error),
            _ => {
                best_effort(saved, SAVING, LOST);
                Ok(())
            }
        }
    }
}

impl<T: Toolkit> Drop for Guest<'_, T> {
    fn drop(&mut self) {
        best_effort(self.close(), SAVING, LOST);
    }
}
