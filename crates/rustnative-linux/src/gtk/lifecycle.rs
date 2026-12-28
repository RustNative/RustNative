//! The application's life as the Linux desktop reports it, and the
//! persisted state that has to be on disk before each step of it.
//!
//! | The desktop says | The application hears | State |
//! |---|---|---|
//! | logind's `PrepareForSleep(true)` (suspend, hibernate) | `Lifecycle::Suspending` | flushed before and after |
//! | logind's `PrepareForSleep(false)` | `Lifecycle::Resuming` | — |
//! | logind's `PrepareForShutdown(true)` | the run ends, as below | flushed at once, then as below |
//! | the Inhibit portal's session state "query end" (a logout asked for) | nothing: the person may cancel | flushed, then the portal answered |
//! | the Inhibit portal's session state "ending" | the run ends, as below | flushed at once, then as below |
//! | `SIGTERM` (`systemctl stop`, some session managers), `SIGHUP`, `SIGINT` | the run ends, as below; another one later, or 30 s, ends a stuck process (`gtk::session_end`) | as below |
//! | the display server gone (a compositor or X server that stopped) | nothing: GDK ends the process with `_exit(1)` | what the last flush wrote |
//! | GIO's memory monitor at `low` or worse (the kernel's pressure stall information) | `Lifecycle::LowMemory` | flushed before and after |
//! | the last window closed (the loop ends) | `Lifecycle::Terminating` | flushed before and after (`gtk::app`, through `Application::lifecycle`) |
//! | a changed value has waited long enough | nothing | written on a thread, as `Application::save_when_due` decides ([`save_when_due`]) |
//!
//! "Before and after": before the event, so what was written is on disk
//! even if the system does not wait; after it, so what the components
//! write in answer (a draft saved on `Terminating`) is too (L3-F4). Every
//! window's tree hears each event (`Application::lifecycle`).
//!
//! # Who waits for the disk
//!
//! A file store syncs each key it writes, and its directory, to the disk:
//! milliseconds on a solid-state disk, a tenth of a second on a hard disk,
//! seconds on one that is busy or is reached over a network. The save above
//! that happens while a person types is therefore made by a thread, which the
//! core starts. The others are made on the GTK thread, because the
//! system, the desktop or the process waits for them. Each of them waits for
//! the thread first, which `Application::flush_state` sees to, so the order
//! of the writes and the end of a run do not depend on this module.
//!
//! # The system waits
//!
//! logind sleeps and shuts down without waiting for anyone who does not
//! hold an inhibitor lock, so the run holds a *delay* lock
//! ([`Inhibitor`]) and lets it go only once the state is written
//! (L6-F30). At a suspend the lock goes with the work that saves, so it is
//! let go even if that work is discarded (review A3).
//!
//! An embedded application (`LinuxPlatform::embed`, `with_external`) does
//! not own the process: it takes no signal, and at a shutdown it flushes,
//! reports itself finished, and holds the lock until its host closes it. One
//! that had finished before, and that its host has not closed, holds up
//! neither a suspend nor a shutdown ([`is_over`]).
//!
//! The primary window's placement is saved in the same store when it
//! closes and restored when it next opens: its size and whether it was
//! maximized everywhere, and its position on X11 — a Wayland compositor
//! places windows itself and tells the client nothing of where.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gio, glib};
use rustnative_core::{Clock as _, Lifecycle, ServiceError, StateStore, SystemClock};

use super::backend::{Work, current, post};
use super::callbacks::callback;
use super::registry::WindowRegistry;
use super::session_end::SessionMonitor;
use super::timer::Timer;
use crate::desktop::held::Held;

/// The key the primary window's placement is saved under (the Windows
/// backend's key, so the meaning is the same).
const PLACEMENT_KEY: &str = "rust-native/window-placement/primary";

const LOGIND: &str = "org.freedesktop.login1";
const LOGIND_PATH: &str = "/org/freedesktop/login1";
const LOGIND_MANAGER: &str = "org.freedesktop.login1.Manager";

