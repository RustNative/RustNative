//! One running instance per application, and deep links handed from a
//! second launch to the first.
//!
//! # How
//!
//! The first instance creates a named mutex (`Local\RustNative.<app-id>`)
//! and a message-only window whose class name is derived from the same id.
//! A later launch finds that window and sends it the URL it was launched with in a `WM_COPYDATA` — the standard
//! cross-process way to hand a window a buffer — then exits. `Local\` scopes
//! the mutex to the user's session, so two people signed in to one machine
//! each get their own instance.
//!
//! # What the names do not prove
//!
//! Any process of the person can create the mutex or a window of that
//! class first (`L6-F56`). A listener is therefore believed only when its
//! process runs this same executable, or the executable of the same name in
//! another version of this installation: the updater unpacks a version
//! beside the one that runs ([`crate::update`]). No link, which may carry a
//! sign-in code, is sent to any other. The path compared is Windows' own
//! name of the running file, in which every link is resolved: a version
//! folder that is a link to somewhere else counts as that other place.
//!
//! Names held by something else do not keep the application from starting:
//! it starts, and listens, without them. Each launch that finds no listener
//! then waits a second first, and two at the same moment can both become
//! instances.
//!
//! The other way round nothing is proven, and nothing needs to be: whoever
//! can send the listener a message can also start this executable with a
//! link on its command line, as a web page's link does. So a link is
//! untrusted input by either way in, held to the same rule by both
//! ([`is_link`]), and the application must treat it as such (`L6-F14`).
//!
//! # Reentrancy
//!
//! `WM_COPYDATA` is *sent*, from another process, so it can arrive while
//! this thread is in the middle of anything that pumps sent messages. The
//! listener therefore never touches a `Runtime`: it queues the URL and
//! posts [`WM_FRAMEWORK_DEEP_LINK`] to the primary window, which delivers
//! the queued links from its own message handling, on its own terms —
//! the same discipline every other asynchronous source in this backend
//! follows.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};

use rustnative_core::WindowId;
use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
use windows_sys::Win32::System::Threading::{
    CreateMutexW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowExW, GetWindowThreadProcessId,
    HWND_MESSAGE, PostMessageW, RegisterClassW, SMTO_ABORTIFHUNG, SW_RESTORE, SendMessageTimeoutW,
    SetForegroundWindow, ShowWindow, WM_APP, WM_COPYDATA, WNDCLASSW,
};

use super::util::{module_instance, wide};
use super::win32::{best_effort, ignored_by_contract, must_succeed};

/// Posted to the primary window when deep links are waiting.
pub(crate) const WM_FRAMEWORK_DEEP_LINK: u32 = WM_APP + 6;

/// Identifies a deep-link `WM_COPYDATA` among any others the window might
/// receive: "RNDL".
const COPY_DATA_TAG: usize = 0x524E_444C;

thread_local! {
    /// Links received and not yet delivered.
    static PENDING: RefCell<VecDeque<String>> = const { RefCell::new(VecDeque::new()) };
}

/// Queues `url` for the primary window and tells it so.
pub(crate) fn deliver_later(url: String) {
    PENDING.with(|pending| pending.borrow_mut().push_back(url));
    if let Some(primary) = super::window_handles::get(WindowId::PRIMARY) {
        let primary = primary as HWND;
        // SAFETY: `primary` is a live window on this thread (the table
        // only holds live ones); the message carries no pointers.
        let posted = unsafe { PostMessageW(primary, WM_FRAMEWORK_DEEP_LINK, 0, 0) } != 0;
        best_effort(posted, "PostMessageW(deep link)", "the link is delivered with the next one");
    }
}

/// Takes every link waiting for delivery.
pub(crate) fn take_pending() -> Vec<String> {
    PENDING.with(|pending| pending.borrow_mut().drain(..).collect())
}

/// This process's place as the instance of an application.
///
/// Holding it keeps the mutex and the listener window alive; dropping it
/// releases both, after which a new launch becomes the instance.
#[derive(Debug)]
pub(crate) struct Instance {
    /// `None` when something else holds the name.
    _mutex: Option<OwnedHandle>,
    listener: HWND,
}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: the window `listen` created on this thread.
        ignored_by_contract(unsafe { DestroyWindow(self.listener) });
    }
}

