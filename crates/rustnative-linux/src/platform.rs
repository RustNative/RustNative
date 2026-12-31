//! The `Platform` entry point this backend exposes to `rustnative_core`.

use rustnative_core::app_id::InvalidAppId;
use rustnative_core::{Application, Platform, PlatformCapabilities, RunError};

use crate::Error;
use crate::desktop::Session;
use crate::toolkit::ToolkitKind;

/// The Linux backend an application hands to `rustnative_core::Application`
/// to run.
///
/// Carries only configuration; everything a running application needs is
/// owned by [`Platform::run`]'s own frame for as long as the toolkit's main
/// loop runs, as on Windows.
#[derive(Debug, Default, Clone)]
pub struct LinuxPlatform {
    app_id: Option<String>,
    toolkit: ToolkitKind,
}

#[cfg(target_os = "linux")]
impl LinuxPlatform {
    /// Brings up `application`'s windows without running a main loop and
    /// lends them to `run`, in which the host's own loop drives them by
    /// iterating GLib's default context (guest-runtime mode, `PLAN.md`
    /// Milestone 40). See [`crate::ExternalLoop`]. The windows close when
    /// `run` returns or unwinds.
    ///
    /// ```no_run
    /// # use rustnative_core::{Application, Component, Event, Node, Size, Window};
    /// # struct Hello;
    /// # impl Component for Hello {
    /// #     type Props = ();
    /// #     type Message = ();
    /// #     fn new((): ()) -> Self { Self }
    /// #     fn props(&self) -> &() { &() }
    /// #     fn set_props(&mut self, (): ()) {}
    /// #     fn view(&self) -> Node { Node::label("hello", "Hello") }
    /// #     fn update(&mut self, _: Event) {}
    /// # }
    /// let mut application = Application::new(Hello, Window::new("Hello", Size::new(320, 200)));
    /// rustnative_linux::LinuxPlatform::new().with_external(&mut application, |guest| {
    ///     // The host's `MainLoop::run`, or its own iteration of the
    ///     // context, until `guest.finished()`.
    ///     while !guest.finished() {
    ///         gtk::glib::MainContext::default().iteration(true);
    ///     }
    /// })?;
    /// # Ok::<(), rustnative_linux::Error>(())
    /// ```
    ///
    /// The guest cannot be returned, stored, or leaked past the borrow of
    /// `application` (L6-F54):
    ///
    /// ```compile_fail,E0521
    /// # use rustnative_core::{Application, Component, Event, Node, Size, Window};
    /// # struct Hello;
    /// # impl Component for Hello {
    /// #     type Props = ();
    /// #     type Message = ();
    /// #     fn new((): ()) -> Self { Self }
    /// #     fn props(&self) -> &() { &() }
    /// #     fn set_props(&mut self, (): ()) {}
    /// #     fn view(&self) -> Node { Node::label("hello", "Hello") }
    /// #     fn update(&mut self, _: Event) {}
    /// # }
    /// let mut application = Application::new(Hello, Window::new("Hello", Size::new(320, 200)));
    /// let mut escaped = None;
    /// rustnative_linux::LinuxPlatform::new()
    ///     .with_external(&mut application, |guest| escaped = Some(guest));
    /// ```
    ///
    /// (`tests/borrow.rs` holds the compiler to that very error; a stable
    /// `rustdoc` accepts any.)
    ///
    /// # Errors
    ///
    /// There is no display, the first windows could not be realized, or
    /// another application is already running on this thread. After `run`: a
    /// component panicked as it heard of the end
    /// ([`Error::ComponentPanicked`]), where nothing had failed before and
    /// `run` had not closed the application itself.
    pub fn with_external<'a, R>(
        &self,
        application: &'a mut Application,
        run: impl FnOnce(&mut crate::ExternalLoop<'a>) -> R,
    ) -> Result<R, Error> {
        application.set_environment(&rustnative_core::keys::CAPABILITIES, self.capabilities());
        crate::gtk::embed::ExternalLoop::run(application, run)
    }

