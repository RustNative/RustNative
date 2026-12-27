//! Isolated worker processes (`PLAN.md` Milestone 51, `C67`): untrusted or
//! fragile work — a parser for files from the internet, a plug-in — runs
//! in a child process that can reach almost nothing, talking to the
//! application over a typed channel.
//!
//! The sandbox, on Windows:
//!
//! - **An `AppContainer` with no capabilities.** The child can open only what
//!   grants access to application packages: Windows' own files and parts of
//!   the registry (the names under `HKEY_CURRENT_USER\Software`, so which
//!   programs the person has), not the person's documents, keys, or browser
//!   profiles, neither to read nor to write. It cannot open a network
//!   connection, the machine's own services included. Its one writable
//!   folder (`LOCALAPPDATA` and `TEMP` point into it) is deleted with the
//!   worker, or by the person's next one when the owner was killed.
//! - **A job object.** The job kills the child when the worker is dropped
//!   (it cannot outlive its owner), and forbids it from touching other
//!   processes' windows, the clipboard, and system settings. It caps the
//!   memory the worker and every process it starts commit together
//!   ([`Sandbox::memory`]), and how many of them there are at once
//!   ([`IsolatedWorker::MAX_PROCESSES`]). It does not cap processor time: a
//!   worker that never answers keeps [`IsolatedWorker::recv`] waiting, so
//!   call that where waiting is harmless.
//! - **A channel.** Standard input and output are anonymous pipes carrying
//!   one JSON message per line, each at most
//!   [`IsolatedWorker::MAX_MESSAGE_BYTES`] long. The child inherits its ends
//!   of them and no other handle.
//!
//! # The worker's own executable
//!
//! Windows opens the executable for the owner, so it may be anywhere the
//! owner can read: a per-user install (`%LOCALAPPDATA%\Programs`) or a build
//! folder grants the container nothing, and needs to grant it nothing. What
//! the worker opens itself it opens as the container, so a file or a DLL
//! beside the executable is refused there, unlike under `Program Files`. A
//! worker that needs one of its own DLLs ends before its first message
//! (0xC0000135), and one that starts its own executable again is refused.
//! Build the worker without DLLs of its own, which is how Rust builds by
//! default. No folder's access list is ever changed.
//!
//! # What it is given
//!
//! What the worker is to work on goes through the channel: hand it the
//! file's bytes, not its path. It starts in the Windows folder, and it
//! inherits the environment variables, so keep secrets out of those.
//!
//! While [`IsolatedWorker::spawn`] runs, its pipe ends can be inherited by
//! any process another thread starts with inheritance, as
//! `std::process::Command` does. `recv` then sees the worker's end only when
//! that process has ended too. Start workers before such processes, or on
//! the thread that starts them.
//!
//! A crash is reported to the owner (`recv` ends), which restarts it by its
//! supervision policy (`rustnative_durable::supervise`).
//!
//! # Migration (2026-12, U42)
//!
//! The worker used to run at low integrity, which stopped it from writing
//! the person's files but not from reading them or using the network
//! (`L6-F18`). A worker that opened files or connections itself must now be
//! sent their contents. A line longer than
//! [`IsolatedWorker::MAX_MESSAGE_BYTES`] ends the worker.
//! [`Sandbox::memory`] was each process's own limit and is now all of them
//! together.

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicU32, Ordering};

use serde::Serialize;
use serde::de::DeserializeOwned;
use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_INVALID_PARAMETER, HANDLE, HANDLE_FLAG_INHERIT, STILL_ACTIVE,
    SetHandleInformation,
};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile,
};
use windows_sys::Win32::Security::{FreeSid, PSID, SECURITY_CAPABILITIES};
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_UILIMIT_DESKTOP,
    JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS,
    JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_HANDLES, JOB_OBJECT_UILIMIT_READCLIPBOARD,
    JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS, JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
    JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOBOBJECTINFOCLASS,
    JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetExitCodeProcess, InitializeProcThreadAttributeList, OpenProcess,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    UpdateProcThreadAttribute, WaitForSingleObject,
};