/// logind's leave to finish writing before the system sleeps or shuts
/// down: a *delay* inhibitor lock, held as the descriptor logind gave and
/// let go by closing it. Clones share the one lock.
#[derive(Debug, Clone, Default)]
pub(crate) struct Inhibitor(Rc<RefCell<Lock>>);

#[derive(Debug, Default)]
struct Lock {
    held: Option<Held>,
    /// Whether one is to be held: not while the system sleeps.
    wanted: bool,
}

impl Inhibitor {
    /// Asks logind for the lock. The answer arrives through the main loop,
    /// so nothing waits for it; without one (no logind, or it refused) the
    /// system does not wait either, as before.
    fn take(&self, system: &gio::DBusConnection) {
        self.0.borrow_mut().wanted = true;
        let inhibitor = self.clone();
        let who = glib::application_name().or_else(glib::prgname);
        let who = who.as_deref().unwrap_or("Rust Native");
        system.call_with_unix_fd_list(
            Some(LOGIND),
            LOGIND_PATH,
            LOGIND_MANAGER,
            "Inhibit",
            Some(&("sleep:shutdown", who, "Saving changes", "delay").to_variant()),
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            -1,
            gio::UnixFDList::NONE,
            gio::Cancellable::NONE,
            callback!("inhibitor lock", None, || (), move |reply| {
                let lock = reply.ok().and_then(|(answer, descriptors)| {
                    let glib::variant::Handle(index) = answer.child_value(0).get()?;
                    descriptors?.get(index).ok()
                });
                if let Some(lock) = lock {
                    inhibitor.granted(Held::new(move || drop(lock)));
                }
            }),
        );
    }

    /// logind's answer. One that comes once the system is going to sleep is
    /// let go at once: nobody would before logind's own limit (review A18).
    fn granted(&self, lock: Held) {
        let mut state = self.0.borrow_mut();
        if state.wanted {
            state.held = Some(lock);
        }
    }

    /// Hands the lock over to whoever lets the system go on by dropping it.
    pub(super) fn hand_over(&self) -> Option<Held> {
        let mut state = self.0.borrow_mut();
        state.wanted = false;
        state.held.take()
    }
}

/// The desktop's lifecycle sources, watched while the application runs.
#[derive(Default)]
pub(crate) struct Watchers {
    subscriptions: Vec<gio::SignalSubscription>,
    memory: Option<(gio::MemoryMonitor, glib::SignalHandlerId)>,
    /// Has the application save what it persisted ([`save_when_due`]).
    save_timer: Timer,
    inhibitor: Inhibitor,
    session: Option<SessionMonitor>,
}

impl std::fmt::Debug for Watchers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watchers")
            .field("logind", &self.subscriptions.len())
            .finish_non_exhaustive()
    }
}

/// Whether the run is over and only its host carries on, which no lock may
/// hold the system up for: what the run still has in memory is saved, and
/// the lock let go (re-review R2).
fn is_over(inhibitor: &Inhibitor) -> bool {
    let Some(backend) = current().filter(|backend| backend.is_finished()) else { return false };
    let lock = inhibitor.hand_over();
    backend.save_finished();
    drop(lock);
    true
}

/// logind's `PrepareForSleep(starting)`.
fn sleep_changed(starting: bool, inhibitor: &Inhibitor, system: &gio::DBusConnection) {
    if is_over(inhibitor) {
        return;
    }
    if starting {
        let lock = inhibitor.hand_over();
        post(Work::Lifecycle(Lifecycle::Suspending));
        // After the work above, whatever was running when it was posted:
        // the lock is what keeps the system awake until the state is saved.
        // Work that is discarded, because the run is over, lets it go too.
        post(Work::Call(Box::new(move |_| drop(lock))));
    } else {
        inhibitor.take(system);
        post(Work::Lifecycle(Lifecycle::Resuming));
    }
}

