//! The Milestone 41 guarantees on the Windows backend (`docs/guarantees.md`):
//! the shared suites from `rustnative-conformance`, run through the native
//! harness, and the guarantees only a real host can answer — the GDI/USER
//! leak gate, the host's modal loops, fidelity to the system's own
//! controls and settings, and text through the system's own stack.

use std::time::{Duration, Instant};

use rustnative_conformance::host::{ConformanceHost, Driver, Means, Offer, Unsupported};
use rustnative_core::{
    AccessibleAction, Application, Component, Composition, KeyCode, KeyModifiers, Lifecycle,
    ManualFrameClock, MotionPreference, Rect, Size, Window, WindowId,
};
use windows::Win32::UI::Accessibility::{IUIAutomationInvokePattern, UIA_InvokePatternId};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseWindowStation, CreateWindowStationW, GetProcessWindowStation, HWINSTA, OpenWindowStationW,
    SetProcessWindowStation,
};
use windows_sys::Win32::UI::Controls::EM_SETSEL;
use windows_sys::Win32::UI::Input::Ime::{
    CPS_COMPLETE, ImmGetContext, ImmNotifyIME, ImmReleaseContext, ImmSetCompositionStringW,
    NI_COMPOSITIONSTR, SCS_SETSTR,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyboardState, IsWindowEnabled, SetActiveWindow, SetFocus, SetKeyboardState,
    VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_F1, VK_F4, VK_LEFT, VK_MENU, VK_RETURN, VK_RIGHT, VK_SHIFT,
    VK_SPACE, VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowRect, IsWindowVisible, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND,
    PostMessageW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SendMessageW, SetWindowPos, WM_CHAR,
    WM_COPY, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NULL, WM_PASTE, WM_POWERBROADCAST,
};

use super::context::root_window;
use super::dpi;
use super::harness::{NativeHarness, station_name};
use super::input::read_only::is_open;
use super::input_integration::client_point;
use super::registry::NativeObject;
use super::uia_integration::{element, with_client};
use super::util::{focus_window, focused_window};
use super::value_driver;

/// The native harness as a conformance host.
struct WindowsHost;

struct WindowsDriver<'a> {
    harness: &'a mut NativeHarness,
    /// What the primary window's animations are timed by.
    frames: ManualFrameClock,
}

impl<'a> WindowsDriver<'a> {
    fn new(harness: &'a mut NativeHarness) -> Self {
        let frames = ManualFrameClock::new();
        let clock = Box::new(frames.clone());
        harness.with_runtime_mut(WindowId::PRIMARY, |runtime| runtime.animation.set_clock(clock));
        Self { harness, frames }
    }
}

/// The process on a window station of its logon session's that is not the
/// person's, until dropped. A clipboard belongs to a window station, so what
/// the process copies and pastes meanwhile is not theirs; the windows stay
/// where they are.
struct OwnClipboard {
    persons: HWINSTA,
    own: HWINSTA,
}

impl OwnClipboard {
    fn new() -> Self {
        /// `WINSTA_ALL_ACCESS`.
        const ALL_ACCESS: u32 = 0x037F;
        // SAFETY: a null name is the logon session's own station, made if it
        // is not there; null attributes are the default ones.
        let own =
            unsafe { CreateWindowStationW(std::ptr::null(), 0, ALL_ACCESS, std::ptr::null()) };
        Self::on(own)
    }

    /// The process on `own`, whose handle this closes, unless that is the
    /// station it is on already.
    fn on(own: HWINSTA) -> Self {
        assert!(!own.is_null(), "a window station: {}", std::io::Error::last_os_error());
        // SAFETY: no arguments; the handle is the process's and is not closed.
        let persons = unsafe { GetProcessWindowStation() };
        // From here on `Drop` puts the person's back.
        let this = Self { persons, own };
        // By their names: one station can have two handles.
        let names = [own, persons].map(|station| station_name(station).expect("its name"));
        assert_ne!(names[0], names[1], "it is not the person's");
        // SAFETY: `own` is a live window station handle.
        let switched = unsafe { SetProcessWindowStation(own) } != 0;
        assert!(switched, "using it: {}", std::io::Error::last_os_error());
        this
    }
}

// U51k second review 9: the handles were compared, and two handles of one
// station differ. Nothing here opens a clipboard.
#[test]
fn a_second_handle_to_the_persons_window_station_is_not_a_station_of_our_own() {
    /// `WINSTA_READATTRIBUTES | WINSTA_ACCESSCLIPBOARD`.
    const ACCESS: u32 = 0x0006;
    let _exclusive = super::harness::exclusive();
    // SAFETY: no arguments; the handle is the process's and is not closed.
    let persons = unsafe { GetProcessWindowStation() };
    let name: Vec<u16> =
        station_name(persons).expect("its name").encode_utf16().chain([0]).collect();
    // SAFETY: `name` is terminated and lives through the call.
    let second = unsafe { OpenWindowStationW(name.as_ptr(), 0, ACCESS) };
    assert!(!second.is_null() && second != persons, "{}", std::io::Error::last_os_error());
    let refused = std::panic::catch_unwind(|| drop(OwnClipboard::on(second)));
    let refused = refused.expect_err("its clipboard would be the person's");
    let why = refused.downcast_ref::<String>().map_or("", String::as_str);
    assert!(why.contains("it is not the person's"), "{why}");
    // SAFETY: no arguments.
    assert_eq!(unsafe { GetProcessWindowStation() }, persons);
}

impl Drop for OwnClipboard {
    fn drop(&mut self) {
        // SAFETY: both are live window station handles; `own` is closed once,
        // and only when the process no longer uses it.
        let back = unsafe {
            SetProcessWindowStation(self.persons) != 0 && CloseWindowStation(self.own) != 0
        };
        assert!(
            back || std::thread::panicking(),
            "back to the person's window station: {}",
            std::io::Error::last_os_error()
        );
    }
}

impl WindowsDriver<'_> {
    /// The field `key`, with the keyboard and its caret at the end.
    fn caret_at_the_end(&mut self, key: &str) -> HWND {
        let field = self.harness.expect_control(WindowId::PRIMARY, key);
        // SAFETY: a live window of this thread.
        unsafe { SetFocus(field) };
        // Past the end is the end.
        self.harness.send(field, EM_SETSEL, 0x7FFF, 0x7FFF);
        field
    }

    /// Has Windows' own input-method manager compose `preedit`, then `commit`,
    /// in `field`, and commit it. Whether there is one for that field: Windows
    /// takes it from one that is read only, and from a masked one.
    fn compose_in(&mut self, field: HWND, preedit: &str, commit: &str) -> bool {
        for text in [preedit, commit] {
            let units: Vec<u16> = text.encode_utf16().collect();
            let bytes = u32::try_from(std::mem::size_of_val(units.as_slice())).expect("short");
            // SAFETY: the context is the live field's and is released; `units`
            // is `bytes` long, and there is no reading string.
            let set = unsafe {
                let context = ImmGetContext(field);
                let text = units.as_ptr().cast();
                let set =
                    ImmSetCompositionStringW(context, SCS_SETSTR, text, bytes, std::ptr::null(), 0);
                ImmReleaseContext(field, context);
                set
            };
            self.harness.pump();
            if set == 0 {
                return false;
            }
        }
        // SAFETY: as above.
        let committed = unsafe {
            let context = ImmGetContext(field);
            let committed = ImmNotifyIME(context, NI_COMPOSITIONSTR, CPS_COMPLETE, 0);
            ImmReleaseContext(field, context);
            committed
        };
        self.harness.pump();
        committed != 0
    }
}

