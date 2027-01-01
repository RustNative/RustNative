//! The `Platform::run` entry point for the native Win32 backend: registers
//! window classes, brings up every window the `Application` currently wants
//! open, and runs the message loop until the process quits.

use rustnative_core::Application;

use super::message_loop::{register_window_classes, run_message_loop};
use super::runtime::Run;
use super::util::module_instance;
use super::win32::best_effort;
use crate::Error;
use crate::ffi::Apartment;

/// OLE initialized on the UI thread for as long as this value lives.
///
/// Drag-and-drop registration (`RegisterDragDrop`) requires the calling
/// thread to have entered a single-threaded apartment through
/// `OleInitialize` — plain `CoInitializeEx` is not enough. It also makes the
/// COM objects the accessibility bridge creates on this thread available,
/// which previously degraded to a no-op outside of the dialog threads.
///
/// Initialization failing (most likely because the application already
/// entered a multithreaded apartment on this thread) is not fatal: windows
/// still work, they just do not accept drops.
pub(crate) struct OleApartment {
    _entered: Option<Apartment>,
}

impl OleApartment {
    pub(crate) fn enter() -> Self {
        super::uia::run_begins();
        let entered = Apartment::ole().ok();
        best_effort(
            entered.is_some(),
            "OleInitialize",
            "windows on this thread do not accept drops",
        );
        Self { _entered: entered }
    }
}

/// Tells the startup model when this process was created (`GetProcessTimes`),
/// so its phases are measured from the process's start rather than from
/// `run`.
fn process_start() {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = || FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user, mut now) =
        (zero(), zero(), zero(), zero(), zero());
    // SAFETY: the current process's pseudo-handle; five writable
    // `FILETIME`s.
    let read = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &raw mut created,
            &raw mut exited,
            &raw mut kernel,
            &raw mut user,
        )
    } != 0;
    // SAFETY: a writable `FILETIME`.
    unsafe { GetSystemTimePreciseAsFileTime(&raw mut now) };
    let ticks =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    if read {
        // `FILETIME`s count 100-nanosecond intervals.
        let before = ticks(now).saturating_sub(ticks(created)).saturating_mul(100);
        rustnative_core::perf::set_process_start(std::time::Duration::from_nanos(before));
    }
}

/// What [`prepare`] has ready for a run, and holds until its end.
pub(crate) struct Ready {
    _instance: Option<super::single_instance::Instance>,
}

/// Everything a start can be refused for, before `application` is changed or
/// told anything: a refused one is handed back as it was. `None` if this
/// launch is done, as the instance that runs has its `launch_url`.
pub(crate) fn prepare(
    application: &Application,
    app_id: Option<&str>,
    launch_url: Option<&str>,
) -> Result<Option<Ready>, Error> {
    // From inside one of this backend's own callbacks, which hold the state
    // a run needs.
    if super::context::busy() {
        return Err(Error::Reentered);
    }
    // A single-instance application hands its launch URL to the running
    // instance, if there is one, instead of starting a second copy.
    let instance = match app_id {
        Some(app_id) => {
            let url = launch_url.unwrap_or_default();
            match super::single_instance::launch(app_id, url) {
                Ok(super::single_instance::Launch::Instance(instance)) => Some(instance),
                Ok(super::single_instance::Launch::HandedOver) => return Ok(None),
                Err(error) => {
                    let limit = super::single_instance::UNATTENDED;
                    let name = super::single_instance::known_as(application, app_id);
                    super::single_instance::tell_the_person(name, &error, limit);
                    return Err(error);
                }
            }
        }
        None => None,
    };
    process_start();
    rustnative_core::log::set_error_log(crate::crash::log);
    rustnative_core::dev::capture_panics();
    register_window_classes(module_instance())?;
    Ok(Some(Ready { _instance: instance }))
}

pub(crate) fn run_application(
    application: &mut Application,
    _ready: Ready,
    launch_url: Option<String>,
) -> Result<(), Error> {
    rustnative_core::perf::mark(rustnative_core::perf::StartupPhase::RuntimeReady);
    // Declared before the registry so it is dropped after it: OLE must stay
    // initialized until every window has revoked its drop target.
    let _ole = OleApartment::enter();

    // Host traits are in the environment before the first window renders,
    // so the first frame is already in the person's scheme, scale, and
    // direction.
    super::host_traits::apply(application, &super::host_traits::read());
    // `RUSTNATIVE_INSPECT=1` attaches the inspector (`PLAN.md` Milestone
    // 44); requests are answered when the primary window's loop is woken.
    let _ = application.enable_inspection_from_env();

    let run = Run::start(application, std::ptr::null_mut())?;
    // The first window exists, its tree realized.
    rustnative_core::perf::mark(rustnative_core::perf::StartupPhase::FirstFrame);
    if let Some(url) = launch_url {
        super::single_instance::deliver_later(url);
    }
    // Stopped (and its thread joined) once the loop has ended, before the
    // run is.
    let memory = super::memory_watch::MemoryWatcher::start();

    let looped = run_message_loop();
    drop(memory);
    super::teardown::restore(&super::teardown::policy());

    let mut failure = looped.err();
    // The loop has ended: work queued after it is not delivered, so the
    // errors collected are all there are (re-review 2, finding 3).
    super::context::discard_postponed();
    run.registry.with(|registry| {
        let recorded = registry
            .error
            .take()
            .into_iter()
            .chain(registry.runtimes.values_mut().filter_map(|runtime| runtime.error.take()));
        for error in recorded {
            failure.get_or_insert(error);
        }
    });
    // Destroys any window still open, drops what was postponed for it, and
    // tells the application.
    let panicked = matches!(failure, Some(Error::ComponentPanicked { .. }));
    match run.end(panicked) {
        Ok(saved) => best_effort(saved.is_ok(), "flush_state(exit)", "unsaved state is lost"),
        Err(again) => {
            failure.get_or_insert(super::message_loop::failure(again));
        }
    }
    failure.map_or(Ok(()), Err)
}