/// Writes what waits to be written.
pub(super) fn flush(registry: &WindowRegistry, when: &str) {
    super::best_effort(
        registry.with_application(rustnative_core::Application::flush_state),
        when,
        "the next flush retries",
    );
}

/// Has the application save what is due
/// (`Application::save_when_due`, which decides when), and the timer ask again
/// at the next time. After every piece of work.
pub(super) fn save_when_due(registry: &WindowRegistry) {
    let now = SystemClock.now();
    let next = registry.with_application(|application| application.save_when_due(now));
    let timer = &registry.lifecycle_watchers().save_timer;
    let Some(next) = next else { return timer.stop() };
    // Rounded up: GLib counts in milliseconds, and one that fires early finds
    // nothing due.
    let wait = next.saturating_sub(now) + Duration::from_millis(1);
    // The work itself has nothing to do: what follows every work saves.
    timer.set(wait, || post(Work::Call(Box::new(|_| ()))));
}

/// logind's `PrepareForShutdown(true)`, and the session ending: what is
/// written is saved at once, and the run ends. The lock is let go by whoever
/// ends the run, after the final flush.
pub(super) fn shutting_down() {
    if let Some(backend) = current() {
        backend.save_finished();
    }
    post(Work::Call(Box::new(|registry| {
        flush(registry, "flushing state at shutdown");
        if let Some(backend) = current() {
            backend.quit();
        }
    })));
}

impl Watchers {
    /// Starts watching logind (on the system bus, if there is one), the
    /// desktop session (on the session bus) and the memory monitor. Runs on
    /// the GTK thread, whose context delivers them; the first window waits
    /// for neither bus.
    pub(crate) fn start() -> Self {
        for (bus, watch) in [
            (gio::BusType::System, Self::watch_logind as fn(&mut Self, &gio::DBusConnection)),
            (gio::BusType::Session, |watchers, session| {
                watchers.session = Some(SessionMonitor::start(session));
            }),
        ] {
            gio::bus_get(
                bus,
                gio::Cancellable::NONE,
                callback!("bus for the lifecycle", None, || (), move |connection| {
                    // Without that bus there is nothing on it to hear.
                    let Ok(connection) = connection else { return };
                    post(Work::Call(Box::new(move |registry| {
                        watch(registry.lifecycle_watchers_mut(), &connection);
                    })));
                }),
            );
        }
        let mut watchers = Self::default();
        let monitor = gio::MemoryMonitor::dup_default();
        let handler = monitor.connect_low_memory_warning(crate::gtk::callbacks::callback!(
            "low memory warning",
            None,
            || (),
            move |_, level| {
                use glib::translate::IntoGlib as _;
                if level.into_glib() >= gio::MemoryMonitorWarningLevel::Low.into_glib() {
                    post(Work::Lifecycle(Lifecycle::LowMemory));
                }
            }
        ));
        watchers.memory = Some((monitor, handler));
        watchers
    }

    /// Hears logind on `system`, and holds its lock.
    fn watch_logind(&mut self, system: &gio::DBusConnection) {
        let subscribe = |signal: &str, handler: Box<dyn Fn(bool)>| {
            system.subscribe_to_signal(
                Some(LOGIND),
                Some(LOGIND_MANAGER),
                Some(signal),
                Some(LOGIND_PATH),
                None,
                gio::DBusSignalFlags::NONE,
                callback!("logind signal", None, || (), move |signal| {
                    if let Some((starting,)) = signal.parameters.get::<(bool,)>() {
                        handler(starting);
                    }
                }),
            )
        };
        let (inhibitor, bus) = (self.inhibitor.clone(), system.clone());
        let sleep = subscribe(
            "PrepareForSleep",
            Box::new(move |starting| sleep_changed(starting, &inhibitor, &bus)),
        );
        let inhibitor = self.inhibitor.clone();
        let shutdown = subscribe(
            "PrepareForShutdown",
            Box::new(move |starting| {
                if starting && !is_over(&inhibitor) {
                    shutting_down();
                }
            }),
        );
        self.subscriptions = vec![sleep, shutdown];
        self.inhibitor.take(system);
    }