    /// Realizes `application`'s primary window as a widget and lends it to
    /// `run`, in which the host places it in its own widget tree and runs
    /// its own loop (embedding inward, `PLAN.md` Milestone 40). See
    /// [`crate::EmbeddedRoot`]. The widget is released, and nothing of the
    /// host's, when `run` returns or unwinds.
    ///
    /// The root exists only for `run`'s extent, so no safe code can keep it
    /// past the borrow of `application` (L6-F54).
    ///
    /// # Errors
    ///
    /// As [`Self::with_external`].
    pub fn embed<'a, R>(
        &self,
        application: &'a mut Application,
        run: impl FnOnce(&mut crate::EmbeddedRoot<'a>) -> R,
    ) -> Result<R, Error> {
        application.set_environment(&rustnative_core::keys::CAPABILITIES, self.capabilities());
        crate::gtk::embed::EmbeddedRoot::run(application, run)
    }
}

impl LinuxPlatform {
    /// Creates the backend, realizing the tree with GTK 4. Equivalent to
    /// [`Default::default`].
    #[must_use]
    pub const fn new() -> Self {
        Self { app_id: None, toolkit: ToolkitKind::Gtk4 }
    }

    /// Identifies the application, which makes it **single-instance**.
    ///
    /// The id is the application's D-Bus name (a reverse domain name,
    /// `com.example.Notes`), which is also its desktop entry's name. A
    /// second launch does not open a second copy: it hands the URL it was
    /// launched with to the running instance as
    /// [`rustnative_core::Event::DeepLink`] and exits. If that instance does
    /// not answer, the launch says so in a dialog and `run` refuses with
    /// [`Error::InstanceNotAnswering`].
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

    /// Realizes the tree with `toolkit` instead of the default.
    #[must_use]
    pub const fn with_toolkit(mut self, toolkit: ToolkitKind) -> Self {
        self.toolkit = toolkit;
        self
    }

    /// The toolkit this backend realizes the tree with.
    #[must_use]
    pub const fn toolkit(&self) -> ToolkitKind {
        self.toolkit
    }

    /// The session this backend would run in: display server and desktop
    /// environment, as the environment describes them.
    #[must_use]
    pub fn session(&self) -> Session {
        Session::detect()
    }
}

#[cfg(target_os = "linux")]
impl Platform for LinuxPlatform {
    type Error = Error;

    fn run(&mut self, application: Application) -> Result<(), RunError<Self::Error>> {
        let options = crate::toolkit::RunOptions {
            launch_url: crate::toolkit::launch_url(std::env::args_os()),
            app_id: self.app_id.clone(),
        };
        crate::toolkit::run(self.toolkit, application, &options, &Session::detect())
    }

    fn style_capabilities(&self) -> rustnative_core::StyleCapabilities {
        rustnative_style::LINUX
    }

    fn unit_mapping(&self) -> Option<rustnative_core::UnitMapping> {
        Some(rustnative_style::LINUX_UNITS)
    }

    fn capabilities(&self) -> PlatformCapabilities {
        crate::toolkit::capabilities(self.toolkit, &Session::detect())
    }

    fn native_extension(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(not(target_os = "linux"))]
impl Platform for LinuxPlatform {
    type Error = Error;

    fn run(&mut self, application: Application) -> Result<(), RunError<Self::Error>> {
        Err(RunError::refused(application, Error::UnsupportedHost))
    }

    // The tables describe the backend, not the machine compiling it: a
    // build-time check on another OS reads the same answers.
    fn style_capabilities(&self) -> rustnative_core::StyleCapabilities {
        rustnative_style::LINUX
    }

    fn unit_mapping(&self) -> Option<rustnative_core::UnitMapping> {
        Some(rustnative_style::LINUX_UNITS)
    }

    fn capabilities(&self) -> PlatformCapabilities {
        PlatformCapabilities::default()
    }

    fn native_extension(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // L6-F56
    #[test]
    fn an_id_the_host_refuses_is_refused_here_too() {
        for id in ["", "notes", "../x.y", r"C:\x.y", "con.example", "a/b.c"] {
            let error = LinuxPlatform::new().with_app_id(id).unwrap_err();
            assert!(error.to_string().contains(&format!("{id:?}")), "{error}");
        }
        let platform = LinuxPlatform::new().with_app_id("com.example.notes").unwrap();
        assert_eq!(platform.app_id(), Some("com.example.notes"));
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_start_on_another_system_gives_the_application_back() {
        let refused =
            rustnative_conformance::refusal::a_refused_start_leaves_it_unstarted(|application| {
                LinuxPlatform::new().run(application)
            });
        assert!(matches!(refused, Error::UnsupportedHost), "{refused:?}");
    }
}
