//! `run` for the GTK toolkit: initializes GTK, brings up every window the
//! application wants open, and runs the main loop until the application
//! ends.

use gtk::prelude::*;
use rustnative_core::Application;

use super::backend::Backend;
use crate::Error;
use crate::desktop::Session;
use crate::desktop::single_instance::{Instance, Launch, launch, launch_token};
use crate::toolkit::RunOptions;

/// Initializes GTK on this thread, answering a missing display server as
/// [`Error::NoDisplay`].
pub(crate) fn init() -> Result<(), Error> {
    gtk::init().map_err(|error| Error::NoDisplay { detail: error.to_string() })?;
    // GTK calls itself initialized after an attempt that found no display,
    // too, and then dies at the first widget: a later attempt opens one here.
    if gtk::gdk::Display::default().is_none() && gtk::gdk::Display::open(None).is_none() {
        return Err(Error::NoDisplay { detail: "no display server answers".to_owned() });
    }
    Ok(())
}

/// Refuses to start an application while another runs on this thread (from
/// one of its callbacks, or beside an embedded one): there is one running
/// backend per GTK thread, and a second would silence the first.
pub(crate) fn refuse_nested() -> Result<(), Error> {
    if super::backend::current().is_none() {
        return Ok(());
    }
    Err(Error::Toolkit {
        operation: "starting the application",
        detail: "another application is already running on this thread".to_owned(),
        context: crate::NativeContext::none(),
    })
}

/// What the person knows the application as: its window's title, or its id
/// when that has none.
pub(super) fn known_as<'a>(application: &'a Application, app_id: &'a str) -> &'a str {
    let title = application.window().title().trim();
    if title.is_empty() { app_id } else { title }
}

/// Says on the screen that the application `name` runs and does not answer,
/// and returns once that is closed. A launch from the desktop has no terminal to read an
/// error in, so without this nothing at all would be seen to happen.
fn tell_the_person(name: &str) {
    let dialog = gtk::AlertDialog::builder()
        .modal(false)
        .message(format!("{name} is already running, but it does not answer."))
        .detail("Close it, or end its process, and then start it again.")
        .build();
    // How it was closed makes no difference.
    let closed = dialog.choose_future(gtk::Window::NONE);
    drop(gtk::glib::MainContext::default().block_on(closed));
}

/// What [`prepare`] has ready for a run, and holds until its end.
pub(crate) struct Ready {
    _instance: Option<Instance>,
}

/// Everything a start can be refused for, before `application` is asked or
/// told anything: a refused one is handed back as it was. `None` if this
/// launch is done, as the instance that runs has its link.
pub(crate) fn prepare(
    application: &Application,
    options: &RunOptions,
) -> Result<Option<Ready>, Error> {
    init()?;
    refuse_nested()?;
    // The id names the application to the desktop: its Wayland app id and
    // X11 class (which match it to its desktop entry), and its one instance.
    let mut instance = None;
    if let Some(app_id) = options.app_id.as_deref() {
        gtk::glib::set_prgname(Some(app_id));
        let activated = |activation: crate::desktop::single_instance::Activation| {
            if let Some(window) = super::registry::gtk_window(rustnative_core::WindowId::PRIMARY) {
                if let Some(token) = &activation.token {
                    window.set_startup_id(token);
                }
                window.present();
            }
            if let Some(url) = activation.url {
                super::backend::post(super::backend::Work::Event(
                    rustnative_core::WindowId::PRIMARY,
                    rustnative_core::Event::DeepLink { url },
                ));
            }
        };
        let url = options.launch_url.as_deref();
        match launch(app_id, url, launch_token().as_deref(), activated) {
            Ok(Launch::Run(of_this_process)) => instance = of_this_process,
            // Another instance runs: it got this launch's link (or just
            // comes forward) and this one ends.
            Ok(Launch::HandedOver) => return Ok(None),
            Err(error) => {
                tell_the_person(known_as(application, app_id));
                return Err(error);
            }
        }
    }
    Ok(Some(Ready { _instance: instance }))
}

