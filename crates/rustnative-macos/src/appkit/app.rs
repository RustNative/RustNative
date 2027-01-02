//! `run`: brings up every window the application wants open and holds the
//! main thread in `AppKit`'s loop until the application ends.

use std::rc::Rc;

use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
use rustnative_apple::runtime::{Backend, best_effort, current};
use rustnative_core::perf::{self, StartupPhase};
use rustnative_core::{Application, Event, Lifecycle, WindowId};

use super::delegate::Delegate;
use super::{AppKit, Presence, Work, post, window};
use crate::{Error, NativeContext};

/// Everything a start can be refused for, before `application` is told
/// anything.
pub(crate) fn prepare() -> Result<MainThreadMarker, Error> {
    let main = MainThreadMarker::new().ok_or(Error::NotMainThread)?;
    if current::<AppKit>().is_some() {
        return Err(Error::Toolkit {
            operation: "starting the application",
            detail: "another application is already running on this thread".to_owned(),
            context: NativeContext::none(),
        });
    }
    Ok(main)
}

pub(crate) fn run(
    application: &mut Application,
    main: MainThreadMarker,
    launch_url: Option<String>,
) -> Result<(), Error> {
    rustnative_core::dev::capture_panics();
    perf::mark(StartupPhase::RuntimeReady);
    // `RUSTNATIVE_INSPECT=1` attaches the inspector.
    application.enable_inspection_from_env();

    let native = NSApplication::sharedApplication(main);
    native.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let _delegate = Delegate::of(&native);
    super::surfaces::listen();
    let toolkit = Rc::new(AppKit::new(main, Presence::Seen));
    // SAFETY: `application` is borrowed for this whole function, and the
    // backend is dropped, and so detached, before the borrow is used again or
    // ends: below, or as a panic of the application's unwinds.
    let backend = unsafe { Backend::attach(application, toolkit, None) };
    // The system's settings are in the environment before the first window
    // renders, so the first frame is already in the person's scheme.
    let started = backend.enter(|registry| {
        registry.refresh_host_traits()?;
        registry.sync()
    });
    let mut failure = started.err();
    if failure.is_none() {
        perf::mark(StartupPhase::FirstFrame);
        if let Some(url) = launch_url {
            post(Work::Event(WindowId::PRIMARY, Event::DeepLink { url }));
        }
        window::activate(main);
        backend.drain();
        watch_startup(main);
        backend.run_loop();
    }
    if let Some(error) = backend.take_error() {
        failure.get_or_insert(error);
    }
    drop(backend);
    // Every window is gone: state is saved whether the loop ended cleanly or
    // not, and also where a component panics in answer, which is the failure
    // of the run only if it had none.
    let panicked = matches!(failure, Some(Error::ComponentPanicked { .. }));
    let told = rustnative_core::panic::guarded("the end of the run", panicked, || {
        application.lifecycle(Lifecycle::Terminating)
    });
    match told {
        Ok(saved) => best_effort(saved, "flushing state at exit", "the last changes are lost"),
        Err(again) => {
            failure.get_or_insert(Error::ComponentPanicked { message: again.message });
        }
    }
    failure.map_or(Ok(()), Err)
}

/// Marks the startup model's "first content" once the windows have drawn, and
/// "interactive" when nothing is left to do after it. A scripted startup
/// (`perf::ends_when_interactive`) then ends the run.
fn watch_startup(main: MainThreadMarker) {
    use rustnative_apple::run_loop::when_idle;
    if perf::reached(StartupPhase::FirstContent) {
        return;
    }
    when_idle(main, move || {
        perf::mark(StartupPhase::FirstContent);
        when_idle(main, || {
            if perf::mark(StartupPhase::Interactive)
                && perf::ends_when_interactive()
                && let Some(backend) = current::<AppKit>()
            {
                backend.quit();
            }
        });
    });
}
