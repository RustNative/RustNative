//! What this backend realizes on the running device — answered from the
//! device (`RnPlatform.device`), never from the build (`PLAN.md` 2.5).

use rustnative_core::Capability;

/// What the device has.
#[allow(
    clippy::struct_excessive_bools,
    reason = "each is an independent fact the device answers yes or no"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct DeviceFacts {
    pub(crate) api_level: i32,
    pub(crate) keyboard: bool,
    pub(crate) stylus: bool,
    pub(crate) mouse: bool,
    pub(crate) gamepad: bool,
    pub(crate) touch: bool,
    pub(crate) camera: bool,
    pub(crate) play_services: bool,
    pub(crate) web_view: bool,
    pub(crate) printing: bool,
    pub(crate) camera_allowed: bool,
}

impl DeviceFacts {
    /// The facts from `RnPlatform.device`'s numbers.
    pub(crate) fn from_values(values: &[i32]) -> Self {
        let flag = |index: usize| values.get(index).is_some_and(|value| *value != 0);
        Self {
            api_level: values.first().copied().unwrap_or(0),
            keyboard: flag(1),
            stylus: flag(2),
            mouse: flag(3),
            gamepad: flag(4),
            touch: flag(5),
            camera: flag(6),
            play_services: flag(7),
            web_view: flag(8),
            printing: flag(9),
            camera_allowed: flag(10),
        }
    }
}

/// Every capability realized on a device with `facts`.
pub(crate) fn realized(facts: &DeviceFacts) -> Vec<Capability> {
    let mut capabilities = vec![
        // Each window is an activity of its own (`registry::sync`).
        Capability::MultipleWindows,
        // The options menu (`menus`).
        Capability::Menus,
        // The layout engine mirrors placement; views mirror what they draw.
        Capability::RightToLeft,
        // Night mode, font scale, contrast, animations, locale
        // (`host_traits`), followed through configuration changes.
        Capability::HostTraits,
        Capability::SystemAppearance,
        Capability::ReducedMotionPreference,
        // The activity lifecycle (`lifecycle`).
        Capability::Lifecycle,
        // `ACTION_VIEW` intents for the application's schemes (`intents`).
        Capability::DeepLinks,
        // `Choreographer`-paced transitions and animations (`animation`).
        Capability::Animations,
        // Canvas nodes replayed with `Canvas` and `StaticLayout` (`canvas`).
        Capability::CustomDrawing,
        // `SurfaceView` surfaces as `ANativeWindow`s (`surface`).
        Capability::NativeSurfaces,
        // `VideoView` with the host's controls (`foreign`).
        Capability::MediaPlayback,
        // The services (`services`): `ClipboardManager`, the Storage
        // Access Framework's pickers, `ACTION_VIEW`, notification channels,
        // the share sheet, `HttpsURLConnection`, crash-safe state files, and
        // the five permission states.
        Capability::Clipboard,
        Capability::FileDialogs,
        Capability::UrlLaunch,
        Capability::Notifications,
        Capability::SystemShare,
        Capability::Http,
        Capability::StatePersistence,
        // `FileStateStore` for values, `AndroidSecureStorage` for secrets.
        Capability::Storage,
        Capability::Permissions,
        // The input method for custom text targets (`input`), and drag and
        // drop between views and applications (`input::drag`).
        Capability::Ime,
        Capability::DragAndDrop,
        // Surfaces beyond the activity (`surfaces`): app widgets,
        // quick-settings tiles, ongoing notifications, and launcher
        // shortcuts (Android's jump list).
        Capability::Surface(rustnative_core::SurfaceKind::Widget),
        Capability::Surface(rustnative_core::SurfaceKind::Tile),
        Capability::Surface(rustnative_core::SurfaceKind::LiveActivity),
        Capability::Surface(rustnative_core::SurfaceKind::JumpList),
    ];
    if facts.printing {
        // `PrintManager` (`services::industrial`).
        capabilities.push(Capability::Printing);
    }
    if facts.gamepad {
        // Game controllers as `InputDevice`s (`input::gamepad`).
        capabilities.push(Capability::Gamepad);
    }
    if facts.web_view {
        capabilities.push(Capability::WebContent);
    }
    if facts.camera_allowed {
        // A Camera2 preview, once the person allowed the camera.
        capabilities.push(Capability::CameraPreview);
    }
    if facts.touch {
        capabilities.push(Capability::Touch);
    }
    if facts.stylus {
        capabilities.push(Capability::Pen);
    }
    if facts.mouse || facts.stylus {
        // A hovering mouse or pen (`ACTION_HOVER_*`), and the node's cursor
        // as its view's `PointerIcon`.
        capabilities.push(Capability::Hover);
        capabilities.push(Capability::Cursors);
    }
    if facts.keyboard {
        // Shortcuts need keys to press.
        capabilities.push(Capability::CommandShortcuts);
    }
    capabilities
}

