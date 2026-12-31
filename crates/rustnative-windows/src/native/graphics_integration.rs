//! Milestone 29 native integration tests: canvases and native surfaces in
//! real windows, driven through the production message loop.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use rustnative_core::{
    Application, Color, ColumnStyle, Component, ComponentContext, DrawList, EdgeInsets, Event,
    ImageData, InputInterest, ItemExtent, LayoutStyle, Node, NodeId, Paint, RectF, Size, SizeMode,
    SurfaceId, VirtualListStyle, Window, WindowId,
};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::UpdateWindow;
use windows_sys::Win32::System::SystemServices::MK_LBUTTON;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsWindow, IsWindowVisible, SendMessageW, WM_DPICHANGED,
    WM_DPICHANGED_AFTERPARENT, WM_LBUTTONDOWN,
};

use super::graphics::canvas;
use super::harness::NativeHarness;

#[derive(Clone, PartialEq, Default)]
struct Log {
    renders: Rc<Cell<u32>>,
    regions: Rc<RefCell<Vec<Option<u32>>>>,
    surfaces: Rc<RefCell<Vec<(SurfaceId, Size)>>>,
    scales: Rc<RefCell<Vec<f32>>>,
}

/// A canvas whose color a button toggles, next to a label that never
/// changes, and a native surface a second button removes.
struct Scene {
    log: Log,
    blue: bool,
    surface_shown: bool,
    image: ImageData,
}

fn fixed(width: u32, height: u32) -> LayoutStyle {
    LayoutStyle::new().width(SizeMode::Fixed(width)).height(SizeMode::Fixed(height))
}

impl Scene {
    fn drawing(&self) -> DrawList {
        let color = if self.blue { Color::rgb(0, 0, 255) } else { Color::rgb(255, 0, 0) };
        DrawList::new()
            .fill_rect(RectF::new(0.0, 0.0, 100.0, 60.0), Paint::color(color))
            .image(self.image.clone(), RectF::new(90.0, 50.0, 4.0, 4.0))
            // Two regions: left half is 1, right half is 2.
            .hit_region(1, RectF::new(0.0, 0.0, 50.0, 60.0))
            .hit_region(2, RectF::new(50.0, 0.0, 50.0, 60.0))
    }
}

impl Component for Scene {
    type Props = Log;
    type Message = ();

    fn new(log: Log) -> Self {
        let image = ImageData::rgba(1, 1, vec![0, 255, 0, 255], false).expect("one pixel");
        Self { log, blue: false, surface_shown: true, image }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }

    fn view(&self) -> Node {
        let mut children = vec![
            Node::canvas("canvas", self.drawing(), fixed(100, 60))
                .with_input(InputInterest::new().pointer()),
            Node::label("steady", "I never change"),
            Node::button("recolor", "Recolor"),
            Node::button("drop-surface", "Remove surface"),
        ];
        if self.surface_shown {
            children.push(Node::native_surface("surface", fixed(120, 80)));
        }
        Node::column("root", children)
    }

    fn render(&mut self, _context: &mut ComponentContext<'_, ()>) -> Node {
        self.log.renders.set(self.log.renders.get() + 1);
        self.view()
    }

    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } if target == NodeId::from_key("recolor") => {
                self.blue = !self.blue;
            }
            Event::Click { target } if target == NodeId::from_key("drop-surface") => {
                self.surface_shown = false;
            }
            Event::PointerDown { pointer, .. } => {
                self.log.regions.borrow_mut().push(pointer.region());
            }
            Event::SurfaceResized { surface, size, scale_factor, .. } => {
                self.log.surfaces.borrow_mut().push((surface, size));
                self.log.scales.borrow_mut().push(scale_factor.get());
            }
            _ => {}
        }
    }
}

fn application(log: &Log) -> Application {
    Application::new(Scene::new(log.clone()), Window::new("graphics", Size::new(360, 420)))
}

