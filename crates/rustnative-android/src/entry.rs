//! Where Android starts the application.
//!
//! Android owns the main thread's loop, and an activity's `onCreate` must
//! return before the activity can start, so `Platform::run` cannot block
//! there as it does on a desktop. The application's portable `main` stays
//! as it is everywhere else; `export_main!` exports the `JNI_OnLoad` that
//! records it, and the launcher activity's creation runs it on the main
//! thread. Its `AndroidPlatform::run` adopts the application
//! (`Application::take`) and returns; the main looper drives it from then
//! on.

use std::cell::RefCell;
use std::sync::OnceLock;

use rustnative_core::capability::SurfaceKind;
use rustnative_core::{Event, WindowId};

use crate::backend::{Work, post};
use crate::jni_host::{Arg, Class, JavaRef, call_static};
use crate::lifecycle::{Arrival, arriving};

static MAIN: OnceLock<Option<fn()>> = OnceLock::new();

/// The activity `main`'s `run` attaches the application to.
pub(crate) struct Pending {
    pub(crate) activity: JavaRef,
    pub(crate) root: JavaRef,
    pub(crate) intent: Option<JavaRef>,
    /// Whether what `intent` brings was told before: it is not told again.
    pub(crate) told: bool,
}

thread_local! {
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
    static CONTEXT: RefCell<Option<JavaRef>> = const { RefCell::new(None) };
    static TAPS: RefCell<Vec<(SurfaceKind, String)>> = const { RefCell::new(Vec::new()) };
}

/// Records the application's `main` (from `JNI_OnLoad`).
pub(crate) fn set_main(main: Option<fn()>) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "set once at load; a second call keeps the first value"
    )]
    let _ = MAIN.set(main);
}

/// The process loaded the library (`RnBridge.nativeInit`, main thread).
pub(crate) fn init(context: JavaRef) {
    rustnative_core::log::set_error_log(crate::log::error);
    crate::looper::install();
    CONTEXT.with(|slot| *slot.borrow_mut() = Some(context));
    crate::services::settle_documents();
}

/// The application context, once the library is loaded.
#[allow(dead_code, reason = "read by the services and the library-only mode")]
pub(crate) fn application_context() -> Option<JavaRef> {
    CONTEXT.with(|slot| slot.borrow().clone())
}

/// A tap on one of the application's surfaces (`RnBridge.nativeSurface`):
/// delivered to the running application, or kept for the one the launcher
/// is about to start in this process.
pub(crate) fn surface_tapped(surface: SurfaceKind, action: String) {
    if crate::backend::current().is_some_and(|backend| !backend.is_finished()) {
        post(surface_action(surface, action));
    } else {
        TAPS.with(|taps| taps.borrow_mut().push((surface, action)));
    }
}

/// Delivers the taps that came before the application started.
pub(crate) fn deliver_taps() {
    for (surface, action) in TAPS.with(|taps| std::mem::take(&mut *taps.borrow_mut())) {
        post(surface_action(surface, action));
    }
}

const fn surface_action(surface: SurfaceKind, action: String) -> Work {
    let window = WindowId::PRIMARY;
    Work::Event(window, Event::SurfaceAction { window, surface, action })
}

/// The activity `main`'s `run` attaches to, taken by `run`.
pub(crate) fn take_pending() -> Option<Pending> {
    PENDING.with(|pending| pending.borrow_mut().take())
}

/// An activity was created (`RnBridge.nativeCreate`). `told` says that what
/// `intent` brings was told before.
pub(crate) fn activity_created(
    activity: JavaRef,
    window_raw: u64,
    root: JavaRef,
    told: bool,
    intent: Option<JavaRef>,
) {
    crate::looper::install();
    let test = call_static(
        Class::Bridge,
        "isTestActivity",
        "(Landroid/app/Activity;)Z",
        &[Arg::Obj(&activity)],
    )
    .is_ok_and(crate::jni_host::Ret::bool);
    if test {
        #[cfg(feature = "device-tests")]
        crate::device_tests::activity_ready(activity, root, intent.filter(|_| !told));
        return;
    }
    if let Some(backend) = crate::backend::current() {
        if backend.is_finished() {
            // The application ended and the person opened it again in the
            // same process: a fresh start.
            backend.stop();
        }
    }
    let running = crate::backend::current().is_some();
    match arriving(window_raw, running, crate::backend::window_opened_as(window_raw)) {
        Arrival::Start => {}
        Arrival::Attach(window) => {
            // A window's activity, or one the system recreated: attach it to
            // the running application.
            let intent = intent.filter(|_| !told);
            post(Work::Call(Box::new(move |registry| {
                if let Err(error) =
                    registry.attach_activity(window, activity, root, intent.as_ref())
                {
                    rustnative_core::log::error(&format!(
                        "attaching an activity to window {} failed: {error}",
                        window.get()
                    ));
                }
            })));
            return;
        }
        Arrival::Replace => {
            crate::jni_host::best_effort(
                Class::Bridge,
                "replaceWithLauncher",
                "(Landroid/app/Activity;)V",
                &[Arg::Obj(&activity)],
            );
            return;
        }
    }
    PENDING.with(|pending| {
        *pending.borrow_mut() = Some(Pending { activity: activity.clone(), root, intent, told });
    });
    match MAIN.get().copied().flatten() {
        Some(main) => main(),
        None => rustnative_core::log::error(
            "this library exports no main (`export_main!` without one): nothing to show",
        ),
    }
    if take_pending().is_some() {
        // `main` returned without `run`: there is nothing to show.
        rustnative_core::log::error(
            "the application's main returned without calling AndroidPlatform::run",
        );
        crate::jni_host::best_effort(
            Class::Bridge,
            "finishWindow",
            "(Landroid/app/Activity;)V",
            &[Arg::Obj(&activity)],
        );
    }
}