pub(crate) fn run_application(
    application: &mut Application,
    _ready: Ready,
    options: &RunOptions,
    _session: &Session,
) -> Result<(), Error> {
    rustnative_core::dev::capture_panics();
    rustnative_core::perf::mark(rustnative_core::perf::StartupPhase::RuntimeReady);

    // `RUSTNATIVE_INSPECT=1` attaches the inspector (`PLAN.md` Milestone
    // 44); requests are answered when the primary window's loop is woken.
    let _ = application.enable_inspection_from_env();

    // SAFETY: `application` is borrowed for this whole function, and the
    // backend is dropped, and so detached, before the borrow is used again
    // or ends: below, or as a panic of the application's unwinds.
    let backend = unsafe { Backend::attach(application, false) };
    // Held until the final flush below is done (L6-F30): a signal asks the
    // loop to end, and the system waits for the lock before it sleeps or
    // shuts down.
    let signals = super::session_end::ExitSignals::watch();
    let inhibitor = backend.enter(|registry| registry.lifecycle_watchers().inhibitor());
    // Host traits are in the environment before the first window renders,
    // so the first frame is already in the person's scheme, scale, and
    // direction.
    let started = backend.enter(|registry| {
        registry.app_id.clone_from(&options.app_id);
        registry.refresh_host_traits()?;
        registry.sync()
    });
    let mut failure = started.err();
    if failure.is_none() {
        rustnative_core::perf::mark(rustnative_core::perf::StartupPhase::FirstFrame);
        if let Some(url) = options.launch_url.clone() {
            // As an instance that runs hears the link of a later launch: what
            // it changes is shown, and saved.
            super::backend::post(super::backend::Work::Event(
                rustnative_core::WindowId::PRIMARY,
                rustnative_core::Event::DeepLink { url },
            ));
        }
        backend.drain();
        backend.run_loop();
    }
    if let Some(error) = backend.take_error() {
        failure.get_or_insert(error);
    }
    drop(backend);
    // Every window is gone: the application is terminating. State is
    // flushed whether the loop ended cleanly or not, and also where a
    // component panics in answer, which is the failure of the run only if
    // it had none.
    let panicked = matches!(failure, Some(Error::ComponentPanicked { .. }));
    let told = rustnative_core::panic::guarded("the end of the run", panicked, || {
        application.lifecycle(rustnative_core::Lifecycle::Terminating)
    });
    match told {
        Ok(saved) => {
            super::best_effort(saved, "flushing state at exit", "the last changes are lost");
        }
        Err(again) => {
            failure.get_or_insert(Error::ComponentPanicked { message: again.message });
        }
    }
    drop(inhibitor);
    drop(signals);
    failure.map_or(Ok(()), Err)
}

/// Marks the startup model's "first content" when `window` (the primary
/// window) first paints, and "interactive" at the first idle after it —
/// nothing left to do, so the next input is answered at once. A scripted
/// startup (`perf::ends_when_interactive`) then ends the run.
pub(crate) fn watch_startup(window: &gtk::Window) {
    use rustnative_core::perf::{self, StartupPhase};
    if perf::reached(StartupPhase::FirstContent) {
        return;
    }
    window.connect_map(crate::gtk::callbacks::callback!(
        "window map",
        None,
        || (),
        move |window| {
            let Some(clock) = window.frame_clock() else { return };
            clock.connect_after_paint(crate::gtk::callbacks::callback!(
                "after-paint",
                None,
                || (),
                move |_| {
                    if !perf::mark(StartupPhase::FirstContent) {
                        return;
                    }
                    // The lowest priority: runs once nothing else is waiting.
                    gtk::glib::idle_add_local_full(
                        gtk::glib::Priority::LOW,
                        crate::gtk::callbacks::callback!(
                            "startup idle",
                            None,
                            || gtk::glib::ControlFlow::Break,
                            move || {
                                if perf::mark(StartupPhase::Interactive)
                                    && perf::ends_when_interactive()
                                    && let Some(backend) = super::backend::current()
                                {
                                    backend.quit();
                                }
                                gtk::glib::ControlFlow::Break
                            }
                        ),
                    );
                }
            ));
        }
    ));
}