/// What the sandbox allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sandbox {
    /// The most memory the worker and every process it starts may commit
    /// together, in bytes.
    pub memory: usize,
}

impl Default for Sandbox {
    fn default() -> Self {
        Self { memory: 256 * 1024 * 1024 }
    }
}

/// A running isolated worker, killed when dropped.
pub struct IsolatedWorker {
    input: std::fs::File,
    output: BufReader<std::fs::File>,
    // Dropped in this order: closing the job kills the child
    // (`KILL_ON_JOB_CLOSE`), `child` waits for that, and the container's
    // folder goes once nothing runs in it. `None` once the worker broke the
    // channel's rules.
    job: Option<OwnedHandle>,
    _child: Child,
    _container: Container,
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(std::iter::once(0)).collect()
}

fn check(ok: i32, what: &str) -> std::io::Result<()> {
    if ok == 0 {
        Err(std::io::Error::other(format!("{what}: {}", std::io::Error::last_os_error())))
    } else {
        Ok(())
    }
}

fn size_of_as_u32<T>() -> u32 {
    u32::try_from(size_of::<T>()).unwrap_or(u32::MAX)
}

/// An `AppContainer` of this worker's own, deleted when dropped. Windows
/// starts no process in one that has no profile (`CreateProcessW` answers
/// `ERROR_FILE_NOT_FOUND`), so it has one while the worker lives.
struct Container {
    name: Vec<u16>,
    sid: PSID,
}

// SAFETY: the SID is plain memory this value owns, read by whoever holds it
// and freed once; the functions used on it have no thread affinity.
unsafe impl Send for Container {}

/// What every container's name starts with, before its owner's process id
/// and a number.
const NAMES: &str = "rustnative.worker.";

/// Whether there is proof that process `id` runs no more. One that may not
/// be asked (it runs elevated, or restricts who may open it) runs, for all
/// that is known.
fn is_gone(id: u32) -> bool {
    let mut code = 0;
    // SAFETY: the process is opened for querying only and closed when
    // `process` drops; the code is a writable out-value.
    let read = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
        if process.is_null() {
            // What Windows answers when no process has this id.
            let error = std::io::Error::last_os_error().raw_os_error();
            return error == i32::try_from(ERROR_INVALID_PARAMETER).ok();
        }
        GetExitCodeProcess(own(process).as_raw_handle(), &raw mut code)
    };
    // One that ended with this very code is kept, too.
    read != 0 && i32::try_from(code) != Ok(STILL_ACTIVE)
}

/// Deletes the containers in `folder` whose owners were killed before they
/// could. Every application of this framework that the person runs has its
/// containers there, so one whose owner may still run is left.
fn sweep(folder: &std::path::Path) {
    let abandoned = |name: &str| {
        let owner = name.strip_prefix(NAMES)?.split('.').next()?.parse::<u32>().ok()?;
        is_gone(owner).then_some(())
    };
    // Best effort: what cannot be read or deleted is left for the next.
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        if name.to_str().and_then(abandoned).is_some() {
            drop(Container { name: wide(&name), sid: std::ptr::null_mut() });
        }
    }
}

