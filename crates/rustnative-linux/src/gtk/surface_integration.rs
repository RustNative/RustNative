//! Native surfaces on the running display server (Phase 5).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::{CastNone as _, DisplayExt as _};
use raw_window_handle::{HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle};
use rustnative_core::{
    Application, Component, Event, LayoutStyle, Node, NodeId, Size, SizeMode, SurfaceId, Window,
};

use super::testing::{Harness, on_gtk, pump_for, pump_until};

type Log = Rc<RefCell<Vec<(SurfaceId, Size)>>>;

struct Viewport {
    log: Log,
    wide: bool,
    shown: bool,
}

impl Component for Viewport {
    type Props = Log;
    type Message = ();
    fn new(log: Log) -> Self {
        Self { log, wide: false, shown: true }
    }
    fn props(&self) -> &Log {
        &self.log
    }
    fn set_props(&mut self, log: Log) {
        self.log = log;
    }
    fn view(&self) -> Node {
        let width = if self.wide { 120 } else { 80 };
        let mut children = vec![Node::button("grow", "Grow"), Node::button("hide", "Hide")];
        if self.shown {
            children.push(Node::native_surface(
                "scene",
                LayoutStyle::new().width(SizeMode::Fixed(width)).height(SizeMode::Fixed(60)),
            ));
        }
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } if target == NodeId::from_key("grow") => self.wide = true,
            Event::Click { target } if target == NodeId::from_key("hide") => self.shown = false,
            Event::SurfaceResized { surface, size, .. } => {
                self.log.borrow_mut().push((surface, size));
            }
            _ => {}
        }
    }
}

/// The surface's pixel at `(x, y)` after filling it red with Xlib, read back
/// with `XGetImage` — proof the window is real and is where the handle says.
fn x11_fill_and_read(display: *mut x11::xlib::Display, window: x11::xlib::Window) -> u64 {
    // SAFETY: `display` and `window` come from a live surface handle; the
    // GC and image are freed before returning.
    unsafe {
        let gc = x11::xlib::XCreateGC(display, window, 0, std::ptr::null_mut());
        x11::xlib::XSetForeground(display, gc, 0x00ff_0000);
        x11::xlib::XFillRectangle(display, window, gc, 0, 0, 40, 40);
        x11::xlib::XSync(display, 0);
        let image = x11::xlib::XGetImage(display, window, 5, 5, 1, 1, !0, x11::xlib::ZPixmap);
        let pixel = if image.is_null() { 0 } else { x11::xlib::XGetPixel(image, 0, 0) };
        if !image.is_null() {
            x11::xlib::XDestroyImage(image);
        }
        x11::xlib::XFreeGC(display, gc);
        pixel
    }
}

#[test]
fn a_rendered_surface_is_a_live_native_surface_that_follows_its_node() {
    on_gtk(|| {
        let log: Log = Rc::default();
        let mut application = Application::new(
            Viewport::new(log.clone()),
            Window::new("Surface", Size::new(240, 200)),
        );
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        pump_until("the surface's first size", Duration::from_secs(5), || {
            harness.pump();
            !log.borrow().is_empty()
        });
        let (surface, size) = log.borrow()[0];
        let scale = harness
            .gtk_window(rustnative_core::WindowId::PRIMARY)
            .map_or(1, |window| gtk::prelude::WidgetExt::scale_factor(&window));
        let device = |logical: u32| logical * u32::try_from(scale).unwrap_or(1);
        assert!(
            size.width >= device(80) && size.height >= device(60),
            "device pixels of an 80×60 node at scale {scale}: {size:?}"
        );
        // A scale notification at the same scale reports nothing new; a
        // different one reports the new device size (mixed DPI).
        let reports = log.borrow().len();
        super::backend::post(super::backend::Work::ScaleChanged(
            rustnative_core::WindowId::PRIMARY,
        ));
        harness.pump();
        assert_eq!(log.borrow().len(), reports, "an unchanged scale is not reported again");
        let handle = crate::native_surface(surface).expect("a live surface");
        let raw = handle.window_handle().expect("available").as_raw();
        match (std::env::var("GDK_BACKEND").as_deref(), raw) {
            (Ok("wayland"), RawWindowHandle::Wayland(_)) => {}
            (Ok("x11"), RawWindowHandle::Xlib(xlib)) => {
                let raw_display = handle.display_handle().expect("a display").as_raw();
                let raw_window_handle::RawDisplayHandle::Xlib(display) = raw_display else {
                    panic!("an Xlib display")
                };
                let display = display.display.expect("a display pointer").as_ptr().cast();
                assert_eq!(
                    x11_fill_and_read(display, xlib.window) & 0x00ff_ffff,
                    0x00ff_0000,
                    "drawn into the child window"
                );
            }
            (backend, raw) => panic!("{backend:?} produced {raw:?}"),
        }

        harness.click("grow");
        pump_until("the resize report", Duration::from_secs(5), || {
            harness.pump();
            log.borrow().iter().any(|(_, size)| size.width >= 120)
        });
        assert_eq!(
            log.borrow().iter().filter(|(id, _)| *id == surface).count(),
            log.borrow().len(),
            "the same surface"
        );

        harness.click("hide");
        assert!(
            matches!(handle.window_handle(), Err(HandleError::Unavailable)),
            "a removed node's surface is gone"
        );
        assert!(crate::native_surface(surface).is_none());
    });
}