/// How a launch of a single-instance application goes on.
#[derive(Debug)]
pub(crate) enum Launch {
    /// This process is the instance.
    Instance(Instance),
    /// The running instance has the link; this process is done.
    HandedOver,
}

fn listener_class(app_id: &str) -> Vec<u16> {
    wide(format!("RustNative.DeepLink.{app_id}"))
}

/// Becomes the instance of `app_id`, or hands `url` (possibly empty: just
/// "come to the front") to the one that is running.
///
/// # Errors
///
/// The running instance does not answer. Starting beside it would give two
/// processes one state store, so the launch fails, visibly.
pub(crate) fn launch(app_id: &str, url: &str) -> Result<Launch, crate::Error> {
    // An instance that is starting holds the mutex a moment before it
    // listens, and one that is ending a moment after.
    const TRIES: u32 = 20;
    for attempt in 0..TRIES {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // Before the mutex: an instance the name was kept from listens too.
        if let Some(listener) = genuine_listener(app_id) {
            hand_over(listener, url)?;
            return Ok(Launch::HandedOver);
        }
        if let Some(mutex) = claim(app_id) {
            return Ok(Launch::Instance(Instance {
                _mutex: Some(mutex),
                listener: listen(app_id),
            }));
        }
    }
    // Held by something that is not this application.
    Ok(Launch::Instance(Instance { _mutex: None, listener: listen(app_id) }))
}

/// The application's mutex, if this call created it.
fn claim(app_id: &str) -> Option<OwnedHandle> {
    let name = wide(format!("Local\\RustNative.{app_id}"));
    // SAFETY: `name` is a NUL-terminated wide string living for the call;
    // null security attributes are the documented default. The error is
    // read right after the call it describes. A handle that is not null is
    // this function's own.
    unsafe {
        let mutex = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        let existed = GetLastError() == ERROR_ALREADY_EXISTS;
        let mutex = (!mutex.is_null()).then(|| OwnedHandle::from_raw_handle(mutex))?;
        (!existed).then_some(mutex)
    }
}

/// Creates the window later launches hand their links to.
fn listen(app_id: &str) -> HWND {
    let class = listener_class(app_id);
    let definition = WNDCLASSW {
        lpfnWndProc: Some(listener_proc),
        hInstance: module_instance(),
        lpszClassName: class.as_ptr(),
        ..WNDCLASSW::default()
    };
    // SAFETY: `definition` and the class name it points to live for the
    // call. Registering a class that already exists (a second launch in one
    // process, as in tests) fails harmlessly and the existing one is used.
    ignored_by_contract(unsafe { RegisterClassW(&raw const definition) });
    // SAFETY: the class was just registered; `HWND_MESSAGE` makes this a
    // message-only window, which is never shown.
    let listener = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            std::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            module_instance(),
            std::ptr::null(),
        )
    };
    best_effort(
        !listener.is_null(),
        "CreateWindowExW(deep-link listener)",
        "a second launch cannot hand over its link",
    );
    listener
}

/// The listener of a running instance: a window of the application's class
/// whose process runs this application.
fn genuine_listener(app_id: &str) -> Option<HWND> {
    let class = listener_class(app_id);
    let mut previous = std::ptr::null_mut();
    loop {
        // SAFETY: `class` lives for the call; `previous` is null or a window
        // this search just found (one that went ends the search).
        let found =
            unsafe { FindWindowExW(HWND_MESSAGE, previous, class.as_ptr(), std::ptr::null()) };
        if found.is_null() {
            return None;
        }
        if runs_this_application(found) {
            return Some(found);
        }
        previous = found;
    }
}

/// Whether the process that owns `window` runs this application.
fn runs_this_application(window: HWND) -> bool {
    let mut process = 0;
    // SAFETY: any window handle, and a writable out-value.
    unsafe { GetWindowThreadProcessId(window, &raw mut process) };
    executable_of(process)
        .zip(executable_of(std::process::id()))
        .is_some_and(|(theirs, ours)| same_application(&theirs, &ours))
}