/// What the running device realizes.
#[cfg(target_os = "android")]
pub(crate) fn current() -> rustnative_core::PlatformCapabilities {
    use crate::jni_host::{Arg, Class, call_static};
    let Some(context) = crate::entry::application_context() else {
        return rustnative_core::PlatformCapabilities::default();
    };
    let values = call_static(
        Class::Platform,
        "device",
        "(Landroid/content/Context;)[I",
        &[Arg::Obj(&context)],
    )
    .map(crate::jni_host::Ret::ints)
    .unwrap_or_default();
    rustnative_core::PlatformCapabilities::new(realized(&DeviceFacts::from_values(&values)))
}

#[cfg(test)]
mod tests {
    use rustnative_core::SurfaceKind;

    use super::*;

    const CONFORMANCE: &str = include_str!("device_tests/conformance.rs");
    const GRAPHICS: &str = include_str!("device_tests/graphics.rs");
    const INPUT: &str = include_str!("device_tests/input.rs");
    const REALIZATION: &str = include_str!("device_tests/realization.rs");
    const SERVICES: &str = include_str!("device_tests/services.rs");
    const STYLING: &str = include_str!("device_tests/styling.rs");
    const SURFACES: &str = include_str!("device_tests/surfaces.rs");
    const POINTER: &str = include_str!("input/pointer.rs");
    const SUITES: &str = "the_shared_guarantee_suites_hold_on_android";

    /// Each capability this backend can answer, and the test that sees it
    /// work: on a device where there is one, and on the host (`POINTER`,
    /// menus, intents, traits) where the test is of the translation alone.
    /// This holds that the test exists, not that it tests the capability.
    const WITNESSES: &[(Capability, &str, &str)] = &[
        (
            Capability::MultipleWindows,
            CONFORMANCE,
            "a_second_window_is_an_activity_until_it_closes",
        ),
        (
            Capability::Menus,
            include_str!("menus.rs"),
            "a_menu_flattens_with_its_submenus_and_commands",
        ),
        (Capability::RightToLeft, STYLING, "right_to_left_mirrors_with_the_same_views"),
        (Capability::HostTraits, STYLING, "font_scale_reaches_the_environment_and_remeasures"),
        (
            Capability::SystemAppearance,
            STYLING,
            "night_mode_reaches_the_environment_and_keeps_the_views",
        ),
        (
            Capability::ReducedMotionPreference,
            include_str!("host_traits.rs"),
            "the_host_librarys_numbers_become_traits",
        ),
        (Capability::Lifecycle, REALIZATION, SUITES),
        (
            Capability::DeepLinks,
            include_str!("intents.rs"),
            "descriptions_become_what_the_application_hears",
        ),
        (Capability::Animations, GRAPHICS, "a_transition_runs_across_frames_and_settles"),
        (Capability::CustomDrawing, GRAPHICS, "a_canvas_draws_its_list"),
        (
            Capability::NativeSurfaces,
            GRAPHICS,
            "a_native_surface_is_a_live_window_the_size_of_its_node",
        ),
        (Capability::MediaPlayback, GRAPHICS, "a_media_file_is_ready_to_play_in_a_video_view"),
        (Capability::Clipboard, SERVICES, "the_clipboard_round_trips"),
        (Capability::FileDialogs, SERVICES, "a_dismissed_document_picker_answers_none"),
        (Capability::UrlLaunch, SERVICES, "a_url_the_policy_allows_reaches_what_opens_it"),
        (
            Capability::Notifications,
            SERVICES,
            "a_notification_posts_on_its_channel_with_its_actions",
        ),
        (Capability::SystemShare, SERVICES, "a_share_opens_the_share_sheet"),
        (Capability::Http, SERVICES, "the_client_keeps_the_conformance_suites_http_promises"),
        (Capability::StatePersistence, SERVICES, "state_persists_in_the_application_files"),
        (Capability::Storage, SERVICES, "state_persists_in_the_application_files"),
        (Capability::Permissions, SERVICES, "permission_states_follow_the_system"),
        (Capability::Ime, INPUT, "an_input_method_composes_into_a_custom_text_target"),
        (
            Capability::DragAndDrop,
            include_str!("intents.rs"),
            "dropped_text_never_becomes_a_dropped_file",
        ),
        (
            Capability::Surface(SurfaceKind::Widget),
            SURFACES,
            "a_widget_keeps_what_the_application_sent",
        ),
        (Capability::Surface(SurfaceKind::Tile), SURFACES, "a_tile_keeps_its_state"),
        (
            Capability::Surface(SurfaceKind::LiveActivity),
            SURFACES,
            "an_ongoing_activity_shows_until_it_ends",
        ),
        (
            Capability::Surface(SurfaceKind::JumpList),
            SURFACES,
            "the_jump_list_becomes_launcher_shortcuts",
        ),
        (Capability::Printing, SERVICES, "a_print_job_becomes_a_pdf"),
        (Capability::Gamepad, INPUT, "a_controller_button_reaches_the_node_that_wants_it"),
        (Capability::WebContent, GRAPHICS, "web_content_loads_in_a_web_view"),
        (Capability::CameraPreview, GRAPHICS, "an_allowed_camera_is_previewed"),
        (Capability::Touch, POINTER, "fingers_are_touch_contacts_numbered_from_sixteen"),
        (Capability::Pen, POINTER, "a_pen_reports_its_pressure_and_a_mouse_its_buttons"),
        (Capability::Hover, REALIZATION, SUITES),
        (Capability::Cursors, CONFORMANCE, "a_node_s_cursor_is_its_view_s_pointer_icon"),
        (Capability::CommandShortcuts, REALIZATION, SUITES),
    ];

