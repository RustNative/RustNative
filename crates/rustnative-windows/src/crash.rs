//! Crash capture on Windows (`PLAN.md` Milestone 51). The report — the
//! message, the backtrace (symbolicated in process when the PDB is beside
//! the executable), the versions, and the UI tree as it stood — is
//! `rustnative_core::crash`'s, shared with every backend, in
//! `%LOCALAPPDATA%\<app id>\crashes\`. What Windows adds: a minidump beside
//! each report, and a report for an unhandled structured exception as well
//! as a panic. `rustnative crash list` and `rustnative crash show <id>` read
//! them.
//!
//! The dump holds each thread's registers and stack, and the list of
//! modules: enough for a native backtrace of every thread. The program's
//! globals and heap, where its data is, are left out (L6-F20, as L3-F5 for
//! the report itself); a value on a stack is still in it, so a dump is for
//! the person to send, not for the application to upload unasked.
//!
//! An unhandled exception is reported from inside the process that failed,
//! which may be unable to finish: the failure may have come while a lock the
//! report needs was held (the heap's, for one). A thread started beforehand
//! ends the process after `REPORT_TIME` if it has not, so such a crash
//! costs its report and not a window that never closes. That thread turns
//! the reporting of exceptions on itself, once it watches: until then, and
//! where no thread can be had, Windows ends the process as it ends any
//! other, without a report of ours.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Once, OnceLock};
use std::thread::Thread;
use std::time::{Duration, Instant};

pub use rustnative_core::crash::{
    CrashReport, directory, directory_in, installed, record_tree, reports,
};
use windows_sys::Win32::Foundation::{GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL};
use windows_sys::Win32::System::Diagnostics::Debug::{
    EXCEPTION_POINTERS, MINIDUMP_EXCEPTION_INFORMATION, MiniDumpNormal, MiniDumpWriteDump,
    OutputDebugStringW, SetUnhandledExceptionFilter,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId,
};

/// The error log of an application with windows, which usually has no
/// standard error: the debugger's output as well.
pub(crate) fn log(line: &str) {
    rustnative_core::log::standard_error(line);
    let line: Vec<u16> = line.encode_utf16().chain([u16::from(b'\n'), 0]).collect();
    // SAFETY: a nul-terminated string that outlives the call.
    unsafe { OutputDebugStringW(line.as_ptr()) };
}

/// How long reporting an unhandled exception may take.
const REPORT_TIME: Duration = Duration::from_secs(10);

/// Where reporting an unhandled exception stands.
static STAGE: AtomicU8 = AtomicU8::new(RUNNING);
const RUNNING: u8 = 0;
const REPORTING: u8 = 1;
const REPORTED: u8 = 2;

/// The thread that ends a process whose report does not finish. It is set
/// before [`on_exception`] can run, which wakes it.
static WATCHDOG: OnceLock<Thread> = OnceLock::new();

/// Done once [`start_watchdog`] was called.
static STARTED: Once = Once::new();

/// Whether [`WATCHDOG`] watches, and exceptions are reported.
static WATCHING: AtomicBool = AtomicBool::new(false);

/// How long [`install`] waits for that. It is no more than a moment, unless
/// no thread can start before `install` returns (it was called while a DLL
/// loads).
const START_TIME: Duration = Duration::from_secs(1);

/// Starts [`watch`], and returns once it watches, or after [`START_TIME`].
fn start_watchdog() {
    let installer = std::thread::current();
    let started =
        std::thread::Builder::new().name("crash watchdog".into()).spawn(move || watch(&installer));
    if let Err(error) = started {
        rustnative_core::log::error(&format!(
            "rustnative: only panics are reported, no other crash: no thread to watch over \
             a report: {error}"
        ));
        return;
    }
    let deadline = Instant::now() + START_TIME;
    while !WATCHING.load(Ordering::Acquire) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::park_timeout(left);
    }
}

/// Turns the reporting of exceptions on, and watches over it. A thread that
/// starts allocates: one that a crash finds starting, with the heap locked,
/// waits for that lock as the report would, and nothing would end the
/// process. So no crash is reported before, and nothing is allocated after.
fn watch(installer: &Thread) {
    #[cfg(test)]
    tests::hold_back();
    // What the clock sets up when it is first used is set up now.
    std::hint::black_box(Instant::now());
    WATCHDOG.get_or_init(std::thread::current);
    report_exceptions();
    WATCHING.store(true, Ordering::Release);
    installer.unpark();
    while STAGE.load(Ordering::Acquire) == RUNNING {
        std::thread::park();
    }
    let deadline = Instant::now() + REPORT_TIME;
    while STAGE.load(Ordering::Acquire) == REPORTING {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            std::process::abort();
        }
        std::thread::park_timeout(left);
    }
}

/// Moves reporting to `stage`, allocating nothing.
fn stage(stage: u8) {
    STAGE.store(stage, Ordering::Release);
    if let Some(watchdog) = WATCHDOG.get() {
        watchdog.unpark();
    }
}

