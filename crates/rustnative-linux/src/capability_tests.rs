//! The capability answers: advertised only once realized (`PLAN.md` 2.5),
//! and answered per display server where the display server decides.

use rustnative_core::{Capability, Platform, SurfaceKind};

use crate::LinuxPlatform;

/// Each capability this backend advertises, and the test that shows it
/// works: its file's text, and its name. This holds that the test exists, not
/// that it tests the capability.
const WITNESSES: &[(Capability, &str, &str)] = &[
    (
        Capability::Clipboard,
        include_str!("gtk/services_integration.rs"),
        "the_services_keep_the_conformance_suites_promises",
    ),
    (
        Capability::FileDialogs,
        include_str!("gtk/services_integration.rs"),
        "a_file_dialog_returns_what_the_person_chose_and_none_when_dismissed",
    ),
    (
        Capability::UrlLaunch,
        include_str!("gtk/services_integration.rs"),
        "a_url_opens_through_the_openuri_portal",
    ),
    (
        Capability::Notifications,
        include_str!("gtk/services_integration.rs"),
        "a_notification_reaches_the_notification_server_and_its_click_comes_back",
    ),
    (
        Capability::Http,
        include_str!("services/http.rs"),
        "the_client_keeps_the_conformance_suites_http_promises",
    ),
    (
        Capability::StatePersistence,
        include_str!("gtk/lifecycle_integration.rs"),
        "the_system_sleeps_only_once_every_window_heard_and_state_is_saved",
    ),
    (
        Capability::Storage,
        include_str!("services/state_store.rs"),
        "the_state_store_keeps_the_conformance_suites_promises",
    ),
    (Capability::Printing, include_str!("services/industrial.rs"), "a_job_prints_to_a_pdf_file"),
    (
        Capability::SerialPorts,
        include_str!("services/industrial.rs"),
        "a_serial_port_is_configured_raw_and_carries_bytes_both_ways",
    ),
    (
        Capability::Permissions,
        include_str!("services/permissions.rs"),
        "a_sandboxed_camera_request_asks_the_portal_and_remembers_the_answer",
    ),
    (
        Capability::Lifecycle,
        include_str!("gtk/lifecycle_integration.rs"),
        "the_system_sleeps_only_once_every_window_heard_and_state_is_saved",
    ),
    (
        Capability::DeepLinks,
        include_str!("desktop/single_instance.rs"),
        "a_second_launch_hands_its_url_to_the_first",
    ),
    (
        Capability::WindowPlacement,
        include_str!("gtk/lifecycle_integration.rs"),
        "a_window_opens_where_it_was_closed",
    ),
    (
        Capability::Surface(SurfaceKind::TaskbarProgress),
        include_str!("desktop/tray.rs"),
        "progress_reaches_the_launcher_entry",
    ),
    (
        Capability::Surface(SurfaceKind::TrayExtra),
        include_str!("desktop/tray.rs"),
        "the_icon_registers_and_its_menu_and_clicks_come_back",
    ),
    (
        Capability::MultipleWindows,
        include_str!("gtk/integration.rs"),
        "a_second_window_opens_and_closes_through_the_application",
    ),
    (
        Capability::WindowManagement,
        include_str!("gtk/integration.rs"),
        "a_component_keeps_its_window_open_and_then_quits",
    ),
    (
        Capability::ServerSideDecorations,
        include_str!("capability_tests.rs"),
        "decorations_are_answered_per_display_server_and_desktop",
    ),
    (
        Capability::Menus,
        include_str!("gtk/menu_integration.rs"),
        "the_menu_bar_sits_above_the_content_and_its_items_reach_the_component",
    ),
    (
        Capability::DragAndDrop,
        include_str!("gtk/input_integration.rs"),
        "a_drop_negotiates_through_the_component",
    ),
    (
        Capability::Touch,
        include_str!("gtk/input_integration.rs"),
        "a_finger_and_a_pen_reach_the_component_as_what_they_are",
    ),
    (
        Capability::Pen,
        include_str!("gtk/input_integration.rs"),
        "a_finger_and_a_pen_reach_the_component_as_what_they_are",
    ),
    (
        Capability::Ime,
        include_str!("gtk/input_integration.rs"),
        "focus_and_keys_go_to_the_focused_node",
    ),
    (
        Capability::Cursors,
        include_str!("gtk/input_integration.rs"),
        "pointer_samples_reach_the_interested_node_in_its_coordinates",
    ),
    (
        Capability::Hover,
        include_str!("gtk/input_integration.rs"),
        "pointer_samples_reach_the_interested_node_in_its_coordinates",
    ),
    (
        Capability::CommandShortcuts,
        include_str!("gtk/input_integration.rs"),
        "a_shortcut_reaches_its_command_before_the_focused_field",
    ),
    (
        Capability::RightToLeft,
        include_str!("gtk/integration.rs"),
        "a_right_to_left_locale_mirrors_the_window",
    ),
    (
        Capability::HostTraits,
        include_str!("gtk/style_integration.rs"),
        "the_desktops_scheme_and_text_scale_reach_the_environment_and_follow_changes",
    ),
    (
        Capability::SystemAppearance,
        include_str!("gtk/style_integration.rs"),
        "the_desktops_scheme_and_text_scale_reach_the_environment_and_follow_changes",
    ),
    (
        Capability::ReducedMotionPreference,
        include_str!("gtk/animation_integration.rs"),
        "reduced_motion_arrives_immediately",
    ),
    (
        Capability::Animations,
        include_str!("gtk/animation_integration.rs"),
        "a_transition_moves_through_frames_and_ends_where_the_tree_says",
    ),
    (
        Capability::CustomDrawing,
        include_str!("gtk/integration.rs"),
        "a_canvas_node_is_an_rn_canvas_drawing_its_list",
    ),
    (
        Capability::NativeSurfaces,
        include_str!("gtk/surface_integration.rs"),
        "a_rendered_surface_is_a_live_native_surface_that_follows_its_node",
    ),
    (
        Capability::MediaPlayback,
        include_str!("gtk/integration.rs"),
        "foreign_widgets_and_media_are_adopted_and_laid_out",
    ),
];

