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
//! When the running instance does not answer, or was started as administrator
//! and may not be sent anything, the launch fails and the person is told
//! ([`launch`], [`tell_the_person`]).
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
use std::sync::mpsc;
use std::time::Duration;

use rustnative_core::WindowId;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_INVALID_WINDOW_HANDLE, ERROR_SUCCESS,
    ERROR_TIMEOUT, GetLastError, HWND, LPARAM, LRESULT, SetLastError, WPARAM,
};
use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
use windows_sys::Win32::System::StationsAndDesktops::{
    GetProcessWindowStation, GetUserObjectInformationW, UOI_FLAGS, USEROBJECTFLAGS,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, FindWindowExW, GetWindowThreadProcessId, HWND_MESSAGE, IsIconic,
    RegisterClassW, SMTO_ABORTIFHUNG, SW_RESTORE, SW_SHOW, SendMessageTimeoutW,
    SetForegroundWindow, ShowWindow, WM_APP, WM_CLOSE, WM_COPYDATA, WNDCLASSW, WSF_VISIBLE,
};

use super::context::{current_thread, window_thread};
use super::delivered::Delivered;
use super::util::{destroy_window, error_box, module_instance, post, wide};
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
        let posted = post(primary as HWND, WM_FRAMEWORK_DEEP_LINK);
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
        // A launch that waits for an answer gets 0 now, without the window
        // hearing of it: nothing was taken.
        // The window `listen` created on this thread.
        ignored_by_contract(destroy_window(self.listener));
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
/// The running instance does not answer, or takes nothing from this launch.
/// Starting beside it would give two processes one state store, so the launch
/// fails, visibly.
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
            match hand_over(listener, url) {
                Ok(true) => return Ok(Launch::HandedOver),
                // It is ending, and the name is free in a moment.
                Ok(false) => {}
                Err(error) => return Err(not_taken(app_id, error)),
            }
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

/// What it means that the running instance did not take the link, from the
/// `error` [`hand_over`] ended with.
fn not_taken(app_id: &str, error: crate::Error) -> crate::Error {
    let app_id = app_id.to_owned();
    match error {
        // Hung, or busy for longer than anyone waits.
        crate::Error::WindowsApi { code: ERROR_SUCCESS | ERROR_TIMEOUT, .. } => {
            crate::Error::InstanceNotAnswering { app_id }
        }
        // Windows lets nobody send to a process with more rights than its own.
        crate::Error::WindowsApi { code: ERROR_ACCESS_DENIED, .. } => {
            crate::Error::InstanceElevated { app_id }
        }
        error => error,
    }
}

/// How long [`tell_the_person`] waits for one, when a launch fails.
pub(crate) const UNATTENDED: Duration = Duration::from_secs(60);

/// What the person knows the application as: its window's title, or its id
/// when that has none.
pub(crate) fn known_as<'a>(
    application: &'a rustnative_core::Application,
    app_id: &'a str,
) -> &'a str {
    let title = application.window().title().trim();
    if title.is_empty() { app_id } else { title }
}

/// Says on the screen why the running instance of the application `name` did
/// not take this launch, and returns once that is closed. An application
/// started from the desktop has no console to read an error in, so without
/// this nothing at all would be seen to happen. Any other `error` is the
/// application's to show.
///
/// Nobody may be there to close it: the box closes by itself after `limit`,
/// and none is shown where no window can be seen, as in a service.
pub(crate) fn tell_the_person(name: &str, error: &crate::Error, limit: Duration) {
    let text = match error {
        crate::Error::InstanceNotAnswering { .. } => format!(
            "{name} is already running, but it does not answer.\n\n\
             Close it, or end its process, and then start it again."
        ),
        crate::Error::InstanceElevated { .. } => format!(
            "{name} is already running as administrator, so this window could not be handed \
             over.\n\nGo on in the one that is open, or close it and start it again."
        ),
        _ => return,
    };
    if !windows_can_be_seen() {
        return;
    }
    let title = wide(name);
    // Its box is this thread's; one of the same title on another thread, or in
    // another process, is not this function's to close.
    let asking = current_thread();
    let (gone, open) = mpsc::channel::<()>();
    let closer =
        std::thread::Builder::new().name("rustnative-unattended".into()).spawn(move || {
            let mut patience = limit;
            // Again until the box is gone: it may not have been there yet.
            while open.recv_timeout(patience) == Err(mpsc::RecvTimeoutError::Timeout) {
                patience = Duration::from_millis(100);
                for window in message_boxes(&title) {
                    if window_thread(window) == asking {
                        ignored_by_contract(post(window, WM_CLOSE));
                    }
                }
            }
        });
    // Without it the box could stay for ever, so there is none.
    let Ok(closer) = closer else { return };
    let shown = error_box(std::ptr::null_mut(), &text, name);
    best_effort(shown, "MessageBoxW(running instance)", "`run` still returns the error");
    drop(gone);
    best_effort(closer.join().is_ok(), "closing the box", "it is closed already");
}

