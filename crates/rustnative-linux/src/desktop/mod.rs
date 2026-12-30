//! The toolkit-independent half of the Linux backend: what every Linux
//! desktop shares whichever toolkit draws its widgets — the display-server
//! and desktop-environment model, and (on Linux) the freedesktop services
//! reached over D-Bus.
//!
//! Nothing here names GTK. A second toolkit behind `crate::toolkit` reuses
//! all of it.

#[cfg(target_os = "linux")]
mod error;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod fake_bus;
#[cfg(target_os = "linux")]
pub(crate) mod held;
pub mod locale;
#[cfg(target_os = "linux")]
pub mod notifications;
#[cfg(target_os = "linux")]
pub mod open_uri;
// The decoder of `services::data` asks it; its tests run on any system.
#[cfg(any(target_os = "linux", test))]
pub(crate) mod picture;
#[cfg(target_os = "linux")]
pub mod portal;
mod session;
#[cfg(target_os = "linux")]
pub mod settings;
#[cfg(target_os = "linux")]
pub mod single_instance;
#[cfg(target_os = "linux")]
pub mod tray;

#[cfg(target_os = "linux")]
pub use error::DesktopError;
pub use session::{DesktopEnvironment, DisplayServer, Session};

/// `label` as the label of an item in a `GMenu` or a dbusmenu, both of
/// which read `_` as "the next character is the access key" and `__` as an
/// underscore. A portable label has no access key, so it is shown as it is
/// written (L6-F75).
#[cfg(target_os = "linux")]
pub(crate) fn literal_label(label: &str) -> String {
    label.replace('_', "__")
}

/// Whether the bus connection `name` belongs to the user this process runs
/// as, as the bus itself says; `None` when it cannot say: no name, a peer
/// that has gone, no bus. Only `Some(true)` is leave to do anything.
#[cfg(target_os = "linux")]
pub(crate) fn same_user(connection: &gio::DBusConnection, name: Option<&str>) -> Option<bool> {
    use gio::prelude::*;
    let user = |name: &str| {
        connection
            .call_sync(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "GetConnectionUnixUser",
                Some(&(name,).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                1_000,
                gio::Cancellable::NONE,
            )
            .ok()
            .and_then(|reply| reply.child_value(0).get::<u32>())
    };
    Some(user(&connection.unique_name()?)? == user(name?)?)
}

/// The longest link accepted, in UTF-16 units: the Windows backend's bound,
/// so a link that opens the application on one opens it on the other.
#[cfg(target_os = "linux")]
const LINK_MAX_UNITS: usize = 32_767;

/// Whether `text` is a link an application can be started for:
/// `scheme://...`, of a sane length, with no control character in it. Asked
/// of a launch's arguments and of what a second launch sends alike.
#[cfg(target_os = "linux")]
pub(crate) fn is_link(text: &str) -> bool {
    text.split_once("://").is_some_and(|(scheme, _)| {
        scheme.starts_with(|first: char| first.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    }) && !text.contains(char::is_control)
        && text.encode_utf16().count() <= LINK_MAX_UNITS
}

/// What the toolkit-independent half realizes in `session`: answers that
/// depend on the display server or the desktop rather than on the widgets.
#[cfg(target_os = "linux")]
pub(crate) fn capabilities(session: &Session) -> Vec<rustnative_core::Capability> {
    use rustnative_core::Capability;
    // Every session: URLs through the OpenURI portal or GIO's handlers,
    // notifications through the notification server or the portal, and
    // state files under the XDG state directory (`crate::services`).
    // Serial ports through termios, and permissions (ungated, or the
    // portals in a sandbox).
    let mut answered = vec![
        Capability::UrlLaunch,
        Capability::Notifications,
        Capability::StatePersistence,
        Capability::Storage,
        // libsoup, with certificate pins checked at the handshake
        // (`crate::services::SoupHttp`).
        Capability::Http,
        Capability::SerialPorts,
        Capability::Permissions,
        // logind, the memory monitor, and the idle flush
        // (`gtk::lifecycle`); launch URLs and a second launch's link
        // (`desktop::single_instance`).
        Capability::Lifecycle,
        Capability::DeepLinks,
        // The launcher entry's progress (`desktop::tray::set_progress`).
        Capability::Surface(rustnative_core::SurfaceKind::TaskbarProgress),
    ];
    // A tray icon only where a tray host runs.
    if tray::available() {
        answered.push(Capability::Surface(rustnative_core::SurfaceKind::TrayExtra));
    }
    // X11 honours a client's requested position; a Wayland compositor
    // places every window itself and tells the client nothing.
    if session.display_server() == Some(DisplayServer::X11) {
        answered.push(Capability::WindowPlacement);
    }
    answered
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    // L6-F32
    #[test]
    fn a_link_has_a_scheme_no_control_characters_and_a_bounded_length() {
        assert!(is_link("notes://open/42") && is_link("web+x.y-z://"));
        for refused in ["file.txt", "://x", "1a://x", "a b://x", "--to=http://x", "notes://a\nb"] {
            assert!(!is_link(refused), "{refused:?}");
        }
        assert!(is_link(&format!("a://{}", "b".repeat(LINK_MAX_UNITS - 4))));
        assert!(!is_link(&format!("a://{}", "b".repeat(LINK_MAX_UNITS - 3))));
    }

    // Task 6.5. That another user's peer is refused needs a second user on
    // the bus: the CI job `linux-other-user`.
    #[test]
    fn a_peer_is_served_only_when_the_bus_says_it_is_the_same_user() {
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            crate::skip::skip("no session bus (run under tools/linux-session.sh)");
            return;
        }
        let connection = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
            .expect("a session bus");
        let own = connection.unique_name().expect("a name on the bus");
        assert_eq!(same_user(&connection, Some(&own)), Some(true));
        assert_eq!(same_user(&connection, Some(":0.0")), None, "nobody");
        assert_eq!(same_user(&connection, None), None, "a caller the bus did not name");
    }
}