fn screen_rect(hwnd: HWND) -> RECT {
    let mut rect = RECT::default();
    // SAFETY: `hwnd` is a live window of this thread; `rect` is writable.
    unsafe { GetWindowRect(hwnd, &raw mut rect) };
    rect
}

impl WindowsDriver<'_> {
    /// Sends `strokes` of `key`, each a message and its `lParam`, with
    /// `modifiers` down.
    fn strike(
        &mut self,
        key: KeyCode,
        modifiers: KeyModifiers,
        strokes: &[(u32, isize)],
    ) -> Result<(), Unsupported> {
        let virtual_key: u16 = match key {
            KeyCode::Tab => VK_TAB,
            KeyCode::Enter => VK_RETURN,
            KeyCode::Space => VK_SPACE,
            KeyCode::Escape => VK_ESCAPE,
            KeyCode::ArrowDown => VK_DOWN,
            KeyCode::ArrowUp => VK_UP,
            KeyCode::ArrowLeft => VK_LEFT,
            KeyCode::ArrowRight => VK_RIGHT,
            KeyCode::Character(character) if character.is_ascii_alphanumeric() => {
                u16::from(character.to_ascii_uppercase() as u8)
            }
            KeyCode::Function(number @ 1..=24) => VK_F1 + u16::from(number) - 1,
            _ => return Err(Unsupported),
        };
        if modifiers.meta {
            return Err(Unsupported);
        }
        // Posted messages carry no modifier state: `GetKeyState` reads this
        // thread's keyboard state, which a real press of each modifier
        // would have set, so it is set for the press and restored.
        let mut saved = [0_u8; 256];
        // SAFETY: `saved` is the 256-byte buffer the call requires.
        unsafe { GetKeyboardState(saved.as_mut_ptr()) };
        let mut held = saved;
        for (on, modifier) in
            [(modifiers.shift, VK_SHIFT), (modifiers.ctrl, VK_CONTROL), (modifiers.alt, VK_MENU)]
        {
            if on {
                held[usize::from(modifier)] = 0x80;
            }
        }
        // SAFETY: as above; affects only this thread's view of the keyboard.
        unsafe { SetKeyboardState(held.as_ptr()) };
        // As Windows does it: to what has the keyboard, if that is in the window.
        // Not the same for both, where the press took it elsewhere.
        let window = self.harness.hwnd(WindowId::PRIMARY);
        for &(message, flags) in strokes {
            let at = focused_window();
            let at = if root_window(at) == window { at } else { window };
            self.harness.post(at, message, usize::from(virtual_key), flags);
        }
        self.harness.pump();
        // SAFETY: restores the state saved above.
        unsafe { SetKeyboardState(saved.as_ptr()) };
        Ok(())
    }
}