/// The message boxes on this desktop with this title, any process's.
fn message_boxes(title: &[u16]) -> impl Iterator<Item = HWND> {
    // The class of every dialog.
    windows_of(std::ptr::null_mut(), wide("#32770"), Some(title))
}

/// The windows of `class`, with `title` if one is given, in `parent`.
fn windows_of(parent: HWND, class: Vec<u16>, title: Option<&[u16]>) -> impl Iterator<Item = HWND> {
    let next = move |previous: HWND| {
        let title = title.map_or(std::ptr::null(), <[u16]>::as_ptr);
        // SAFETY: `class` and `title` are NUL-terminated and live for the
        // call; `previous` is null or a window this search just found (one
        // that went ends the search).
        let found = unsafe { FindWindowExW(parent, previous, class.as_ptr(), title) };
        (!found.is_null()).then_some(found)
    };
    std::iter::successors(next(std::ptr::null_mut()), move |previous| next(*previous))
}

/// Whether this process's windows are on a window station that has a screen,
/// a mouse and a keyboard. A service's has none.
fn windows_can_be_seen() -> bool {
    let mut flags = USEROBJECTFLAGS::default();
    // SAFETY: the process's own station, which is not closed; `flags` is
    // writable and has the size given.
    let read = unsafe {
        GetUserObjectInformationW(
            GetProcessWindowStation(),
            UOI_FLAGS,
            (&raw mut flags).cast(),
            u32::try_from(size_of_val(&flags)).unwrap_or(0),
            std::ptr::null_mut(),
        )
    } != 0;
    read && flags.dwFlags & WSF_VISIBLE.unsigned_abs() != 0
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
    windows_of(HWND_MESSAGE, listener_class(app_id), None)
        .find(|found| runs_this_application(*found))
}

/// The process that owns `window`; 0 for one that is gone.
fn process_of(window: HWND) -> u32 {
    let mut process = 0;
    // SAFETY: any window handle, and a writable out-value.
    unsafe { GetWindowThreadProcessId(window, &raw mut process) };
    process
}

/// Whether the process that owns `window` runs this application.
fn runs_this_application(window: HWND) -> bool {
    executable_of(process_of(window))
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

/// Sends `url` to a running instance's `listener`. Whether it was taken: an
/// instance that ends, or has ended, takes nothing.
fn hand_over(listener: HWND, url: &str) -> Result<bool, crate::Error> {
    /// How long an instance that is busy, not hung, is waited for.
    const PATIENCE_MS: u32 = 10_000;
    let payload = url.encode_utf16().collect::<Vec<_>>();
    let data = COPYDATASTRUCT {
        dwData: COPY_DATA_TAG,
        cbData: u32::try_from(size_of_val(payload.as_slice())).unwrap_or(u32::MAX),
        lpData: payload.as_ptr().cast_mut().cast(),
    };
    let mut taken = 0;
    // SAFETY: `data`, the payload it points to and `taken` live for this
    // synchronous call; Windows marshals them into the receiving process. It
    // does not always say why it failed, so what an earlier call said is
    // cleared.
    let sent = unsafe {
        SetLastError(ERROR_SUCCESS);
        SendMessageTimeoutW(
            listener,
            WM_COPYDATA,
            0,
            (&raw const data) as LPARAM,
            SMTO_ABORTIFHUNG,
            PATIENCE_MS,
            &raw mut taken,
        )
    } != 0;
    match must_succeed(sent, "SendMessageTimeoutW(the running instance)") {
        // It ended after it was found.
        Err(crate::Error::WindowsApi { code: ERROR_INVALID_WINDOW_HANDLE, .. }) => Ok(false),
        sent => sent.map(|()| taken != 0),
    }
}

unsafe extern "system" fn listener_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    super::message_loop::guarded_proc(
        "listener_proc",
        // SAFETY: this procedure's own arguments, dropped before it returns.
        &unsafe { Delivered::new(hwnd, message, wparam, lparam) },
        listener_proc_impl,
    )
}