/// Whether two executables are one application: the same file, or two
/// versions of one installation (review A1). A version is a folder that
/// [`Version`](crate::update::Version) parses: a running application started
/// from `versions/1` is not known to its successor, which starts beside it.
fn same_application(theirs: &Path, ours: &Path) -> bool {
    let installed = crate::update::installed(theirs);
    theirs == ours || (installed.is_some() && installed == crate::update::installed(ours))
}

/// The full path of the file process `id` runs, as the system has it: every
/// link resolved and each name as it is on disk, but for an 8.3 name, which
/// is written out here. It is never opened or resolved again: a process that
/// renamed its folder and put a link in its place would be taken for what
/// the link leads to.
fn executable_of(id: u32) -> Option<PathBuf> {
    // The longest path Windows supports.
    let mut path = vec![0_u16; 32_768];
    let mut long = path.clone();
    let mut length = u32::try_from(path.len()).unwrap_or(0);
    let capacity = length;
    // SAFETY: the process is opened for querying only and closed when
    // `process` drops; each buffer holds the units it is said to, and the
    // first is NUL-terminated where it is read.
    let (read, expanded) = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
        let process = (!process.is_null()).then(|| OwnedHandle::from_raw_handle(process))?;
        let process = process.as_raw_handle();
        let read = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &raw mut length);
        (read, GetLongPathNameW(path.as_ptr(), long.as_mut_ptr(), capacity))
    };
    // A name that cannot be written out (its folder is not readable, or was
    // renamed) is compared as it is.
    let (name, length) =
        if (1..capacity).contains(&expanded) { (long, expanded) } else { (path, length) };
    let name = std::ffi::OsString::from_wide(name.get(..usize::try_from(length).ok()?)?);
    (read != 0).then(|| name.into())
}

/// Sends `url` to a running instance's `listener`.
fn hand_over(listener: HWND, url: &str) -> Result<(), crate::Error> {
    /// How long an instance that is busy, not hung, is waited for.
    const PATIENCE_MS: u32 = 10_000;
    let payload = url.encode_utf16().collect::<Vec<_>>();
    let data = COPYDATASTRUCT {
        dwData: COPY_DATA_TAG,
        cbData: u32::try_from(size_of_val(payload.as_slice())).unwrap_or(u32::MAX),
        lpData: payload.as_ptr().cast_mut().cast(),
    };
    // SAFETY: `data` and the payload it points to live for this synchronous
    // call; Windows marshals them into the receiving process.
    let sent = unsafe {
        SendMessageTimeoutW(
            listener,
            WM_COPYDATA,
            0,
            (&raw const data) as LPARAM,
            SMTO_ABORTIFHUNG,
            PATIENCE_MS,
            std::ptr::null_mut(),
        )
    } != 0;
    must_succeed(sent, "SendMessageTimeoutW(the running instance)")
}

unsafe extern "system" fn listener_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    super::message_loop::guarded(
        "listener_proc",
        hwnd,
        // SAFETY: exactly what Win32 delivered.
        || unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        || listener_proc_impl(hwnd, message, wparam, lparam),
    )
}

