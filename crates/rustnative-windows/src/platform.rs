//! The `Platform` entry point this backend exposes to `rustnative_core`.

#[cfg(windows)]
use rustnative_core::Capability;
use rustnative_core::app_id::InvalidAppId;
use rustnative_core::{Application, Platform, PlatformCapabilities, RunError};

use crate::Error;

/// The Win32 backend an application hands to `rustnative_core::Application`
/// to run.
///
/// Carries only configuration: everything a running application needs
/// (`WindowRegistry`, per-window `Runtime`s, native object registries) is
/// owned by [`Platform::run`]'s own stack frame for exactly as long as the
/// message loop runs — see `native::context`'s module documentation for why
/// that lifetime relationship is what makes the backend's raw-pointer
/// bookkeeping sound.
///
/// # More than one run
///
/// Give each run in a process a thread of its own, which ends with it:
///
/// ```no_run
/// use rustnative_core::{Application, Platform, Size, Window};
/// use rustnative_windows::WindowsPlatform;
/// # use rustnative_core::{Component, Event, Node};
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
///
/// for title in ["First", "Second"] {
///     let run = std::thread::spawn(move || {
///         let application = Application::new(Hello, Window::new(title, Size::new(320, 200)));
///         WindowsPlatform::new().run(application).map_err(|error| error.to_string())
///     });
///     run.join().map_err(|_| "the run's thread panicked".to_owned())??;
/// }
/// # Ok::<(), String>(())
/// ```
///
/// On a thread that had a run before, the controls can have no names, values
/// or actions for a screen reader but those that Windows itself knows: COM
/// goes with a run, and where a question of the screen reader's waits just
/// then, Windows refuses what we say of every later window of that thread.
/// The error log says so, once in a run. It is the same for the guests of
/// [`Self::embed`] and [`Self::with_external`]; a host that has entered COM
/// itself (`OleInitialize`) before the first and leaves it after the last does
/// not meet it, but has to go on handling the thread's messages in between: a
/// screen reader that asks then waits until it does.
#[derive(Debug, Default, Clone)]
pub struct WindowsPlatform {
    app_id: Option<String>,
}

impl WindowsPlatform {
    /// Creates the backend. Equivalent to [`Default::default`].
    #[must_use]
    pub const fn new() -> Self {
        Self { app_id: None }
    }

    /// Identifies the application, which makes it **single-instance**.
    ///
    /// With an id, a second launch does not open a second copy: it hands
    /// the URL it was launched with (the first `scheme://…` command-line
    /// argument, which is how Windows launches an application for a
    /// protocol it handles) to the running instance as
    /// [`rustnative_core::Event::DeepLink`], brings that instance to the
    /// front, and exits. The first launch's own URL, if any, is delivered
    /// the same way once its windows exist. If the running instance does not
    /// answer, the launch says so in a message box, which closes by itself
    /// after a minute, and `run` fails with [`Error::InstanceNotAnswering`].
    /// So it does, with [`Error::InstanceElevated`], when that instance was
    /// started as administrator and this launch was not.
    ///
    /// Use the same id as `FileStateStore::for_app` (Windows): a reverse
    /// domain name (`com.example.notes`).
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

    /// Realizes `application`'s primary window as a child of `parent`, a
    /// window the host created and owns (embedding inward, `PLAN.md`
    /// Milestone 40), and lends it to `run`: the host's message loop runs
    /// inside `run` and drives it; see [`crate::EmbeddedRoot`]. The root is
    /// destroyed, and nothing of the host's, when `run` returns or unwinds.
    ///
    /// The root exists only for `run`'s extent, so no safe code can keep it
    /// past the borrow of `application` (L6-F54).
    ///
    /// # Errors
    ///
    /// `parent` is not a window, the root cannot be created, or this was
    /// called from inside one of this backend's own callbacks
    /// ([`Error::Reentered`]). After `run`: as [`Self::with_external`].
    #[cfg(windows)]
    pub fn embed<'a, R>(
        &self,
        parent: windows_sys::Win32::Foundation::HWND,
        application: &'a mut Application,
        run: impl FnOnce(&mut crate::EmbeddedRoot<'a>) -> R,
    ) -> Result<R, Error> {
        application.set_environment(&rustnative_core::keys::CAPABILITIES, self.capabilities());
        crate::native::embed::EmbeddedRoot::run(application, parent, run)
    }