fn rect(hwnd: HWND) -> RECT {
    let mut rect = RECT::default();
    // SAFETY: `hwnd` is a live window; `rect` is exclusively borrowed.
    let read = unsafe { GetWindowRect(hwnd, &raw mut rect) } != 0;
    assert!(read, "GetWindowRect on a live window must succeed");
    rect
}

/// Paints `hwnd` now, synchronously, through its own window procedure.
fn paint_now(hwnd: HWND) {
    // SAFETY: `hwnd` is a live window on this thread.
    unsafe { UpdateWindow(hwnd) };
}

/// Changing a canvas's draw list reaches that canvas — same window, new
/// list — and costs one ordinary render; nothing else is rebuilt.
#[test]
fn a_changed_draw_list_redraws_the_same_canvas_window() {
    let log = Log::default();
    let mut application = application(&log);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let canvas_hwnd = harness.expect_control(WindowId::PRIMARY, "canvas");
    let steady = harness.expect_control(WindowId::PRIMARY, "steady");
    paint_now(canvas_hwnd);
    let red = canvas::draw_list_of(canvas_hwnd).expect("a canvas has a list");
    assert_eq!(canvas::targets_created(canvas_hwnd), 1, "painting created the render target");

    let renders = log.renders.get();
    harness.click(WindowId::PRIMARY, "recolor");
    paint_now(canvas_hwnd);

    assert_eq!(harness.expect_control(WindowId::PRIMARY, "canvas"), canvas_hwnd, "not recreated");
    assert_eq!(harness.expect_control(WindowId::PRIMARY, "steady"), steady);
    let blue = canvas::draw_list_of(canvas_hwnd).expect("still a canvas");
    assert_ne!(blue, red, "the window has the new list");
    assert_eq!(log.renders.get(), renders + 1, "one render for one click");
    assert_eq!(
        canvas::targets_created(canvas_hwnd),
        1,
        "a new drawing reuses the device resources rather than rebuilding them"
    );
}

// L6-F29: each paint uploaded every image and made every brush again.
#[test]
fn an_image_is_uploaded_once_for_the_canvas_that_goes_on_drawing_it() {
    let log = Log::default();
    let mut application = application(&log);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let canvas_hwnd = harness.expect_control(WindowId::PRIMARY, "canvas");
    paint_now(canvas_hwnd);
    let (_, first) = canvas::device_of(canvas_hwnd).expect("painted");
    assert_eq!(first.len(), 1);
    harness.click(WindowId::PRIMARY, "recolor");
    paint_now(canvas_hwnd);
    let (_, second) = canvas::device_of(canvas_hwnd).expect("painted");
    assert_eq!(second, first, "another drawing with the same image");
}

// L6-F70: the target kept the DPI it was made at, so on a denser monitor
// the canvas drew small and its hit regions were elsewhere.
#[test]
fn a_canvas_draws_at_the_dpi_its_window_is_at_now() {
    let log = Log::default();
    let mut application = application(&log);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let window = harness.hwnd(WindowId::PRIMARY);
    let canvas_hwnd = harness.expect_control(WindowId::PRIMARY, "canvas");
    paint_now(canvas_hwnd);
    let _dpi = super::dpi::force_dpi(192);
    let suggested = RECT { left: 40, top: 50, right: 40 + 720, bottom: 50 + 840 };
    harness.send(window, WM_DPICHANGED, 0x00c0_00c0, (&raw const suggested) as isize);
    paint_now(canvas_hwnd);
    let (dpi, _) = canvas::device_of(canvas_hwnd).expect("painted");
    assert!((dpi - 192.0).abs() < f32::EPSILON, "{dpi}");
    assert_eq!(canvas::targets_created(canvas_hwnd), 1, "on the target it had");
}