impl Driver for WindowsDriver<'_> {
    // The messages a mouse sends, to the control itself: it takes the
    // keyboard, as under a person's, and then says that it was clicked. (To
    // our own window only; the mouse stays where it is.) Both are in the
    // queue before either is handled: a move of the real mouse comes after
    // them, and cannot take the press away in between.
    fn click(&mut self, key: &str) {
        let control = self.harness.expect_control(WindowId::PRIMARY, key);
        let mut client = RECT::default();
        // SAFETY: a live window of this thread, and a writable rectangle.
        unsafe { GetClientRect(control, &raw mut client) };
        let middle = client_point(client.right / 2, client.bottom / 2);
        // Asked before the click, which may take the control away.
        // SAFETY: a live window of this thread.
        let usable = unsafe { IsWindowEnabled(control) != 0 && IsWindowVisible(control) != 0 };
        // SAFETY: a live window of this thread; neither message carries a
        // pointer.
        let posted = unsafe { PostMessageW(control, WM_LBUTTONDOWN, 0x0001, middle) };
        assert!(posted != 0, "the press is in the queue");
        self.harness.post(control, WM_LBUTTONUP, 0, middle);
        if !usable {
            // A control that Windows keeps from the mouse may say nothing of
            // it; one that says it was clicked all the same is refused too.
            self.harness.click(WindowId::PRIMARY, key);
        }
    }

    fn type_text(&mut self, key: &str, text: &str) {
        let field = self.harness.expect_control(WindowId::PRIMARY, key);
        // One `WM_CHAR` per UTF-16 unit, sent to the EDIT control itself —
        // the control inserts it and raises `EN_CHANGE`, as for a keystroke.
        for unit in text.encode_utf16() {
            self.harness.send(field, WM_CHAR, usize::from(unit), 1);
            self.harness.pump();
        }
    }

    fn scroll(&mut self, key: &str, dy: i32) {
        let viewport = screen_rect(self.harness.expect_control(WindowId::PRIMARY, key));
        let (x, y) = (viewport.left + 5, viewport.top + 5);
        #[allow(
            clippy::cast_sign_loss,
            clippy::cast_possible_wrap,
            reason = "the documented WM_MOUSEWHEEL layout: two 16-bit coordinates in one LPARAM"
        )]
        let lparam = ((((y as u32) & 0xFFFF) << 16) | ((x as u32) & 0xFFFF)) as isize;
        // One detent (-120, scrolling down) moves 40 px.
        let wparam = (u32::from(0xFF88_u16) << 16) as usize;
        let window = self.harness.hwnd(WindowId::PRIMARY);
        for _ in 0..(dy / 40).max(1) {
            self.harness.post(window, WM_MOUSEWHEEL, wparam, lparam);
        }
        self.harness.pump();
    }

    fn scroll_offset(&self, key: &str) -> i32 {
        // Read from the windows themselves: how far the container's first
        // child has moved up inside it (L4-F17).
        let (container, first) = self.harness.with_runtime(WindowId::PRIMARY, |runtime| {
            let renderer = &runtime.renderer;
            let node = renderer
                .snapshot
                .nodes()
                .find(|node| node.id.local_key().as_deref() == Some(key))
                .unwrap_or_else(|| panic!("no `{key}` to read"));
            let child = renderer
                .snapshot
                .nodes()
                .find(|child| child.parent == Some(node.id) && child.index == 0)
                .unwrap_or_else(|| panic!("`{key}` has no child to measure its scroll by"));
            let hwnd = |id| renderer.registry.get(id).map(NativeObject::hwnd);
            (hwnd(node.id), hwnd(child.id))
        });
        let (Some(container), Some(first)) = (container, first) else {
            panic!("`{key}` or its first child has no window");
        };
        screen_rect(container).top - screen_rect(first).top
    }

    // What moves does so by the driver's own clock, so that a machine that
    // stands still for a second takes no second from it. The frames are the
    // frame driver's.
    fn advance(&mut self, duration: Duration) {
        self.frames.advance(duration);
        let until = Instant::now() + duration;
        while Instant::now() < until {
            self.harness.pump();
            std::thread::sleep(Duration::from_millis(5));
        }
        self.harness.pump();
        let late = Instant::now() + Duration::from_secs(20);
        while !self.harness.with_runtime(WindowId::PRIMARY, |runtime| runtime.animation.is_drawn())
        {
            assert!(Instant::now() < late, "no frame came for what moves");
            std::thread::sleep(Duration::from_millis(1));
            self.harness.pump();
        }
    }

    fn realized_objects(&self) -> usize {
        self.harness.with_runtime(WindowId::PRIMARY, |runtime| runtime.renderer.registry.len())
    }

    fn press(&mut self, key: KeyCode, modifiers: KeyModifiers) -> Result<(), Unsupported> {
        self.strike(key, modifiers, &[(WM_KEYDOWN, 0), (WM_KEYUP, 0xC000_0001)])
    }

    // As Windows sends a key that is held down: bit 30 says that it was down.
    fn hold(&mut self, key: KeyCode, modifiers: KeyModifiers) -> Result<(), Unsupported> {
        let again = (WM_KEYDOWN, 1 << 30);
        let strokes = [(WM_KEYDOWN, 0), again, again, again, (WM_KEYUP, 0xC000_0001)];
        self.strike(key, modifiers, &strokes)
    }

    fn open_list(&mut self, key: &str) -> Result<(), Unsupported> {
        let list = self.harness.expect_control(WindowId::PRIMARY, key);
        focus_window(list);
        self.harness.post(list, WM_KEYDOWN, usize::from(VK_F4), 0);
        self.harness.post(list, WM_KEYUP, usize::from(VK_F4), 0xC000_0001);
        Ok(())
    }

    fn list_is_open(&self, key: &str) -> Result<bool, Unsupported> {
        Ok(is_open(self.harness.expect_control(WindowId::PRIMARY, key)))
    }

    fn focused(&self) -> Result<Option<String>, Unsupported> {
        // SAFETY: `GetFocus` takes no arguments.
        let focus = unsafe { GetFocus() };
        Ok(self.harness.with_runtime(WindowId::PRIMARY, |runtime| {
            let renderer = &runtime.renderer;
            renderer
                .snapshot
                .nodes()
                .find(|node| renderer.registry.get(node.id).map(NativeObject::hwnd) == Some(focus))
                .and_then(|node| node.id.local_key())
        }))
    }

    fn request_close(&mut self) -> Result<bool, Unsupported> {
        self.harness.request_close(WindowId::PRIMARY);
        Ok(self.harness.is_destroyed(WindowId::PRIMARY))
    }

    // U38 fix round 1 (review H1): the window is really resized, so Windows
    // itself sends the `WM_SIZE` the backend reads, as when a person drags
    // the frame.
    fn resize(&mut self, size: Size) -> Result<(), Unsupported> {
        let window = self.harness.hwnd(WindowId::PRIMARY);
        let dpi = dpi::dpi_of(window);
        let outer = screen_rect(window);
        let mut client = RECT::default();
        // SAFETY: `window` is live; `client` is writable.
        unsafe { GetClientRect(window, &raw mut client) };
        // The frame: what the window is beyond its client area.
        let frame_x = (outer.right - outer.left) - (client.right - client.left);
        let frame_y = (outer.bottom - outer.top) - (client.bottom - client.top);
        let width = dpi::to_device(i32::try_from(size.width).unwrap_or(i32::MAX), dpi) + frame_x;
        let height = dpi::to_device(i32::try_from(size.height).unwrap_or(i32::MAX), dpi) + frame_y;
        // SAFETY: `window` is live; plain values.
        unsafe {
            SetWindowPos(
                window,
                std::ptr::null_mut(),
                0,
                0,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE,
            )
        };
        self.harness.pump();
        Ok(())
    }

    // The power broadcast Windows sends before sleep and after waking,
    // through the production window procedure (`message_loop.rs`).
    fn lifecycle(&mut self, lifecycle: Lifecycle) -> Result<(), Unsupported> {
        let event = match lifecycle {
            Lifecycle::Suspending => PBT_APMSUSPEND,
            Lifecycle::Resuming => PBT_APMRESUMEAUTOMATIC,
            _ => return Err(Unsupported),
        };
        let window = self.harness.hwnd(WindowId::PRIMARY);
        self.harness.send(window, WM_POWERBROADCAST, event as usize, 0);
        Ok(())
    }

    // A press, a move and a release posted to the node's window, in its
    // client coordinates (device pixels), as `input_integration.rs` drives
    // pointer input.
    fn drag(&mut self, key: &str, dx: i32, dy: i32) -> Result<(), Unsupported> {
        let target = self.harness.expect_control(WindowId::PRIMARY, key);
        let device = |value: i32| dpi::to_device(value, dpi::dpi_of(target));
        let (x, y) = (device(10), device(10));
        let (to_x, to_y) = (x + device(dx), y + device(dy));
        self.harness.post(target, WM_LBUTTONDOWN, 0x0001, client_point(x, y));
        self.harness.post(target, WM_MOUSEMOVE, 0x0001, client_point(to_x, to_y));
        self.harness.post(target, WM_LBUTTONUP, 0, client_point(to_x, to_y));
        Ok(())
    }

    // The move Windows posts when a pointer comes over the node's window, as
    // for `drag`. Whether hover ends when the pointer goes is up to where the
    // real one is: `native_pointer_hover_follows_the_real_cursor`.
    fn hover(&mut self, key: &str) -> Result<(), Unsupported> {
        let target = self.harness.expect_control(WindowId::PRIMARY, key);
        self.harness.post(target, WM_MOUSEMOVE, 0, client_point(10, 10));
        self.harness.pump();
        Ok(())
    }

    // `WM_PASTE`, which an `EDIT` sends itself for Ctrl+V: it reads the
    // clipboard, a copy of `text` made for it on a window station that is not
    // the person's.
    fn paste(&mut self, key: &str, text: &str) -> Result<(), Unsupported> {
        let field = self.caret_at_the_end(key);
        {
            let _own = OwnClipboard::new();
            crate::ffi::Clipboard::open()
                .and_then(|clipboard| crate::ffi::Clipboard::set_text(&clipboard, text))
                .unwrap_or_else(|error| panic!("copying `{text}`: {error}"));
            // SAFETY: a live window of this thread; `WM_PASTE` has no
            // arguments.
            unsafe { SendMessageW(field, WM_PASTE, 0, 0) };
        }
        self.harness.pump();
        Ok(())
    }

    // Through Windows' own input-method manager: it keeps the composition and
    // sends the field `WM_IME_STARTCOMPOSITION`, `WM_IME_COMPOSITION` and what
    // follows, as for an installed input method, whose keys and candidates
    // are not covered (`OWED.md`).
    fn compose(&mut self, key: &str, preedit: &str, commit: &str) -> Result<(), Unsupported> {
        let field = self.caret_at_the_end(key);
        assert!(
            self.compose_in(field, preedit, commit),
            "Windows' input-method manager took no composition"
        );
        Ok(())
    }

    // The preference alone is set: the frames are the backend's own, from its
    // driver thread and its real clock.
    fn set_motion(&mut self, motion: MotionPreference) -> Result<(), Unsupported> {
        self.harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
            runtime.animation.set_motion_preference(motion);
            runtime.with_application(|application| application.set_motion_preference(motion));
        });
        Ok(())
    }

    fn top(&self, key: &str) -> Result<i32, Unsupported> {
        Ok(screen_rect(self.harness.expect_control(WindowId::PRIMARY, key)).top)
    }

    fn frame(&self, key: &str) -> Result<Rect, Unsupported> {
        let on_screen = screen_rect(self.harness.expect_control(WindowId::PRIMARY, key));
        let RECT { left, top, right, bottom } = on_screen;
        Ok(Rect::new(left, top, right - left, bottom - top))
    }

    // What `ime::handle` says to core of an input method's messages, whose
    // text only an installed one can supply. As there, core hears of the
    // focus first.
    fn input_method(&mut self, key: &str, step: Composition) -> Result<(), Unsupported> {
        let target = Some(NodeId::from_key(key));
        self.harness
            .with_runtime_mut(WindowId::PRIMARY, |runtime| {
                super::input::sync_focus(runtime);
                runtime.dispatch(Event::Composition { target, composition: step })
            })
            .unwrap_or_else(|error| panic!("an input-method step in `{key}`: {error}"));
        self.harness.pump();
        Ok(())
    }

    // UI Automation's Invoke pattern, called from a client thread exactly
    // as a screen reader calls it (`uia_integration.rs`).
    fn accessibility_action(
        &mut self,
        key: &str,
        action: AccessibleAction,
    ) -> Result<(), Unsupported> {
        if !matches!(action, AccessibleAction::Invoke) {
            return Err(Unsupported);
        }
        let target = self.harness.expect_control(WindowId::PRIMARY, key) as usize;
        let name = key.to_owned();
        with_client(self.harness, move |automation| {
            let element = element(automation, target);
            // SAFETY: plain UI Automation client calls on a live element.
            unsafe {
                let invoke: IUIAutomationInvokePattern = element
                    .GetCurrentPatternAs(UIA_InvokePatternId)
                    .unwrap_or_else(|error| panic!("`{name}` offers no Invoke pattern: {error}"));
                invoke.Invoke().unwrap_or_else(|error| panic!("invoking `{name}`: {error}"));
            }
        });
        self.harness.pump();
        Ok(())
    }

    // To the control's own window, which takes messages while it is disabled
    // or hidden: the notification of a click, a key press, and a character
    // (an EDIT inserts one, disabled or not).
    fn offer(&mut self, key: &str, input: Offer) -> Result<(), Unsupported> {
        let Some(target) = self.harness.control(WindowId::PRIMARY, key) else { return Ok(()) };
        match input {
            Offer::Click => self.harness.click(WindowId::PRIMARY, key),
            Offer::Key(character) => {
                // SAFETY: `target` is a live window of this thread; Windows
                // refuses a disabled one the focus.
                unsafe { SetFocus(target) };
                let virtual_key = usize::from(character.to_ascii_uppercase() as u8);
                self.harness.post(target, WM_KEYDOWN, virtual_key, 0);
                self.harness.post(target, WM_KEYUP, virtual_key, 0);
            }
            Offer::Text(character) => {
                self.harness.send(target, WM_CHAR, usize::from(character as u8), 1);
            }
            Offer::Invoke => {
                let target = target as usize;
                with_client(self.harness, move |automation| {
                    // SAFETY: plain UI Automation client calls on a live
                    // window; Windows' provider refuses at a disabled one,
                    // and may offer none at a hidden one.
                    unsafe {
                        let invoke = automation
                            .ElementFromHandle(windows::Win32::Foundation::HWND(target as _))
                            .and_then(|element| {
                                element.GetCurrentPatternAs::<IUIAutomationInvokePattern>(
                                    UIA_InvokePatternId,
                                )
                            });
                        if let Ok(invoke) = invoke {
                            drop(invoke.Invoke());
                        }
                    }
                });
            }
        }
        self.harness.pump();
        Ok(())
    }

    fn change(&mut self, key: &str, means: Means) -> Result<(), Unsupported> {
        let node = value_driver::node(self.harness, key);
        match means {
            Means::Keyboard => value_driver::by_keys(self.harness, key),
            Means::Pointer => value_driver::by_mouse(self.harness, key),
            Means::Assistive => value_driver::by_a_client(self.harness, key),
            Means::Paste if value_driver::is_text(&node) => self.paste(key, "c"),
            Means::InputMethod if value_driver::is_text(&node) => {
                let field = self.caret_at_the_end(key);
                let composed = self.compose_in(field, "k", "c");
                if node.masked && !composed {
                    return Err(Unsupported);
                }
                assert!(composed || node.accessibility.is_read_only(), "`{key}` took none");
                Ok(())
            }
            Means::Paste | Means::InputMethod => Err(Unsupported),
        }
    }

    fn shown(&self, key: &str) -> Result<String, Unsupported> {
        Ok(value_driver::shown(self.harness, key))
    }

    // `WM_COPY`, which an `EDIT` sends itself for Ctrl+C, on the same station
    // as a paste.
    fn copied(&mut self, key: &str) -> Result<String, Unsupported> {
        let field = self.caret_at_the_end(key);
        self.harness.send(field, EM_SETSEL, 0, -1);
        let _own = OwnClipboard::new();
        // SAFETY: a live window of this thread; `WM_COPY` has no arguments.
        unsafe { SendMessageW(field, WM_COPY, 0, 0) };
        let copied = crate::ffi::Clipboard::open()
            .and_then(|clipboard| crate::ffi::Clipboard::text(&clipboard))
            .unwrap_or_else(|error| panic!("what was copied from `{key}`: {error}"));
        Ok(copied.unwrap_or_default())
    }

    fn told_read_only(&self, key: &str) -> Result<bool, Unsupported> {
        Ok(value_driver::told_read_only(self.harness, key))
    }
}

