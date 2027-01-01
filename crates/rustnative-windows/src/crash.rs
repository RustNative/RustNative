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
//! A dump is written from a snapshot of the process, not from the process
//! itself: for that, Windows stops every other thread first and loads
//! libraries then, and waits without end when one of those threads holds the
//! loader's lock or the heap's. The report is on disk before the dump is
//! begun. A panic's dump is written on a thread of its own, and the thread
//! that reports the panic waits for it, [`DUMP_TIME`] at most: then it goes on,
//! with a report and no dump.
//!
//! An unhandled exception is reported from inside the process that failed,
//! which may be unable to finish: the failure may have come while a lock the
//! report needs was held (the heap's, for one). A thread started beforehand
//! ends the process after `REPORT_TIME` if it has not, so such a crash
//! costs its report, or the dump alone, and not a window that never closes.
//! When the report is done but for the dump it ends the process itself, with
//! the exception's code. Before, it aborts, so that Windows may write its own
//! report, which may be the only trace: the end is in Windows' hands then, and
//! may come later. A second thread that fails meanwhile writes its report,
//! without a dump, and waits for the first to end the process.
//! Nothing here stops that thread, and it writes no dump itself, so the limit
//! holds while a panic's dump is being written, or is stuck. It also turns
//! the reporting of exceptions on, once it watches: until then, and
//! where no thread can be had, Windows ends the process as it ends any
//! other, without a report of ours.
//!
//! A thread that used its stack up has a few pages left, and how many of them
//! Windows needs before it calls anything here depends on the processor, whose
//! registers it saves there. So that thread only passes its failure on and
//! waits. Another one, started beforehand too, writes the report and the
//! dump, on a stack of its own. If there is no report after
//! `HAND_OVER_TIME`, the thread that failed tries itself: it may hold the lock
//! the other one waits for. This is for the first crash alone: a second one
//! that used its stack up has no report.

use std::cell::Cell;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, Ordering};
use std::sync::{Once, OnceLock, mpsc};
use std::thread::Thread;
use std::time::{Duration, Instant};

pub use rustnative_core::crash::{
    CrashReport, directory, directory_in, installed, record_tree, reports,
};
use windows_sys::Win32::Foundation::{
    GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, S_FALSE, STATUS_STACK_BUFFER_OVERRUN,
    STATUS_STACK_OVERFLOW,
};
use windows_sys::Win32::Storage::FileSystem::{CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL};
use windows_sys::Win32::System::Diagnostics::Debug::{
    EXCEPTION_POINTERS, IsProcessSnapshotCallback, MINIDUMP_CALLBACK_INFORMATION,
    MINIDUMP_CALLBACK_INPUT, MINIDUMP_CALLBACK_OUTPUT, MINIDUMP_EXCEPTION_INFORMATION,
    MiniDumpNormal, MiniDumpWriteDump, OutputDebugStringW, SetUnhandledExceptionFilter,
};
use windows_sys::Win32::System::Diagnostics::ProcessSnapshotting::{
    HPSS, PSS_CAPTURE_THREAD_CONTEXT, PSS_CAPTURE_THREADS, PSS_CAPTURE_VA_CLONE,
    PssCaptureSnapshot, PssFreeSnapshot,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, TerminateProcess,
};

use crate::native::context::current_thread;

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

/// How long a thread whose stack is used up waits for another one to have
/// written its report, before it tries itself.
const HAND_OVER_TIME: Duration = Duration::from_secs(5);

/// How long a thread that panicked waits for its dump.
const DUMP_TIME: Duration = Duration::from_secs(10);

/// Where reporting an unhandled exception stands.
static STAGE: AtomicU8 = AtomicU8::new(RUNNING);
const RUNNING: u8 = 0;
const REPORTING: u8 = 1;
/// The report is on disk, and the dump still to come.
const WRITTEN: u8 = 2;
const REPORTED: u8 = 3;
/// The thread whose stack is used up reports itself after all.
const TAKEN_BACK: u8 = 4;

/// Whether an exception is being reported. The stage and the code are the
/// first one's alone.
static REPORTS: AtomicBool = AtomicBool::new(false);

/// What the process ends with when its dump is not finished in time: the
/// exception's code, or what an abort ends with for one without.
static CODE: AtomicU32 = AtomicU32::new(STATUS_STACK_BUFFER_OVERRUN.cast_unsigned());

