//! The seam a platform backend implements to run an [`crate::Application`].

use std::any::Any;
use std::error::Error;
use std::fmt;

use crate::application::Application;
use crate::capability::PlatformCapabilities;

/// A native platform adapter capable of running an [`Application`]'s event
/// loop. Implemented by platform crates (for example,
/// `rustnative-windows::WindowsPlatform`); `rustnative-core` itself never
/// implements this for a real backend — see the crate root's module-level
/// documentation for why no platform/OS API dependency belongs here.
pub trait Platform {
    /// This backend's error type for a failed [`Self::run`].
    type Error: Error + Send + Sync + 'static;

    /// Runs the native event loop until the application exits. On a system
    /// that owns the loop itself (Android), it hands the application to that
    /// loop and returns.
    ///
    /// An application runs once: it is this backend's from here on, and gone
    /// when it has exited. Only a start that is refused gives it back.
    ///
    /// `Ok(())` does not always mean that it ran: where one instance runs at
    /// a time and another has taken this launch, it is dropped without having
    /// been started.
    ///
    /// # Errors
    ///
    /// - [`RunError::Refused`], with the application, if nothing of it was
    ///   started: no display answers, or this is not the backend's own
    ///   system. Nothing was asked of the application or told to it, so
    ///   another platform can run it.
    /// - [`RunError::Failed`] if it had begun and an unrecoverable native
    ///   error ended it — for `rustnative-windows`, this includes a component
    ///   panicking inside a `WNDPROC` callback (see its
    ///   `Error::ComponentPanicked`).
    fn run(&mut self, application: Application) -> Result<(), RunError<Self::Error>>;

    /// Reports the portable features available from this adapter at
    /// runtime.
    fn capabilities(&self) -> PlatformCapabilities {
        PlatformCapabilities::default()
    }

    /// How this backend answers each style property — realized,
    /// approximated (and how), or unavailable (and why) — `PLAN.md` 2.14's
    /// per-property form of 2.5. A backend that has not answered reports
    /// everything unavailable.
    fn style_capabilities(&self) -> crate::style::StyleCapabilities {
        crate::style::StyleCapabilities::NONE
    }

    /// How this backend maps the style vocabulary's units onto its own, if
    /// it has recorded one.
    fn unit_mapping(&self) -> Option<crate::style::UnitMapping> {
        None
    }

    /// Explicit escape hatch for backend-specific functionality.
    /// Applications may downcast this value at their platform boundary
    /// without allowing platform types to leak into `rustnative-core`.
    fn native_extension(&self) -> &dyn Any;
}

/// Why [`Platform::run`] did not run an application to its end: `E` is the
/// backend's own error.
///
/// ```
/// use rustnative_core::{Application, Platform, RunError};
///
/// /// On `first`, or on `second` if `first` cannot start.
/// fn run_on<A: Platform, B: Platform>(
///     first: &mut A,
///     second: &mut B,
///     application: Application,
/// ) -> Result<(), Box<dyn std::error::Error>> {
///     match first.run(application) {
///         Err(RunError::Refused { application, .. }) => second.run(*application)?,
///         ran => ran?,
///     }
///     Ok(())
/// }
/// ```
///
/// In a backend, `?` on its own error says the run failed
/// ([`Self::Failed`]): a refusal is always said on purpose, by
/// [`Self::refused`].
#[non_exhaustive]
pub enum RunError<E> {
    /// The start was refused before anything was done with the application,
    /// which another platform may run.
    Refused {
        /// The application, as it was handed over.
        application: Box<Application>,
        /// Why this backend cannot start it; boxed, so that this error is
        /// no larger than the backend's own.
        error: Box<E>,
    },
    /// The application had begun, and is gone.
    Failed(E),
}

impl<E> RunError<E> {
    /// Refuses to start `application`, and gives it back.
    #[must_use]
    pub fn refused(application: Application, error: E) -> Self {
        Self::Refused { application: Box::new(application), error: Box::new(error) }
    }

    /// The backend's own error.
    pub const fn error(&self) -> &E {
        match self {
            Self::Refused { error, .. } => error,
            Self::Failed(error) => error,
        }
    }

    /// The backend's own error; an application that was given back is
    /// dropped.
    pub fn into_error(self) -> E {
        match self {
            Self::Refused { error, .. } => *error,
            Self::Failed(error) => error,
        }
    }
}

impl<E> From<E> for RunError<E> {
    fn from(error: E) -> Self {
        Self::Failed(error)
    }
}

impl<E: fmt::Debug> fmt::Debug for RunError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Refused { .. } => "Refused",
            Self::Failed(_) => "Failed",
        };
        f.debug_tuple(name).field(self.error()).finish()
    }
}

/// As the backend's own error says it.
impl<E: fmt::Display> fmt::Display for RunError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error().fmt(f)
    }
}

impl<E: Error> Error for RunError<E> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.error().source()
    }
}

/// A marker error for a [`Platform`] implementation that has no real
/// backend for the current build (for example, a target with no realized
/// platform adapter yet). Not itself a [`Platform`] impl — it exists to be
/// used as `Platform::Error` by a stub implementation, so that stub fails
/// with a clear, catchable error instead of an opaque abort or a
/// compile-time absence of any `Platform` impl at all.
#[derive(Debug)]
pub struct UnsupportedPlatform;

impl fmt::Display for UnsupportedPlatform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("this platform is not implemented by the selected backend")
    }
}

impl Error for UnsupportedPlatform {}

impl From<RunError<Self>> for UnsupportedPlatform {
    fn from(error: RunError<Self>) -> Self {
        error.into_error()
    }
}