impl ConformanceHost for WindowsHost {
    fn name(&self) -> &'static str {
        "windows"
    }

    fn run<C, F>(&mut self, window: Window, root: F, script: &mut dyn FnMut(&mut dyn Driver))
    where
        C: Component,
        F: Fn() -> C + 'static,
    {
        let mut application = Application::new(root(), window);
        // SAFETY: `application` is declared before the harness and outlives
        // it (the harness is dropped at the end of this scope, first).
        let mut harness = unsafe { NativeHarness::attach(&mut application) };
        script(&mut WindowsDriver::new(&mut harness));
    }
}

#[test]
#[ignore = "a UI Automation client's call sends real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn the_shared_guarantee_suites_hold_on_windows() {
    rustnative_conformance::suites::all(&mut WindowsHost);
}

// ---------------------------------------------------------------------------
// Native-object lifetime: the GDI/USER leak gate
// ---------------------------------------------------------------------------

use std::cell::RefCell;
use std::rc::Rc;

use rustnative_core::environment::keys;
use rustnative_core::{
    AnimatedProperty, AnimatedValue, Animation, AnimationRequests, ColumnStyle, ComponentContext,
    Contrast, Event, LayoutStyle, Node, NodeId, Overflow, SizeMode, Transition, classes,
};
use windows_sys::Win32::Graphics::Gdi::{
    COLOR_WINDOW, COLOR_WINDOWTEXT, CreateCompatibleDC, DeleteDC, GetBkColor, GetObjectW,
    GetSysColor, GetTextColor, GetTextExtentPoint32W, HGDIOBJ, LOGFONTW, SelectObject,
};
use windows_sys::Win32::System::Threading::{
    GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources, GetProcessHandleCount,
};
use windows_sys::Win32::UI::Controls::EM_POSFROMCHAR;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, EndMenu, GetClassNameW, GetWindowTextLengthW,
    GetWindowTextW, KillTimer, MF_STRING, SC_SIZE, SetTimer, TPM_RETURNCMD, TrackPopupMenu,
    UISF_HIDEFOCUS, WM_CANCELMODE, WM_COMMAND, WM_CTLCOLORSTATIC, WM_GETFONT, WM_QUERYUISTATE,
    WM_SYSCOMMAND,
};