    // Plan 6.2: a capability answered without a test, a test for one never
    // answered, and a device test that no run includes all fail here.
    #[test]
    fn every_capability_answered_has_a_test_and_every_test_a_capability() {
        let everything = realized(&DeviceFacts::from_values(&[36, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]));
        for capability in Capability::ALL {
            assert_eq!(
                everything.contains(capability),
                WITNESSES.iter().any(|(witnessed, ..)| witnessed == capability),
                "{capability:?}"
            );
        }
        let suite = include_str!("device_tests/mod.rs");
        for (capability, source, test) in WITNESSES {
            assert!(source.contains(&format!("fn {test}(")), "{capability:?}: no test {test}");
            if source.contains("Instrumentation") {
                assert!(suite.contains(&format!("::{test}\"")), "{test} is in no run");
            }
        }
    }

    #[test]
    fn capabilities_follow_the_device() {
        let phone = DeviceFacts::from_values(&[36, 0, 0, 0, 0, 1, 1, 1, 1, 1]);
        let answered = realized(&phone);
        assert!(answered.contains(&Capability::Touch));
        assert!(!answered.contains(&Capability::Pen), "no stylus on this phone");
        assert!(!answered.contains(&Capability::Hover), "a finger does not hover");
        assert!(!answered.contains(&Capability::CommandShortcuts), "no keyboard to press them on");
        assert!(!answered.contains(&Capability::Cursors), "no pointer to show one");
        for realized in [
            Capability::Clipboard,
            Capability::FileDialogs,
            Capability::UrlLaunch,
            Capability::Notifications,
            Capability::SystemShare,
            Capability::Http,
            Capability::StatePersistence,
            Capability::Permissions,
            Capability::Ime,
            Capability::DragAndDrop,
            Capability::Printing,
            Capability::Surface(rustnative_core::SurfaceKind::Widget),
            Capability::Surface(rustnative_core::SurfaceKind::Tile),
            Capability::Surface(rustnative_core::SurfaceKind::LiveActivity),
            Capability::Surface(rustnative_core::SurfaceKind::JumpList),
        ] {
            assert!(answered.contains(&realized), "{realized:?} is realized on every device");
        }
        assert!(!answered.contains(&Capability::Gamepad), "no controller attached");
        // Never claimed on Android: no tray, no taskbar.
        assert!(!answered.contains(&Capability::Surface(rustnative_core::SurfaceKind::TrayExtra)));
        // Never claimed on Android: the host places and sizes every window.
        assert!(!answered.contains(&Capability::WindowManagement));
        assert!(!answered.contains(&Capability::WindowPlacement));
        let tablet = DeviceFacts::from_values(&[35, 1, 1, 1, 0, 1, 1, 1, 1, 1]);
        let answered = realized(&tablet);
        assert!(answered.contains(&Capability::Pen));
        assert!(answered.contains(&Capability::Hover));
        assert!(answered.contains(&Capability::CommandShortcuts));
    }
}