    /// The lock, for whoever ends the run to hold until its state is saved.
    pub(crate) fn inhibitor(&self) -> Inhibitor {
        self.inhibitor.clone()
    }

    /// Stops watching.
    pub(crate) fn release(&mut self) {
        self.subscriptions.clear();
        self.session = None;
        self.ignore_memory();
        self.save_timer.stop();
    }

    /// Stops watching the machine's memory.
    pub(crate) fn ignore_memory(&mut self) {
        if let Some((monitor, handler)) = self.memory.take() {
            monitor.disconnect(handler);
        }
    }
}

/// A saved placement: the size, whether maximized, and (X11) the position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Placement {
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) maximized: bool,
    pub(crate) position: Option<(i32, i32)>,
}

impl Placement {
    fn encode(self) -> Vec<u8> {
        let (x, y) = self
            .position
            .map_or((String::new(), String::new()), |(x, y)| (x.to_string(), y.to_string()));
        format!("{} {} {} {x} {y}", self.width, self.height, u8::from(self.maximized))
            .trim_end()
            .as_bytes()
            .to_vec()
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut fields = text.split(' ');
        let width = fields.next()?.parse().ok().filter(|width| *width > 0)?;
        let height = fields.next()?.parse().ok().filter(|height| *height > 0)?;
        let maximized = fields.next()? == "1";
        let position = match (fields.next(), fields.next()) {
            (Some(x), Some(y)) => Some((x.parse().ok()?, y.parse().ok()?)),
            _ => None,
        };
        Some(Self { width, height, maximized, position })
    }
}

/// `window`'s X11 handle, if it is on X11 and realized.
fn x11(window: &gtk::Window) -> Option<(gdk4_x11::X11Display, x11::xlib::Window)> {
    let surface = window.surface()?;
    let x11 = surface.downcast_ref::<gdk4_x11::X11Surface>()?;
    Some((x11.display().downcast().ok()?, x11.xid()))
}

/// Where `window`'s content is on the X screen.
pub(super) fn x11_position(window: &gtk::Window) -> Option<(i32, i32)> {
    let (display, xid) = x11(window)?;
    let (mut x, mut y, mut child) = (0, 0, 0);
    // SAFETY: a live display; the outputs are plain values.
    let translated = super::x11::request(&display, |display| unsafe {
        let root = x11::xlib::XDefaultRootWindow(display);
        x11::xlib::XTranslateCoordinates(
            display,
            xid,
            root,
            0,
            0,
            &raw mut x,
            &raw mut y,
            &raw mut child,
        )
    });
    (translated != 0).then_some((x, y))
}

/// Says of `window` what a window manager says: that it is in `states`
/// (`_NET_WM_STATE`), and in no other.
#[cfg(test)]
pub(super) fn say_x11_state(window: &gtk::Window, states: &[&std::ffi::CStr]) {
    let (display, xid) = x11(window).expect("a window on X11");
    // SAFETY: a live display and window; `atoms` outlives the call, which
    // copies its `atoms.len()` elements of format 32, a C `long` each, as
    // `Atom` is.
    super::x11::request(&display, |display| unsafe {
        let atom = |name: &std::ffi::CStr| {
            x11::xlib::XInternAtom(display, name.as_ptr(), x11::xlib::False)
        };
        let atoms: Vec<x11::xlib::Atom> = states.iter().map(|name| atom(name)).collect();
        x11::xlib::XChangeProperty(
            display,
            xid,
            atom(c"_NET_WM_STATE"),
            x11::xlib::XA_ATOM,
            32,
            x11::xlib::PropModeReplace,
            atoms.as_ptr().cast(),
            i32::try_from(atoms.len()).expect("a few states"),
        )
    });
}