/// The GDI objects, USER objects, and kernel handles this process has.
fn host_resources() -> [u32; 3] {
    let mut handles = 0;
    // SAFETY: the pseudo-handle for this process, documented flags, and a
    // writable count.
    unsafe {
        let process = GetCurrentProcess();
        assert_ne!(GetProcessHandleCount(process, &raw mut handles), 0);
        [GetGuiResources(process, GR_GDIOBJECTS), GetGuiResources(process, GR_USEROBJECTS), handles]
    }
}

struct Churn {
    showing: bool,
}

impl Component for Churn {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { showing: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let mut children = vec![Node::button("toggle", "Toggle")];
        if self.showing {
            children.push(
                Node::column(
                    "panel",
                    (0..10).map(|index| {
                        Node::label(format!("item-{index}"), format!("Item {index}"))
                            .with_class(classes!("font-bold text-sm bg-sky-100 text-sky-900"))
                    }),
                )
                .with_class(classes!("bg-white border-sky-300 rounded-lg")),
            );
        }
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { target } if target == NodeId::from_key("toggle")) {
            self.showing = !self.showing;
        }
    }
}

/// Mounting and unmounting a styled subtree — windows, fonts, window
/// regions — a hundred times returns the process's GDI objects, USER
/// objects, and kernel handles to where they were: every native resource is
/// released with its node.
#[test]
fn gdi_and_user_objects_return_to_baseline() {
    // The counts are the process's, so it is one that runs nothing else: the
    // other tests' threads, sockets and files are kernel handles too.
    let _exclusive = super::harness::exclusive();
    let child = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", "native::guarantees_integration::objects_return_in_a_process_alone"])
        .args(["--nocapture", "--test-threads=1"])
        .env(ALONE, "1")
        .output()
        .expect("running it");
    let said = String::from_utf8_lossy(&child.stdout);
    let error = String::from_utf8_lossy(&child.stderr);
    assert!(child.status.success() && said.contains("1 passed"), "{said}\n{error}");
}

const ALONE: &str = "RUSTNATIVE_MEASURE_ALONE";

/// What the test above runs. Not a test of its own.
#[test]
fn objects_return_in_a_process_alone() {
    if std::env::var_os(ALONE).is_none() {
        return;
    }
    let mut application = Application::new(Churn::new(()), window());
    // SAFETY: `application` outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let mut cycles = |count| {
        for _ in 0..count {
            harness.click(WindowId::PRIMARY, "toggle");
            harness.click(WindowId::PRIMARY, "toggle");
        }
        host_resources()
    };
    // What is kept by design (the measuring fonts), and what Windows itself
    // makes at first use, is made by now.
    let before = cycles(10);
    let halfway = cycles(50);
    let after = cycles(50);
    let counted = format!(
        "GDI, USER, and kernel handles: {before:?} before, {halfway:?} after 50 cycles, \
         {after:?} after 100"
    );
    assert!(after[0] <= before[0] && after[1] <= before[1], "{counted}");
    // Windows makes kernel handles of its own at a time of its own: 30
    // seconds after the start its thread pool starts another thread, with an
    // event, whatever this process does. That falls into one half; what a
    // cycle leaves behind is in both.
    assert!(halfway[2] <= before[2] || after[2] <= halfway[2], "{counted}");
}

// ---------------------------------------------------------------------------
// Modal operations
// ---------------------------------------------------------------------------

type Log = Rc<RefCell<Vec<&'static str>>>;

struct Busy {
    log: Log,
    animations: Option<AnimationRequests>,
    started: bool,
}

impl Component for Busy {
    type Props = Log;
    type Message = &'static str;
    fn new(log: Log) -> Self {
        Self { log, animations: None, started: false }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn view(&self) -> Node {
        Node::column("root", [Node::button("start", "Start"), Node::label("moving", "Moving")])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, &'static str>) -> Node {
        self.animations = Some(context.animations());
        if self.started {
            context.effect("work", (), |effects| {
                let delay = effects.sleep(Duration::from_millis(60));
                effects.spawn(async move {
                    delay.await;
                    "task"
                });
                Box::new(|| {})
            });
        }
        self.view()
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } if target == NodeId::from_key("start") => {
                self.started = true;
                if let Some(animations) = &self.animations {
                    animations.animate(
                        "moving",
                        Animation::new(
                            AnimatedProperty::Opacity,
                            AnimatedValue::Scalar(rustnative_core::input::Scalar::new(0.2)),
                            Transition::new(Duration::from_millis(120)),
                        ),
                    );
                }
            }
            Event::AnimationFinished { .. } => self.log.borrow_mut().push("animation"),
            _ => {}
        }
    }
    fn message(&mut self, message: &'static str) {
        self.log.borrow_mut().push(message);
    }
}