/// A lost device is recovered from: the render target is rebuilt on the
/// next paint, from the draw list, which survives because it is data.
#[test]
fn a_lost_device_is_rebuilt_on_the_next_paint() {
    let log = Log::default();
    let mut application = application(&log);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let harness = unsafe { NativeHarness::attach(&mut application) };
    let canvas_hwnd = harness.expect_control(WindowId::PRIMARY, "canvas");
    paint_now(canvas_hwnd);
    assert_eq!(canvas::targets_created(canvas_hwnd), 1);

    // L6-F70: the device says so itself, at the end of a paint.
    canvas::lose_device(canvas_hwnd);
    paint_now(canvas_hwnd);
    assert!(canvas::device_of(canvas_hwnd).is_none(), "nothing of a lost device is kept");
    paint_now(canvas_hwnd);
    assert_eq!(canvas::targets_created(canvas_hwnd), 2, "the next paint built a new target");
    assert!(canvas::draw_list_of(canvas_hwnd).is_some(), "and still has what to draw");
}

/// Pointer input on a canvas reports which drawn region it landed in.
#[test]
fn a_pointer_press_on_a_canvas_reports_the_region_under_it() {
    let log = Log::default();
    let mut application = application(&log);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let canvas_hwnd = harness.expect_control(WindowId::PRIMARY, "canvas");

    // `MAKELPARAM(x, y)` of two client coordinates, as the mouse delivers.
    let press = |x: i16, y: i16| (MK_LBUTTON as usize, (isize::from(y) << 16) | isize::from(x));
    let (wparam, lparam) = press(20, 30);
    harness.post(canvas_hwnd, WM_LBUTTONDOWN, wparam, lparam);
    let (wparam, lparam) = press(80, 30);
    harness.post(canvas_hwnd, WM_LBUTTONDOWN, wparam, lparam);

    assert_eq!(*log.regions.borrow(), vec![Some(1), Some(2)]);
}

/// A native surface is sized by layout, reported with its size, and its
/// handle round-trips through `raw-window-handle` to the very window layout
/// positioned — until the node is removed, after which there is no handle.
#[test]
fn a_native_surface_is_laid_out_reported_and_handed_out() {
    let log = Log::default();
    let mut application = application(&log);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let surface_hwnd = harness.expect_control(WindowId::PRIMARY, "surface");

    let reported = log.surfaces.borrow().clone();
    assert_eq!(reported.len(), 1, "one report for the first layout, not one per pass");
    let (surface, size) = reported[0];
    assert_eq!(size, Size::new(120, 80));
    let bounds = rect(surface_hwnd);
    assert_eq!((bounds.right - bounds.left, bounds.bottom - bounds.top), (120, 80));

    let handle = crate::native_surface(surface).expect("the surface exists");
    let raw = handle.window_handle().expect("a live window").as_raw();
    let RawWindowHandle::Win32(win32) = raw else { panic!("a Win32 handle, got {raw:?}") };
    assert_eq!(win32.hwnd.get(), surface_hwnd as isize, "the handle is the laid-out window");
    assert!(win32.hinstance.is_some(), "with the module that created it");

    harness.click(WindowId::PRIMARY, "drop-surface");
    assert!(crate::native_surface(surface).is_none(), "a removed surface has no handle");
    assert!(handle.window_handle().is_err(), "and a kept handle reports it unavailable");
}

fn exists(hwnd: isize) -> bool {
    // SAFETY: `IsWindow` takes any value.
    unsafe { IsWindow(hwnd as HWND) != 0 }
}

// L6-F31: the UI thread destroyed the window while a render thread was
// presenting into it.
#[test]
fn a_surfaces_window_lasts_as_long_as_a_handle_to_it() {
    let log = Log::default();
    let mut application = application(&log);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let (surface, _) = log.surfaces.borrow()[0];
    let handle = crate::native_surface(surface).expect("the surface exists");
    let hwnd = handle.hwnd();

    let borrowed = handle.window_handle().expect("a live window");
    harness.click(WindowId::PRIMARY, "drop-surface");
    assert!(exists(hwnd), "what is borrowed is still there");
    let RawWindowHandle::Win32(raw) = borrowed.as_raw() else { panic!("a Win32 handle") };
    assert_eq!(raw.hwnd.get(), hwnd);
    // SAFETY: a live window of this thread.
    assert_eq!(unsafe { IsWindowVisible(hwnd as HWND) }, 0, "though no longer on screen");

    std::thread::spawn(move || drop(handle)).join().expect("the render thread");
    harness.pump();
    assert!(!exists(hwnd), "and gone with the last handle, wherever that was dropped");
}

