//! The `Platform::run` entry point for the native Win32 backend: registers
//! window classes, brings up every window the `Application` currently wants
//! open, and runs the message loop until the process quits.

use rustnative_core::Application;

use super::message_loop::{register_window_classes, run_message_loop};
use super::runtime::OwnedRegistry;
use super::util::module_instance;
use super::win32::best_effort;
use crate::Error;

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
    initialized: bool,
}

impl OleApartment {
    pub(crate) fn enter() -> Self {
        // SAFETY: a null reserved pointer is the documented argument; the
        // call is made on the UI thread before any window exists.
        let initialized = unsafe { windows::Win32::System::Ole::OleInitialize(None) }.is_ok();
        best_effort(initialized, "OleInitialize", "windows on this thread do not accept drops");
        Self { initialized }
    }
}

impl Drop for OleApartment {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: pairs the successful `OleInitialize` in `enter`, on the
            // same thread (this type is `!Send` through its use sites: it is
            // created and dropped within one function or one harness).
            unsafe { windows::Win32::System::Ole::OleUninitialize() };
        }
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

pub(crate) fn run_application(
    application: &mut Application,
    app_id: Option<&str>,
    launch_url: Option<String>,
) -> Result<(), Error> {
    // A single-instance application hands its launch URL to the running
    // instance, if there is one, instead of starting a second copy.
    let _instance = match app_id.map(super::single_instance::claim) {
        Some(super::single_instance::Claim::AlreadyRunning) => {
            let handed_over = super::single_instance::forward(
                app_id.unwrap_or_default(),
                launch_url.as_deref().unwrap_or_default(),
            );
            super::win32::best_effort(handed_over, "forward(deep link)", "the link is dropped");
            return Ok(());
        }
        Some(super::single_instance::Claim::First(instance)) => Some(instance),
        None => None,
    };
    process_start();
    rustnative_core::log::set_error_log(crate::crash::log);
    rustnative_core::dev::capture_panics();
    let instance = module_instance();
    register_window_classes(instance)?;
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

    // The panic policy is read first, before the registry takes the borrow.
    let contains = super::message_loop::start_contains(application);
    // SAFETY: `application` is borrowed for the whole of this function, and
    // `registry` — along with every `Runtime` it creates, each of which
    // captures a copy of the same borrow — is dropped before it is used
    // again (the `Lifecycle::Terminating` below), on every path out,
    // including a failed start: point 1 of `native::context`'s module
    // documentation. Dropping it destroys whatever windows are still open.
    let registry = unsafe { OwnedRegistry::new(application, std::ptr::null_mut()) };
    // Through the one entry, under the panic guard: a window's creation
    // sends it messages, and those are postponed rather than run under this
    // borrow. Refused when `run` was called from inside one of this
    // backend's callbacks. On failure `registry` is dropped, which tears
    // down what was created.
    super::message_loop::start(contains, &registry)?;
    // The first window exists, its tree realized.
    rustnative_core::perf::mark(rustnative_core::perf::StartupPhase::FirstFrame);
    if let Some(url) = launch_url {
        super::single_instance::deliver_later(url);
    }
    // Stopped (and its thread joined) once the loop has ended, before the
    // registry is dropped.
    let memory = super::memory_watch::MemoryWatcher::start();

    let looped = run_message_loop();
    drop(memory);
    super::teardown::restore(&super::teardown::policy());

    let mut failure = looped.err();
    // The loop has ended: work queued after it is not delivered, so the
    // errors collected are all there are (re-review 2, finding 3).
    super::context::discard_postponed();
    registry.with(|registry| {
        let recorded = registry
            .error
            .take()
            .into_iter()
            .chain(registry.runtimes.values_mut().filter_map(|runtime| runtime.error.take()));
        for error in recorded {
            failure.get_or_insert(error);
        }
    });
    // Destroys any window still open and drops what was postponed for it.
    drop(registry);
    // Every window is gone: the application is terminating. State is
    // flushed (and components told) whether the loop ended cleanly or not,
    // so a failure elsewhere does not also lose what the person was doing.
    let flushed = application.lifecycle(rustnative_core::Lifecycle::Terminating);
    super::win32::best_effort(flushed.is_ok(), "flush_state(exit)", "unsaved state is lost");
    failure.map_or(Ok(()), Err)
}
