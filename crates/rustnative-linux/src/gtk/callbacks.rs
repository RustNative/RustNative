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

use rustnative_core::WindowId;

/// The backend a callback made now is bound to: its generation, or `None`
/// when no backend runs on this thread.
pub(crate) fn generation() -> Option<u64> {
    super::backend::current().map(|backend| backend.generation())
}

/// Runs a callback's body made under `generation`, guarded, for `window`;
/// `fallback()` when it panicked, or when the backend it was made under is
/// no longer the running one.
pub(crate) fn run<R>(
    generation: Option<u64>,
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
/// must work under every backend that runs.
macro_rules! callback {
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

/// A D-Bus method handler: `dbus_method!(entry, move |connection, sender,
/// path, interface, method, parameters, invocation| body)`. A panic answers
/// the caller with an error rather than leaving it to time out.
macro_rules! dbus_method {
    ($entry:expr, move |$a:pat_param, $b:pat_param, $c:pat_param, $d:pat_param, $method:pat_param, $parameters:pat_param, $invocation:ident| $body:expr) => {{
        let generation = $crate::gtk::callbacks::generation();
        move |$a, $b, $c, $d, $method, $parameters, $invocation: gtk::gio::DBusMethodInvocation| {
            let reply = $invocation.clone();
            $crate::gtk::callbacks::run(
                generation,
                $entry,
                None,
                move || reply.return_error(gtk::gio::DBusError::Failed, "the handler failed"),
                || $body,
            )
        }
    }};
}

pub(crate) use {callback, dbus_method};
