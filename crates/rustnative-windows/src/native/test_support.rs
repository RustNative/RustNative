//! Test-only support for creating throwaway real `HWND`s.
//!
//! Every test that needs a live window handle to exercise real Win32
//! behavior (not just data-structure logic) goes through
//! [`message_only_window`]: a **message-only window** (`HWND_MESSAGE` as
//! its parent — see Microsoft's documentation on message-only windows)
//! never has any on-screen presence and needs no display driver, so these
//! tests run the same way whether or not a display is attached — including
//! under Wine's "null" graphics driver, not only under a real display or
//! Xvfb. That matters because it means these tests are meaningfully
//! stronger than the crate's pre-existing single unit test
//! (`platform::tests::capabilities_only_advertise_realized_backend_features`,
//! which doesn't touch `native` at all): they exercise real `HWND`
//! lifetime, real `GetWindowLongPtrW`/`SetWindowLongPtrW` round-trips, and
//! real registry bookkeeping against handles Win32 itself issued, not
//! against hand-constructed test doubles.
//!
//! Each call registers its own uniquely named window class (via an atomic
//! counter) rather than reusing [`super::WINDOW_CLASS_NAME`]/
//! [`super::CONTAINER_CLASS_NAME`]: Rust's test harness runs tests in one
//! process, often concurrently, and `RegisterClassW` fails
//! (`ERROR_CLASS_ALREADY_EXISTS`) on a second registration of the same
//! class name — a per-test unique name sidesteps that instead of requiring
//! tests to coordinate a single shared registration.

use std::sync::atomic::{AtomicU32, Ordering};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::StationsAndDesktops::GetThreadDesktop;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetActiveWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, GW_HWNDNEXT, GW_OWNER,
    GetForegroundWindow, GetMessageW, GetTopWindow, GetWindow, GetWindowThreadProcessId,
    HWND_MESSAGE, IsWindowVisible, MSG, PostThreadMessageW, RegisterClassW, WM_QUIT, WNDCLASSW,
    WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use super::harness::NativeHarness;
use super::util::{active_window, focused_window, module_instance, wide};

static CLASS_COUNTER: AtomicU32 = AtomicU32::new(0);

unsafe extern "system" fn minimal_wndproc(
    hwnd: HWND,
    message: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    // SAFETY: forwarding every message to the default window procedure is
    // always valid; this test double implements no custom behavior.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// A throwaway, message-only `HWND` that is destroyed when this guard is
/// dropped, so a test cannot leak a window handle even if it panics after
/// creating one (`DestroyWindow` on drop; failure there is intentionally
/// ignored, matching [`super::registry::NativeObject::destroy`]'s own
/// "nothing left to report the failure to" reasoning for shutdown-path
/// cleanup).
pub(crate) struct TestWindow {
    pub(crate) hwnd: HWND,
    /// The harness lock, held from before the window exists until after it
    /// is destroyed, so a test that counts USER objects never sees it (M2).
    _exclusive: super::harness::Exclusive,
}

impl TestWindow {
    /// Creates a new message-only window with a freshly registered,
    /// uniquely named window class.
    ///
    /// # Panics
    ///
    /// Panics if class registration or window creation fails — both are
    /// treated as test infrastructure failures, not conditions under test.
    pub(crate) fn new() -> Self {
        Self::create(HWND_MESSAGE, 0)
    }

    /// Creates a visible, ordinary top-level window — for tests that need
    /// a window that can be *activated* (which a message-only window never
    /// can), such as a second window taking activation away from one under
    /// test.
    ///
    /// # Panics
    ///
    /// As [`Self::new`].
    pub(crate) fn new_top_level() -> Self {
        Self::create(std::ptr::null_mut(), WS_VISIBLE)
    }

    /// Creates a message-only window of this crate's own top-level class —
    /// for tests of code that must recognize this crate's windows (and only
    /// them). Its `WM_NCCREATE` receives no runtime, so its slot starts
    /// null.
    ///
    /// # Panics
    ///
    /// As [`Self::new`], or if the crate's window classes cannot be
    /// registered.
    pub(crate) fn top_level_class() -> Self {
        let exclusive = super::harness::exclusive();
        super::message_loop::register_window_classes(module_instance())
            .expect("registering this backend's window classes");
        let class_name = wide(super::WINDOW_CLASS_NAME);
        // SAFETY: the class was registered just above; `class_name`
        // outlives the call; `HWND_MESSAGE` makes a message-only window; a
        // null `lpParam` is what `window_proc`'s `WM_NCCREATE` handles as
        // "no runtime".
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                std::ptr::null(),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                module_instance(),
                std::ptr::null_mut(),
            )
        };
        assert!(!hwnd.is_null(), "CreateWindowExW failed for a top-level-class test window");
        Self { hwnd, _exclusive: exclusive }
    }

    fn create(parent: HWND, extra_style: u32) -> Self {
        let exclusive = super::harness::exclusive();
        let class_name = wide(format!(
            "rustnative-test-window-{}",
            CLASS_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let instance = module_instance();
        let class = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(minimal_wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        // SAFETY: `class` is a fully initialized `WNDCLASSW` with a
        // process-unique `lpszClassName` (via `CLASS_COUNTER`), so this
        // cannot collide with any other registration in this test binary.
        let atom = unsafe { RegisterClassW(&raw const class) };
        assert_ne!(atom, 0, "RegisterClassW failed for a test-only window class");

        // SAFETY: `class_name` was just registered above and outlives
        // this call; `HWND_MESSAGE` is Win32's documented sentinel parent
        // for a message-only window, which requires no display driver.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                std::ptr::null(),
                WS_OVERLAPPEDWINDOW | extra_style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                parent,
                std::ptr::null_mut(),
                instance,
                std::ptr::null_mut(),
            )
        };
        assert!(!hwnd.is_null(), "CreateWindowExW failed for a test-only message-only window");
        Self { hwnd, _exclusive: exclusive }
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        // SAFETY: `self.hwnd` was created by `Self::new` above and is not
        // shared with anything else; destroying it on drop is exactly the
        // ordinary RAII cleanup every other native window owner in this
        // crate performs.
        unsafe {
            DestroyWindow(self.hwnd);
        }
    }
}

