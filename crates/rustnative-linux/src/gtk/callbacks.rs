//! The one place this crate hands GLib, GIO, GTK, GDK or libsoup a
//! closure to call back.
//!
//! The toolkit calls a closure it was given through an `extern "C"`
//! trampoline that does not catch, so a panic there aborts the process
//! whatever the application's panic policy says. Every closure therefore
//! goes through [`callback!`] (or [`dbus_method!`] for a D-Bus method),
//! which wraps its body in the backend's guarded entry
//! ([`super::backend::guarded`]): the panic is contained or not as the
//! policy resolved before the body ran, the host gets the fallback, and the
//! action is applied to the window the closure serves.
//!
//! A closure is also bound to the backend that was running when it was
//! made: a source or signal that outlives that backend (a test harness's,
//! or a run that ended) does nothing when it fires under another one.
//!
//! The `ffi_entries` source test forbids handing the toolkit a closure any
//! other way: every registration's callback argument outside this module
//! is a [`callback!`] or [`dbus_method!`].

use std::marker::PhantomData;
use std::time::{Duration, Instant};

use gtk::glib;
use rustnative_core::WindowId;

/// The backend a callback is bound to, by its generation. Not `Send`, and so
/// neither is a bound callback: generations are per thread, and one handed
/// to another thread would find itself bound to a backend that is not there
/// and do nothing. What crosses threads is `callback!(@unbound …)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Bound(u64, PhantomData<*const ()>);

/// The backend a callback made now is bound to, or `None` when no backend
/// runs on this thread.
pub(crate) fn generation() -> Option<Bound> {
    super::backend::current().map(|backend| Bound(backend.generation(), PhantomData))
}

/// Runs a callback's body made under `generation`, guarded, for `window`;
/// `fallback()` when it panicked, or when the backend it was made under is
/// no longer the running one.
pub(crate) fn run<R>(
    generation: Option<Bound>,
    entry: &'static str,
    window: Option<WindowId>,
    fallback: impl FnOnce() -> R,
    body: impl FnOnce() -> R,
) -> R {
    if generation.is_some() && generation != self::generation() {
        return fallback();
    }
    super::backend::guarded(entry, window, fallback, body)
}

/// Runs `work` with a main context of its own as this thread's, for a signal
/// the main loop is not to hear, and lets go of what its closures held.
///
/// Ending a D-Bus subscription (or a connection with a filter) does not free
/// its closure: GLib hands that to the context it was made under, as an idle
/// source, and a context that goes with the source undispatched drops the
/// source alone. So the context is turned once more after `work`. That never
/// waits: only what is ready runs, and not past 50 ms. What GIO's own thread
/// still holds a subscriber for at that moment is not freed.
pub(crate) fn on_own_context<R>(
    work: impl FnOnce(&glib::MainContext) -> R,
) -> Result<R, glib::BoolError> {
    let context = glib::MainContext::new();
    let result = context.with_thread_default(|| work(&context));
    let until = Instant::now() + Duration::from_millis(50);
    while context.iteration(false) && Instant::now() < until {}
    result
}

/// A closure for the toolkit to call back: `callback!(entry, window,
/// fallback, move |arguments| body)`. The body runs through [`run`].
///
/// `window` and `fallback` are evaluated outside the guard (the guard needs
/// the window before the body runs, and the fallback is what it answers
/// after a panic), so neither may panic: a constant, a captured id, or
/// `registry::window_of`, which cannot.
///
/// `callback!(@unbound …)` makes a closure bound to no backend, for one
/// the toolkit keeps for the life of the process (a class's action), which
/// must work under every backend that runs, and for one that runs on another
/// thread than the one it is made on ([`Bound`]).
macro_rules! callback {
    (@unbound $entry:expr, $window:expr, $fallback:expr, move || $body:expr) => {
        move || $crate::gtk::callbacks::run(None, $entry, $window, $fallback, || $body)
    };
    (@unbound $entry:expr, $window:expr, $fallback:expr, move |$($argument:pat_param),*| $body:expr) => {
        move |$($argument),*| {
            $crate::gtk::callbacks::run(None, $entry, $window, $fallback, || $body)
        }
    };
    ($entry:expr, $window:expr, $fallback:expr, move || $body:expr) => {{
        let generation = $crate::gtk::callbacks::generation();
        move || $crate::gtk::callbacks::run(generation, $entry, $window, $fallback, || $body)
    }};
    ($entry:expr, $window:expr, $fallback:expr, || $body:expr) => {
        $crate::gtk::callbacks::callback!($entry, $window, $fallback, move || $body)
    };
    ($entry:expr, $window:expr, $fallback:expr, move |$($argument:pat_param),*| $body:expr) => {{
        let generation = $crate::gtk::callbacks::generation();
        move |$($argument),*| {
            $crate::gtk::callbacks::run(generation, $entry, $window, $fallback, || $body)
        }
    }};
    ($entry:expr, $window:expr, $fallback:expr, |$($argument:pat_param),*| $body:expr) => {
        $crate::gtk::callbacks::callback!($entry, $window, $fallback, move |$($argument),*| $body)
    };
}

/// A D-Bus method handler: `dbus_method!(entry, move |method, parameters,
/// invocation| body)`. Only the person this process runs as is served: the
/// bus lets another user's process call what we export when its policy does,
/// and an activation or a tray command is not theirs to give (L6-F32). A
/// panic answers the caller with an error rather than leaving it to time out.
macro_rules! dbus_method {
    ($entry:expr, move |$method:pat_param, $parameters:pat_param, $invocation:ident| $body:expr) => {{
        let generation = $crate::gtk::callbacks::generation();
        move |connection,
              sender,
              _,
              _,
              $method,
              $parameters,
              $invocation: gtk::gio::DBusMethodInvocation| {
            let reply = $invocation.clone();
            $crate::gtk::callbacks::run(
                generation,
                $entry,
                None,
                move || reply.return_error(gtk::gio::DBusError::Failed, "the handler failed"),
                || {
                    if $crate::desktop::same_user(&connection, sender) != Some(true) {
                        $invocation.return_error(
                            gtk::gio::DBusError::AccessDenied,
                            "only the person running this application may ask",
                        );
                        return;
                    }
                    $body
                },
            )
        }
    }};
}

pub(crate) use {callback, dbus_method};

#[cfg(test)]
mod tests {
    use gtk::gio;

    use super::*;

    /// Whatever way `work` ends: GLib only queues the closure of a
    /// subscription that ends, and the context goes right after.
    #[test]
    fn a_context_of_its_own_frees_what_its_closures_held() {
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            crate::skip::skip("no session bus (run under tools/linux-session.sh)");
            return;
        }
        for answer in [Ok(()), Err("refused")] {
            let held = std::rc::Rc::new(());
            let left = std::rc::Rc::downgrade(&held);
            let ended = on_own_context(|_| {
                let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
                    .expect("a session bus");
                let _subscription = bus.subscribe_to_signal(
                    None,
                    Some("dev.rustnative.Nobody"),
                    Some("Never"),
                    None,
                    None,
                    gio::DBusSignalFlags::NONE,
                    callback!(
                        @unbound "never",
                        None,
                        || (),
                        move |_signal| drop(std::rc::Rc::clone(&held))
                    ),
                );
                answer
            });
            assert_eq!(ended.expect("a free context"), answer);
            assert!(left.upgrade().is_none(), "the closure is still there after {answer:?}");
        }
    }
}