    /// Brings up `application`'s windows without running a message loop
    /// and lends them to `run`, in which the host's loop drives them
    /// (guest-runtime mode, `PLAN.md` Milestone 40). See
    /// [`crate::ExternalLoop`]. When `run` returns or unwinds the
    /// windows are destroyed, `application` hears `Lifecycle::Terminating`,
    /// and its state is written.
    ///
    /// The guest exists only for `run`'s extent. The host's loop goes
    /// inside the closure:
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
    /// rustnative_windows::WindowsPlatform::new().with_external(&mut application, |guest| {
    ///     // The host's `GetMessageW` loop, offering each message to
    ///     // `guest.handle_message` first, until `guest.finished()`.
    ///     let _ = guest.finished();
    /// })?;
    /// # Ok::<(), rustnative_windows::Error>(())
    /// ```
    ///
    /// and the guest cannot be returned, stored, or leaked past the borrow
    /// of `application` (L6-F54):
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
    /// rustnative_windows::WindowsPlatform::new()
    ///     .with_external(&mut application, |guest| escaped = Some(guest));
    /// ```
    ///
    /// (`tests/borrow.rs` holds the compiler to that very error; a stable
    /// `rustdoc` accepts any.)
    ///
    /// # Errors
    ///
    /// A window cannot be created, or this was called from inside one of
    /// this backend's own callbacks ([`Error::Reentered`]). After `run`: a
    /// component panicked as it heard of the end
    /// ([`Error::ComponentPanicked`]), where nothing had failed before and
    /// `run` had not closed the application itself.
    #[cfg(windows)]
    pub fn with_external<'a, R>(
        &self,
        application: &'a mut Application,
        run: impl FnOnce(&mut crate::ExternalLoop<'a>) -> R,
    ) -> Result<R, Error> {
        application.set_environment(&rustnative_core::keys::CAPABILITIES, self.capabilities());
        crate::native::embed::ExternalLoop::run(application, std::ptr::null_mut(), run)
    }
}

#[cfg(windows)]
impl Platform for WindowsPlatform {
    type Error = Error;

    fn run(&mut self, mut application: Application) -> Result<(), RunError<Self::Error>> {
        let launch_url = crate::native::single_instance::launch_url(std::env::args_os());
        let ready = match crate::native::prepare(
            &application,
            self.app_id.as_deref(),
            launch_url.as_deref(),
        ) {
            Ok(Some(ready)) => ready,
            // The running instance has the link: this launch is done.
            Ok(None) => return Ok(()),
            Err(error) => return Err(RunError::refused(application, error)),
        };
        application.set_environment(&rustnative_core::keys::CAPABILITIES, self.capabilities());
        Ok(crate::native::run_application(&mut application, ready, launch_url)?)
    }

    fn style_capabilities(&self) -> rustnative_core::StyleCapabilities {
        rustnative_style::WINDOWS
    }

    fn unit_mapping(&self) -> Option<rustnative_core::UnitMapping> {
        Some(rustnative_style::WINDOWS_UNITS)
    }

    fn capabilities(&self) -> PlatformCapabilities {
        PlatformCapabilities::new(
            [
                Capability::Clipboard,
                Capability::UrlLaunch,
                // WinHTTP, with certificate pins (`services::http`).
                Capability::Http,
                Capability::MultipleWindows,
                Capability::WindowManagement,
                Capability::FileDialogs,
                Capability::Notifications,
                Capability::Menus,
                Capability::DragAndDrop,
                Capability::Touch,
                Capability::Pen,
                Capability::Gamepad,
                Capability::Ime,
                Capability::Animations,
                Capability::ReducedMotionPreference,
                Capability::CustomDrawing,
                Capability::NativeSurfaces,
                Capability::StatePersistence,
                Capability::Storage,
                Capability::DeepLinks,
                Capability::Lifecycle,
                // Milestone 39: cursors per node, hover, command shortcuts,
                // host-mirrored right-to-left, host traits in the environment
                // (which includes following the system appearance), and the
                // consent-store permission states.
                Capability::Cursors,
                Capability::Hover,
                Capability::CommandShortcuts,
                Capability::RightToLeft,
                Capability::HostTraits,
                Capability::SystemAppearance,
                Capability::Permissions,
                // Milestone 48: host content. Media always (`MCIWnd`); the
                // camera where a capture driver is installed; web content is
                // not offered (see `native::host_content`).
                Capability::MediaPlayback,
                // Milestone 51: the spooler and COM ports.
                Capability::Printing,
                Capability::SerialPorts,
                // Milestone 57: surfaces beyond the window.
                Capability::Surface(rustnative_core::SurfaceKind::TrayExtra),
                Capability::Surface(rustnative_core::SurfaceKind::JumpList),
                Capability::Surface(rustnative_core::SurfaceKind::TaskbarProgress),
                // Milestone 34's display-server answers, which Windows gives
                // unconditionally: a top-level window goes where it is put
                // (its saved placement is restored), and the system draws
                // its frame. The menu bar is in the window, never global.
                Capability::WindowPlacement,
                Capability::ServerSideDecorations,
            ]
            .into_iter()
            .chain(crate::native::accelerator::gpu_available().then_some(Capability::Accelerator(
                rustnative_core::capability::AcceleratorKind::Gpu,
            )))
            .chain(crate::native::accelerator::npu_available().then_some(Capability::Accelerator(
                rustnative_core::capability::AcceleratorKind::Npu,
            )))
            .chain(
                crate::native::host_content::camera_available()
                    .then_some(Capability::CameraPreview),
            ),
        )
    }