/// Turns crash capture on for application `id` at `version`: the portable
/// panic report, a minidump beside each report of a panic that ends the
/// application, and unhandled exceptions reported. Nothing but a line in the
/// error log, when there is no crash directory for `id` ([`directory`]) or
/// it cannot be used.
///
/// Exceptions are reported when this returns, unless the thread that watches
/// over the report took more than a second to start: then from when it has.
/// Called while a DLL loads, that is after the DLL has loaded.
pub fn install(id: &str, version: &str) {
    rustnative_core::log::set_error_log(log);
    if let Err(error) = rustnative_core::crash::install(id, version) {
        rustnative_core::log::error(&format!("rustnative: crash capture is off: {error}"));
        return;
    }
    rustnative_core::crash::set_dump_writer(|path| write_dump(path, None));
    STARTED.call_once(start_watchdog);
    if WATCHING.load(Ordering::Acquire) {
        // Again, if something else took its place since.
        report_exceptions();
    }
}

/// Makes [`on_exception`] what Windows calls for an unhandled exception.
fn report_exceptions() {
    // SAFETY: the filter is a plain `extern "system"` function that lives
    // for the whole process.
    unsafe {
        SetUnhandledExceptionFilter(Some(on_exception));
    }
}

unsafe extern "system" fn on_exception(pointers: *const EXCEPTION_POINTERS) -> i32 {
    stage(REPORTING);
    // SAFETY: Windows passes a valid EXCEPTION_POINTERS to the filter.
    let code = unsafe {
        pointers
            .as_ref()
            .and_then(|pointers| pointers.ExceptionRecord.as_ref())
            .map_or(0, |record| record.ExceptionCode)
    };
    let _ = rustnative_core::crash::write_report(
        &format!("unhandled exception 0x{code:08X}"),
        Some(|path: &std::path::Path| write_dump(path, Some(pointers))),
    );
    stage(REPORTED);
    0 // EXCEPTION_CONTINUE_SEARCH: let Windows end the process as usual.
}

fn write_dump(path: &std::path::Path, pointers: Option<*const EXCEPTION_POINTERS>) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is a NUL-terminated path alive for the call.
    let file: HANDLE = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE,
            0,
            std::ptr::null(),
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if file == INVALID_HANDLE_VALUE {
        return false;
    }
    let information = pointers.map(|pointers| MINIDUMP_EXCEPTION_INFORMATION {
        // SAFETY: plain thread id query.
        ThreadId: unsafe { GetCurrentThreadId() },
        ExceptionPointers: pointers.cast_mut(),
        ClientPointers: 0,
    });
    // SAFETY: the process and file handles are valid; the exception
    // information, when present, points at a live structure for the call.
    let written = unsafe {
        MiniDumpWriteDump(
            GetCurrentProcess(),
            GetCurrentProcessId(),
            file,
            MiniDumpNormal,
            information.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
            std::ptr::null(),
            std::ptr::null(),
        )
    } != 0;
    // SAFETY: closing the handle this function opened.
    unsafe {
        windows_sys::Win32::Foundation::CloseHandle(file);
    }
    written
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use windows_sys::Win32::Foundation::STATUS_ACCESS_VIOLATION;
    use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapLock};

    use super::*;

    const APP_ID: &str = "dev.rustnative.unwatched";
    const CHILD: &str = "RUSTNATIVE_CRASH_CHILD";

    static HELD_BACK: AtomicBool = AtomicBool::new(false);

    /// Keeps the watchdog from watching, as a machine with too much to do may.
    pub(super) fn hold_back() {
        while HELD_BACK.load(Ordering::Acquire) {
            std::thread::park();
        }
    }

    #[test]
    fn child_crashes_before_anybody_watches() {
        static LOCKED: AtomicBool = AtomicBool::new(false);
        if std::env::var_os(CHILD).is_none() {
            return;
        }
        HELD_BACK.store(true, Ordering::Release);
        install(APP_ID, "1.0.0");
        std::thread::spawn(|| {
            // SAFETY: the process's own heap; locked for good, on purpose.
            if unsafe { HeapLock(GetProcessHeap()) } != 0 {
                LOCKED.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_secs(60));
            }
            // Ends well, which fails the test.
            std::process::exit(0);
        });
        while !LOCKED.load(Ordering::Acquire) {
            std::hint::spin_loop();
        }
        // SAFETY: none; this deliberately reads address zero to raise an
        // access violation, the crash this test is about.
        let value = unsafe { std::ptr::read_volatile(std::ptr::null::<u8>()) };
        std::hint::black_box(value);
    }

    // It was reported all the same: the report waited for the heap without
    // end, and so did the thread that was to end the process.
    #[test]
    fn a_crash_before_anybody_watches_is_windows_to_end() {
        let appdata =
            std::env::temp_dir().join(format!("rustnative-unwatched-{}", std::process::id()));
        std::fs::create_dir_all(&appdata).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash::tests::child_crashes_before_anybody_watches"])
            .args(["--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .env("LOCALAPPDATA", &appdata)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // One that has not ended after two minutes never will.
        let started = Instant::now();
        let ended = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if started.elapsed() > Duration::from_secs(120) {
                child.kill().unwrap();
                child.wait().unwrap();
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let reports = reports(&directory_in(&appdata, APP_ID).unwrap());
        std::fs::remove_dir_all(&appdata).unwrap();
        let code = ended.expect("the child crashed and did not end").code();
        assert_eq!(code, Some(STATUS_ACCESS_VIOLATION), "ended by Windows");
        assert!(reports.is_empty(), "{reports:#?}");
    }
}