const TWICE: &str = "RUSTNATIVE_TEST_TWICE_THE_SCALE";

/// Only does something as the child of the test below.
#[test]
fn child_lays_out_at_twice_the_scale() {
    if std::env::var_os(TWICE).is_none() {
        return;
    }
    on_gtk(|| {
        let log: Log = Rc::default();
        let mut application =
            Application::new(Viewport::new(log.clone()), Window::new("Twice", Size::new(240, 200)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let window = harness.gtk_window(rustnative_core::WindowId::PRIMARY).expect("a window");
        pump_until("the surface at twice the scale", Duration::from_secs(5), || {
            harness.pump();
            log.borrow().last().is_some_and(|(_, size)| *size == Size::new(160, 120))
        });
        assert_eq!(gtk::prelude::WidgetExt::scale_factor(&window), 2);
        let scene = gtk::prelude::WidgetExt::compute_bounds(&harness.expect("scene"), &window)
            .expect("in its window");
        assert_eq!(
            (scene.width().round(), scene.height().round()),
            (80.0, 60.0),
            "the layout stays in logical pixels"
        );
    });
}

// L4-F8: the shared suites cannot change a display's scale. GTK reads it from
// the X server or `GDK_SCALE` as it starts, so another process does.
#[test]
fn layout_is_logical_and_surfaces_are_scaled_on_a_display_of_twice_the_scale() {
    if std::env::var("GDK_BACKEND").as_deref() == Ok("wayland") {
        // `GDK_SCALE` is X11's alone; a Wayland compositor states its scale,
        // and the one of `tools/linux-session.sh` has one output, at one.
        eprintln!("the X11 session's: the compositor's scale is not this test's to change");
        return;
    }
    let mut child = std::process::Command::new(std::env::current_exe().expect("the test binary"));
    child
        .args(["gtk::surface_integration::child_lays_out_at_twice_the_scale", "--exact"])
        .env(TWICE, "1")
        .env("GDK_SCALE", "2");
    let output = super::testing::alone_on_the_display(child);
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success() && said.contains("1 passed"), "{said}");
}

/// Whether the display server still has `surface`: X is asked by another
/// client (an error reply on GDK's own connection ends the process). A
/// Wayland surface cannot be asked after, so its being there is only that
/// nothing below is a protocol error.
fn exists(surface: RawWindowHandle) -> bool {
    let RawWindowHandle::Xlib(window) = surface else { return true };
    std::process::Command::new("xdotool")
        .args(["getwindowgeometry", &window.window.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("xdotool (tools/linux-session.sh)")
        .success()
}

// L6-F31: the UI thread destroyed the surface while a render thread was
// presenting into it.
#[test]
fn a_native_surface_lasts_as_long_as_a_handle_to_it() {
    on_gtk(|| {
        let log: Log = Rc::default();
        let mut application = Application::new(
            Viewport::new(log.clone()),
            Window::new("Held surface", Size::new(240, 200)),
        );
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        pump_until("the surface's first size", Duration::from_secs(5), || {
            harness.pump();
            !log.borrow().is_empty()
        });
        let surface = log.borrow()[0].0;
        let handle = crate::native_surface(surface).expect("a live surface");
        let raw = handle.window_handle().expect("available").as_raw();
        harness.click("hide");
        assert!(crate::native_surface(surface).is_none(), "a removed node has no surface");
        assert!(matches!(handle.window_handle(), Err(HandleError::Unavailable)));
        assert!(exists(raw), "what was borrowed is still there");
        // Its window closing does not take it either.
        drop(harness);
        assert!(exists(raw), "nor does it go with its window");
        std::thread::spawn(move || drop(handle)).join().expect("the render thread");
        pump_for(Duration::from_millis(50));
        if matches!(raw, RawWindowHandle::Xlib(_)) {
            assert!(!exists(raw), "gone with the last handle, wherever that was dropped");
        }
    });
}

/// Two surfaces side by side.
struct Two;

impl Component for Two {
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
        let size = LayoutStyle::new().width(SizeMode::Fixed(40)).height(SizeMode::Fixed(40));
        Node::row("root", ["one", "two"].map(|key| Node::native_surface(key, size)))
    }
    fn update(&mut self, _event: Event) {}
}

// L6-F42: each surface asked the compositor for a registry of its own, which
// the connection keeps until the process ends.
#[test]
fn all_surfaces_of_a_display_share_its_globals() {
    if std::env::var("GDK_BACKEND").as_deref() != Ok("wayland") {
        // Said, not refused as `skip` does: a session that is required is not
        // short of anything here. CI's Wayland job runs this.
        crate::skip::say("X11 has no registry (tools/linux-session.sh wayland)");
        return;
    }
    on_gtk(|| {
        let mut held: Vec<*const ()> = Vec::new();
        // The second window's too: it is the display they share, not a window.
        let mut applications =
            [(); 2].map(|()| Application::new(Two, Window::new("Two", Size::new(240, 200))));
        let harnesses = applications.each_mut().map(|application| {
            // SAFETY: `applications` outlives the harnesses, declared after it.
            unsafe { Harness::attach(application) }
        });
        for harness in &harnesses {
            let bindings = || {
                harness.with_registry(|registry| {
                    registry.windows[&rustnative_core::WindowId::PRIMARY].surfaces.bindings()
                })
            };
            pump_until("both surfaces", Duration::from_secs(5), || {
                harness.pump();
                bindings().len() == 2
            });
            held.extend(bindings());
        }
        assert!(held.iter().all(|binding| *binding == held[0]), "{held:?}");
    });
}

// U43 review B8: the X server destroys a toplevel's children with it, and a
// request about a window that is gone ends the process unless GDK is told to
// expect it. Here the child goes first, by itself.
#[test]
fn a_surface_whose_x_window_is_gone_does_not_end_the_process() {
    on_gtk(|| {
        let log: Log = Rc::default();
        let mut application = Application::new(
            Viewport::new(log.clone()),
            Window::new("Lost surface", Size::new(240, 200)),
        );
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        pump_until("the surface's first size", Duration::from_secs(5), || {
            harness.pump();
            !log.borrow().is_empty()
        });
        let handle = crate::native_surface(log.borrow()[0].0).expect("a live surface");
        let RawWindowHandle::Xlib(child) = handle.window_handle().expect("available").as_raw()
        else {
            // Wayland's requests name objects of ours, which stay ours.
            return;
        };
        let display = gtk::gdk::Display::default().and_downcast::<gdk4_x11::X11Display>();
        let display = display.expect("an X11 display");
        super::x11::request(&display, |display| {
            // SAFETY: a live display and window; only this module's requests
            // name it from here on, which is what is tested.
            unsafe { x11::xlib::XDestroyWindow(display, child.window) }
        });
        // Moved, taken off the screen, and let go.
        harness.click("grow");
        super::testing::wait_frames(&harness.expect("root"), 3);
        harness.click("hide");
        drop(handle);
        pump_for(Duration::from_millis(100));
        // The server's answers to all of that have arrived.
        display.sync();
        pump_for(Duration::from_millis(100));
        harness.click("grow");
    });
}