    fn native_extension(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(not(windows))]
impl Platform for WindowsPlatform {
    type Error = Error;

    fn run(&mut self, application: Application) -> Result<(), RunError<Self::Error>> {
        Err(RunError::refused(application, Error::UnsupportedHost))
    }

    // The tables describe the backend, not the machine compiling it: a
    // build-time check on another OS reads the same answers.
    fn style_capabilities(&self) -> rustnative_core::StyleCapabilities {
        rustnative_style::WINDOWS
    }

    fn unit_mapping(&self) -> Option<rustnative_core::UnitMapping> {
        Some(rustnative_style::WINDOWS_UNITS)
    }

    fn capabilities(&self) -> PlatformCapabilities {
        PlatformCapabilities::default()
    }

    fn native_extension(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(all(test, windows))]
mod tests {
    use rustnative_core::capability::{AcceleratorKind, SurfaceKind};

    use super::*;

    // L6-F56
    #[test]
    fn an_id_the_host_refuses_is_refused_here_too() {
        for id in ["", "notes", "../x.y", r"C:\x.y", "con.example", "a/b.c"] {
            let error = WindowsPlatform::new().with_app_id(id).unwrap_err();
            assert!(error.to_string().contains(&format!("{id:?}")), "{error}");
        }
        let platform = WindowsPlatform::new().with_app_id("com.example.notes").unwrap();
        assert_eq!(platform.app_id(), Some("com.example.notes"));
    }