fn listener_proc_impl(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message != WM_COPYDATA {
        // SAFETY: exactly what Win32 delivered.
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    // SAFETY: for `WM_COPYDATA`, `lParam` points to a `COPYDATASTRUCT`
    // valid for the duration of this call.
    let data = unsafe { &*(lparam as *const COPYDATASTRUCT) };
    if data.dwData != COPY_DATA_TAG {
        return 0;
    }
    let units = usize::try_from(data.cbData / 2).unwrap_or(0);
    if units > LINK_MAX_UNITS {
        return 0;
    }
    let url = if units == 0 || data.lpData.is_null() {
        String::new()
    } else {
        // SAFETY: the sender described `cbData` bytes at `lpData`, which
        // Windows copied into this process for the duration of the call.
        let slice = unsafe { std::slice::from_raw_parts(data.lpData.cast::<u16>(), units) };
        String::from_utf16_lossy(slice)
    };
    if let Some(primary) = super::window_handles::get(WindowId::PRIMARY) {
        let primary = primary as HWND;
        // A second launch means "show me the application": bring it forward
        // whether or not there is a link. Windows allows it because the
        // sender, the process the person just started, is the foreground.
        // SAFETY: `primary` is a live window on this thread.
        unsafe {
            ignored_by_contract(ShowWindow(primary, SW_RESTORE));
            ignored_by_contract(SetForegroundWindow(primary));
        }
    }
    if is_link(&url) {
        deliver_later(url);
    }
    1
}

/// The longest link accepted, in UTF-16 units: what fits a command line.
const LINK_MAX_UNITS: usize = 32_767;

/// Whether `text` is a link an application can be started for:
/// `scheme://...` with no control character in it.
fn is_link(text: &str) -> bool {
    text.split_once("://").is_some_and(|(scheme, _)| {
        !scheme.is_empty()
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    }) && !text.contains(char::is_control)
}

/// The first command-line argument that is a link, which is how Windows
/// launches an application for a protocol it handles. One that is not
/// Unicode, as a file's name may be, is none (L5-F23).
pub(crate) fn launch_url(
    arguments: impl IntoIterator<Item = std::ffi::OsString>,
) -> Option<String> {
    arguments
        .into_iter()
        .skip(1)
        .filter_map(|argument| argument.into_string().ok())
        .find(|argument| is_link(argument))
}

#[cfg(test)]
mod tests {
    use super::*;

    // L5-F1 (R8): the longest application id still makes a window class
    // name Windows registers; one byte longer would not.
    #[test]
    fn the_longest_app_id_names_a_registrable_listener_class() {
        use windows_sys::Win32::UI::WindowsAndMessaging::UnregisterClassW;

        let longest = format!("a.{}", "b".repeat(rustnative_core::app_id::MAX_LEN - 2));
        assert_eq!(rustnative_core::app_id::check(&longest), Ok(()));
        let register = |app_id: &str| {
            let class = listener_class(app_id);
            let definition = WNDCLASSW {
                lpfnWndProc: Some(listener_proc),
                hInstance: module_instance(),
                lpszClassName: class.as_ptr(),
                ..WNDCLASSW::default()
            };
            // SAFETY: `definition` and its class name live for the call.
            let atom = unsafe { RegisterClassW(&raw const definition) };
            if atom != 0 {
                // SAFETY: the class this closure just registered.
                ignored_by_contract(unsafe { UnregisterClassW(class.as_ptr(), module_instance()) });
            }
            atom != 0
        };
        assert!(register(&longest), "a {}-byte id", longest.len());
        assert!(!register(&format!("{longest}b")), "the bound is the atom's");
    }

    #[test]
    fn the_launch_url_is_the_first_argument_that_is_a_url() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt as _;

        let args = ["app.exe", "--flag", "C:\\file.txt", "myapp://open/7", "other://x"]
            .map(OsString::from);
        assert_eq!(launch_url(args).as_deref(), Some("myapp://open/7"));
        assert_eq!(
            launch_url(["app.exe", "C:\\a://b"].map(OsString::from)),
            None,
            "a path is not a URL"
        );
        assert_eq!(launch_url(["myapp://skipped-program-name"].map(OsString::from)), None);
        // L5-F23: `a://` and half of a surrogate pair.
        let foreign = OsString::from_wide(&[0x61, 0x3A, 0x2F, 0x2F, 0xD800]);
        assert_eq!(launch_url(["app.exe".into(), foreign.clone()]), None);
        assert_eq!(
            launch_url(["app.exe".into(), foreign, "myapp://x".into()]).as_deref(),
            Some("myapp://x")
        );
    }

    // L6-F14: a link sent to the listener is held to the command line's
    // rule.
    #[test]
    fn the_listener_takes_links_and_nothing_else() {
        // It brings the primary window forward: no other test's
        // (`harness::exclusive`).
        let _exclusive = crate::native::harness::exclusive();
        let send = |text: &str| {
            let units = text.encode_utf16().collect::<Vec<_>>();
            let data = COPYDATASTRUCT {
                dwData: COPY_DATA_TAG,
                cbData: u32::try_from(size_of_val(units.as_slice())).unwrap(),
                lpData: units.as_ptr().cast_mut().cast(),
            };
            listener_proc_impl(std::ptr::null_mut(), WM_COPYDATA, 0, (&raw const data) as LPARAM);
            take_pending()
        };
        assert_eq!(send("myapp://open/7"), ["myapp://open/7"]);
        assert_eq!(send(""), [] as [String; 0]);
        assert_eq!(send("not a link"), [] as [String; 0]);
        assert!(send("myapp://open\n--flag").is_empty(), "a control character");
        assert!(send(&format!("myapp://{}", "x".repeat(40_000))).is_empty(), "longer than any");
    }

    // L6-F56: the mutex held by something that never listens.
    #[test]
    fn a_name_something_else_holds_does_not_keep_the_application_from_starting() {
        // Its listener is a window, a USER object (`harness::exclusive`).
        let _exclusive = crate::native::harness::exclusive();
        let app_id = format!("rust-native-squatted.{}", std::process::id());
        let _squatter = claim(&app_id).unwrap();
        let launched = launch(&app_id, "myapp://cb?code=1").unwrap();
        assert!(matches!(launched, Launch::Instance(_)), "it starts: {launched:?}");
        // And later launches find it, though the name is not its own.
        assert!(matches!(launch(&app_id, ""), Ok(Launch::HandedOver)));
    }

    // Review A1: after an update the running version is another file. The
    // paths are those Windows reports of running processes.
    #[test]
    fn a_running_version_of_this_installation_is_this_application() {
        struct Running(std::process::Child);
        impl Drop for Running {
            fn drop(&mut self) {
                drop(self.0.kill());
                drop(self.0.wait());
            }
        }
        // No other test may be measuring what this one's processes inherit.
        let _exclusive = crate::native::harness::exclusive();
        let root = std::env::temp_dir().join(format!("rustnative-u42-a1-{}", std::process::id()));
        let program = std::path::Path::new(&std::env::var_os("SystemRoot").unwrap())
            .join("System32\\findstr.exe");
        // A copy at `place` that runs until it is dropped, and its path.
        let run = |place: &str| {
            let path = root.join(place);
            if !path.exists() {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::copy(&program, &path).unwrap();
            }
            let child = std::process::Command::new(&path)
                .arg("^")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let named = executable_of(child.id()).unwrap();
            (Running(child), named)
        };
        let old = run("app/versions/1.0.0/app.exe");
        let new = run("app/versions/1.1.0-beta.1/app.exe");
        let helper = run("app/versions/1.1.0-beta.1/helper.exe");
        let unversioned = run("app/versions/latest/app.exe");
        let beside = run("app/app.exe");
        let other = run("other/versions/1.0.0/app.exe");
        // A version folder that is a link to a folder outside the root.
        let elsewhere = run("elsewhere/app.exe");
        let link = root.join("app\\versions\\1.2.0");
        let made = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .args([&link, &root.join("elsewhere")])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let linked = run("app/versions/1.2.0/app.exe");

        let same = |theirs: &(Running, PathBuf)| same_application(&theirs.1, &new.1);
        let believed = [&old, &new, &helper, &unversioned, &beside, &other, &elsewhere, &linked]
            .map(|theirs| (same(theirs), theirs.1.clone()));
        drop((old, new, helper, unversioned, beside, other, elsewhere, linked));
        // The link first, or its target is emptied through it.
        std::fs::remove_dir(&link).unwrap();
        rustnative_core::fs::retry_sharing(|| std::fs::remove_dir_all(&root)).unwrap();
        assert_eq!(
            believed.each_ref().map(|(same, _)| *same),
            [true, true, false, false, false, false, false, false],
            "{believed:#?}"
        );
    }

    // L6-F56: the class name is no proof, the executable is.
    #[test]
    fn only_a_window_of_this_executable_is_sent_a_link() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetDesktopWindow, GetShellWindow};
        let own = crate::native::test_support::TestWindow::new();
        assert!(runs_this_application(own.hwnd));
        // The desktop's process names no executable to a person; the shell's,
        // where one runs, does.
        // SAFETY: no arguments.
        for other in unsafe { [GetDesktopWindow(), GetShellWindow()] } {
            assert!(!runs_this_application(other), "a window of another process");
        }
        assert!(!runs_this_application(std::ptr::null_mut()), "a window that is gone");
    }
}