impl Container {
    fn create() -> std::io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        static SWEPT: std::sync::Once = std::sync::Once::new();
        SWEPT.call_once(|| {
            if let Some(local) = std::env::var_os("LOCALAPPDATA") {
                sweep(&std::path::Path::new(&local).join("Packages"));
            }
        });
        Self::named(&format!(
            "{NAMES}{}.{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn named(name: &str) -> std::io::Result<Self> {
        let name = wide(OsStr::new(name));
        let create = || {
            let mut container = Self { name: name.clone(), sid: std::ptr::null_mut() };
            // SAFETY: NUL-terminated names, no capabilities, and an
            // out-pointer whose SID `container` frees.
            let result = unsafe {
                CreateAppContainerProfile(
                    container.name.as_ptr(),
                    container.name.as_ptr(),
                    container.name.as_ptr(),
                    std::ptr::null(),
                    0,
                    &raw mut container.sid,
                )
            };
            (result, container)
        };
        let (mut result, mut container) = create();
        // `HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS)`: left by a process of
        // this id that was killed. Dropping it deletes it.
        if result & 0xFFFF == i32::try_from(ERROR_ALREADY_EXISTS).unwrap_or_default() {
            drop(container);
            (result, container) = create();
        }
        if result < 0 {
            return Err(std::io::Error::other(format!(
                "CreateAppContainerProfile: HRESULT 0x{result:08X}"
            )));
        }
        Ok(container)
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        // SAFETY: the profile named by this value, and the SID it was given
        // (null when creation failed, which `FreeSid` is not asked about).
        unsafe {
            // Best effort: a profile that cannot be deleted is an empty
            // folder, which `sweep` deletes later.
            DeleteAppContainerProfile(self.name.as_ptr());
            if !self.sid.is_null() {
                FreeSid(self.sid);
            }
        }
    }
}

/// The child's process handle; dropping it waits for the child to be gone.
struct Child(OwnedHandle);

impl Drop for Child {
    fn drop(&mut self) {
        // SAFETY: a process handle this value owns. The job killed it just
        // before; the limit only bounds a wait that is already over.
        unsafe { WaitForSingleObject(self.0.as_raw_handle(), 5_000) };
    }
}

/// Takes ownership of a handle a successful call returned.
///
/// # Safety
///
/// `handle` must be valid and owned by the caller, who gives it up.
unsafe fn own(handle: HANDLE) -> OwnedHandle {
    // SAFETY: this function's contract.
    unsafe { OwnedHandle::from_raw_handle(handle) }
}

fn limit<T>(job: &OwnedHandle, class: JOBOBJECTINFOCLASS, limits: &T) -> std::io::Result<()> {
    // SAFETY: a live job, and a structure passed with its own size: Windows
    // refuses a size that is not `class`'s.
    let ok = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            class,
            std::ptr::from_ref(limits).cast(),
            size_of_as_u32::<T>(),
        )
    };
    check(ok, "SetInformationJobObject")
}

fn job(sandbox: Sandbox) -> std::io::Result<OwnedHandle> {
    // SAFETY: no attributes, no name.
    let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if job.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the job just created.
    let job = unsafe { own(job) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        | JOB_OBJECT_LIMIT_JOB_MEMORY
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
    // The job's, not each process's: the worker may start others.
    limits.JobMemoryLimit = sandbox.memory;
    limits.BasicLimitInformation.ActiveProcessLimit = IsolatedWorker::MAX_PROCESSES;
    limit(&job, JobObjectExtendedLimitInformation, &limits)?;
    let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
        UIRestrictionsClass: JOB_OBJECT_UILIMIT_HANDLES
            | JOB_OBJECT_UILIMIT_READCLIPBOARD
            | JOB_OBJECT_UILIMIT_WRITECLIPBOARD
            | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
            | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
            | JOB_OBJECT_UILIMIT_GLOBALATOMS
            | JOB_OBJECT_UILIMIT_DESKTOP
            | JOB_OBJECT_UILIMIT_EXITWINDOWS,
    };
    limit(&job, JobObjectBasicUIRestrictions, &ui)?;
    Ok(job)
}

/// A pipe's read and write ends.
fn pipe() -> std::io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: out-pointers; null attributes make handles no child inherits.
    let ok = unsafe { CreatePipe(&raw mut read, &raw mut write, std::ptr::null(), 0) };
    check(ok, "CreatePipe")?;
    // SAFETY: the two handles just created.
    Ok(unsafe { (own(read), own(write)) })
}