/// What [`tick`] does inside a modal loop.
struct Inside {
    log: Log,
    /// The button that starts the work, until it is pressed.
    start: Option<HWND>,
    until: Instant,
    end: Box<dyn Fn()>,
}

thread_local! {
    static INSIDE: RefCell<Option<Inside>> = const { RefCell::new(None) };
}

/// Has [`tick`] called inside the modal loop that this thread enters next:
/// it presses `start` there, and calls `end` once the work and the animation
/// that this starts have arrived, or after a time in which they always would.
fn inside_the_next_loop(log: &Log, start: HWND, end: impl Fn() + 'static) {
    let until = Instant::now() + Duration::from_secs(20);
    let inside = Inside { log: log.clone(), start: Some(start), until, end: Box::new(end) };
    INSIDE.with(|kept| *kept.borrow_mut() = Some(inside));
    // SAFETY: a timer of this thread, which `tick` kills.
    unsafe { SetTimer(std::ptr::null_mut(), 0, 10, Some(tick)) };
}

unsafe extern "system" fn tick(_: HWND, _: u32, timer: usize, _: u32) {
    let start = INSIDE.with(|inside| inside.borrow_mut().as_mut()?.start.take());
    if let Some(button) = start {
        // SAFETY: a live control of this thread, and its own notification.
        unsafe {
            let parent = windows_sys::Win32::UI::WindowsAndMessaging::GetParent(button);
            SendMessageW(parent, WM_COMMAND, 0, button as isize);
        }
    }
    let done = INSIDE.with(|inside| {
        inside.borrow_mut().take_if(|inside| {
            let log = inside.log.borrow();
            let arrived = log.contains(&"task") && log.contains(&"animation");
            arrived || Instant::now() > inside.until
        })
    });
    if let Some(inside) = done {
        // SAFETY: this timer, of this thread.
        unsafe { KillTimer(std::ptr::null_mut(), timer) };
        (inside.end)();
    }
}

/// While the host runs its own modal loop — here the popup-menu loop —
/// animations keep ticking and scheduled work keeps completing: both reach
/// the component before the menu closes.
#[test]
fn the_application_keeps_running_inside_a_menu_loop() {
    let log = Log::default();
    let mut application = Application::new(Busy::new(log.clone()), window());
    // SAFETY: `application` outlives the harness.
    let harness = unsafe { NativeHarness::attach(&mut application) };
    let window = harness.hwnd(WindowId::PRIMARY);
    let start = harness.expect_control(WindowId::PRIMARY, "start");
    let item = super::util::wide("Nothing");
    inside_the_next_loop(&log, start, || {
        // SAFETY: ends this thread's menu mode.
        unsafe { EndMenu() };
    });
    // SAFETY: a popup menu owned by this test, tracked on this thread's
    // window, ended from inside its loop, and destroyed.
    unsafe {
        let menu = CreatePopupMenu();
        AppendMenuW(menu, MF_STRING, 1, item.as_ptr());
        TrackPopupMenu(menu, TPM_RETURNCMD, 10, 10, 0, window, std::ptr::null());
        DestroyMenu(menu);
    }
    // Read before pumping anything: what is here arrived inside the loop.
    let seen = log.borrow().clone();
    assert!(seen.contains(&"task"), "the scheduled task completed inside the menu loop: {seen:?}");
    assert!(seen.contains(&"animation"), "the animation finished inside the menu loop: {seen:?}");
}

/// The same inside the window's own size loop.
#[test]
fn the_application_keeps_running_inside_the_size_loop() {
    let log = Log::default();
    let mut application = Application::new(Busy::new(log.clone()), window());
    // SAFETY: `application` outlives the harness.
    let harness = unsafe { NativeHarness::attach(&mut application) };
    let window = harness.hwnd(WindowId::PRIMARY);
    let start = harness.expect_control(WindowId::PRIMARY, "start");
    inside_the_next_loop(&log, start, move || {
        // SAFETY: cancels the sizing loop of this thread's window.
        unsafe { SendMessageW(window, WM_CANCELMODE, 0, 0) };
    });
    // SAFETY: enters the system's keyboard sizing loop on this thread's
    // window, which is ended from inside.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
            window,
            WM_SYSCOMMAND,
            SC_SIZE as usize,
            0,
        );
    }
    let seen = log.borrow().clone();
    assert!(seen.contains(&"task"), "the scheduled task completed inside the size loop: {seen:?}");
    assert!(seen.contains(&"animation"), "the animation finished inside the size loop: {seen:?}");
}

// ---------------------------------------------------------------------------
// Fidelity
// ---------------------------------------------------------------------------

struct Controls;

impl Component for Controls {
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
        Node::column(
            "root",
            [
                Node::label("label", "A label").with_class(classes!("bg-[#123456] text-[#abcdef]")),
                Node::button("button", "A button"),
                Node::text_input("input", "text"),
                Node::tab_bar("tabs", ["One", "Two"], 0, rustnative_core::LayoutStyle::default()),
            ],
        )
    }
    fn update(&mut self, _: Event) {}
}

fn class_name(hwnd: HWND) -> String {
    let mut buffer = [0_u16; 64];
    // SAFETY: `buffer` is writable for its length.
    let length = unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), 64) };
    String::from_utf16_lossy(&buffer[..usize::try_from(length).unwrap_or(0)])
}

fn font_height(harness: &mut NativeHarness, control: HWND) -> i32 {
    let font = harness.send(control, WM_GETFONT, 0, 0);
    let mut logfont = LOGFONTW::default();
    let size = i32::try_from(std::mem::size_of::<LOGFONTW>()).unwrap();
    // SAFETY: `font` is the control's live font; `logfont` is writable.
    unsafe { GetObjectW(font as HGDIOBJ, size, (&raw mut logfont).cast()) };
    logfont.lfHeight
}

fn painted_colors(harness: &mut NativeHarness, control: HWND) -> (u32, u32) {
    let window = harness.hwnd(WindowId::PRIMARY);
    // SAFETY: a memory DC, released below.
    let hdc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
    harness.send(window, WM_CTLCOLORSTATIC, hdc as usize, control as isize);
    // SAFETY: `hdc` is live until deleted.
    let colors = unsafe { (GetTextColor(hdc), GetBkColor(hdc)) };
    // SAFETY: deleted once.
    unsafe { DeleteDC(hdc) };
    colors
}

/// Every control is the system's own class — never an imitation.
#[test]
fn controls_are_the_systems_own_classes() {
    let mut application = Application::new(Controls, window());
    // SAFETY: `application` outlives the harness.
    let harness = unsafe { NativeHarness::attach(&mut application) };
    for (key, class) in
        [("label", "Static"), ("button", "Button"), ("input", "Edit"), ("tabs", "SysTabControl32")]
    {
        let actual = class_name(harness.expect_control(WindowId::PRIMARY, key));
        assert!(actual.eq_ignore_ascii_case(class), "`{key}` is a {class}, not {actual}");
    }
}