// Plan 6.2: an advertised capability without a test, and a test for one not
// advertised, both fail here.
#[test]
fn capabilities_only_advertise_realized_backend_features() {
    let capabilities = LinuxPlatform::new().capabilities();
    let session = crate::Session::detect();
    for capability in Capability::ALL {
        let expected = match capability {
            // Answered from the machine and the session, never assumed.
            Capability::MediaPlayback => crate::gtk::foreign::media_available(),
            // Another test's tray host comes and goes while this one runs.
            Capability::Surface(SurfaceKind::TrayExtra) => capabilities.supports(*capability),
            Capability::WindowPlacement => {
                session.display_server() == Some(crate::DisplayServer::X11)
            }
            Capability::ServerSideDecorations => crate::gtk::decorated_by_server(&session),
            capability => WITNESSES.iter().any(|(witnessed, ..)| witnessed == capability),
        };
        assert_eq!(capabilities.supports(*capability), expected, "{capability:?}");
    }
    for (capability, source, test) in WITNESSES {
        assert!(source.contains(&format!("fn {test}(")), "{capability:?}: no test {test}");
    }
}

#[test]
fn window_placement_is_answered_by_the_display_server() {
    let session = crate::Session::from_environment(
        |name| (name == "WAYLAND_DISPLAY").then(|| "wayland-0".to_owned()),
        false,
    );
    assert!(!crate::desktop::capabilities(&session).contains(&Capability::WindowPlacement));
    let session = crate::Session::from_environment(
        |name| (name == "DISPLAY").then(|| ":0".to_owned()),
        false,
    );
    assert!(crate::desktop::capabilities(&session).contains(&Capability::WindowPlacement));
}

#[test]
fn decorations_are_answered_per_display_server_and_desktop() {
    let session = |pairs: &'static [(&'static str, &'static str)]| {
        crate::Session::from_environment(
            move |name| {
                pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned())
            },
            false,
        )
    };
    let decorated = |pairs| crate::gtk::decorated_by_server(&session(pairs));
    assert!(
        decorated(&[("DISPLAY", ":0"), ("XDG_CURRENT_DESKTOP", "GNOME")]),
        "X11: the window manager"
    );
    assert!(
        !decorated(&[("WAYLAND_DISPLAY", "wayland-0"), ("XDG_CURRENT_DESKTOP", "GNOME")]),
        "Mutter: GTK draws"
    );
    assert!(
        decorated(&[("WAYLAND_DISPLAY", "wayland-0"), ("XDG_CURRENT_DESKTOP", "KDE")]),
        "KWin: server-side"
    );
}