// L6-F31: Windows destroys a window's children with it.
#[test]
fn a_surfaces_window_outlasts_the_window_it_was_in_while_a_handle_is_held() {
    let log = Log::default();
    let mut application = application(&log);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let (surface, _) = log.surfaces.borrow()[0];
    let handle = crate::native_surface(surface).expect("the surface exists");
    let hwnd = handle.hwnd();
    harness.request_close(WindowId::PRIMARY);
    assert!(harness.is_destroyed(WindowId::PRIMARY));
    assert!(exists(hwnd));
    assert!(handle.window_handle().is_err());
    assert!(crate::native_surface(surface).is_none());
    drop(handle);
    harness.pump();
    assert!(!exists(hwnd));
}

/// A list with a surface in each row, shown three rows at a time.
struct Previews {
    first: usize,
    surfaces: Rc<RefCell<Vec<SurfaceId>>>,
}

impl Component for Previews {
    type Props = Rc<RefCell<Vec<SurfaceId>>>;
    type Message = ();

    fn new(surfaces: Self::Props) -> Self {
        Self { first: 0, surfaces }
    }
    fn props(&self) -> &Self::Props {
        &self.surfaces
    }
    fn set_props(&mut self, surfaces: Self::Props) {
        self.surfaces = surfaces;
    }
    fn view(&self) -> Node {
        let rows = (self.first..self.first + 3).map(|index| {
            let surface = Node::native_surface(format!("preview-{index}"), fixed(100, 16));
            Node::column(format!("row-{index}"), [surface]).with_item_index(index)
        });
        let style = VirtualListStyle::new(100, ItemExtent::Fixed(20));
        let list = Node::virtual_list_with_layout("list", style, fixed(200, 60), rows);
        Node::column("root", [Node::button("next", "Next"), list])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { .. } => self.first += 3,
            Event::SurfaceResized { surface, .. } => self.surfaces.borrow_mut().push(surface),
            _ => {}
        }
    }
}

// Review B2: a row's surface was parked with it, so it died with a parked
// container under the thread rendering to it, or became the next row's.
#[test]
fn a_surface_scrolled_out_of_a_list_is_its_handles_and_no_other_rows() {
    let surfaces = Rc::default();
    let window = Window::new("previews", Size::new(320, 320));
    let mut application = Application::new(Previews::new(Rc::clone(&surfaces)), window);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let shown = surfaces.borrow().clone();
    assert_eq!(shown.len(), 3, "one surface a row");
    let held: Vec<_> = shown
        .iter()
        .map(|surface| crate::native_surface(*surface).expect("the surface exists"))
        .collect();
    let on_screen = |harness: &NativeHarness, first: usize| -> Vec<isize> {
        (first..first + 3)
            .map(|index| {
                harness.expect_control(WindowId::PRIMARY, &format!("preview-{index}")) as isize
            })
            .collect()
    };
    harness.click(WindowId::PRIMARY, "next");
    harness.pump();
    let now = on_screen(&harness, 3);
    for handle in &held {
        assert!(exists(handle.hwnd()), "a thread is rendering to it");
        assert!(!now.contains(&handle.hwnd()), "another row has it");
    }
    let windows: Vec<_> = held.iter().map(crate::SurfaceHandle::hwnd).collect();
    drop(held);
    harness.pump();
    assert!(windows.iter().all(|hwnd| !exists(*hwnd)), "gone with the last handle");
}