/// Lets a child inherit `handle`; the worker still inherits only what its
/// [`Attributes`] list.
fn inheritable(handle: &OwnedHandle) -> std::io::Result<HANDLE> {
    let raw = handle.as_raw_handle();
    // SAFETY: a live handle this process owns.
    let ok = unsafe { SetHandleInformation(raw, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    check(ok, "SetHandleInformation").map(|()| raw)
}

/// The extended attributes a process is created with. Each value is
/// borrowed until the list is dropped, as Windows requires.
struct Attributes<'a> {
    list: Vec<usize>,
    _values: std::marker::PhantomData<&'a ()>,
}

impl<'a> Attributes<'a> {
    fn new(count: u32) -> std::io::Result<Self> {
        let mut bytes = 0;
        // SAFETY: a null list asks for the size needed.
        unsafe {
            InitializeProcThreadAttributeList(std::ptr::null_mut(), count, 0, &raw mut bytes);
        }
        // Words, not bytes: the list must be aligned for a pointer.
        let mut list = vec![0_usize; bytes.div_ceil(size_of::<usize>())];
        // SAFETY: a buffer of at least the size asked for.
        let ok = unsafe {
            InitializeProcThreadAttributeList(list.as_mut_ptr().cast(), count, 0, &raw mut bytes)
        };
        check(ok, "InitializeProcThreadAttributeList")?;
        Ok(Self { list, _values: std::marker::PhantomData })
    }

    fn set<T: ?Sized>(&mut self, attribute: u32, value: &'a T) -> std::io::Result<()> {
        // SAFETY: a list `new` initialized, and a value that lives as long
        // as it (`'a`), passed with its size.
        let ok = unsafe {
            UpdateProcThreadAttribute(
                self.list.as_mut_ptr().cast(),
                0,
                attribute as usize,
                std::ptr::from_ref(value).cast(),
                size_of_val(value),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        check(ok, "UpdateProcThreadAttribute")
    }
}

impl Drop for Attributes<'_> {
    fn drop(&mut self) {
        // SAFETY: a list `new` initialized, ended once.
        unsafe { DeleteProcThreadAttributeList(self.list.as_mut_ptr().cast()) };
    }
}

impl IsolatedWorker {
    /// The longest line [`Self::recv`] and [`Self::recv_line`] accept. A
    /// worker that sends more is killed, so one that was taken over cannot
    /// use up its owner's memory.
    pub const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

    /// The most processes at once, the worker included: a program that runs
    /// a tool of Windows' for part of its work fits, and one that starts
    /// copies of itself without end does not. Past it the worker's next
    /// process fails to start or ends at once; the worker itself goes on.
    pub const MAX_PROCESSES: u32 = 16;

    /// Starts `command_line` (the executable and its arguments) in the
    /// sandbox. The executable is found as `CreateProcessW` finds it: give
    /// its full path, in quotes when it holds spaces. It must need no DLL
    /// of its own (see the [module documentation](self)).
    ///
    /// # Errors
    ///
    /// The sandbox or the process could not be set up; nothing is left
    /// running.
    pub fn spawn(command_line: &str, sandbox: Sandbox) -> std::io::Result<Self> {
        let container = Container::create()?;
        let job = job(sandbox)?;
        let (child_in, input) = pipe()?;
        let (output, child_out) = pipe()?;
        let capabilities =
            SECURITY_CAPABILITIES { AppContainerSid: container.sid, ..Default::default() };
        let inherited = [inheritable(&child_in)?, inheritable(&child_out)?];
        let jobs = [job.as_raw_handle()];
        let mut attributes = Attributes::new(3)?;
        attributes.set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &capabilities)?;
        attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &inherited)?;
        // In the job from its first instruction on.
        attributes.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = size_of_as_u32::<STARTUPINFOEXW>();
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = child_in.as_raw_handle();
        startup.StartupInfo.hStdOutput = child_out.as_raw_handle();
        startup.StartupInfo.hStdError = child_out.as_raw_handle();
        startup.lpAttributeList = attributes.list.as_mut_ptr().cast();
        let mut process = PROCESS_INFORMATION::default();
        let mut command = wide(OsStr::new(command_line));
        // A folder the container can open, unlike most of this process's.
        let folder = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let folder = wide(&folder);
        // SAFETY: every pointer is valid for the call; the command line is
        // a mutable NUL-terminated buffer as the API requires, and the flag
        // says the startup structure is the extended one.
        let created = unsafe {
            CreateProcessW(
                std::ptr::null(),
                command.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT,
                std::ptr::null(),
                folder.as_ptr(),
                (&raw const startup).cast(),
                &raw mut process,
            )
        };
        check(created, "CreateProcessW")?;
        drop(attributes);
        // SAFETY: the two handles the successful call returned; the thread's
        // is not needed.
        let (child, _thread) = unsafe { (own(process.hProcess), own(process.hThread)) };
        Ok(Self {
            input: input.into(),
            output: BufReader::new(output.into()),
            job: Some(job),
            _child: Child(child),
            _container: container,
        })
    }

    /// Sends a message.
    ///
    /// # Errors
    ///
    /// The worker is gone.
    pub fn send<T: Serialize>(&mut self, message: &T) -> std::io::Result<()> {
        let line = serde_json::to_string(message).map_err(std::io::Error::other)?;
        writeln!(self.input, "{line}")?;
        self.input.flush()
    }

    /// Receives a message; `None` when the worker has ended (or crashed).
    ///
    /// # Errors
    ///
    /// A malformed message, which the error does not quote, or one over
    /// [`Self::MAX_MESSAGE_BYTES`].
    pub fn recv<T: DeserializeOwned>(&mut self) -> std::io::Result<Option<T>> {
        let Some(line) = self.recv_line()? else { return Ok(None) };
        serde_json::from_str(&line)
            .map(Some)
            .map_err(|error| std::io::Error::other(rustnative_core::log::json_error(&error)))
    }

    /// Receives the next raw line (for workers that do not speak JSON).
    ///
    /// # Errors
    ///
    /// The pipe failed, the line is not UTF-8, or it is over
    /// [`Self::MAX_MESSAGE_BYTES`], which also ends the worker.
    pub fn recv_line(&mut self) -> std::io::Result<Option<String>> {
        let broken = || {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("the worker sent a line of over {} bytes", Self::MAX_MESSAGE_BYTES),
            )
        };
        if self.job.is_none() {
            return Err(broken());
        }
        let Some(line) = bounded_line(&mut self.output, Self::MAX_MESSAGE_BYTES)? else {
            // Its rest is not a message either: nothing more is read.
            self.job = None;
            return Err(broken());
        };
        if line.is_empty() {
            return Ok(None);
        }
        let line = String::from_utf8(line)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
        Ok(Some(line.trim_end().to_owned()))
    }

    /// Closes the input (the worker sees end of input).
    pub fn close_input(&mut self) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the worker may already have exited, and then nothing reads the input"
        )]
        let _ = self.input.flush();
        // Replace the pipe with a null handle file: dropping it closes it.
        if let Ok(null) = std::fs::File::open("NUL") {
            drop(std::mem::replace(&mut self.input, null));
        }
    }
}

