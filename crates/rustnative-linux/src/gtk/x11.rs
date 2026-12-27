//! Requests on GDK's X connection.
//!
//! X answers a request about a window that is gone with an error, later,
//! and GDK ends the process at one it did not expect. A window goes without
//! asking: another client, or the window manager, can destroy a toplevel,
//! and it takes its children with it. So everything this backend asks of
//! the X server is asked here, inside GDK's error trap (review B8).

use gdk4_x11::X11Display;
use gtk::glib::object::Cast as _;
use x11::xlib;

/// Makes `request` on `display`'s connection and sends it. An error it
/// causes, then or later, is ignored.
pub(super) fn request<R>(display: &X11Display, request: impl FnOnce(*mut xlib::Display) -> R) -> R {
    display.error_trap_push();
    let connection = connection(display);
    let answer = request(connection);
    // SAFETY: GDK's X connection, open while `display` is.
    unsafe { xlib::XFlush(connection) };
    display.error_trap_pop_ignored();
    answer
}

/// The display whose connection is `connection`, if it is still open.
pub(super) fn display_of(connection: *mut xlib::Display) -> Option<X11Display> {
    let displays = gtk::gdk::DisplayManager::get().list_displays();
    let mut x11 = displays.into_iter().filter_map(|display| display.downcast::<X11Display>().ok());
    x11.find(|display| self::connection(display) == connection)
}

fn connection(display: &X11Display) -> *mut xlib::Display {
    // SAFETY: only read here; `request` is what uses it, while the display
    // is open.
    unsafe { display.xdisplay() }
}