/// The thread that ends a process whose report does not finish. It is set
/// before [`on_exception`] can run, which wakes it.
static WATCHDOG: OnceLock<Thread> = OnceLock::new();

/// The thread that reports for one whose stack is used up. It is set before
/// [`on_exception`] can run, which wakes it.
static REPORTER: OnceLock<Thread> = OnceLock::new();

/// What a thread whose stack is used up passes on to it: the exception, and
/// before that the thread's id.
static OVERFLOW: AtomicPtr<EXCEPTION_POINTERS> = AtomicPtr::new(std::ptr::null_mut());
static OVERFLOWED: AtomicU32 = AtomicU32::new(0);

/// The stack of [`REPORTER`]. In a debug build a report and its dump use 18 KiB
/// of it, and a crash of its own, with a backtrace, twice that. Only what is
/// used of it costs memory.
const REPORTER_STACK: usize = 256 * 1024;

/// Done once [`start_watchdog`] was called.
static STARTED: Once = Once::new();

/// Whether [`WATCHDOG`] watches, and exceptions are reported.
static WATCHING: AtomicBool = AtomicBool::new(false);

/// How long [`install`] waits for that. It is no more than a moment, unless
/// no thread can start before `install` returns (it was called while a DLL
/// loads).
const START_TIME: Duration = Duration::from_secs(1);