/// A window that is not this thread's, as another program's are: while one is
/// there, a dialog of this thread that closes leaves the thread without an
/// active window, unless the program is in front. So it most likely is on
/// CI's runner.
///
/// Not measured: this program in front, and another one's window right behind
/// it. None is ever in front on a desktop that is not shown (`OWED.md`).
///
/// Made while a harness is, which holds the lock.
pub(crate) struct OtherProgram {
    thread: Option<std::thread::JoinHandle<()>>,
    id: u32,
}

impl OtherProgram {
    pub(crate) fn new() -> Self {
        let (tell, told) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let class = wide("STATIC");
            // SAFETY: a class of the system's and a text that outlive the
            // call; the window goes with this thread.
            let hwnd = unsafe {
                let (none, no_menu) = (std::ptr::null_mut(), std::ptr::null_mut());
                let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
                let (text, nothing) = (class.as_ptr(), std::ptr::null());
                CreateWindowExW(0, text, text, style, 0, 0, 400, 300, none, no_menu, none, nothing)
            };
            assert!(!hwnd.is_null(), "a window of another thread");
            // SAFETY: no arguments.
            tell.send(unsafe { GetCurrentThreadId() }).expect("the test waits");
            let mut message = MSG::default();
            // SAFETY: a writable message; this thread's windows have the
            // system's own procedures.
            while unsafe { GetMessageW(&raw mut message, std::ptr::null_mut(), 0, 0) } > 0 {
                // SAFETY: a message just taken off this thread's queue.
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::DispatchMessageW(
                        &raw const message,
                    )
                };
            }
        });
        let id = told.recv().expect("the window is there");
        assert!(another_program_shows(), "it shows");
        Self { thread: Some(thread), id }
    }
}

impl Drop for OtherProgram {
    fn drop(&mut self) {
        // SAFETY: plain values; the thread has a queue, as it has a window.
        unsafe { PostThreadMessageW(self.id, WM_QUIT, 0, 0) };
        let ended = self.thread.take().map(std::thread::JoinHandle::join);
        assert!(!matches!(ended, Some(Err(_))) || std::thread::panicking(), "it went on");
    }
}

/// Whether a window over nothing, and not of this thread, shows here.
fn another_program_shows() -> bool {
    // SAFETY: no arguments but null, the desktop.
    let mut at = unsafe { GetTopWindow(std::ptr::null_mut()) };
    // SAFETY: any handle values; one that is none is answered with null.
    unsafe {
        while !at.is_null() {
            let thread = GetWindowThreadProcessId(at, std::ptr::null_mut());
            let over = GetWindow(at, GW_OWNER);
            if thread != GetCurrentThreadId() && over.is_null() && IsWindowVisible(at) != 0 {
                return true;
            }
            at = GetWindow(at, GW_HWNDNEXT);
        }
    }
    false
}

/// Whether this thread has no active window and another program's window shows,
/// which is reason enough for it.
pub(crate) fn behind_another_program() -> bool {
    active_window().is_null() && another_program_shows()
}

/// Which window has what, for the message of a test that is red on a machine
/// nobody can look at.
pub(crate) fn who_has_what() -> String {
    // SAFETY: no arguments, and this thread; neither handle is to be closed.
    let (front, desktop) =
        unsafe { (GetForegroundWindow(), GetThreadDesktop(GetCurrentThreadId())) };
    format!(
        "in front {front:?}, active {:?}, the keyboard {:?}, another program's window shows: {}, \
         desktop {:?}",
        active_window(),
        focused_window(),
        another_program_shows(),
        super::harness::station_name(desktop).ok(),
    )
}

/// Comes back to `window` as a person does, if this program is behind another:
/// Windows makes the window active and gives it the keyboard.
pub(crate) fn come_back(harness: &mut NativeHarness, window: HWND) {
    if behind_another_program() {
        // SAFETY: a live window.
        unsafe { SetActiveWindow(window) };
        harness.pump();
    }
}

/// M2: a test window holds the USER-object lock from creation to drop, so
/// another thread's harness or counting test waits for it.
#[test]
fn a_test_window_holds_the_user_object_lock() {
    let window = TestWindow::new();
    let held = std::thread::spawn(|| {
        matches!(
            super::harness::harness_lock().try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        )
    })
    .join()
    .expect("the probing thread");
    assert!(held, "another thread took the lock while a test window was alive");
    drop(window);
}
