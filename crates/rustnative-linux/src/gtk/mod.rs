//! The GTK 4 realization of the tree — the one toolkit behind
//! `crate::toolkit` today.

mod accessibility;
#[cfg(test)]
mod accessibility_integration;
mod animation;
#[cfg(test)]
mod animation_integration;
mod app;
#[cfg(test)]
mod atspi_reader;
pub(crate) mod backend;
// Node visits are counted in debug builds only.
#[cfg(all(test, debug_assertions))]
mod budget_integration;
pub(crate) mod callbacks;
pub(crate) mod canvas;
mod context;
pub(crate) mod embed;
#[cfg(test)]
mod embed_integration;
pub(crate) mod foreign;
#[cfg(test)]
mod guarantees;
#[cfg(test)]
mod held_integration;
mod host_traits;
pub(crate) mod input;
#[cfg(test)]
mod input_integration;
pub(crate) mod inspect;
#[cfg(test)]
mod inspect_integration;
#[cfg(test)]
mod integration;
pub(crate) mod layout_widget;
pub(crate) mod lifecycle;
#[cfg(test)]
mod lifecycle_integration;
mod measure;
pub(crate) mod menu;
#[cfg(test)]
mod menu_integration;
#[cfg(test)]
mod number_integration;
#[cfg(test)]
mod open_list_integration;
#[cfg(test)]
mod radio_integration;
#[cfg(test)]
mod read_only_integration;
pub(crate) mod registry;
pub(crate) mod rendering;
#[cfg(test)]
mod rows_integration;
#[cfg(test)]
mod services_integration;
pub(crate) mod session_end;
#[cfg(test)]
mod space_integration;
#[cfg(test)]
mod style_integration;
pub(crate) mod surface;
#[cfg(test)]
mod surface_integration;
#[cfg(test)]
pub(crate) mod testing;
pub(crate) mod timer;
#[cfg(test)]
mod value_driver;
pub(crate) mod virtual_accessible;
#[cfg(test)]
mod virtual_list_integration;
mod x11;

use rustnative_core::{Application, Capability};

use crate::Error;
use crate::desktop::Session;
use crate::toolkit::{RunOptions, Toolkit};

/// GTK 4.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Gtk4;

impl Toolkit for Gtk4 {
    type Ready = app::Ready;

    fn prepare(
        &self,
        application: &Application,
        options: &RunOptions,
    ) -> Result<Option<Self::Ready>, Error> {
        app::prepare(application, options)
    }

    fn run(
        &self,
        application: &mut Application,
        ready: Self::Ready,
        options: &RunOptions,
        session: &Session,
    ) -> Result<(), Error> {
        app::run_application(application, ready, options, session)
    }

    fn capabilities(&self, session: &Session) -> Vec<Capability> {
        let media = foreign::media_available().then_some(Capability::MediaPlayback);
        let mut realized = vec![
            Capability::MultipleWindows,
            Capability::WindowManagement,
            // Services (`crate::services`): GDK's clipboard and GTK's file
            // dialog.
            Capability::Clipboard,
            Capability::FileDialogs,
            // GTK's print operation over CUPS.
            Capability::Printing,
            // Menu bars (`gtk::menu`).
            Capability::Menus,
            // Input (`gtk::input`): GTK's drop targets, touch sequences and
            // pen samples through the legacy controller, an input method for
            // custom text targets, per-node cursors, hover, and shortcuts
            // offered before the focused widget sees the key.
            Capability::DragAndDrop,
            Capability::Touch,
            Capability::Pen,
            Capability::Ime,
            Capability::Cursors,
            Capability::Hover,
            Capability::CommandShortcuts,
            // The layout engine mirrors placement and GTK mirrors each
            // widget's content (`rendering::realization`).
            Capability::RightToLeft,
            // Host traits (`gtk::host_traits`): the Settings portal and
            // GTK's own settings, followed live.
            Capability::HostTraits,
            Capability::SystemAppearance,
            Capability::ReducedMotionPreference,
            // `GdkFrameClock`-paced transitions and animations
            // (`gtk::animation`).
            Capability::Animations,
            // Canvas nodes drawn with cairo and Pango (`gtk::canvas`).
            Capability::CustomDrawing,
            // `wl_subsurface` or child X window surfaces, through
            // `raw-window-handle` (`gtk::surface`).
            Capability::NativeSurfaces,
        ];
        // Media through GTK's media backend, where one is installed.
        realized.extend(media);
        if decorated_by_server(session) {
            realized.push(Capability::ServerSideDecorations);
        }
        realized
    }
}

/// Whether GTK leaves a window's frame to the host in `session`. On X11
/// GTK asks the window manager to decorate (no custom title bar is set); on
/// Wayland it draws its own unless the compositor offers `KWin`'s
/// server-side decoration protocol, which only Plasma's does — GTK 4 does
/// not use `xdg-decoration`.
pub(crate) fn decorated_by_server(session: &Session) -> bool {
    use crate::desktop::{DesktopEnvironment, DisplayServer};
    match session.display_server() {
        Some(DisplayServer::X11) => true,
        Some(DisplayServer::Wayland) => matches!(session.desktop(), DesktopEnvironment::Kde),
        _ => false,
    }
}

/// `(x, y)` as GTK's own coordinates.
#[allow(clippy::cast_possible_truncation, reason = "widget coordinates are f32 in GTK")]
pub(crate) fn point(x: f64, y: f64) -> gtk::graphene::Point {
    gtk::graphene::Point::new(x as f32, y as f32)
}

/// The pixel nearest to `point`.
#[allow(clippy::cast_possible_truncation, reason = "a pixel coordinate inside one window")]
pub(crate) fn pixel(point: gtk::graphene::Point) -> (i32, i32) {
    (point.x().round() as i32, point.y().round() as i32)
}

/// A failure on a path where carrying on is right — the state flush on
/// suspend, a window's saved placement — reported on standard error, where
/// GLib's own warnings go, rather than dropped. The counterpart of the
/// Windows backend's `best_effort` and the Android backend's logged calls.
pub(crate) fn best_effort<T, E: std::fmt::Display>(
    result: Result<T, E>,
    operation: &str,
    consequence: &str,
) {
    if let Err(error) = result {
        rustnative_core::log::error(&format!(
            "rustnative: {operation} failed ({error}); {consequence}"
        ));
    }
}