/// Keyboard navigation shows focus rectangles, as the system's dialog
/// manager does.
#[test]
fn keyboard_traversal_shows_focus_cues() {
    let mut application = Application::new(Controls, window());
    // SAFETY: `application` outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    harness.press_key(
        WindowId::PRIMARY,
        u32::from(windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_TAB),
    );
    let button = harness.expect_control(WindowId::PRIMARY, "button");
    let state = harness.send(button, WM_QUERYUISTATE, 0, 0);
    assert_eq!(
        state & isize::try_from(UISF_HIDEFOCUS).unwrap(),
        0,
        "focus cues are shown after Tab"
    );
}

/// One button above more text than the window shows.
struct OneStop;

impl Component for OneStop {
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
        let high = LayoutStyle::new().height(SizeMode::Fixed(2_000));
        Node::column_with_layout(
            "page",
            [Node::button("only", "Only"), Node::label_with_layout("rest", "Rest", high)],
            LayoutStyle::new().height(SizeMode::Fill),
            ColumnStyle::new().overflow(Overflow::Scroll),
        )
    }
    fn update(&mut self, _: Event) {}
}

/// With one stop, Tab goes to where the focus is, and moves nothing (U51c
/// review 9).
#[test]
#[ignore = "its driver can send real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn a_tab_that_leaves_the_focus_where_it_is_scrolls_nothing() {
    let mut application = Application::new(OneStop, window());
    // SAFETY: `application` outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let mut driver = WindowsDriver::new(&mut harness);
    let tab = |driver: &mut WindowsDriver<'_>| {
        assert!(driver.press(KeyCode::Tab, KeyModifiers::default()).is_ok());
        driver.focused().ok().flatten()
    };
    assert_eq!(tab(&mut driver).as_deref(), Some("only"));
    let start = driver.scroll_offset("page");
    driver.scroll("page", 400);
    let before = driver.scroll_offset("page");
    // Ten steps of the wheel, 40 pixels each or more on a scaled screen: a
    // page brought back to its focus by every message is never as far.
    assert!(before - start >= 400, "scrolled from {start} to {before} only");
    assert_eq!(tab(&mut driver).as_deref(), Some("only"));
    assert_eq!(driver.scroll_offset("page"), before);
}

/// A control that is given the focus back, as when its window is activated
/// again, is where it was: the page stays where it was scrolled to (U51c).
#[test]
#[ignore = "its driver can send real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn a_control_given_the_focus_back_scrolls_nothing() {
    let mut application = Application::new(OneStop, window());
    // SAFETY: `application` outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let window = harness.hwnd(WindowId::PRIMARY);
    let button = harness.expect_control(WindowId::PRIMARY, "only");
    let mut driver = WindowsDriver::new(&mut harness);
    // The runtime looks where the focus is after each message.
    let focus = |driver: &mut WindowsDriver<'_>, hwnd| {
        focus_window(hwnd);
        driver.harness.post(window, WM_NULL, 0, 0);
        driver.harness.pump();
        let known = driver.harness.with_runtime(WindowId::PRIMARY, |runtime| runtime.focused);
        known.and_then(NodeId::local_key)
    };
    assert_eq!(focus(&mut driver, button).as_deref(), Some("only"));
    let start = driver.scroll_offset("page");
    driver.scroll("page", 400);
    let before = driver.scroll_offset("page");
    assert!(before - start >= 400, "scrolled from {start} to {before} only");
    assert_eq!(focus(&mut driver, std::ptr::null_mut()), None);
    assert_eq!(focus(&mut driver, button).as_deref(), Some("only"));
    assert_eq!(driver.scroll_offset("page"), before);
    // And by the window itself, which was left and is activated again.
    let other = super::test_support::TestWindow::new_top_level();
    for active in [other.hwnd, window] {
        // SAFETY: a live window of this thread.
        unsafe { SetActiveWindow(active) };
        driver.harness.pump();
    }
    assert_eq!(super::util::focused_window(), button);
    assert_eq!(driver.scroll_offset("page"), before);
}

/// High contrast gives every control the system's colours — over the
/// theme and over the application's own classes — with no application
/// code, on the same windows.
#[test]
fn high_contrast_uses_the_system_colours() {
    let mut application = Application::new(Controls, window());
    // SAFETY: `application` outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let label = harness.expect_control(WindowId::PRIMARY, "label");
    assert_eq!(
        painted_colors(&mut harness, label),
        (0x00EF_CDAB, 0x0056_3412),
        "the class colours, normally"
    );
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        runtime.with_application(|application| {
            application.set_environment(&keys::CONTRAST, Contrast::High);
        });
        runtime.render().unwrap();
    });
    // SAFETY: documented indexes, no pointers.
    let system = unsafe { (GetSysColor(COLOR_WINDOWTEXT), GetSysColor(COLOR_WINDOW)) };
    assert_eq!(
        painted_colors(&mut harness, label),
        system,
        "the system's colours under high contrast"
    );
    assert_eq!(harness.expect_control(WindowId::PRIMARY, "label"), label, "the same window");
}

/// The person's text size scales every font — themed or declared — and
/// layout measures in the scaled font, so text still fits.
#[test]
fn the_text_scale_scales_every_font_and_the_layout_follows() {
    let mut application = Application::new(Controls, window());
    // SAFETY: `application` outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let label = harness.expect_control(WindowId::PRIMARY, "label");
    let before = font_height(&mut harness, label);
    let height_before = screen_rect(label).bottom - screen_rect(label).top;
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        runtime.with_application(|application| {
            application
                .set_environment(&keys::TEXT_SCALE, rustnative_core::input::Scalar::new(1.5));
        });
        runtime.render().unwrap();
    });
    assert_eq!(font_height(&mut harness, label), before * 3 / 2, "the font is 1.5 times as tall");
    let height_after = screen_rect(label).bottom - screen_rect(label).top;
    assert!(
        height_after > height_before,
        "the label grew with its font: {height_before} → {height_after}"
    );
}

// ---------------------------------------------------------------------------
// Text through the system's own stack
// ---------------------------------------------------------------------------

const SCRIPTS: [(&str, &str); 6] = [
    ("arabic", "مرحبا بالعالم"),
    ("mixed-bidi", "שלום world 123 עולם"),
    ("devanagari", "नमस्ते दुनिया"),
    ("emoji-zwj", "👩‍👩‍👧‍👦 family"),
    ("thai", "สวัสดีชาวโลกยินดีต้อนรับทุกคน"),
    ("cjk", "你好，世界。日本語のテキスト"),
];

struct Scripts;