/// The surface hand-off's DPI contract (`docs/interop/surface-handoff.md`):
/// on `WM_DPICHANGED` the window takes the rectangle Windows suggests, and
/// every surface is told its new scale factor even though its size in
/// layout units is unchanged — what a swapchain needs to re-create at.
#[test]
fn a_dpi_change_moves_the_window_and_re_reports_every_surface() {
    let log = Log::default();
    let mut application = application(&log);
    // SAFETY: `application` is declared first, so it outlives the harness.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let window = harness.hwnd(WindowId::PRIMARY);
    let before = log.surfaces.borrow().len();
    let _now = super::dpi::force_dpi(144);
    let suggested = RECT { left: 40, top: 50, right: 40 + 540, bottom: 50 + 630 };
    harness.send(window, WM_DPICHANGED, 0x0090_0090, (&raw const suggested) as isize);
    harness.pump();
    let after = rect(window);
    assert_eq!(
        (after.left, after.top, after.right, after.bottom),
        (40, 50, 580, 680),
        "the suggested rectangle"
    );
    let surfaces = log.surfaces.borrow();
    assert!(surfaces.len() > before, "the surface was reported again");
    assert_eq!(
        surfaces.last().map(|(_, size)| *size),
        Some(Size::new(120, 80)),
        "its layout size is unchanged"
    );
    assert_eq!(log.scales.borrow().last().copied(), Some(1.5), "and its scale is the new DPI's");
}

/// A surface as large as its window, and what it was told.
struct Whole(Rc<RefCell<Vec<(Size, f32)>>>);

impl Component for Whole {
    type Props = Rc<RefCell<Vec<(Size, f32)>>>;
    type Message = ();

    fn new(told: Self::Props) -> Self {
        Self(told)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, told: Self::Props) {
        self.0 = told;
    }
    fn view(&self) -> Node {
        let whole = LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fill);
        let plain = ColumnStyle::new().padding(EdgeInsets::all(0));
        Node::column_with_layout("root", [Node::native_surface("surface", whole)], whole, plain)
    }
    fn update(&mut self, event: Event) {
        if let Event::SurfaceResized { size, scale_factor, .. } = event {
            self.0.borrow_mut().push((size, scale_factor.get()));
        }
    }
}

/// Catches: a swapchain made anew for the scale of the monitor before, with
/// the size it has on this one, each time a host's window moves to another
/// but the first: whether the host leaves the root as it is, or lays it out
/// before Windows tells the root.
// The first was found by 4aa50470, by reading.
#[test]
fn a_surface_in_a_hosts_window_is_told_one_size_and_scale_a_monitor() {
    let host = super::test_support::TestWindow::top_level_class();
    let told: Rc<RefCell<Vec<(Size, f32)>>> = Rc::default();
    let window = Window::new("whole", Size::new(288, 144));
    let mut application = Application::new(Whole::new(Rc::clone(&told)), window);
    crate::WindowsPlatform::new()
        .embed(host.hwnd, &mut application, |root| {
            root.set_bounds(0, 0, 288, 144);
            // The monitor's DPI, how wide its host makes the root there, and
            // what the surface then is.
            for (dpi, width, now) in [
                (144, 288, (Size::new(192, 96), 1.5)),
                (192, 288, (Size::new(144, 72), 2.0)),
                (96, 288, (Size::new(288, 144), 1.0)),
                (192, 576, (Size::new(288, 72), 2.0)),
                (144, 432, (Size::new(288, 96), 1.5)),
            ] {
                let _monitor = super::dpi::force_dpi(dpi);
                told.borrow_mut().clear();
                root.set_bounds(0, 0, width, 144);
                // SAFETY: the root, and a message without parameters: what
                // Windows sends it once its host was told.
                unsafe { SendMessageW(root.hwnd(), WM_DPICHANGED_AFTERPARENT, 0, 0) };
                assert_eq!(*told.borrow(), [now], "{dpi} DPI, {width} wide");
            }
        })
        .unwrap();
}