/// Saves `window`'s placement in `store`; called as the primary window
/// closes. A store that panics is one that refuses, as wherever core writes
/// to it: the window still goes.
pub(crate) fn save_placement(window: &gtk::Window, store: &dyn StateStore) {
    let (width, height) = window.default_size();
    let placement = Placement {
        width: if width > 0 { width } else { window.width() },
        height: if height > 0 { height } else { window.height() },
        maximized: window.is_maximized(),
        position: x11_position(window),
    };
    let saved = rustnative_core::panic::guarded("a save", true, || {
        store.save(PLACEMENT_KEY, &placement.encode())
    });
    super::best_effort(
        saved.unwrap_or_else(|panic| Err(ServiceError::from_error(panic))),
        "saving the window placement",
        "the window opens at its default place next time",
    );
}

/// The saved placement, if any.
///
/// # Errors
///
/// It cannot be read, which does not say that there is none (L3-F17).
pub(crate) fn saved_placement(store: &dyn StateStore) -> Result<Option<Placement>, ServiceError> {
    Ok(store.load(PLACEMENT_KEY)?.as_deref().and_then(Placement::decode))
}

/// Applies `placement` to `window` before it is shown: the size and
/// maximized state now, the position (X11) once it is mapped — if that
/// position is still on a connected monitor.
pub(crate) fn restore_placement(window: &gtk::Window, placement: Placement) {
    window.set_default_size(placement.width, placement.height);
    if placement.maximized {
        window.maximize();
    }
    let Some((x, y)) = placement.position else { return };
    let on_screen =
        WidgetExt::display(window).monitors().iter::<gtk::gdk::Monitor>().flatten().any(
            |monitor| {
                let geometry = monitor.geometry();
                let scale = monitor.scale_factor().max(1);
                let (left, top) = (geometry.x() * scale, geometry.y() * scale);
                let (right, bottom) =
                    (left + geometry.width() * scale, top + geometry.height() * scale);
                (left..right).contains(&x) && (top..bottom).contains(&y)
            },
        );
    if !on_screen {
        return;
    }
    window.connect_map(crate::gtk::callbacks::callback!(
        "window map",
        None,
        || (),
        move |window| {
            if let Some((display, xid)) = x11(window) {
                // The window manager may offset this by its frame, as it does
                // for any client-requested position.
                // SAFETY: a live display and the mapped window.
                super::x11::request(&display, |display| unsafe {
                    x11::xlib::XMoveWindow(display, xid, x, y)
                });
            }
        }
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    // Review A18
    #[test]
    fn a_lock_granted_once_the_system_is_going_to_sleep_is_let_go_at_once() {
        let let_go = Arc::new(AtomicU32::new(0));
        let times = || let_go.load(Ordering::SeqCst);
        let lock = || {
            let let_go = Arc::clone(&let_go);
            Held::new(move || {
                let_go.fetch_add(1, Ordering::SeqCst);
            })
        };
        let inhibitor = Inhibitor::default();
        inhibitor.0.borrow_mut().wanted = true;
        assert!(inhibitor.hand_over().is_none(), "not granted yet");
        inhibitor.granted(lock());
        assert_eq!(times(), 1);
        inhibitor.0.borrow_mut().wanted = true;
        inhibitor.granted(lock());
        assert_eq!(times(), 1, "awake again, it is held");
        drop(inhibitor.hand_over());
        assert_eq!(times(), 2);
    }

    #[test]
    fn a_placement_round_trips_and_garbage_reads_as_none() {
        let wayland = Placement { width: 800, height: 600, maximized: true, position: None };
        assert_eq!(Placement::decode(&wayland.encode()), Some(wayland));
        let x11 =
            Placement { width: 640, height: 480, maximized: false, position: Some((-20, 35)) };
        assert_eq!(Placement::decode(&x11.encode()), Some(x11));
        assert_eq!(Placement::decode(b"0 600 0"), None, "an empty size");
        assert_eq!(Placement::decode(b"not a placement"), None);
        assert_eq!(
            Placement::decode(b"800 600 0 12"),
            Some(Placement { width: 800, height: 600, maximized: false, position: None })
        );
    }
}