impl Component for Scripts {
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
        Node::column(
            "root",
            SCRIPTS.iter().flat_map(|(key, text)| {
                [
                    Node::label(format!("{key}-label"), *text),
                    Node::text_input(format!("{key}-input"), *text),
                ]
            }),
        )
    }
    fn update(&mut self, _: Event) {}
}

/// Complex scripts, mixed bidirectional text, grapheme clusters, emoji
/// sequences, scripts without spaces, and CJK go through the system's own
/// text stack: every string round-trips through the edit control exactly,
/// every caret position resolves, and the framework's measurement agrees
/// with the system's own for the font that draws it.
#[test]
fn text_goes_through_the_systems_own_stack() {
    let mut application = Application::new(Scripts, Window::new("scripts", Size::new(600, 600)));
    // SAFETY: `application` outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    for (key, text) in SCRIPTS {
        let input = harness.expect_control(WindowId::PRIMARY, &format!("{key}-input"));
        // SAFETY: a live control of this thread; `buffer` is writable.
        let round_trip = unsafe {
            let length = GetWindowTextLengthW(input);
            let mut buffer = vec![0_u16; usize::try_from(length).unwrap() + 1];
            let copied = GetWindowTextW(input, buffer.as_mut_ptr(), length + 1);
            String::from_utf16_lossy(&buffer[..usize::try_from(copied).unwrap()])
        };
        assert_eq!(round_trip, text, "`{key}` round-trips through the edit control");
        for index in 0..text.encode_utf16().count() {
            let position = harness.send(input, EM_POSFROMCHAR, index, 0);
            assert_ne!(position, -1, "`{key}`: caret position {index} resolves");
        }

        let label = harness.expect_control(WindowId::PRIMARY, &format!("{key}-label"));
        let font = harness.send(label, WM_GETFONT, 0, 0);
        let wide: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: a memory DC with the label's own font selected, released
        // below; `extent` is writable.
        let system_width = unsafe {
            let hdc = CreateCompatibleDC(std::ptr::null_mut());
            let previous = SelectObject(hdc, font as HGDIOBJ);
            let mut extent = windows_sys::Win32::Foundation::SIZE::default();
            GetTextExtentPoint32W(
                hdc,
                wide.as_ptr(),
                i32::try_from(wide.len()).unwrap(),
                &raw mut extent,
            );
            SelectObject(hdc, previous);
            DeleteDC(hdc);
            extent.cx
        };
        let measurer = super::measure::WindowsIntrinsicMeasurer {
            window: harness.hwnd(WindowId::PRIMARY),
            text_scale: 1.0,
            dpi: 96,
        };
        let ours = rustnative_core::IntrinsicMeasurer::measure_styled(
            &measurer,
            rustnative_core::NodeKind::Label,
            Some(text),
            None,
            Some(&rustnative_core::Typography::default()),
        );
        let ours = i32::try_from(ours.width).unwrap();
        assert!(ours > 0 && system_width > 0, "`{key}` measures");
        assert!(
            (ours - system_width).abs() <= 2,
            "`{key}`: our measurement {ours} and the system's {system_width} agree"
        );
    }
}

// ---------------------------------------------------------------------------
// Layout conformance with the system's own font metrics
// ---------------------------------------------------------------------------

/// The text a label or button needs, in its own font, at `width` (wrapping)
/// or unconstrained.
fn needed(harness: &mut NativeHarness, control: HWND, width: Option<i32>) -> (i32, i32) {
    const DT_CALCRECT: u32 = 0x0400;
    const DT_WORDBREAK: u32 = 0x0010;
    let length = {
        // SAFETY: a live control of this thread.
        unsafe { GetWindowTextLengthW(control) }
    };
    let mut buffer = vec![0_u16; usize::try_from(length).unwrap() + 1];
    // SAFETY: `buffer` is writable for its length.
    unsafe { GetWindowTextW(control, buffer.as_mut_ptr(), length + 1) };
    let font = harness.send(control, WM_GETFONT, 0, 0);
    let mut rect =
        RECT { left: 0, top: 0, right: width.unwrap_or(i32::MAX / 4), bottom: i32::MAX / 4 };
    // SAFETY: a memory DC with the control's font, released below; `rect`
    // is writable.
    unsafe {
        let hdc = CreateCompatibleDC(std::ptr::null_mut());
        let previous = SelectObject(hdc, font as HGDIOBJ);
        let flags = DT_CALCRECT | if width.is_some() { DT_WORDBREAK } else { 0 };
        windows_sys::Win32::Graphics::Gdi::DrawTextW(
            hdc,
            buffer.as_ptr(),
            length,
            &raw mut rect,
            flags,
        );
        SelectObject(hdc, previous);
        DeleteDC(hdc);
    }
    (rect.right - rect.left, rect.bottom - rect.top)
}

/// The reference screen at text scales 1.0, 1.5, and 2.0, plain and
/// pseudo-localized, measured with the fonts that draw it: no label or
/// button is smaller than its text needs.
#[test]
fn the_reference_screen_fits_its_text_at_every_scale() {
    use rustnative_conformance::reference::{ReferenceScreen, Variant};
    let mut problems = Vec::new();
    for scale in [1.0_f32, 1.5, 2.0] {
        for pseudo in [false, true] {
            let variant = Variant { pseudo, right_to_left: false };
            let mut application = Application::new(
                ReferenceScreen::new(variant),
                Window::new("reference", Size::new(480, 900)),
            );
            // SAFETY: `application` outlives the harness.
            let mut harness = unsafe { NativeHarness::attach(&mut application) };
            harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
                runtime.with_application(|application| {
                    application.set_environment(
                        &keys::TEXT_SCALE,
                        rustnative_core::input::Scalar::new(scale),
                    );
                });
                runtime.render().unwrap();
            });
            for key in ["heading", "intro", "name-label", "email-label"] {
                let label = harness.expect_control(WindowId::PRIMARY, key);
                let rect = screen_rect(label);
                let (_, height) = needed(&mut harness, label, Some(rect.right - rect.left));
                if height > rect.bottom - rect.top {
                    problems.push(format!(
                        "scale {scale}, pseudo {pseudo}: `{key}` needs {height}px, has {}",
                        rect.bottom - rect.top
                    ));
                }
            }
            for key in ["cancel", "save"] {
                let button = harness.expect_control(WindowId::PRIMARY, key);
                let rect = screen_rect(button);
                let (width, height) = needed(&mut harness, button, None);
                if width > rect.right - rect.left || height > rect.bottom - rect.top {
                    problems.push(format!(
                        "scale {scale}, pseudo {pseudo}: `{key}` needs {width}×{height}, has {}×{}",
                        rect.right - rect.left,
                        rect.bottom - rect.top
                    ));
                }
            }
        }
    }
    assert!(problems.is_empty(), "layout conformance on Windows:\n  {}", problems.join("\n  "));
}

fn window() -> Window {
    Window::new("guarantees", Size::new(360, 240))
}