    /// Each capability this backend advertises, and the test that shows it
    /// works: its file's text, and its name. This holds that the test exists,
    /// not that it tests the capability.
    const WITNESSES: &[(Capability, &str, &str)] = &[
        (Capability::Clipboard, include_str!("services/clipboard.rs"), "written_text_reads_back"),
        (
            Capability::UrlLaunch,
            include_str!("services/system.rs"),
            "a_url_the_policy_allows_reaches_the_program_registered_for_it",
        ),
        (
            Capability::Http,
            include_str!("services/http.rs"),
            "the_client_keeps_the_conformance_suites_http_promises",
        ),
        (
            Capability::MultipleWindows,
            include_str!("native/integration.rs"),
            "native_dynamic_window_creation",
        ),
        (
            Capability::WindowManagement,
            include_str!("native/integration.rs"),
            "native_modal_window_lifecycle",
        ),
        (
            Capability::FileDialogs,
            include_str!("services/dialogs.rs"),
            "a_file_dialog_is_set_up_as_it_was_asked_for",
        ),
        (
            Capability::Notifications,
            include_str!("services/notifications.rs"),
            "the_notification_window_outlives_the_thread_that_asked_for_it",
        ),
        (Capability::Menus, include_str!("native/integration.rs"), "native_menu_dispatch"),
        (
            Capability::DragAndDrop,
            include_str!("native/input_integration.rs"),
            "native_drop_target_negotiates_and_delivers_files",
        ),
        (
            Capability::Touch,
            include_str!("native/input_integration.rs"),
            "native_touch_contacts_are_implicitly_captured_and_pinch",
        ),
        (
            Capability::Pen,
            include_str!("native/input_integration.rs"),
            "a_pens_tilt_and_rotation_reach_the_component",
        ),
        (
            Capability::Gamepad,
            include_str!("native/input_integration.rs"),
            "native_gamepad_polling_is_opt_in_and_active_window_only",
        ),
        (
            Capability::Ime,
            include_str!("native/input_integration.rs"),
            "native_ime_composition_on_a_focusable_container",
        ),
        (
            Capability::Animations,
            include_str!("native/animation_integration.rs"),
            "native_transition_moves_the_control_without_rerendering",
        ),
        (
            Capability::ReducedMotionPreference,
            include_str!("native/animation_integration.rs"),
            "native_reduced_motion_arrives_immediately",
        ),
        (
            Capability::CustomDrawing,
            include_str!("native/graphics_integration.rs"),
            "a_changed_draw_list_redraws_the_same_canvas_window",
        ),
        (
            Capability::NativeSurfaces,
            include_str!("native/graphics_integration.rs"),
            "a_native_surface_is_laid_out_reported_and_handed_out",
        ),
        (
            Capability::StatePersistence,
            include_str!("native/navigation_integration.rs"),
            "ending_the_session_flushes_state_before_the_application_is_told",
        ),
        (
            Capability::Storage,
            include_str!("services/state_store.rs"),
            "a_saved_value_loads_back_and_removing_it_forgets_it",
        ),
        (
            Capability::DeepLinks,
            include_str!("native/navigation_integration.rs"),
            "a_second_launch_hands_its_link_to_the_first_instance",
        ),
        (
            Capability::Lifecycle,
            include_str!("native/navigation_integration.rs"),
            "low_memory_flushes_state_before_the_application_is_told",
        ),
        (
            Capability::Cursors,
            include_str!("native/integration.rs"),
            "native_declared_cursor_is_shown",
        ),
        (
            Capability::Hover,
            include_str!("native/input_integration.rs"),
            "native_pointer_hover_follows_the_real_cursor",
        ),
        (
            Capability::CommandShortcuts,
            include_str!("native/integration.rs"),
            "native_commands_drive_shortcuts_and_menu_state",
        ),
        (
            Capability::RightToLeft,
            include_str!("native/integration.rs"),
            "native_right_to_left_locale_mirrors_the_window",
        ),
        (
            Capability::HostTraits,
            include_str!("native/host_traits.rs"),
            "host_traits_reach_the_environment",
        ),
        (
            Capability::SystemAppearance,
            include_str!("native/host_traits.rs"),
            "host_traits_reach_the_environment",
        ),
        (
            Capability::Permissions,
            include_str!("services/permissions.rs"),
            "a_permission_is_what_the_registry_says_and_an_error_when_it_cannot_say",
        ),
        (
            Capability::MediaPlayback,
            include_str!("native/controls_integration.rs"),
            "native_host_content_is_the_hosts_player_or_the_stated_fallback",
        ),
        (
            Capability::CameraPreview,
            include_str!("native/controls_integration.rs"),
            "native_host_content_is_the_hosts_player_or_the_stated_fallback",
        ),
        (
            Capability::Printing,
            "tests/observability.rs",
            "printers_are_listed_and_print_to_a_file_where_a_document_writer_exists",
        ),
        (
            Capability::SerialPorts,
            "tests/observability.rs",
            "a_missing_serial_port_is_an_error_not_a_hang",
        ),
        (
            Capability::Surface(SurfaceKind::TrayExtra),
            include_str!("native/surfaces_integration.rs"),
            "native_tray_icon_answers_with_surface_actions",
        ),
        (
            Capability::Surface(SurfaceKind::JumpList),
            include_str!("native/surfaces_integration.rs"),
            "native_tray_icon_answers_with_surface_actions",
        ),
        (
            Capability::Surface(SurfaceKind::TaskbarProgress),
            include_str!("native/surfaces_integration.rs"),
            "native_tray_icon_answers_with_surface_actions",
        ),
        (
            Capability::WindowPlacement,
            include_str!("native/navigation_integration.rs"),
            "the_primary_window_reopens_where_it_was_closed",
        ),
        (
            Capability::ServerSideDecorations,
            include_str!("native/integration.rs"),
            "native_window_lifecycle",
        ),
    ];

    // Plan 6.2: an advertised capability without a test, and a test for one
    // not advertised, both fail here.
    #[test]
    fn capabilities_only_advertise_realized_backend_features() {
        let capabilities = WindowsPlatform::new().capabilities();
        for capability in Capability::ALL {
            let expected = match capability {
                // Answered from the machine, never assumed.
                Capability::Accelerator(AcceleratorKind::Gpu) => {
                    crate::native::accelerator::gpu_available()
                }
                Capability::Accelerator(AcceleratorKind::Npu) => {
                    crate::native::accelerator::npu_available()
                }
                Capability::CameraPreview => crate::native::host_content::camera_available(),
                capability => WITNESSES.iter().any(|(witnessed, ..)| witnessed == capability),
            };
            assert_eq!(capabilities.supports(*capability), expected, "{capability:?}");
        }
        for (capability, source, test) in WITNESSES {
            // A test target's file is not in the package: read, not included.
            let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(source);
            let source = if source.starts_with("tests/") {
                std::fs::read_to_string(file).unwrap()
            } else {
                (*source).to_owned()
            };
            assert!(source.contains(&format!("fn {test}(")), "{capability:?}: no test {test}");
        }
    }
}

#[cfg(all(test, not(windows)))]
mod elsewhere {
    use rustnative_conformance::refusal::a_refused_start_leaves_it_unstarted;

    use super::*;

    #[test]
    fn a_start_on_another_system_gives_the_application_back() {
        let refused = a_refused_start_leaves_it_unstarted(|application| {
            WindowsPlatform::new().run(application)
        });
        assert!(matches!(refused, Error::UnsupportedHost), "{refused:?}");
    }
}
