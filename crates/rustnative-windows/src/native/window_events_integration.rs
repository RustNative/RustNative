//! What an application hears of its window's size, place and state: against
//! real windows, on a desktop where nobody touches them.

use std::cell::RefCell;
use std::rc::Rc;

use rustnative_core::{
    Application, Component, ComponentContext, Event, ItemExtent, LayoutStyle, MemoryStateStore,
    Node, Services, Size, SizeMode, VirtualListStyle, VirtualRange, Window, WindowId, WindowMode,
    keys,
};
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SHOW_WINDOW_CMD, SPI_GETWORKAREA, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SWP_NOACTIVATE,
    SWP_NOZORDER, SetWindowPos, ShowWindow, SystemParametersInfoW,
};

use super::harness::NativeHarness;

type Log = Rc<RefCell<Vec<Event>>>;

/// A list that fills its window, and all the window tells.
struct Watcher {
    log: Log,
    range: VirtualRange,
    /// As the last render read it.
    mode: WindowMode,
}

impl Component for Watcher {
    type Props = Log;
    type Message = ();

    fn new(log: Log) -> Self {
        Self { log, range: VirtualRange::EMPTY, mode: WindowMode::Full }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn view(&self) -> Node {
        let rows = self.range.indices().map(|index| {
            let row = LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(20));
            Node::label_with_layout(format!("row-{index}"), format!("{index}"), row)
                .with_item_index(index)
        });
        Node::column(
            "root",
            [
                Node::label("mode", format!("{:?}", self.mode)),
                Node::virtual_list_with_layout(
                    "list",
                    VirtualListStyle::new(1_000, ItemExtent::Fixed(20)),
                    LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fill),
                    rows,
                ),
            ],
        )
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.mode = context.env(&keys::WINDOW_MODE);
        self.view()
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::VisibleRangeChanged { range, .. } => self.range = range,
            Event::WindowResized { .. }
            | Event::WindowMoved { .. }
            | Event::WindowStateChanged { .. } => self.log.borrow_mut().push(event),
            _ => {}
        }
    }
}

fn application(log: &Log) -> Application {
    Application::new(Watcher::new(log.clone()), Window::new("watched", Size::new(360, 400)))
}

fn show(harness: &mut NativeHarness, how: SHOW_WINDOW_CMD) {
    // SAFETY: a live window of this thread.
    unsafe { ShowWindow(harness.hwnd(WindowId::PRIMARY), how) };
    harness.pump();
}

/// How many rows of the list have a window.
fn rows(harness: &NativeHarness) -> usize {
    (0..1_000)
        .take_while(|row| harness.control(WindowId::PRIMARY, &format!("row-{row}")).is_some())
        .count()
}

/// Catches: a minimized window that says it is 0 by 0 and far off the
/// screen, and lays its tree out for that: a component that keeps its size
/// or picks a layout by it had the wrong one, and a list lost its rows.
#[test]
fn a_minimized_window_tells_of_no_size_and_keeps_its_layout() {
    use rustnative_core::WindowPresentation::{Minimized, Normal};

    let log = Log::default();
    let mut application = application(&log);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let window = WindowId::PRIMARY;
    let size = |log: &Log| {
        log.borrow().iter().rev().find_map(|event| match event {
            Event::WindowResized { size, .. } => Some(*size),
            _ => None,
        })
    };
    let (sized, shown) = (size(&log), rows(&harness));
    assert!(sized.is_some_and(|size| size.width > 0) && shown > 5, "{sized:?}, {shown} rows");

    log.borrow_mut().clear();
    show(&mut harness, SW_MINIMIZE);
    assert_eq!(*log.borrow(), [Event::WindowStateChanged { window, state: Minimized }]);
    // What a task or a timer changes meanwhile is laid out too.
    harness.with_runtime_mut(window, |runtime| {
        runtime.render().unwrap();
        runtime.relayout();
    });
    harness.pump();
    assert_eq!(rows(&harness), shown, "rows while it is minimized");

    show(&mut harness, SW_RESTORE);
    let heard = log.borrow().clone();
    assert!(heard.contains(&Event::WindowStateChanged { window, state: Normal }), "{heard:?}");
    assert_eq!(size(&log), sized, "{heard:?}");
    assert_eq!(rows(&harness), shown);
}

/// Catches: a window mode set only when a setting of the person's changed:
/// not as a window was snapped, and not as one opened where it was snapped.
#[test]
fn the_window_mode_follows_a_snap_and_is_there_from_the_start() {
    let store = MemoryStateStore::new();
    let stored = || {
        Application::with_services(
            Watcher::new(Log::default()),
            Window::new("watched", Size::new(360, 400)),
            Services::default().with_state_store(std::sync::Arc::new(store.clone())),
        )
    };
    let mode = |harness: &NativeHarness| {
        super::util::window_text(harness.expect_control(WindowId::PRIMARY, "mode"))
    };
    let mut work = RECT::default();
    // SAFETY: this query writes one `RECT`.
    let known = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut work).cast(), 0) };
    assert_ne!(known, 0);
    let half = (work.right - work.left) / 2;
    #[expect(clippy::cast_possible_truncation, reason = "a fraction between 0 and 1")]
    let share = (f64::from(half) / f64::from(work.right - work.left)) as f32;
    let split =
        format!("{:?}", WindowMode::Split { fraction: rustnative_core::Scalar::new(share) });
    let full = format!("{:?}", WindowMode::Full);

    let mut application = stored();
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    assert_eq!(mode(&harness), full);
    let window = harness.hwnd(WindowId::PRIMARY);
    let (height, flags) = (work.bottom - work.top, SWP_NOZORDER | SWP_NOACTIVATE);
    // SAFETY: a live window of this thread; plain values.
    unsafe { SetWindowPos(window, std::ptr::null_mut(), work.left, work.top, half, height, flags) };
    harness.pump();
    assert_eq!(mode(&harness), split, "snapped to a half");
    show(&mut harness, SW_MAXIMIZE);
    assert_eq!(mode(&harness), full, "maximized");
    show(&mut harness, SW_MINIMIZE);
    assert_eq!(mode(&harness), full, "minimized: as it was");
    show(&mut harness, SW_RESTORE);
    show(&mut harness, SW_RESTORE);
    assert_eq!(mode(&harness), split, "back at the half");
    harness.request_close(WindowId::PRIMARY);
    drop(harness);

    let mut application = stored();
    // SAFETY: as above.
    let harness = unsafe { NativeHarness::attach(&mut application) };
    assert_eq!(mode(&harness), split, "opened where it was closed");
}
