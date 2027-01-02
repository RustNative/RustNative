//! The `Platform` entry point this backend gives an application.

use rustnative_core::app_id::InvalidAppId;
use rustnative_core::{Application, Platform, PlatformCapabilities, RunError};

use crate::Error;

/// The macOS backend an application hands to `rustnative_core::Application`
/// to run.
///
/// It carries only configuration. Everything a running application needs is
/// owned by [`Platform::run`]'s own frame for as long as `AppKit`'s loop
/// runs. The application must be started on the main thread, the only one
/// `AppKit` works on.
#[derive(Debug, Default, Clone)]
pub struct MacosPlatform {
    app_id: Option<String>,
}

impl MacosPlatform {
    /// The backend, as the system has it.
    #[must_use]
    pub const fn new() -> Self {
        Self { app_id: None }
    }

    /// Says which application it is.
    ///
    /// There is one copy of an application in a bundle at a time, and a link
    /// reaches the one that runs: the system sees to both, by the identifier
    /// in the bundle. This id is what the application's own state is kept by
    /// ([`FileStateStore`](crate::FileStateStore)).
    ///
    /// # Errors
    ///
    /// `app_id` is not a reverse domain name of ASCII letters, digits, `-`,
    /// and `_` ([`rustnative_core::app_id::check`]).
    pub fn with_app_id(mut self, app_id: impl Into<String>) -> Result<Self, InvalidAppId> {
        self.app_id = Some(rustnative_core::app_id::checked(app_id)?);
        Ok(self)
    }

    /// The application id, if one was set.
    #[must_use]
    pub fn app_id(&self) -> Option<&str> {
        self.app_id.as_deref()
    }

    /// Runs `application` under a loop that is not the framework's: its
    /// windows come up, and `run` is lent the guest while the host's own
    /// `AppKit` loop runs in it. See [`ExternalLoop`](crate::ExternalLoop).
    ///
    /// ```no_run
    /// # // (Not run: see `Cargo.toml`, `doctest`.)
    /// MacosPlatform::new().with_external(&mut application, |guest| {
    ///     // The host's `NSApplication::run`, or its own turns of the run
    ///     // loop, until `guest.finished()`.
    /// })?;
    /// ```
    ///
    /// The guest cannot be returned, stored, or leaked past the borrow of
    /// `application` (`tests/ui`).
    ///
    /// # Errors
    ///
    /// This is not the main thread, another application already runs on it, or
    /// the first windows could not be realized. After `run`: a component
    /// panicked as it heard of the end ([`Error::ComponentPanicked`]), where
    /// nothing had failed before and `run` had not closed the application
    /// itself.
    #[cfg(target_os = "macos")]
    pub fn with_external<'a, R>(
        &self,
        application: &'a mut Application,
        run: impl FnOnce(&mut crate::ExternalLoop<'a>) -> R,
    ) -> Result<R, Error> {
        application.set_environment(&rustnative_core::keys::CAPABILITIES, self.capabilities());
        crate::appkit::embed::ExternalLoop::run(application, run)
    }

    /// Realizes `application`'s primary window as a view and lends it to
    /// `run`, in which the host places it among its own views and runs its own
    /// loop. See [`EmbeddedRoot`](crate::EmbeddedRoot). The view is released,
    /// and nothing of the host's, when `run` returns or unwinds.
    ///
    /// # Errors
    ///
    /// As [`Self::with_external`].
    #[cfg(target_os = "macos")]
    pub fn embed<'a, R>(
        &self,
        application: &'a mut Application,
        run: impl FnOnce(&mut crate::EmbeddedRoot<'a>) -> R,
    ) -> Result<R, Error> {
        application.set_environment(&rustnative_core::keys::CAPABILITIES, self.capabilities());
        crate::appkit::embed::EmbeddedRoot::run(application, run)
    }
}

impl Platform for MacosPlatform {
    type Error = Error;

    #[cfg(target_os = "macos")]
    fn run(&mut self, mut application: Application) -> Result<(), RunError<Self::Error>> {
        let main = match crate::appkit::app::prepare() {
            Ok(main) => main,
            Err(error) => return Err(RunError::refused(application, error)),
        };
        application.set_environment(&rustnative_core::keys::CAPABILITIES, self.capabilities());
        let url = crate::appkit::surfaces::launch_url(std::env::args_os());
        crate::appkit::app::run(&mut application, main, url).map_err(RunError::from)
    }

    #[cfg(not(target_os = "macos"))]
    fn run(&mut self, application: Application) -> Result<(), RunError<Self::Error>> {
        Err(RunError::refused(application, Error::UnsupportedHost { needs: "macOS" }))
    }

    // The tables describe the backend, not the machine compiling it: a
    // build-time check on another system reads the same answers.
    fn style_capabilities(&self) -> rustnative_core::StyleCapabilities {
        rustnative_style::MACOS
    }

    fn unit_mapping(&self) -> Option<rustnative_core::UnitMapping> {
        Some(rustnative_style::MACOS_UNITS)
    }

    #[cfg(target_os = "macos")]
    fn capabilities(&self) -> PlatformCapabilities {
        crate::appkit::capabilities()
    }

    #[cfg(not(target_os = "macos"))]
    fn capabilities(&self) -> PlatformCapabilities {
        PlatformCapabilities::default()
    }

    fn native_extension(&self) -> &dyn std::any::Any {
        self
    }
}