fn listener_proc_impl(delivered: &Delivered) -> LRESULT {
    let (_, message, _, lparam) = delivered.parts();
    if message != WM_COPYDATA {
        return delivered.by_default();
    }
    // SAFETY: for `WM_COPYDATA`, `lParam` points to a `COPYDATASTRUCT` valid
    // for the duration of this call.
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
        // Restoring is for a minimised window only: it takes a maximised one
        // back to its small size.
        // SAFETY: `primary` is a live window on this thread.
        unsafe {
            let how = if IsIconic(primary) == 0 { SW_SHOW } else { SW_RESTORE };
            ignored_by_contract(ShowWindow(primary, how));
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
    // name Windows registers; one byte longer is refused here, and would be
    // by Windows.
    #[test]
    fn the_longest_app_id_names_a_registrable_listener_class() {
        use rustnative_core::app_id::{AppIdError, MAX_LEN, check};
        use windows_sys::Win32::UI::WindowsAndMessaging::UnregisterClassW;

        use crate::native::test_support::{FaultTeller, under_application_verifier};

        let longest = format!("a.{}", "b".repeat(MAX_LEN - 2));
        let longer = format!("{longest}b");
        assert_eq!(check(&longest), Ok(()));
        assert_eq!(check(&longer), Err(AppIdError::TooLong));
        assert_eq!(listener_class(&longest).len(), 255 + 1, "units, and the NUL");
        let teller = FaultTeller::new();
        let register = |app_id: &str, doing: [&'static str; 2]| {
            let class = listener_class(app_id);
            let definition = WNDCLASSW {
                lpfnWndProc: Some(listener_proc),
                hInstance: module_instance(),
                lpszClassName: class.as_ptr(),
                ..WNDCLASSW::default()
            };
            teller.doing(doing[0]);
            // SAFETY: `definition` and its class name live for the call.
            let atom = unsafe { RegisterClassW(&raw const definition) };
            teller.doing(doing[1]);
            if atom != 0 {
                // SAFETY: the class this closure just registered.
                ignored_by_contract(unsafe { UnregisterClassW(class.as_ptr(), module_instance()) });
            }
            atom != 0
        };
        let longest_steps = ["registering 255 units", "unregistering 255 units"];
        assert!(register(&longest, longest_steps), "a {}-byte id", longest.len());
        // Windows copies the name into a block of 256 units before it looks at
        // its length. Of 256 and more the NUL is not among them, and the
        // search for it reads on past the block. That goes unseen, and the
        // name is refused, unless nothing may be read there: the verifier
        // ended the process here with 0xC0000005, in `RtlInitUnicodeString`
        // under user32's `ClassNameToVersion` and `RegisterClassW`, after the
        // 255 units above had passed. Nothing else gives Windows such a name.
        if under_application_verifier() {
            println!("256 units are not tried under Application Verifier");
            return;
        }
        let longer_steps = ["registering 256 units", "after 256 units"];
        assert!(!register(&longer, longer_steps), "the bound is the atom's");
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
            let data = (&raw const data) as LPARAM;
            // SAFETY: what Windows passes a procedure; `data` and what it
            // points to outlive the call.
            listener_proc_impl(&unsafe {
                Delivered::new(std::ptr::null_mut(), WM_COPYDATA, 0, data)
            });
            take_pending()
        };
        assert_eq!(send("myapp://open/7"), ["myapp://open/7"]);
        assert_eq!(send(""), [] as [String; 0]);
        assert_eq!(send("not a link"), [] as [String; 0]);
        assert!(send("myapp://open\n--flag").is_empty(), "a control character");
        assert!(send(&format!("myapp://{}", "x".repeat(40_000))).is_empty(), "longer than any");
    }

    // `SW_RESTORE` whatever the window's state made a maximised one small.
    #[test]
    fn a_second_launch_leaves_a_maximised_window_maximised() {
        use rustnative_core::{Application, Component, Event, Node, Size, Window};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            IsWindowVisible, IsZoomed, SW_HIDE, SW_MAXIMIZE, SW_MINIMIZE,
        };

        struct Plain;
        impl Component for Plain {
            type Props = ();
            type Message = ();
            fn new((): ()) -> Self {
                Self
            }
            fn props(&self) -> &() {
                &()
            }
            fn set_props(&mut self, (): ()) {}
            fn view(&self) -> Node {
                Node::label("title", "Plain")
            }
            fn update(&mut self, _: Event) {}
        }

        let mut application = Application::new(Plain, Window::new("Plain", Size::new(360, 240)));
        // SAFETY: `application` is declared before the harness and outlives it.
        let mut harness =
            unsafe { crate::native::harness::NativeHarness::attach(&mut application) };
        let window = harness.hwnd(WindowId::PRIMARY);
        // Whether the window is seen, minimised and maximised after a second
        // launch that found it as the last of `shown` left it.
        let mut launched_over = |shown: &[i32]| {
            for how in shown {
                // SAFETY: a live window of this thread.
                ignored_by_contract(unsafe { ShowWindow(window, *how) });
                harness.pump();
            }
            let data = COPYDATASTRUCT { dwData: COPY_DATA_TAG, ..COPYDATASTRUCT::default() };
            let data = (&raw const data) as LPARAM;
            // SAFETY: what Windows passes a procedure; `data` outlives the
            // call.
            let taken = listener_proc_impl(&unsafe {
                Delivered::new(std::ptr::null_mut(), WM_COPYDATA, 0, data)
            });
            assert_eq!(taken, 1);
            harness.pump();
            // SAFETY: as above.
            unsafe { (IsWindowVisible(window) != 0, IsIconic(window) != 0, IsZoomed(window) != 0) }
        };
        assert_eq!(launched_over(&[SW_MAXIMIZE]), (true, false, true), "maximised");
        assert_eq!(launched_over(&[SW_MINIMIZE]), (true, false, true), "minimised from there");
        assert_eq!(launched_over(&[SW_RESTORE]), (true, false, false), "neither");
        assert_eq!(launched_over(&[SW_MINIMIZE]), (true, false, false), "minimised");
        assert_eq!(launched_over(&[SW_HIDE]), (true, false, false), "hidden");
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

    /// The application id a child test below launches.
    const LAUNCH: &str = "RUSTNATIVE_TEST_LAUNCH";

    #[derive(Debug)]
    struct Blank;

    impl rustnative_core::Component for Blank {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> rustnative_core::Node {
            rustnative_core::Node::label("blank", "")
        }
        fn update(&mut self, _: rustnative_core::Event) {}
    }

    fn application(title: &str) -> rustnative_core::Application {
        let window = rustnative_core::Window::new(title, rustnative_core::Size::new(200, 100));
        rustnative_core::Application::new(<Blank as rustnative_core::Component>::new(()), window)
    }

    /// The window title of the launch of `app_id` below, no other process's.
    fn title_of(app_id: &str) -> String {
        format!("Notes {}", app_id.trim_start_matches(|c: char| !c.is_ascii_digit()))
    }

    #[test]
    fn an_application_is_named_by_its_window_and_without_a_title_by_its_id() {
        for (title, name) in [("Notes", "Notes"), (" ", "com.example.notes")] {
            assert_eq!(known_as(&application(title), "com.example.notes"), name);
        }
    }

    /// A launch of `app_id` that must fail because the running one does not
    /// answer.
    fn launch_that_fails(app_id: &str) {
        let application = application(&title_of(app_id));
        let ended = crate::native::prepare(&application, Some(app_id), None).map(drop);
        assert!(
            matches!(&ended, Err(crate::Error::InstanceNotAnswering { app_id: of }) if of == app_id),
            "{ended:?}"
        );
    }

    /// The test `name` in a process of its own, ended when this is dropped.
    struct Child(std::process::Child);

    impl Child {
        fn start(name: &str, app_id: &str) -> Self {
            let started = std::process::Command::new(std::env::current_exe().unwrap())
                .args([&format!("native::single_instance::tests::{name}"), "--exact"])
                .args(["--test-threads=1", "--nocapture"])
                .env(LAUNCH, app_id)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn();
            Self(started.unwrap())
        }

        fn ended_by(&mut self, until: std::time::Instant) -> bool {
            while self.0.try_wait().unwrap().is_none() {
                if std::time::Instant::now() > until {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            true
        }

        /// Fails unless the child ended well before `until`.
        fn passed_by(mut self, until: std::time::Instant) {
            use std::io::Read as _;
            let ended = self.ended_by(until);
            drop(self.0.kill());
            let status = self.0.wait().unwrap();
            // Short enough for the pipes, which nobody read until now.
            let mut said = String::new();
            self.0.stdout.take().unwrap().read_to_string(&mut said).unwrap();
            self.0.stderr.take().unwrap().read_to_string(&mut said).unwrap();
            assert!(ended, "it was still running:\n{said}");
            assert!(status.success() && said.contains("1 passed"), "{status}\n{said}");
        }
    }

    impl Drop for Child {
        fn drop(&mut self) {
            drop(self.0.kill());
            drop(self.0.wait());
        }
    }

    /// What the message box with this title says, once it is on the screen.
    /// Nothing is sent to it, so an instance that asks still does not answer.
    fn box_says(title: &[u16]) -> Option<(HWND, String)> {
        use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        // SAFETY: a window handle, stale at worst.
        let shown = message_boxes(title).find(|found| unsafe { IsWindowVisible(*found) } != 0)?;
        let text = windows_of(shown, wide("Static"), None)
            .map(super::super::util::window_text)
            .collect::<String>();
        (!text.is_empty()).then_some((shown, text))
    }

    /// Only does something as the child of the test below.
    #[test]
    fn child_launches_beside_an_instance_that_hangs() {
        if let Ok(app_id) = std::env::var(LAUNCH) {
            launch_that_fails(&app_id);
        }
    }

    // L6-F56: a launch without a console did nothing that could be seen.
    #[test]
    fn a_launch_beside_an_instance_that_hangs_says_so_and_fails() {
        // Its listener is a window (`harness::exclusive`).
        let _exclusive = crate::native::harness::exclusive();
        let app_id = format!("dev.rustnative.Hung{}", std::process::id());
        // It listens, and its message loop does not turn.
        let hung = launch(&app_id, "").unwrap();
        assert!(matches!(hung, Launch::Instance(_)), "{hung:?}");
        let mut child = Child::start("child_launches_beside_an_instance_that_hangs", &app_id);
        let name = title_of(&app_id);
        let title = wide(&name);
        let until = std::time::Instant::now() + Duration::from_secs(40);
        let said = loop {
            let said = box_says(&title);
            if said.is_some() || child.ended_by(std::time::Instant::now()) {
                break said;
            }
            assert!(std::time::Instant::now() < until, "neither a box nor an end");
            std::thread::sleep(Duration::from_millis(20));
        };
        if let Some((shown, _)) = &said {
            assert!(post(*shown, WM_CLOSE), "closing the box");
        }
        // Well before it would close by itself.
        child.passed_by(std::time::Instant::now() + UNATTENDED / 2);
        let (_, said) = said.expect("a message box");
        assert!(said.starts_with(&name) && said.contains("does not answer"), "{said:?}");
        drop(hung);
    }

    /// Whether a box said `words` for `error`, and closed by itself.
    fn told_unattended(app_id: &str, error: &crate::Error, words: &'static str) -> (bool, bool) {
        let _exclusive = crate::native::harness::exclusive();
        let title = wide(app_id);
        let (gone, open) = mpsc::channel::<()>();
        // Looks, and closes it only when it has been there for far too long.
        let watching = std::thread::spawn(move || {
            let late = std::time::Instant::now() + Duration::from_secs(20);
            let mut seen = false;
            while open.recv_timeout(Duration::from_millis(20))
                == Err(mpsc::RecvTimeoutError::Timeout)
            {
                if let Some((shown, said)) = box_says(&title) {
                    seen |= said.contains(words);
                    if std::time::Instant::now() > late {
                        post(shown, WM_CLOSE);
                    }
                }
            }
            (seen, std::time::Instant::now() < late)
        });
        tell_the_person(app_id, error, Duration::from_secs(1));
        drop(gone);
        watching.join().unwrap()
    }

    #[test]
    fn a_message_box_nobody_closes_closes_by_itself() {
        let app_id = format!("dev.rustnative.Unattended{}", std::process::id());
        let error = crate::Error::InstanceNotAnswering { app_id: app_id.clone() };
        assert_eq!(told_unattended(&app_id, &error, "does not answer"), (true, true));
    }

    #[test]
    fn a_launch_beside_an_administrators_instance_says_so() {
        let app_id = format!("dev.rustnative.Elevated{}", std::process::id());
        let error = crate::Error::InstanceElevated { app_id: app_id.clone() };
        assert_eq!(told_unattended(&app_id, &error, "running as administrator"), (true, true));
    }

    // The box was looked for by its title and the process alone.
    #[test]
    fn a_box_of_the_same_title_on_another_thread_stays_open() {
        let _exclusive = crate::native::harness::exclusive();
        let app_id = format!("dev.rustnative.Another{}", std::process::id());
        let title = wide(&app_id);
        let name = app_id.clone();
        let other =
            std::thread::spawn(move || error_box(std::ptr::null_mut(), "of another thread", &name));
        let until = std::time::Instant::now() + Duration::from_secs(20);
        let theirs = loop {
            if let Some((shown, _)) = box_says(&title) {
                break shown;
            }
            assert!(std::time::Instant::now() < until, "the other thread shows no box");
            std::thread::sleep(Duration::from_millis(20));
        };
        let error = crate::Error::InstanceNotAnswering { app_id: app_id.clone() };
        tell_the_person(&app_id, &error, Duration::from_millis(500));
        // As long as a box that was told to close may take.
        std::thread::sleep(Duration::from_secs(1));
        let left: Vec<HWND> = message_boxes(&title).collect();
        post(theirs, WM_CLOSE);
        assert!(other.join().unwrap(), "the other thread's box could not be shown");
        assert_eq!(left, [theirs], "this thread's box is closed, and no other");
    }

    /// How the child below ends when it was refused as expected.
    const REFUSED: i32 = 77;

    /// Only does something as the child of the test below, which has fewer
    /// rights than the instance. It asks for the window by its name alone:
    /// at low integrity, unlike beside an administrator's process, it is not
    /// told whose the window is.
    #[test]
    fn child_hands_over_to_an_instance_with_more_rights() {
        let Ok(app_id) = std::env::var(LAUNCH) else { return };
        let listener = windows_of(HWND_MESSAGE, listener_class(&app_id), None).next().unwrap();
        let error = not_taken(&app_id, hand_over(listener, "").unwrap_err());
        assert!(
            matches!(&error, crate::Error::InstanceElevated { app_id: of } if *of == app_id),
            "{error:?}"
        );
        std::process::exit(REFUSED);
    }

    /// The test `name` as a process of low integrity, which any process may
    /// start; one with an administrator's rights asks the person first. How
    /// it ended.
    fn at_low_integrity(name: &str, app_id: &str) -> u32 {
        use windows_sys::Win32::Security::{
            CreateWellKnownSid, DuplicateTokenEx, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES,
            SecurityAnonymous, SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY,
            TOKEN_DUPLICATE, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel, TokenPrimary,
            WinLowLabelSid,
        };
        use windows_sys::Win32::System::SystemServices::SE_GROUP_INTEGRITY;
        use windows_sys::Win32::System::Threading::{
            CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, GetCurrentProcess,
            GetExitCodeProcess, OpenProcessToken, PROCESS_INFORMATION, STARTUPINFOW,
            TerminateProcess, WaitForSingleObject,
        };
        let failed = || std::io::Error::last_os_error();
        let exe = std::env::current_exe().unwrap();
        let mut line = wide(format!(
            "\"{}\" native::single_instance::tests::{name} --exact --test-threads=1",
            exe.display()
        ));
        let mut variables = Vec::new();
        for (name, value) in std::env::vars_os().chain([(LAUNCH.into(), app_id.into())]) {
            variables.extend(wide([name, value].join(std::ffi::OsStr::new("="))));
        }
        variables.push(0);
        let rights = TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT;
        // 8-byte units: a SID holds nothing with a larger alignment.
        let mut sid = [0_u64; SECURITY_MAX_SID_SIZE.div_ceil(8) as usize];
        let mut size = SECURITY_MAX_SID_SIZE;
        let (mut own, mut low) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: every pointer is to a value that lives for its call, with
        // the size given; the handles are this function's own and closed once.
        unsafe {
            assert_ne!(OpenProcessToken(GetCurrentProcess(), rights, &raw mut own), 0);
            let own = OwnedHandle::from_raw_handle(own);
            let copied = DuplicateTokenEx(
                own.as_raw_handle(),
                0,
                std::ptr::null(),
                SecurityAnonymous,
                TokenPrimary,
                &raw mut low,
            );
            assert_ne!(copied, 0, "{}", failed());
            let low = OwnedHandle::from_raw_handle(low);
            let sid = sid.as_mut_ptr().cast();
            assert_ne!(
                CreateWellKnownSid(WinLowLabelSid, std::ptr::null_mut(), sid, &raw mut size),
                0
            );
            let label = TOKEN_MANDATORY_LABEL {
                Label: SID_AND_ATTRIBUTES {
                    Sid: sid,
                    Attributes: SE_GROUP_INTEGRITY.unsigned_abs(),
                },
            };
            let lowered = SetTokenInformation(
                low.as_raw_handle(),
                TokenIntegrityLevel,
                (&raw const label).cast(),
                u32::try_from(size_of_val(&label)).unwrap() + size,
            );
            assert_ne!(lowered, 0, "{}", failed());
            let startup = STARTUPINFOW {
                cb: u32::try_from(size_of::<STARTUPINFOW>()).unwrap(),
                ..STARTUPINFOW::default()
            };
            let mut child = PROCESS_INFORMATION::default();
            let started = CreateProcessAsUserW(
                low.as_raw_handle(),
                std::ptr::null(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_UNICODE_ENVIRONMENT,
                variables.as_ptr().cast(),
                std::ptr::null(),
                &raw const startup,
                &raw mut child,
            );
            assert_ne!(started, 0, "{}", failed());
            let _thread = OwnedHandle::from_raw_handle(child.hThread);
            let process = OwnedHandle::from_raw_handle(child.hProcess);
            let mut code = 0;
            if WaitForSingleObject(process.as_raw_handle(), 40_000) != 0 {
                TerminateProcess(process.as_raw_handle(), 1);
            }
            assert_ne!(GetExitCodeProcess(process.as_raw_handle(), &raw mut code), 0);
            code
        }
    }

    // What Windows answers a process that sends to one with more rights: an
    // administrator's instance needs a person to start it (`OWED.md`).
    #[test]
    fn an_instance_with_more_rights_is_told_from_one_that_hangs() {
        let _exclusive = crate::native::harness::exclusive();
        let app_id = format!("dev.rustnative.Rights{}", std::process::id());
        let instance = launch(&app_id, "").unwrap();
        assert!(matches!(instance, Launch::Instance(_)), "{instance:?}");
        let ended = at_low_integrity("child_hands_over_to_an_instance_with_more_rights", &app_id);
        assert_eq!(ended, REFUSED.unsigned_abs(), "how the child ended");
        drop(instance);
    }

    /// Only does something as the child of the test below: moves itself to a
    /// window station without a screen, as a service has, where an instance
    /// hangs too.
    #[test]
    fn child_launches_where_no_window_is_seen() {
        use windows_sys::Win32::System::StationsAndDesktops::{
            CreateDesktopW, CreateWindowStationW, SetProcessWindowStation, SetThreadDesktop,
        };
        const EVERY_STATION_RIGHT: u32 = 0x37F;
        const EVERY_DESKTOP_RIGHT: u32 = 0x1FF;
        let Ok(app_id) = std::env::var(LAUNCH) else { return };
        let name = wide(&app_id);
        let null = std::ptr::null();
        // SAFETY: null asks for the logon's station that is not the person's;
        // `name` is NUL-terminated; all of it is the process's until its end.
        let desktop = unsafe {
            let station = CreateWindowStationW(null, 0, EVERY_STATION_RIGHT, std::ptr::null());
            assert_ne!(SetProcessWindowStation(station), 0, "{}", std::io::Error::last_os_error());
            CreateDesktopW(
                name.as_ptr(),
                null,
                std::ptr::null(),
                0,
                EVERY_DESKTOP_RIGHT,
                null.cast(),
            )
        };
        assert!(!desktop.is_null(), "{}", std::io::Error::last_os_error());
        let desktop = desktop as isize;
        // SAFETY: a live desktop, and a thread without a window.
        let enter = move || assert_ne!(unsafe { SetThreadDesktop(desktop as _) }, 0, "no desktop");
        enter();
        let (listens, ready) = mpsc::channel();
        let (over, until) = mpsc::channel::<()>();
        let id = app_id.clone();
        let hung = std::thread::spawn(move || {
            enter();
            let hung = launch(&id, "").unwrap();
            listens.send(matches!(hung, Launch::Instance(_))).unwrap();
            assert!(until.recv().is_err(), "until the end");
        });
        assert!(ready.recv().unwrap());
        let started = std::time::Instant::now();
        launch_that_fails(&app_id);
        assert!(started.elapsed() < UNATTENDED, "it waited for a person: {:?}", started.elapsed());
        drop(over);
        hung.join().unwrap();
    }

    #[test]
    fn a_launch_where_no_window_is_seen_fails_without_a_box() {
        let _exclusive = crate::native::harness::exclusive();
        let app_id = format!("dev.rustnative.Unseen{}", std::process::id());
        let child = Child::start("child_launches_where_no_window_is_seen", &app_id);
        child.passed_by(std::time::Instant::now() + UNATTENDED * 2);
    }

    // Either way neither of the two ran: the launch failed, or the instance
    // took it while its window went.
    #[test]
    fn an_instance_that_ends_while_it_is_called_is_replaced() {
        let _exclusive = crate::native::harness::exclusive();
        for killed in [false, true] {
            let app_id = format!("dev.rustnative.Ending{killed}{}", std::process::id());
            let id = app_id.clone();
            let (listens, ready) = mpsc::channel();
            let ending = std::thread::spawn(move || {
                let (mutex, listener) = (claim(&id), listen(&id));
                assert!(mutex.is_some(), "nothing else runs");
                listens.send(()).unwrap();
                // The launch below waits for its answer by then.
                std::thread::sleep(Duration::from_millis(500));
                // From one that is killed, Windows takes the name and the window.
                drop((!killed).then(|| Instance { _mutex: mutex, listener }));
            });
            ready.recv().unwrap();
            let launched = launch(&app_id, "myapp://open/7");
            ending.join().unwrap();
            assert!(matches!(launched, Ok(Launch::Instance(_))), "killed {killed}: {launched:?}");
        }
        // One that ended after it was found and before it was called.
        let listener = listen(&format!("dev.rustnative.Ended{}", std::process::id()));
        drop(Instance { _mutex: None, listener });
        let taken = hand_over(listener, "myapp://open/7");
        assert!(matches!(taken, Ok(false)), "{taken:?}");
    }
}
