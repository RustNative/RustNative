//! The `Platform` entry point this backend gives an application.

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
    _private: (),
}

impl MacosPlatform {
    /// The backend, as the system has it.
    #[must_use]
    pub const fn new() -> Self {
        Self { _private: () }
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
        crate::appkit::app::run(&mut application, main, None).map_err(RunError::from)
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