/// Starts [`report_overflow`] and [`watch`], and returns once the second
/// watches, or after [`START_TIME`].
fn start_watchdog() {
    let installer = std::thread::current();
    let reporter = std::thread::Builder::new()
        .name("crash reporter".into())
        .stack_size(REPORTER_STACK)
        .spawn(report_overflow);
    let started = reporter.and_then(|reporter| {
        REPORTER.get_or_init(|| reporter.thread().clone());
        std::thread::Builder::new().name("crash watchdog".into()).spawn(move || watch(&installer))
    });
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
    loop {
        let stage = STAGE.load(Ordering::Acquire);
        if stage == REPORTED {
            return;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if !left.is_zero() {
            std::thread::park_timeout(left);
        } else if stage == WRITTEN {
            // SAFETY: this process's own handle. The call ends the process,
            // whatever its other threads are at.
            unsafe { TerminateProcess(GetCurrentProcess(), CODE.load(Ordering::Acquire)) };
        } else {
            std::process::abort();
        }
    }
}

/// Moves reporting on from `from` to `to`, allocating nothing: not if another
/// thread has moved it since.
fn advance(from: u8, to: u8) -> bool {
    let moved = STAGE.compare_exchange(from, to, Ordering::AcqRel, Ordering::Acquire).is_ok();
    if let Some(watchdog) = WATCHDOG.get() {
        watchdog.unpark();
    }
    moved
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
    rustnative_core::crash::set_dump_writer(dump_panic);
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
    let deadline = Instant::now() + REPORT_TIME;
    // Not called again for what fails in here: Windows ends the process then.
    let first = !REPORTS.swap(true, Ordering::AcqRel);
    if first {
        advance(RUNNING, REPORTING);
    }
    // SAFETY: Windows passes a valid EXCEPTION_POINTERS to the filter.
    let code = unsafe {
        pointers
            .as_ref()
            .and_then(|pointers| pointers.ExceptionRecord.as_ref())
            .map_or(0, |record| record.ExceptionCode)
    };
    let overflow = code == STATUS_STACK_OVERFLOW;
    if !first {
        // One that failed again would end the process, and the first's report.
        if !overflow {
            write_report(code, None::<fn(&Path) -> bool>);
        }
        // Once this returns Windows ends the process, and with it the dump of
        // the thread that was first. That one ends the process, or the thread
        // that watches over it does, before this has waited its time; and it
        // may itself wait for the dump that this thread was writing.
        if !Turn::is_of(current_thread()) {
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        }
        return 0;
    }
    if code != 0 {
        CODE.store(code.cast_unsigned(), Ordering::Release);
    }
    let thread = current_thread();
    if overflow {
        OVERFLOWED.store(thread, Ordering::Relaxed);
        OVERFLOW.store(pointers.cast_mut(), Ordering::Release);
        if let Some(reporter) = REPORTER.get() {
            reporter.unpark();
        }
        // No longer than the thread that watches lets the process live.
        let started = Instant::now();
        while STAGE.load(Ordering::Acquire) != REPORTED {
            // The other one may wait for a lock that this one has: the heap's,
            // if the stack ended in it. This one can take it again, and there
            // is no report yet that a second failure would cost.
            if started.elapsed() >= HAND_OVER_TIME && advance(REPORTING, TAKEN_BACK) {
                report(code, Crash { thread, pointers }, deadline, TAKEN_BACK);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    } else {
        report(code, Crash { thread, pointers }, deadline, REPORTING);
    }
    0 // EXCEPTION_CONTINUE_SEARCH: let Windows end the process as usual.
}

/// Waits for a thread to use its stack up, and reports it. It is still there,
/// and so is what it points to: it waits in [`on_exception`].
fn report_overflow() {
    let pointers = loop {
        let pointers = OVERFLOW.load(Ordering::Acquire);
        if !pointers.is_null() {
            break pointers;
        }
        std::thread::park();
    };
    let crash = Crash { thread: OVERFLOWED.load(Ordering::Relaxed), pointers };
    report(STATUS_STACK_OVERFLOW, crash, Instant::now() + REPORT_TIME, REPORTING);
}

/// The thread that failed, which need not be the one that reports it, and how.
#[derive(Clone, Copy)]
struct Crash {
    thread: u32,
    pointers: *const EXCEPTION_POINTERS,
}

/// Writes the report of the first crash, and its dump, at stage `from`. Once
/// that was taken back, whoever had it only ends the report it is at, which is
/// one too many then. Not part of [`on_exception`], whose own stack is all
/// that a used-up one has to carry.
#[inline(never)]
fn report(code: i32, crash: Crash, deadline: Instant, from: u8) {
    let at = Cell::new(from);
    write_report(
        code,
        // Asked for once the report is on disk.
        Some(|path: &Path| {
            if !advance(from, WRITTEN) {
                return false;
            }
            at.set(WRITTEN);
            // A panic's dump may be under way, which ends with the process.
            Turn::wait(deadline, crash.thread).is_some_and(|_turn| write_dump(path, Some(crash)))
        }),
    );
    advance(at.get(), REPORTED);
}

fn write_report(code: i32, dump: Option<impl FnOnce(&Path) -> bool>) {
    let message = format!("unhandled exception 0x{code:08X}");
    let _ = if code == STATUS_STACK_OVERFLOW {
        rustnative_core::crash::write_report_without_stack(&message, dump)
    } else {
        rustnative_core::crash::write_report(&message, dump)
    };
}

/// The thread that writes a dump now, 0 for none.
static DUMPING: AtomicU32 = AtomicU32::new(0);

/// The right to write a dump, which one thread at a time has: Windows'
/// library for it takes no two callers.
struct Turn;

impl Turn {
    fn take() -> Option<Self> {
        let thread = current_thread();
        let free = DUMPING.compare_exchange(0, thread, Ordering::AcqRel, Ordering::Acquire);
        // Made only if it is free: one that is dropped here gives it back.
        if free.is_ok() { Some(Self) } else { None }
    }

    /// Waits for it until `deadline`, as the one before may be stuck or gone;
    /// not at all when `thread` has it, which failed and waits itself.
    fn wait(deadline: Instant, thread: u32) -> Option<Self> {
        loop {
            let turn = Self::take();
            if turn.is_some() || Self::is_of(thread) || Instant::now() >= deadline {
                return turn;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn is_of(thread: u32) -> bool {
        DUMPING.load(Ordering::Acquire) == thread
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        DUMPING.store(0, Ordering::Release);
    }
}

/// Writes a panic's dump on a thread of its own and waits for it, no longer
/// than [`DUMP_TIME`]: the application may live on after the panic. While
/// another dump is written there is none, and no wait; where a panic aborts,
/// this one's end would be that dump's end too, so there it waits.
fn dump_panic(path: &Path) -> bool {
    let deadline = Instant::now() + DUMP_TIME;
    let turn =
        if cfg!(panic = "abort") { Turn::wait(deadline, current_thread()) } else { Turn::take() };
    let Some(turn) = turn else { return false };
    let (done, written) = mpsc::sync_channel(1);
    let to = path.to_owned();
    let writer = std::thread::Builder::new().name("crash dump".into()).spawn(move || {
        let _turn = turn;
        DUMPING.store(current_thread(), Ordering::Release);
        if done.send(write_dump(&to, None)).is_err() {
            // Nobody waits for it any more, and the report does not name it.
            std::fs::remove_file(&to).unwrap_or_default();
        }
    });
    let left = deadline.saturating_duration_since(Instant::now());
    writer.is_ok() && written.recv_timeout(left).unwrap_or(false)
}

/// The registers a dump has of each thread.
#[cfg(target_arch = "x86_64")]
const REGISTERS: u32 = windows_sys::Win32::System::Diagnostics::Debug::CONTEXT_ALL_AMD64;
#[cfg(target_arch = "aarch64")]
const REGISTERS: u32 = windows_sys::Win32::System::Diagnostics::Debug::CONTEXT_ALL_ARM64;
#[cfg(target_arch = "x86")]
const REGISTERS: u32 = windows_sys::Win32::System::Diagnostics::Debug::CONTEXT_ALL_X86;

/// Tells [`MiniDumpWriteDump`] that the handle it has is a snapshot's.
unsafe extern "system" fn is_a_snapshot(
    _: *mut std::ffi::c_void,
    input: *const MINIDUMP_CALLBACK_INPUT,
    output: *mut MINIDUMP_CALLBACK_OUTPUT,
) -> i32 {
    // SAFETY: Windows passes both, valid for the call.
    unsafe {
        if (*input).CallbackType == IsProcessSnapshotCallback.cast_unsigned() {
            (*output).Anonymous.Status = S_FALSE;
        }
    }
    1
}

/// Writes a dump of this process at `path`, from a snapshot: none where
/// Windows gives no snapshot, as it may refuse one more process to a job.
fn write_dump(path: &Path, crash: Option<Crash>) -> bool {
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
    let information = crash.map(|crash| MINIDUMP_EXCEPTION_INFORMATION {
        ThreadId: crash.thread,
        ExceptionPointers: crash.pointers.cast_mut(),
        ClientPointers: 0,
    });
    let callback = MINIDUMP_CALLBACK_INFORMATION {
        CallbackRoutine: Some(is_a_snapshot),
        CallbackParam: std::ptr::null_mut(),
    };
    let mut snapshot: HPSS = std::ptr::null_mut();
    #[cfg(test)]
    tests::dump_begins();
    // SAFETY: the process's own handle and the file's are valid, and the
    // snapshot is freed after its one use; the exception information, when
    // present, points at a live structure for the call, as the callback's
    // does.
    unsafe {
        let refused = PssCaptureSnapshot(
            GetCurrentProcess(),
            PSS_CAPTURE_VA_CLONE | PSS_CAPTURE_THREADS | PSS_CAPTURE_THREAD_CONTEXT,
            REGISTERS,
            &raw mut snapshot,
        );
        let written = refused == 0
            && MiniDumpWriteDump(
                snapshot,
                GetCurrentProcessId(),
                file,
                MiniDumpNormal,
                information.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
                std::ptr::null(),
                &raw const callback,
            ) != 0;
        if refused == 0 {
            PssFreeSnapshot(GetCurrentProcess(), snapshot);
        }
        windows_sys::Win32::Foundation::CloseHandle(file);
        written
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Command, ExitStatus, Stdio};

    use rustnative_core::Node;
    use rustnative_core::crash::record_view;
    use windows_sys::Win32::Foundation::STATUS_ACCESS_VIOLATION;
    use windows_sys::Win32::System::Diagnostics::Debug::{SEM_NOGPFAULTERRORBOX, SetErrorMode};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
        JOBOBJECT_BASIC_LIMIT_INFORMATION, JobObjectBasicLimitInformation, SetInformationJobObject,
    };
    use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapLock, HeapUnlock};
    use windows_sys::Win32::System::Threading::{
        CreateThread, INFINITE, SetThreadStackGuarantee, WaitForSingleObject,
    };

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

    /// What becomes of a dump that is about to be taken.
    static AT_DUMP: AtomicU8 = AtomicU8::new(0);
    const HEAP: u8 = 1;
    const LOADER: u8 = 2;
    const STUCK: u8 = 3;
    /// Another thread fails while the dump is written, or the dump does.
    const BESIDE: u8 = 4;
    const FAILS: u8 = 5;
    /// Another thread is to take the lock, and has it.
    static WANTED: AtomicBool = AtomicBool::new(false);
    static TAKEN: AtomicBool = AtomicBool::new(false);

    /// Lets another thread hold a lock from now on, as those that allocate
    /// or start do; or stays here for good.
    pub(super) fn dump_begins() {
        match AT_DUMP.load(Ordering::Acquire) {
            HEAP | LOADER => {
                WANTED.store(true, Ordering::Release);
                while !TAKEN.load(Ordering::Acquire) {
                    std::hint::spin_loop();
                }
            }
            STUCK => loop {
                std::thread::park();
            },
            BESIDE => {
                WANTED.store(true, Ordering::Release);
                std::thread::sleep(Duration::from_secs(1));
            }
            FAILS => read_address_zero(),
            _ => {}
        }
    }

    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn LdrLockLoaderLock(flags: u32, state: *mut u32, cookie: *mut usize) -> i32;
        fn LdrUnlockLoaderLock(flags: u32, cookie: usize) -> i32;
    }

    /// A thread that has `lock` nine tenths of the time from when a dump
    /// begins. One that took it once would have given it back by the time it
    /// was stopped: the dump needs the lock before that, too.
    fn hold_when_wanted(lock: u8) {
        fn spin(time: Duration) {
            let started = Instant::now();
            while started.elapsed() < time {
                std::hint::spin_loop();
            }
        }
        AT_DUMP.store(lock, Ordering::Release);
        std::thread::spawn(move || {
            while !WANTED.load(Ordering::Acquire) {
                std::hint::spin_loop();
            }
            loop {
                let (mut state, mut cookie) = (0, 0);
                // SAFETY: the process's own heap and loader, each given back
                // by the thread that took it.
                unsafe {
                    if lock == HEAP {
                        HeapLock(GetProcessHeap());
                    } else {
                        LdrLockLoaderLock(0, &raw mut state, &raw mut cookie);
                    }
                    TAKEN.store(true, Ordering::Release);
                    spin(Duration::from_millis(2));
                    if lock == HEAP {
                        HeapUnlock(GetProcessHeap());
                    } else {
                        LdrUnlockLoaderLock(0, cookie);
                    }
                }
                spin(Duration::from_micros(200));
            }
        });
    }

    /// Puts this process in a job that is full with it, as an isolated
    /// worker's may be: its snapshot would be one process more.
    fn allow_no_other_process() {
        let limits = JOBOBJECT_BASIC_LIMIT_INFORMATION {
            LimitFlags: JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
            ActiveProcessLimit: 1,
            ..Default::default()
        };
        // SAFETY: a job of this process's own, which ends with it, and its
        // limits with their size.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            let limits = (&raw const limits).cast();
            let size = size_of::<JOBOBJECT_BASIC_LIMIT_INFORMATION>();
            let size = u32::try_from(size).unwrap();
            assert_ne!(
                SetInformationJobObject(job, JobObjectBasicLimitInformation, limits, size),
                0
            );
            assert_ne!(AssignProcessToJobObject(job, GetCurrentProcess()), 0);
        }
    }

    fn lock_the_heap_for_good() {
        static LOCKED: AtomicBool = AtomicBool::new(false);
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
    }

    fn read_address_zero() {
        // SAFETY: none; this deliberately reads address zero to raise an
        // access violation, the crash these tests are about.
        let value = unsafe { std::ptr::read_volatile(std::ptr::null::<u8>()) };
        std::hint::black_box(value);
    }

    #[test]
    fn child_crashes_before_anybody_watches() {
        if std::env::var_os(CHILD).is_none() {
            return;
        }
        HELD_BACK.store(true, Ordering::Release);
        install(APP_ID, "1.0.0");
        lock_the_heap_for_good();
        read_address_zero();
    }

    // It was reported all the same: the report waited for the heap without
    // end, and so did the thread that was to end the process.
    #[test]
    fn a_crash_before_anybody_watches_is_windows_to_end() {
        let (status, _, reports) =
            crash_child("child_crashes_before_anybody_watches", "1", |_, reports| reports);
        assert_eq!(status.code(), Some(STATUS_ACCESS_VIOLATION), "ended by Windows");
        assert!(reports.is_empty(), "{reports:#?}");
    }

    /// Runs the child test `name` as `case`, and answers how it ended, after
    /// how long, and what `left` makes of its folder and its reports.
    fn crash_child<T>(
        name: &str,
        case: &str,
        left: impl FnOnce(&Path, Vec<CrashReport>) -> T,
    ) -> (ExitStatus, Duration, T) {
        let appdata = std::env::temp_dir().join(format!(
            "rustnative-{name}-{}-{}",
            case.replace(' ', "-"),
            std::process::id()
        ));
        std::fs::create_dir_all(&appdata).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("crash::tests::{name}")])
            .args(["--nocapture", "--test-threads=1"])
            .env(CHILD, case)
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
        let lived = started.elapsed();
        // Seen if a test fails, also one that finds no report.
        eprintln!("{name} {case}: {ended:?} after {lived:?}");
        let folder = directory_in(&appdata, APP_ID).unwrap();
        let reports = reports(&folder);
        let count = reports.len();
        let left = ended.is_some().then(|| left(&folder, reports));
        std::fs::remove_dir_all(&appdata).unwrap();
        let ended = ended
            .unwrap_or_else(|| panic!("{case}: the child did not end, and left {count} reports"));
        (ended, lived, left.unwrap())
    }

    fn use_the_stack_up(depth: u64) -> u64 {
        let room = std::hint::black_box([depth; 64]);
        if depth == u64::MAX { 0 } else { use_the_stack_up(depth + 1) + room[3] }
    }

    fn said() -> std::path::PathBuf {
        let appdata = std::env::var("LOCALAPPDATA").unwrap();
        directory_in(Path::new(&appdata), APP_ID).unwrap().join("said")
    }

    /// A thread that is not Rust's, which keeps 20 KiB of its own threads'
    /// stacks for a crash: of this one's less is left than a report takes.
    unsafe extern "system" fn uses_its_stack_up(_: *mut std::ffi::c_void) -> u32 {
        std::fs::write(said(), current_thread().to_string()).unwrap();
        std::hint::black_box(use_the_stack_up(0));
        0
    }

    #[test]
    fn child_has_its_dump_held_up() {
        let Ok(case) = std::env::var(CHILD) else { return };
        // SAFETY: a setting of this process: Windows reports it to nobody.
        unsafe { SetErrorMode(SEM_NOGPFAULTERRORBOX) };
        install(APP_ID, "1.0.0");
        let said = said();
        let (crash, held) = case.split_once(' ').unwrap();
        if crash == "stuck" {
            AT_DUMP.store(STUCK, Ordering::Release);
            let waited = [(); 2].map(|()| {
                let started = Instant::now();
                std::thread::spawn(|| panic!("on a side thread")).join().unwrap_err();
                started.elapsed().as_secs().to_string()
            });
            std::fs::write(&said, waited.join(" ")).unwrap();
            if held == "heap" {
                lock_the_heap_for_good();
            }
            read_address_zero();
        }
        match held {
            "beside" => {
                AT_DUMP.store(BESIDE, Ordering::Release);
                let wait = || {
                    while !WANTED.load(Ordering::Acquire) {
                        std::hint::spin_loop();
                    }
                };
                if crash == "both" {
                    std::thread::spawn(|| panic!("on a side thread"));
                    wait();
                } else {
                    std::thread::spawn(move || {
                        wait();
                        read_address_zero();
                    });
                }
            }
            "again" => AT_DUMP.store(FAILS, Ordering::Release),
            "deep" => record_view(&(0..2000).fold(Node::label("leaf", "leaf"), |node, depth| {
                Node::column(format!("{depth}"), [node])
            })),
            "stuck" => AT_DUMP.store(STUCK, Ordering::Release),
            "heap" => hold_when_wanted(HEAP),
            "loader" => hold_when_wanted(LOADER),
            "foreign" => {}
            // A stack can end in the allocator. What is kept of this one is
            // enough for a report on every processor.
            "locked" => {
                let mut kept = 64 * 1024;
                // SAFETY: a number that outlives the call, and the process's
                // own heap, locked for good by this thread, on purpose.
                unsafe {
                    SetThreadStackGuarantee(&raw mut kept);
                    HeapLock(GetProcessHeap());
                }
            }
            _ => allow_no_other_process(),
        }
        assert_ne!(crash, "panic", "on purpose");
        if held == "foreign" {
            // SAFETY: a thread without an argument, which ends the process.
            unsafe {
                let own = Some(uses_its_stack_up as _);
                let (security, argument) = (std::ptr::null(), std::ptr::null());
                let thread = CreateThread(security, 0, own, argument, 0, std::ptr::null_mut());
                WaitForSingleObject(thread, INFINITE);
            }
        }
        let thread = current_thread();
        std::fs::write(&said, thread.to_string()).unwrap();
        if crash == "overflow" {
            std::hint::black_box(use_the_stack_up(0));
        }
        read_address_zero();
    }

    /// The thread and the code a dump names as the crash.
    fn crash_in(dump: &[u8]) -> Option<(u32, i32)> {
        let word = |at: u32| {
            let at = at as usize;
            u32::from_le_bytes(dump[at..at + 4].try_into().unwrap())
        };
        // `MINIDUMP_HEADER`, then its directory; 6 is `ExceptionStream`.
        let entry =
            (0..word(8)).map(|index| word(12) + 12 * index).find(|entry| word(*entry) == 6)?;
        let stream = word(entry + 8);
        Some((word(stream), word(stream + 8).cast_signed()))
    }

    // Windows stopped every thread, the one with the lock too, and waited for
    // the lock then: no process ended, no report was left.
    #[test]
    fn a_thread_that_holds_a_lock_costs_a_crash_neither_report_nor_dump() {
        std::thread::scope(|scope| {
            for case in ["panic heap", "panic loader", "fault heap", "fault loader"] {
                scope.spawn(move || {
                    let (status, lived, ()) =
                        crash_child("child_has_its_dump_held_up", case, |folder, reports| {
                            assert_eq!(reports.len(), 1, "{case}");
                            let dump = reports[0].dump.as_ref();
                            let dump = std::fs::read(dump.expect(case)).unwrap();
                            assert!(dump.starts_with(b"MDMP"), "{case}");
                            let crash = std::fs::read_to_string(folder.join("said"))
                                .ok()
                                .map(|thread| (thread.parse().unwrap(), STATUS_ACCESS_VIOLATION));
                            assert_eq!(crash_in(&dump), crash, "{case}");
                            assert_eq!(crash.is_some(), case.starts_with("fault"), "{case}");
                        });
                    let fault = case.starts_with("fault");
                    let code = if fault { STATUS_ACCESS_VIOLATION } else { 101 };
                    assert_eq!(status.code(), Some(code), "{case}, after {lived:?}");
                });
            }
        });
    }

    #[test]
    fn a_crash_that_gets_no_snapshot_leaves_its_report_and_no_half_dump() {
        for (case, code) in [("panic full", 101), ("fault full", STATUS_ACCESS_VIOLATION)] {
            let (status, lived, ()) =
                crash_child("child_has_its_dump_held_up", case, |folder, reports| {
                    assert_eq!(reports.len(), 1, "{case}");
                    assert_eq!(reports[0].dump, None, "{case}");
                    let files = std::fs::read_dir(folder).unwrap().filter(|entry| {
                        entry.as_ref().unwrap().file_name().to_string_lossy().contains(".dmp")
                    });
                    assert_eq!(files.count(), 0, "{case}");
                });
            assert_eq!(status.code(), Some(code), "{case}, after {lived:?}");
        }
    }

    /// Whether one of `dumps` dumps that `reports` have names the thread the
    /// child said and `code`.
    fn assert_dumped(folder: &Path, reports: &[CrashReport], dumps: usize, code: i32) {
        let dumped = reports.iter().filter_map(|report| report.dump.as_ref());
        let crashes =
            dumped.map(|dump| crash_in(&std::fs::read(dump).unwrap())).collect::<Vec<_>>();
        assert_eq!(crashes.len(), dumps, "{reports:#?}");
        let thread = std::fs::read_to_string(folder.join("said")).unwrap().parse().unwrap();
        assert!(crashes.contains(&Some((thread, code))), "{crashes:?}, not {thread}");
    }

    // The report needs more stack than may be left: neither report nor dump.
    #[test]
    fn a_stack_used_up_leaves_a_report_and_a_dump() {
        for case in ["overflow deep", "overflow foreign", "overflow locked"] {
            let (status, lived, ()) =
                crash_child("child_has_its_dump_held_up", case, |folder, reports| {
                    assert_dumped(folder, &reports, 1, STATUS_STACK_OVERFLOW);
                    assert!(reports[0].backtrace.contains("the stack was used up"), "{case}");
                    assert_eq!(reports[0].tree, None, "{case}");
                });
            assert_eq!(status.code(), Some(STATUS_STACK_OVERFLOW), "{case}, after {lived:?}");
        }
    }

    // It ended the process, and the first one's dump was half-written. After a
    // panic's dump, a crash takes its own.
    #[test]
    fn a_second_crash_leaves_the_first_its_dump() {
        for (case, dumps) in [("fault beside", 1), ("both beside", 2)] {
            let (status, lived, ()) =
                crash_child("child_has_its_dump_held_up", case, |folder, reports| {
                    assert_eq!(reports.len(), 2, "{case}: {reports:#?}");
                    assert_dumped(folder, &reports, dumps, STATUS_ACCESS_VIOLATION);
                });
            assert_eq!(status.code(), Some(STATUS_ACCESS_VIOLATION), "{case}, after {lived:?}");
            assert!(lived < REPORT_TIME, "{case}: one held it up: {lived:?}");
        }
    }

    // Nobody waits for a dump that waits for them: a crash's is not reported
    // again, and a panic's is a crash of its own, as is one written for a
    // thread whose stack is used up.
    #[test]
    fn a_dump_that_crashes_leaves_the_report() {
        for (case, expected) in [("fault again", 1), ("panic again", 2), ("overflow again", 2)] {
            let (status, lived, ()) =
                crash_child("child_has_its_dump_held_up", case, |_, reports| {
                    assert_eq!(reports.len(), expected, "{case}: {reports:#?}");
                    assert!(reports.iter().all(|report| report.dump.is_none()), "{case}");
                });
            assert_eq!(status.code(), Some(STATUS_ACCESS_VIOLATION), "{case}, after {lived:?}");
            assert!(lived < REPORT_TIME, "{case}: {lived:?}");
        }
    }

    // It was aborted, and then Windows held it for a report of its own.
    #[test]
    fn a_crash_whose_dump_is_stuck_ends_with_its_own_code_once_it_is_reported() {
        std::thread::scope(|scope| {
            for (case, code) in [
                ("fault stuck", STATUS_ACCESS_VIOLATION),
                ("overflow stuck", STATUS_STACK_OVERFLOW),
            ] {
                scope.spawn(move || {
                    let (status, lived, ()) =
                        crash_child("child_has_its_dump_held_up", case, |_, reports| {
                            assert_eq!(reports.len(), 1, "{case}: {reports:#?}");
                            assert_eq!(reports[0].dump, None, "{case}");
                        });
                    assert_eq!(status.code(), Some(code), "{case}, after {lived:?}");
                    assert!(lived >= REPORT_TIME, "{case}: the dump was not stuck: {lived:?}");
                });
            }
        });
    }

    // A panic may be one the application lives on after, and a crash after it
    // has its limit still.
    #[test]
    fn a_dump_that_is_stuck_holds_up_no_panic_and_no_crash_for_good() {
        std::thread::scope(|scope| {
            // With the heap locked, the crash cannot be reported either,
            // and the watchdog aborts, which leaves the trace to Windows.
            for (case, expected) in [("stuck free", 3), ("stuck heap", 2)] {
                scope.spawn(move || {
                    let (status, lived, ()) =
                        crash_child("child_has_its_dump_held_up", case, |folder, reports| {
                            assert_eq!(reports.len(), expected, "{case}: {reports:#?}");
                            assert!(reports.iter().all(|report| report.dump.is_none()), "{case}");
                            let said = std::fs::read_to_string(folder.join("said")).unwrap();
                            let mut waited =
                                said.split(' ').map(|seconds| seconds.parse::<u64>().unwrap());
                            assert!(waited.next().unwrap() >= DUMP_TIME.as_secs(), "{said}");
                            assert!(waited.next().unwrap() < DUMP_TIME.as_secs(), "{said}");
                            let whole = std::fs::read_dir(folder).unwrap().filter(|entry| {
                                entry.as_ref().unwrap().path().extension() == Some("dmp".as_ref())
                            });
                            assert_eq!(whole.count(), 0, "{case}: a dump no report names");
                        });
                    assert!(!status.success(), "{case}: only the test's own way out ended it");
                    let code = if expected == 3 {
                        STATUS_ACCESS_VIOLATION
                    } else {
                        STATUS_STACK_BUFFER_OVERRUN
                    };
                    assert_eq!(status.code(), Some(code), "{case}: {status}");
                    assert!(lived < DUMP_TIME + 4 * REPORT_TIME, "{case}: {lived:?}");
                });
            }
        });
    }
}
