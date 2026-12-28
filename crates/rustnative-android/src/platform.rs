//! The `Platform` entry point this backend exposes to `rustnative_core`.

use rustnative_core::app_id::InvalidAppId;
use rustnative_core::{Application, Platform, PlatformCapabilities, RunError};

use crate::Error;

/// The Android backend an application hands its `Application` to.
///
/// # `run` on Android
///
/// Android owns the main thread's loop, so `run` does not block: called
/// from the application's `main` — which `export_main!` exports for the
/// launcher activity to start — it keeps the application, shows its primary
/// window in the activity, and returns `Ok(())`. From then on the main
/// looper drives the application until its primary activity finishes; it
/// outlives configuration changes and activity recreation. Called anywhere
/// else, `run` refuses with [`Error::NoActivity`].
#[derive(Debug, Default, Clone)]
pub struct AndroidPlatform {
    app_id: Option<String>,
}

impl AndroidPlatform {
    /// Creates the backend. Equivalent to [`Default::default`].
    #[must_use]
    pub const fn new() -> Self {
        Self { app_id: None }
    }

    /// Identifies the application, with the same signature as the desktop
    /// backends so one `main` builds for all of them. On Android the
    /// package is single-instance by construction and its identity is the
    /// package name fixed at build time (`rustnative.toml`'s `app.id`), so
    /// the id is recorded for [`Self::app_id`] and changes nothing else.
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
}

#[cfg(target_os = "android")]
impl Platform for AndroidPlatform {
    type Error = Error;

    fn run(&mut self, mut application: Application) -> Result<(), RunError<Self::Error>> {
        use rustnative_core::WindowId;
        let Some(pending) = crate::entry::take_pending() else {
            return Err(RunError::refused(application, Error::NoActivity));
        };
        rustnative_core::perf::mark(rustnative_core::perf::StartupPhase::RuntimeReady);
        crate::inspect::enable_from_intent(&mut application, pending.intent.as_ref());
        // Another host may have shown it: here nothing has the focus yet.
        for window in application.window_ids() {
            application.adopt_focus(window, None);
        }
        let backend = crate::backend::Backend::start(application);
        let attached = backend.guarded(WindowId::PRIMARY, |registry| {
            registry.attach_activity(
                WindowId::PRIMARY,
                pending.activity,
                pending.root,
                pending.intent.as_ref().filter(|_| !pending.told),
            )?;
            Ok((registry.flow(), ()))
        });
        crate::entry::deliver_early();
        backend.drain();
        if let Some(error) = backend.take_error() {
            return Err(error.into());
        }
        if attached.is_some() {
            rustnative_core::perf::mark(rustnative_core::perf::StartupPhase::FirstFrame);
            // The first idle after this marks content and interaction.
            crate::jni_host::best_effort(
                crate::jni_host::Class::Bridge,
                "scheduleIdle",
                "()Z",
                &[],
            );
        }
        Ok(())
    }

    fn style_capabilities(&self) -> rustnative_core::StyleCapabilities {
        rustnative_style::ANDROID
    }

    fn unit_mapping(&self) -> Option<rustnative_core::UnitMapping> {
        Some(rustnative_style::ANDROID_UNITS)
    }

    fn capabilities(&self) -> PlatformCapabilities {
        crate::capabilities::current()
    }

    fn native_extension(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(not(target_os = "android"))]
impl Platform for AndroidPlatform {
    type Error = Error;

    fn run(&mut self, application: Application) -> Result<(), RunError<Self::Error>> {
        Err(RunError::refused(application, Error::UnsupportedHost))
    }

    fn style_capabilities(&self) -> rustnative_core::StyleCapabilities {
        rustnative_style::ANDROID
    }

    fn unit_mapping(&self) -> Option<rustnative_core::UnitMapping> {
        Some(rustnative_style::ANDROID_UNITS)
    }

    fn capabilities(&self) -> PlatformCapabilities {
        PlatformCapabilities::default()
    }

    fn native_extension(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use rustnative_conformance::refusal::a_refused_start_leaves_it_unstarted;

    use super::*;

    #[test]
    fn a_start_on_another_system_gives_the_application_back() {
        let refused = a_refused_start_leaves_it_unstarted(|application| {
            AndroidPlatform::new().run(application)
        });
        assert!(matches!(refused, Error::UnsupportedHost), "{refused:?}");
    }
}