/// The next line of `reader`, its end included (empty at the end of
/// input), or `None` when it is over `limit` bytes.
fn bounded_line(reader: &mut impl BufRead, limit: usize) -> std::io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    let most = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    reader.take(most).read_until(b'\n', &mut line)?;
    Ok((line.len() <= limit).then_some(line))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::harness::exclusive;
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;

    /// What makes this test binary run as a worker, [`as_a_worker`].
    const AS_A_WORKER: [&str; 6] = [
        "--exact",
        "isolated::tests::as_a_worker",
        "--nocapture",
        "--test-threads=1",
        "--skip",
        "rustnative-as-a-worker",
    ];

    /// Answers each `hold <bytes>` it is sent by committing that much more
    /// memory. Not a test of its own.
    #[test]
    fn as_a_worker() {
        if !std::env::args_os().any(|argument| argument == AS_A_WORKER[5]) {
            return;
        }
        let mut held: Vec<Vec<u8>> = Vec::new();
        println!("\nworker: ready");
        for line in std::io::stdin().lines() {
            let line = line.unwrap();
            let bytes = line.strip_prefix("hold ").unwrap().parse().unwrap();
            let mut block = Vec::new();
            let answer = block.try_reserve_exact(bytes).map_or("refused", |()| "held");
            held.push(std::hint::black_box(block));
            println!("\nworker: {answer}");
        }
    }

    /// The next thing [`as_a_worker`] says, past the test harness's lines.
    fn said(mut line: impl FnMut() -> Option<String>) -> Option<String> {
        loop {
            if let Some(said) = line()?.trim_end().strip_prefix("worker: ") {
                return Some(said.to_owned());
            }
        }
    }

    /// A process of its own that ends with the test.
    struct Running(std::process::Child);

    impl Drop for Running {
        fn drop(&mut self) {
            drop(self.0.kill());
            drop(self.0.wait());
        }
    }

    fn run(program: &std::path::Path, arguments: &[&str], job: &OwnedHandle) -> (Running, bool) {
        let child = std::process::Command::new(program)
            .args(arguments)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // SAFETY: two live handles.
        let joined =
            unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) };
        (Running(child), joined != 0)
    }

    // Review A3: the cap was each process's own.
    #[test]
    fn the_memory_cap_is_all_the_workers_processes_together() {
        let _exclusive = exclusive();
        let job = job(Sandbox { memory: 300 << 20 }).unwrap();
        let hold = || {
            let (mut running, joined) = run(&std::env::current_exe().unwrap(), &AS_A_WORKER, &job);
            assert!(joined);
            let mut output = BufReader::new(running.0.stdout.take().unwrap()).lines();
            let mut line = || output.next().map(Result::unwrap);
            assert_eq!(said(&mut line).as_deref(), Some("ready"));
            writeln!(running.0.stdin.as_mut().unwrap(), "hold {}", 200 << 20).unwrap();
            let answer = said(&mut line);
            (running, answer)
        };
        let (_first, answer) = hold();
        assert_eq!(answer.as_deref(), Some("held"));
        let (_second, answer) = hold();
        assert_ne!(answer.as_deref(), Some("held"), "two processes hold more than the cap");
    }

    // Review A3
    #[test]
    fn a_worker_has_no_more_processes_than_the_limit() {
        let _exclusive = exclusive();
        let job = job(Sandbox::default()).unwrap();
        let program = std::path::Path::new("findstr.exe");
        let processes: Vec<_> =
            (0..=IsolatedWorker::MAX_PROCESSES).map(|_| run(program, &["^"], &job)).collect();
        let joined = processes.iter().filter(|(_, joined)| *joined).count();
        assert_eq!(u32::try_from(joined), Ok(IsolatedWorker::MAX_PROCESSES));
    }

    // Review A, P2: neither folder grants a container anything, and one is
    // where a per-user install is.
    #[test]
    fn a_worker_starts_from_a_build_folder_and_from_a_per_user_install() {
        let built = std::env::current_exe().unwrap();
        let programs =
            std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("Programs");
        let installed = programs.join(format!("rustnative u42 {}", std::process::id()));
        std::fs::create_dir_all(&installed).unwrap();
        let copy = installed.join("worker.exe");
        std::fs::copy(&built, &copy).unwrap();
        let answers = [&built, &copy].map(|program| {
            let command = format!("\"{}\" {}", program.display(), AS_A_WORKER.join(" "));
            let mut worker = IsolatedWorker::spawn(&command, Sandbox::default())?;
            let ready = said(|| worker.recv_line().ok().flatten());
            writeln!(worker.input, "hold 1000")?;
            Ok::<_, std::io::Error>((ready, said(|| worker.recv_line().ok().flatten())))
        });
        // Not `remove_dir_all`: it opens a folder twice, which some machines
        // refuse below this one (os error 32) whatever is in it.
        rustnative_core::fs::retry_sharing(|| std::fs::remove_file(&copy)).unwrap();
        rustnative_core::fs::retry_sharing(|| std::fs::remove_dir(&installed)).unwrap();
        for answer in answers {
            assert_eq!(answer.unwrap(), (Some("ready".to_owned()), Some("held".to_owned())));
        }
    }

    // Review A8: a worker that waits for input it never gets, and whose
    // input does not end with its owner.
    #[test]
    #[allow(clippy::used_underscore_binding, reason = "the field is held for its drop")]
    fn a_dropped_worker_is_killed() {
        let _exclusive = exclusive();
        let worker = IsolatedWorker::spawn(r#"findstr.exe "^""#, Sandbox::default()).unwrap();
        let _input = worker.input.try_clone().unwrap();
        let process = worker._child.0.try_clone().unwrap();
        // SAFETY: a live process handle.
        let ended = || unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } == WAIT_OBJECT_0;
        assert!(!ended());
        drop(worker);
        assert!(ended(), "it outlived its owner");
    }

    // Review A10: a container is left behind only by an owner that is gone.
    #[test]
    fn a_dead_owners_container_is_swept_and_a_living_ones_kept() {
        let container = Container::create().unwrap();
        let packages =
            std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("Packages");
        let name = String::from_utf16_lossy(&container.name);
        let living = packages.join(name.trim_end_matches('\0'));
        // Far above any id Windows gives a process.
        let left = Container::named(&format!("{NAMES}4294967293.0")).unwrap();
        let dead = packages.join(format!("{NAMES}4294967293.0"));
        assert!(living.exists() && dead.exists());
        sweep(&packages);
        let (kept, swept) = (living.exists(), !dead.exists());
        drop((container, left));
        assert!(kept, "a worker that runs lost its folder");
        assert!(swept, "{}", dead.display());
    }

    // Re-review N1: an owner that could not be asked was taken for dead, and
    // its worker's folder deleted.
    #[test]
    fn an_owner_that_cannot_be_asked_keeps_its_container() {
        use windows_sys::Win32::Security::{
            ACL_REVISION, DACL_SECURITY_INFORMATION, InitializeAcl, InitializeSecurityDescriptor,
            SECURITY_DESCRIPTOR, SetKernelObjectSecurity, SetSecurityDescriptorDacl,
        };
        /// `SECURITY_DESCRIPTOR_REVISION`.
        const REVISION: u32 = 1;
        let _exclusive = exclusive();
        let mut owner = std::process::Command::new("findstr.exe")
            .arg("^")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // An `ACL` with no entry, aligned as one has to be.
        let (mut nobody, mut descriptor) = ([0_u32; 2], SECURITY_DESCRIPTOR::default());
        let nobody = nobody.as_mut_ptr().cast();
        let descriptor = (&raw mut descriptor).cast();
        // SAFETY: a child of this test's own, and structures that live for
        // the calls, each passed with its own size.
        let restricted = unsafe {
            InitializeAcl(nobody, 8, ACL_REVISION) != 0
                && InitializeSecurityDescriptor(descriptor, REVISION) != 0
                && SetSecurityDescriptorDacl(descriptor, 1, nobody, 0) != 0
                && SetKernelObjectSecurity(
                    owner.as_raw_handle(),
                    DACL_SECURITY_INFORMATION,
                    descriptor,
                ) != 0
        };
        let packages =
            std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("Packages");
        // Windows' own System process (4) refuses a person, and has no
        // executable to name for an administrator.
        let kept = [owner.id(), 4].map(|owner| {
            let name = format!("{NAMES}{owner}.0");
            (Container::named(&name).unwrap(), packages.join(name))
        });
        sweep(&packages);
        let living = kept.each_ref().map(|(_, folder)| folder.exists());
        drop(kept);
        owner.kill().unwrap();
        owner.wait().unwrap();
        assert!(restricted);
        assert_eq!(living, [true, true], "refused, and unreadable");

        // An ended process that something still holds can be opened.
        let mut ended =
            std::process::Command::new("cmd.exe").args(["/d", "/c", "exit 3"]).spawn().unwrap();
        ended.wait().unwrap();
        assert!(is_gone(ended.id()));
        assert!(!is_gone(std::process::id()));
    }

    fn output_of(command_line: &str) -> String {
        let mut worker = IsolatedWorker::spawn(command_line, Sandbox::default()).unwrap();
        let mut output = String::new();
        while let Some(line) = worker.recv_line().unwrap() {
            output += &line;
            output.push('\n');
        }
        output
    }

    // L6-F18
    #[test]
    fn a_worker_cannot_read_the_persons_files() {
        let file = std::env::temp_dir().join(format!("rustnative-u42-{}.txt", std::process::id()));
        std::fs::write(&file, "the private key").unwrap();
        let output =
            output_of(&format!(r#"cmd.exe /d /c "type "{}" & echo done""#, file.display()));
        std::fs::remove_file(&file).unwrap();
        assert!(output.contains("done"), "the worker ran: {output}");
        assert!(!output.contains("private key"), "the worker read it: {output}");
    }

    // L6-F18
    #[test]
    fn a_worker_cannot_open_a_connection() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let output = output_of(&format!(
            r#"cmd.exe /d /c "curl.exe -m 3 -sS http://127.0.0.1:{port}/ & echo done""#
        ));
        assert!(output.contains("done"), "the worker ran: {output}");
        assert!(output.contains("curl:"), "curl ran and failed: {output}");
        assert!(listener.accept().is_err(), "the worker reached the network");
    }

    // L6-F18: a handle some other thread made inheritable does not follow
    // the worker into its sandbox.
    #[test]
    fn a_worker_inherits_only_its_channel() {
        // No other test starts a process, which would inherit the pipe.
        let _exclusive = exclusive();
        let (read, write) = pipe().unwrap();
        inheritable(&write).unwrap();
        // A worker that waits for its input to end.
        let worker = IsolatedWorker::spawn(r#"findstr.exe "^""#, Sandbox::default()).unwrap();
        drop(write);
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut rest = Vec::new();
            let ended = std::fs::File::from(read).read_to_end(&mut rest);
            sender.send(ended.is_ok()).ok();
        });
        // The write end was the only one, so the pipe has ended, unless the
        // worker holds a copy.
        let ended = receiver.recv_timeout(std::time::Duration::from_secs(5));
        drop(worker);
        assert_eq!(ended, Ok(true), "the worker holds a handle it was not given");
    }

    // L6-F18
    #[test]
    fn a_line_over_the_limit_is_refused_without_reading_it_all() {
        let mut endless = BufReader::new(std::io::repeat(b'x'));
        assert_eq!(bounded_line(&mut endless, 1000).unwrap(), None);
        let mut fits = BufReader::new(&b"12345\nrest"[..]);
        assert_eq!(bounded_line(&mut fits, 6).unwrap().as_deref(), Some(&b"12345\n"[..]));
        assert_eq!(bounded_line(&mut fits, 6).unwrap().as_deref(), Some(&b"rest"[..]));
        assert_eq!(bounded_line(&mut fits, 6).unwrap().as_deref(), Some(&b""[..]), "the end");
    }

    // L6-F18: the container's folder and registry entry go with the worker.
    #[test]
    fn a_dropped_worker_leaves_no_container_behind() {
        let container = Container::create().unwrap();
        let name = String::from_utf16_lossy(&container.name);
        let folder = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
            .join("Packages")
            .join(name.trim_end_matches('\0'));
        assert!(folder.exists(), "{}", folder.display());
        drop(container);
        assert!(!folder.exists(), "{}", folder.display());
    }
}
