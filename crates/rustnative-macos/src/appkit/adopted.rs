//! What the framework does not draw itself: surfaces of the application's own
//! renderer, its own views, the system's content, and its mappers.

use std::cell::{Cell, RefCell};
use std::io::{Read as _, Write as _};
use std::rc::Rc;
use std::time::{Duration, Instant};

use objc2::encode::{Encode, Encoding};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, NSObjectProtocol as _};
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSAccessibility as _, NSBox, NSButton, NSColorWell, NSTextField, NSView};
use objc2_foundation::{NSArray, NSSize, NSString, NSURL, ns_string};
use objc2_quartz_core::CALayer;
use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle};
use rustnative_apple::content::Camera;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, Color, Component, Event, HostContent,
    LayoutStyle, Node, NodeId, NodeKind, Size, SizeMode, SurfaceId, VisualStyle, Window, WindowId,
};

use super::foreign;
use super::testing::{Harness, on_main, pump_for};
use crate::{MappedProperty, MapperMode, MapperTarget, register_mapper};

type Say = Box<dyn Fn(&[usize]) -> Node>;

/// Shows what its function makes of how often each button was pressed.
struct Shows {
    view: Say,
    presses: Vec<usize>,
    told: Rc<RefCell<Vec<Event>>>,
}

impl Component for Shows {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self {
            view: Box::new(|_| Node::label("none", "")),
            presses: vec![0; 4],
            told: Rc::default(),
        }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let mut nodes: Vec<Node> =
            (0..self.presses.len()).map(|it| Node::button(format!("b{it}"), "+")).collect();
        nodes.push((self.view)(&self.presses));
        Node::column("root", nodes)
    }
    fn update(&mut self, event: Event) {
        if let Event::Click { target } = &event {
            for (index, presses) in self.presses.iter_mut().enumerate() {
                *presses += usize::from(*target == NodeId::from_key(&format!("b{index}")));
            }
        }
        self.told.borrow_mut().push(event);
    }
}

fn presses(harness: &Harness, button: usize) {
    let button = harness.native::<NSButton>(&format!("b{button}"));
    // SAFETY: nobody reads the sender.
    unsafe { button.performClick(None) };
    harness.pump();
}

/// Waits for `done`, for five seconds at most.
fn until(what: &str, harness: &Harness, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < end, "waited for {what}");
        pump_for(Duration::from_millis(5));
        harness.pump();
    }
}

/// Runs `test` on a window that shows `view`, after `before`, with what its
/// component was told.
fn shown(
    view: impl Fn(&[usize]) -> Node + Send + 'static,
    before: impl FnOnce(&Application) + Send + 'static,
    test: impl FnOnce(&Harness, MainThreadMarker, &RefCell<Vec<Event>>) + Send + 'static,
) {
    on_main(move |main| {
        let component = Shows { view: Box::new(view), ..Shows::new(()) };
        let told = Rc::clone(&component.told);
        let window = Window::new("Adopted", Size::new(400, 400));
        let mut application = Application::new(component, window);
        before(&application);
        // SAFETY: the application is declared before the harness.
        let harness = unsafe { Harness::attach(&mut application, main) };
        test(&harness, main, &told);
        drop(harness);
        crate::clear_mappers();
    });
}

/// What the component was told of its surfaces.
fn sizes(told: &RefCell<Vec<Event>>) -> Vec<(SurfaceId, Size, f32)> {
    let told = told.borrow();
    let of = |event: &Event| match event {
        Event::SurfaceResized { surface, size, scale_factor, .. } => {
            Some((*surface, *size, scale_factor.get()))
        }
        _ => None,
    };
    told.iter().filter_map(of).collect()
}

#[repr(C)]
struct Clear([f64; 4]);
// SAFETY: `MTLClearColor` is four doubles.
unsafe impl Encode for Clear {
    const ENCODING: Encoding =
        Encoding::Struct("?", &[f64::ENCODING, f64::ENCODING, f64::ENCODING, f64::ENCODING]);
}

#[repr(C)]
struct Region([[usize; 3]; 2]);
const THREE: Encoding = Encoding::Struct("?", &[usize::ENCODING, usize::ENCODING, usize::ENCODING]);
// SAFETY: `MTLRegion` is an origin and a size of three numbers each.
unsafe impl Encode for Region {
    const ENCODING: Encoding = Encoding::Struct("?", &[THREE, THREE]);
}

#[link(name = "Metal", kind = "framework")]
unsafe extern "C" {
    fn MTLCreateSystemDefaultDevice() -> *mut AnyObject;
}

/// Fills `layer` with red through Metal, as an application's renderer draws,
/// and reads back how large the picture is and one of its pixels (blue,
/// green, red, alpha).
fn draw_red(layer: &AnyObject) -> ((usize, usize), [u8; 4]) {
    // SAFETY: each method is one that Metal's documentation gives the object
    // it is called on, with arguments of the kinds it says; the pixel is four
    // bytes in the layer's own format.
    unsafe {
        let device = Retained::from_raw(MTLCreateSystemDefaultDevice()).expect("a GPU");
        let () = msg_send![layer, setDevice: &*device];
        let () = msg_send![layer, setFramebufferOnly: false];
        let drawable: Retained<AnyObject> = msg_send![layer, nextDrawable];
        let texture: Retained<AnyObject> = msg_send![&drawable, texture];
        let pass: Retained<AnyObject> = msg_send![
            objc2::runtime::AnyClass::get(c"MTLRenderPassDescriptor").expect("Metal"),
            renderPassDescriptor
        ];
        let colors: Retained<AnyObject> = msg_send![&pass, colorAttachments];
        let color: Retained<AnyObject> = msg_send![&colors, objectAtIndexedSubscript: 0_usize];
        let () = msg_send![&color, setTexture: &*texture];
        // Clear first, and keep what was drawn.
        let () = msg_send![&color, setLoadAction: 2_usize];
        let () = msg_send![&color, setStoreAction: 1_usize];
        let () = msg_send![&color, setClearColor: Clear([1.0, 0.0, 0.0, 1.0])];
        let queue: Retained<AnyObject> = msg_send![&device, newCommandQueue];
        let commands: Retained<AnyObject> = msg_send![&queue, commandBuffer];
        let encoder: Retained<AnyObject> =
            msg_send![&commands, renderCommandEncoderWithDescriptor: &*pass];
        let () = msg_send![&encoder, endEncoding];
        let () = msg_send![&commands, presentDrawable: &*drawable];
        let () = msg_send![&commands, commit];
        let () = msg_send![&commands, waitUntilCompleted];
        let size: (usize, usize) = (msg_send![&texture, width], msg_send![&texture, height]);
        let mut pixel = [0_u8; 4];
        let () = msg_send![
            &texture,
            getBytes: pixel.as_mut_ptr().cast::<std::ffi::c_void>(),
            bytesPerRow: 4_usize,
            fromRegion: Region([[5, 5, 0], [1, 1, 1]]),
            mipmapLevel: 0_usize
        ];
        (size, pixel)
    }
}

#[test]
fn a_surface_is_a_metal_layer_that_follows_its_node() {
    let view = |presses: &[usize]| {
        let width = if presses[0] == 0 { 80 } else { 120 };
        let layout = LayoutStyle::new().width(SizeMode::Fixed(width)).height(SizeMode::Fixed(60));
        let scene = Node::native_surface("scene", layout);
        Node::row("row", if presses[1] == 0 { vec![scene] } else { Vec::new() })
    };
    shown(
        view,
        |_| (),
        |harness, _, told| {
            let scale = harness.window(WindowId::PRIMARY).expect("the window").backingScaleFactor();
            let device = |points: u32| super::view::whole(f64::from(points) * scale);
            let (surface, size, told_scale) = sizes(told)[0];
            assert_eq!(size, Size::new(device(80), device(60)), "pixels at {scale}");
            assert!((f64::from(told_scale) - scale).abs() < f64::EPSILON);
            let handle = crate::native_surface(surface).expect("a live surface");
            let RawWindowHandle::AppKit(raw) = handle.window_handle().expect("a view").as_raw()
            else {
                panic!("another system's view")
            };
            // SAFETY: the handle keeps the view, and this is the main thread.
            let view = unsafe { raw.ns_view.cast::<NSView>().as_ref() };
            let layer = handle.metal_layer().expect("its layer");
            assert_eq!(
                view.layer().map(|it| Retained::as_ptr(&it).addr()),
                Some(layer.as_ptr().addr())
            );
            // SAFETY: as above; the view keeps its layer.
            let layer = unsafe { layer.cast::<CALayer>().as_ref() };
            assert!((layer.contentsScale() - scale).abs() < f64::EPSILON);
            let pixels = |size: Size| (size.width as usize, size.height as usize);
            assert_eq!(draw_red(layer), (pixels(size), [0, 0, 255, 255]), "drawn in it");
            // The mouse is at the node, not at what fills it.
            assert_eq!(
                harness.node(WindowId::PRIMARY, "scene"),
                harness
                    .object(WindowId::PRIMARY, "scene", |object| {
                        let middle = view
                            .convertPoint_toView(objc2_foundation::NSPoint::new(40.0, 30.0), None);
                        let root = object.view().window()?.contentView()?;
                        super::node_of(&*root.hitTest(middle)?)
                    })
                    .flatten()
            );

            presses(harness, 0);
            let all = sizes(told);
            assert_eq!(all.len(), 2, "once for each size: {all:?}");
            assert_eq!((all[1].0, all[1].1), (surface, Size::new(device(120), device(60))));
            assert_eq!(draw_red(layer).0, pixels(all[1].1));

            presses(harness, 1);
            assert!(matches!(handle.window_handle(), Err(HandleError::Unavailable)));
            assert!(handle.metal_layer().is_none() && crate::native_surface(surface).is_none());
            assert!(view.window().is_none(), "off the screen");
        },
    );
}

thread_local! {
    /// Where a [`Witness`] was let go of.
    static LET_GO: Cell<bool> = const { Cell::new(false) };
}

/// Notes on the thread that lets go of it that it did.
struct Gone;

impl Drop for Gone {
    fn drop(&mut self) {
        LET_GO.set(true);
    }
}

define_class!(
    // SAFETY: `NSView` asks nothing of a subclass, and this one has no `Drop`.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeTestWitness"]
    #[ivars = Gone]
    /// A view that knows where it was let go of.
    struct Witness;
);

#[test]
fn a_surface_that_another_thread_let_go_of_goes_on_the_main_one() {
    on_main(|main| {
        let (placed, handle) = autoreleasepool(|_| {
            // SAFETY: the superclass's own initializer.
            let view: Retained<Witness> =
                unsafe { msg_send![super(Witness::alloc(main).set_ivars(Gone)), init] };
            let view: Retained<AnyObject> = Retained::into_super(Retained::into_super(
                Retained::into_super(Retained::into_super(view)),
            ));
            let layer = CALayer::new();
            let placed = rustnative_apple::surface::Placed::new(view, &layer, main);
            let handle = crate::native_surface(placed.id()).expect("a handle");
            (placed, handle)
        });
        drop(placed);
        let there = std::thread::spawn(move || {
            drop(handle);
            LET_GO.get()
        });
        assert!(!there.join().expect("dropped elsewhere"), "on the other thread");
        assert!(!LET_GO.get(), "not before the main thread has its turn");
        pump_for(Duration::from_millis(20));
        assert!(LET_GO.get(), "it stays for ever");
    });
}

// Who draws in a surface may be a render thread that has not heard yet that
// its node is gone.
#[test]
fn a_surface_lasts_as_long_as_who_draws_in_it() {
    on_main(|main| {
        let (handle, view) = autoreleasepool(|_| {
            let around =
                super::view::RnView::new(WindowId::PRIMARY, super::view::Tells::Nothing, main);
            let drawable = super::metal::Drawable::within(&around, WindowId::PRIMARY, main);
            let handle = drawable.id().and_then(crate::native_surface).expect("a handle");
            (handle, objc2::rc::Weak::new(&*drawable.view))
        });
        pump_for(Duration::from_millis(20));
        assert!(autoreleasepool(|_| view.load().is_some()), "gone under who draws in it");
        assert!(handle.metal_layer().is_none(), "its node is gone");
        std::thread::spawn(move || drop(handle)).join().expect("dropped elsewhere");
        pump_for(Duration::from_millis(20));
        assert!(autoreleasepool(|_| view.load().is_none()), "it stays for ever");
    });
}

define_class!(
    // SAFETY: `NSView` asks nothing of a subclass that this one does not do,
    // and it has no `Drop`.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeTestClicked"]
    /// Has the keyboard once it is clicked, and is no stop of Tab's.
    struct Clicked;

    impl Clicked {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeKeyView))]
        fn is_stop(&self) -> bool {
            false
        }
    }
);

/// A view of the application's own with one that is only clicked in it, and
/// two fields.
fn trio(main: MainThreadMarker) -> Retained<NSView> {
    let trio = NSView::new(main);
    // SAFETY: the superclass's own initializer.
    let clicked: Retained<Clicked> =
        unsafe { msg_send![super(Clicked::alloc(main).set_ivars(())), init] };
    trio.addSubview(&clicked);
    for _ in 0..2 {
        let field = NSTextField::new(main);
        field.setFrameSize(NSSize::new(80.0, 22.0));
        trio.addSubview(&field);
    }
    trio
}

/// The place of what has the keyboard among the views of its parent.
fn place(harness: &Harness) -> Option<(NodeId, usize)> {
    let window = harness.window(WindowId::PRIMARY)?;
    let view = super::focus::Focus::of(&window)?.view;
    let among = super::parent_of(&view)?.subviews();
    Some((super::node_of(&view)?, among.iter().position(|it| it == view)?))
}

#[test]
fn a_view_of_the_applications_is_laid_out_and_kept_by_the_frameworks_rules() {
    let view = |presses: &[usize]| {
        let of = |key: &str, kind: &str| {
            Node::foreign(key, kind, LayoutStyle::new().width(SizeMode::Auto))
                .disabled(presses[1] == 1)
                .hidden(presses[2] == 1)
        };
        let other = of("other", if presses[3] == 0 { "test.a" } else { "test.b" });
        // Pressed, the same view is another node's too, and then only that
        // one's.
        let mut nodes = vec![other];
        nodes.extend((presses[0] < 2).then(|| of("well", "test.well")));
        nodes.extend((presses[0] > 0).then(|| of("moved", "test.well")));
        Node::row("row", nodes)
    };
    let made = |application: &Application| {
        let main = MainThreadMarker::new().expect("the main thread");
        let well = NSColorWell::new(main);
        WELL.set(Some(well.clone()));
        let ui = application.ui_thread();
        crate::register_foreign(ui, "test.well", Size::new(48, 32), move |_| {
            Some(Retained::into_super(Retained::into_super(well.clone())))
        });
        for kind in ["test.a", "test.b"] {
            crate::register_foreign(ui, kind, Size::new(10, 10), move |main| {
                let view = NSBox::new(main);
                view.setTitle(&NSString::from_str(kind));
                Some(Retained::into_super(view))
            });
        }
    };
    shown(view, made, |harness, main, _| {
        let well = WELL.take().expect("the application's own");
        let plain: Retained<NSView> = Retained::into_super(Retained::into_super(well.clone()));
        assert_eq!(harness.outer("well"), plain, "the factory's own view");
        let size = well.alignmentRectForFrame(well.frame()).size;
        assert!((size.width - 48.0).abs() < 1.0 && (size.height - 32.0).abs() < 1.0, "{size:?}");
        // The framework's rules, and not another view.
        presses(harness, 1);
        assert!(!well.isEnabled() && harness.outer("well") == plain);
        presses(harness, 1);
        assert!(well.isEnabled());
        presses(harness, 2);
        assert!(well.isHidden());
        let other = harness.outer("other");
        presses(harness, 3);
        assert_ne!(harness.outer("other"), other, "another kind is another view");
        presses(harness, 0);
        presses(harness, 0);
        assert_eq!(harness.outer("moved"), plain);
        assert!(well.window().is_some(), "taken out with the node that had it before");
        assert_eq!(harness.node(WindowId::PRIMARY, "moved"), super::node_of(&well));
        let refused = foreign::create("test.none", NodeId::from_key("x"), main);
        let Err(crate::Error::ForeignUnavailable { kind, context, .. }) = refused else {
            panic!("nobody registered it")
        };
        assert!(kind == "test.none" && context.node.is_some());
    });
}

/// Two nodes with the one view that the application keeps: the one that was
/// given it last has it.
#[test]
fn a_node_whose_view_another_one_has_leaves_it_alone() {
    let view = |presses: &[usize]| {
        let of = |key: &str| Node::foreign(key, "test.well", LayoutStyle::new());
        let mut one = of("one");
        one = match presses[1] {
            0 => one,
            1 => one.hidden(true),
            2 => one.disabled(true),
            _ => one.with_style(VisualStyle::new().background(Color::rgb(255, 0, 0))),
        };
        let mut nodes = vec![one];
        nodes.extend((presses[0] > 0).then(|| of("two")));
        Node::row("row", nodes)
    };
    shown(view, keeps_a_well, |harness, _, _| {
        let well = WELL.take().expect("the application's own");
        presses(harness, 0);
        let plain: Retained<NSView> = Retained::into_super(Retained::into_super(well.clone()));
        for what in ["hidden", "disabled", "painted"] {
            presses(harness, 1);
            assert!(!well.isHidden() && well.isEnabled(), "{what}");
            assert!((well.alphaValue() - 1.0).abs() < f64::EPSILON, "{what}");
            assert_eq!(harness.outer("two"), plain, "{what}");
            assert!(well.window().is_some() && !well.isHiddenOrHasHiddenAncestor(), "{what}");
            assert_eq!(super::node_of(&well), harness.node(WindowId::PRIMARY, "two"), "{what}");
        }
    });
}

#[test]
fn a_view_that_is_kept_can_be_used_again_in_another_node() {
    let view = |presses: &[usize]| {
        let of = |key: &str| Node::foreign(key, "test.well", LayoutStyle::new());
        let node = if presses[0] == 0 { of("one").disabled(true) } else { of("two") };
        Node::row("row", if presses[1] == 0 { vec![node] } else { Vec::new() })
    };
    shown(view, keeps_a_well, |harness, _, _| {
        let well = WELL.take().expect("the application's own");
        assert!(!well.isEnabled());
        presses(harness, 0);
        assert!(well.isEnabled() && well.window().is_some());
        // What the application turned off itself stays so.
        well.setEnabled(false);
        presses(harness, 2);
        assert!(!well.isEnabled());
        presses(harness, 1);
        assert!(!well.isEnabled() && well.window().is_none());
    });
}

#[test]
fn a_disabled_view_of_the_applications_takes_nothing() {
    let view = |presses: &[usize]| {
        let trio = Node::foreign("trio", "test.trio", LayoutStyle::new())
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Group).focusable(true))
            .disabled(presses[0] == 1);
        Node::column("column", [Node::text_input("field", ""), trio])
    };
    let made = |application: &Application| {
        crate::register_foreign(application.ui_thread(), "test.trio", Size::new(90, 50), |main| {
            Some(trio(main))
        });
    };
    shown(view, made, |harness, _, _| {
        let window = harness.window(WindowId::PRIMARY).expect("the window");
        let trio = harness.object(WindowId::PRIMARY, "trio", |it| it.part.view()).expect("there");
        let node = harness.node(WindowId::PRIMARY, "trio");
        let inside = trio.subviews().objectAtIndex(1);
        let has = || {
            super::focus::Focus::of(&window).is_some_and(|focus| focus.view.isDescendantOf(&trio))
        };
        let click = || {
            super::person::click(&inside, [0.5, 0.5]);
            harness.pump();
        };
        click();
        assert!(has(), "a click is the view's own");
        presses(harness, 0);
        assert!(!has(), "the keyboard is out of it");
        click();
        assert!(!has());
        let at = super::person::point_in(&inside, [0.5, 0.5]);
        let content = window.contentView().expect("its content");
        let around = super::parent_of(&content).expect("the frame");
        let hit = content.hitTest(around.convertPoint_fromView(at, None)).expect("something");
        assert!(!hit.isDescendantOf(&trio) && super::node_of(&hit) == node);
        presses(harness, 0);
        assert!(!harness.outer("trio").isHidden() && harness.outer("trio") == trio);
        click();
        assert!(has(), "and again");
    });
}

/// Registers a colour well that the application keeps.
fn keeps_a_well(application: &Application) {
    let well = NSColorWell::new(MainThreadMarker::new().expect("the main thread"));
    WELL.set(Some(well.clone()));
    crate::register_foreign(application.ui_thread(), "test.well", Size::new(48, 32), move |_| {
        Some(Retained::into_super(Retained::into_super(well.clone())))
    });
}

thread_local! {
    static WELL: Cell<Option<Retained<NSColorWell>>> = const { Cell::new(None) };
}

#[test]
fn tab_goes_through_a_view_of_the_applications_and_on() {
    let view = |_: &[usize]| {
        Node::column(
            "column",
            [
                Node::text_input("before", ""),
                Node::foreign("trio", "test.trio", LayoutStyle::new()).with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::Group).focusable(true),
                ),
                Node::text_input("after", ""),
            ],
        )
    };
    let made = |application: &Application| {
        crate::register_foreign(application.ui_thread(), "test.trio", Size::new(90, 50), |main| {
            Some(trio(main))
        });
    };
    shown(view, made, |harness, _, _| {
        let window = harness.window(WindowId::PRIMARY).expect("the window");
        let node = |key: &str| harness.node(WindowId::PRIMARY, key).expect("a node");
        window.makeFirstResponder(Some(&harness.native::<NSTextField>("before")));
        let (trio, after) = (node("trio"), node("after"));
        let forward = |expected: Option<(NodeId, usize)>| {
            harness.with_registry(|registry| registry.tab(WindowId::PRIMARY, false));
            harness.pump();
            assert_eq!(place(harness).filter(|_| expected.is_some()), expected);
        };
        forward(Some((trio, 1)));
        forward(Some((trio, 2)));
        // From one that Tab does not stop at, it goes on from there.
        let clicked = harness.outer("trio").subviews().objectAtIndex(0);
        assert!(window.makeFirstResponder(Some(&clicked)));
        forward(Some((trio, 1)));
        forward(Some((trio, 2)));
        // As a page does at its end.
        window.selectKeyViewFollowingView(&harness.outer("trio"));
        assert_eq!(place(harness).map(|(node, _)| node), Some(after));
        window.selectKeyViewPrecedingView(&harness.outer("after"));
        assert_eq!(place(harness).map(|(node, _)| node), Some(trio));
    });
}

/// Serves `pages` by path on this Mac, one for each request.
fn serve(pages: &'static [(&'static str, &'static str)]) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = listener.local_addr().expect("an address").port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut asked = [0_u8; 2048];
            let Ok(read) = stream.read(&mut asked) else { continue };
            let asked = String::from_utf8_lossy(&asked[..read]).into_owned();
            let path = asked.split(' ').nth(1).unwrap_or_default();
            let body = pages.iter().find(|(at, _)| *at == path).map_or("", |(_, body)| *body);
            let answer = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
            drop(stream.write_all(answer.as_bytes()));
        }
    });
    port
}

fn page_title(page: &NSView) -> String {
    // SAFETY: a page's title is a string.
    let title: Option<Retained<NSString>> = unsafe { msg_send![page, title] };
    title.map(|title| title.to_string()).unwrap_or_default()
}

fn page_address(page: &NSView) -> String {
    // SAFETY: a page's address is a URL.
    let url: Option<Retained<NSURL>> = unsafe { msg_send![page, URL] };
    url.and_then(|url| url.absoluteString()).map(|url| url.to_string()).unwrap_or_default()
}

fn runs(page: &NSView, script: &str) {
    let done: Option<&block2::DynBlock<dyn Fn(*mut AnyObject, *mut AnyObject)>> = None;
    let script = NSString::from_str(script);
    // SAFETY: a script, and nobody who waits for its answer.
    unsafe { msg_send![page, evaluateJavaScript: &*script, completionHandler: done] }
}

#[test]
fn a_page_is_shown_and_goes_nowhere_but_on_the_web() {
    let port = serve(&[
        (
            "/",
            "<title>first</title><iframe srcdoc='within' onload=\
             'document.title += contentDocument.body.textContent'></iframe>",
        ),
        ("/second", "<title>second</title>"),
        ("/it's", "<title>third</title>"),
        (
            "/framed",
            "<title>framed</title><script>onmessage = it => document.title = it.data</script>",
        ),
    ]);
    // Another's page, which asks for a window of its own by itself.
    let other = serve(&[(
        "/",
        "<script>let a = document.createElement('a'); a.href = '/phish'; a.target = '_blank';\
         document.documentElement.append(a); a.click(); parent.postMessage('asked', '*')</script>",
    )]);
    let view = move |_: &[usize]| {
        let page = HostContent::Web { url: format!("http://127.0.0.1:{port}/") };
        Node::foreign("page", page.kind(), LayoutStyle::new())
    };
    shown(
        view,
        |_| (),
        move |harness, _, _| {
            let page = harness.outer("page");
            assert!(foreign::is_page(&page));
            assert!(page.frame().size.height > 400.0, "its natural height");
            until("the page and what is in it", harness, || page_title(&page) == "firstwithin");
            let first = page_address(&page);
            for refused in ["file:///etc/hosts", "data:text/html,x", "about:blank"] {
                runs(&page, &format!("location.href = '{refused}'; document.title += '.'"));
            }
            until("the scripts", harness, || page_title(&page) == "firstwithin...");
            pump_for(Duration::from_millis(100));
            assert_eq!((page_address(&page), page_title(&page)), (first, "firstwithin...".into()));
            // A new window opens here, as there is no other.
            runs(
                &page,
                "let a = document.createElement('a'); a.href = '/second'; a.target = '_blank'; a.click()",
            );
            until("the new page", harness, || page_title(&page) == "second");
            runs(&page, r#"location.href = "/it's""#);
            until("an address with a quote", harness, || page_title(&page) == "third");
            // A frame does not get to replace what it is in.
            runs(&page, "location.href = '/framed'");
            until("the page with the frame", harness, || page_title(&page) == "framed");
            let framed = page_address(&page);
            let frame = "let frame = document.createElement('iframe');\
                         document.documentElement.append(frame);";
            runs(&page, &format!("{frame} frame.src = 'http://localhost:{other}/'"));
            until("the frame", harness, || page_title(&page) == "asked");
            pump_for(Duration::from_millis(200));
            assert_eq!(page_address(&page), framed);
            // Tab is the page's own.
            let window = page.window().expect("its window");
            assert!(window.makeFirstResponder(Some(&page)));
            harness.pump();
            let focus = super::focus::Focus::of(&window).expect("the page has the keyboard");
            harness.with_registry(|registry| {
                use rustnative_apple::runtime::Toolkit as _;
                assert!(
                    registry.toolkit().hears_tab(&focus)
                        && registry.toolkit().is_native_text(&focus)
                );
            });
        },
    );
    // WebKit keeps a file for each program that shows a page; this one's name
    // is that of one build of the tests.
    let program = std::env::current_exe().expect("this program");
    let kept = std::env::home_dir().expect("a home").join("Library/WebKit");
    drop(std::fs::remove_dir_all(kept.join(program.file_name().expect("its name"))));
}

/// A tenth of a second of silence.
fn silence() -> Vec<u8> {
    let samples = 800_u32;
    let mut wave = Vec::new();
    wave.extend(b"RIFF");
    wave.extend((36 + samples * 2).to_le_bytes());
    wave.extend(b"WAVEfmt ");
    wave.extend(16_u32.to_le_bytes());
    wave.extend([1_u16, 1].into_iter().flat_map(u16::to_le_bytes));
    wave.extend([8000_u32, 16000].into_iter().flat_map(u32::to_le_bytes));
    wave.extend([2_u16, 16].into_iter().flat_map(u16::to_le_bytes));
    wave.extend(b"data");
    wave.extend((samples * 2).to_le_bytes());
    wave.resize(wave.len() + samples as usize * 2, 0);
    wave
}

#[test]
fn media_is_in_the_systems_player_which_stops_with_its_node() {
    let file = std::env::temp_dir().join(format!("rustnative-silence-{}.wav", std::process::id()));
    std::fs::write(&file, silence()).expect("a file");
    let source = file.to_string_lossy().into_owned();
    let view = move |presses: &[usize]| {
        let media = HostContent::Media { source: source.clone() }.kind();
        let player = Node::foreign("clip", media, LayoutStyle::new());
        Node::row("row", if presses[0] == 0 { vec![player] } else { Vec::new() })
    };
    shown(
        view,
        |_| (),
        |harness, _, _| {
            let view = harness.outer("clip");
            let player = objc2::runtime::AnyClass::get(c"AVPlayerView").expect("AVKit is there");
            assert!(view.isKindOfClass(player));
            // SAFETY: a player's own methods, and those of what it plays.
            let (player, item) = unsafe {
                let player: Retained<AnyObject> = msg_send![&view, player];
                let item: Retained<AnyObject> = msg_send![&player, currentItem];
                (player, item)
            };
            // SAFETY: as above.
            let status = || -> isize { unsafe { msg_send![&item, status] } };
            // SAFETY: as above.
            let rate = || -> f32 { unsafe { msg_send![&player, rate] } };
            until("the file to be read", harness, || {
                let status = status();
                assert_ne!(status, 2, "it cannot be played");
                status == 1
            });
            assert!(rate() == 0.0, "it waits for the person");
            // SAFETY: as above. (It is silence.)
            let () = unsafe { msg_send![&player, play] };
            assert!(rate() > 0.0);
            presses(harness, 0);
            assert!(rate() == 0.0 && view.window().is_none());
        },
    );
    std::fs::remove_file(&file).expect("the file is there");
}

// (No camera is turned on here: `foreign::hosted`.)
#[test]
fn a_cameras_picture_is_a_layer_that_fills_its_view() {
    let view = |presses: &[usize]| {
        let layout = LayoutStyle::new().width(SizeMode::Fixed(64)).height(SizeMode::Fixed(48));
        let camera = Node::foreign("camera", HostContent::Camera { device: 0 }.kind(), layout);
        Node::row("row", [camera]).hidden(presses[0] == 1)
    };
    shown(
        view,
        |_| (),
        |harness, _, _| {
            let layer = harness.outer("camera").layer().expect("its own layer");
            let class = layer.class().name().to_string_lossy();
            assert!(class.starts_with("AVCaptureVideoPreviewLayer"), "{class}");
            let size = layer.bounds().size;
            assert!(
                (size.width - 64.0).abs() < 1.0 && (size.height - 48.0).abs() < 1.0,
                "{size:?}"
            );
            // SAFETY: a preview has a session, which has inputs and runs or not.
            unsafe {
                let session: Retained<AnyObject> = msg_send![&layer, session];
                let inputs: Retained<NSArray<AnyObject>> = msg_send![&session, inputs];
                let running: bool = msg_send![&session, isRunning];
                assert!(inputs.is_empty() && !running);
            }
            // It is on only while it is seen.
            let seen = || {
                let of = |object: &super::HostObject| match &object.part {
                    super::Part::Foreign(foreign) => foreign.camera().map(Camera::is_seen),
                    _ => None,
                };
                harness.object(WindowId::PRIMARY, "camera", of).flatten()
            };
            assert_eq!(seen(), Some(true));
            presses(harness, 0);
            assert_eq!(seen(), Some(false), "what it is in is hidden");
            presses(harness, 0);
            assert_eq!(seen(), Some(true));
        },
    );
}

#[test]
fn mappers_extend_and_replace_what_is_applied() {
    let view = |presses: &[usize]| {
        let red = VisualStyle::new().foreground(Color::rgb(255, 0, 0));
        Node::column(
            "column",
            [
                Node::label("count", format!("{}", presses[0])).with_style(red),
                Node::label("told", "told"),
                Node::label("shy", "shy").hidden(true),
            ],
        )
    };
    let before = |application: &Application| {
        let ui = application.ui_thread();
        let key = |key: &str| MapperTarget::Key(key.into());
        let (extend, replace) = (MapperMode::Extend, MapperMode::Replace);
        let button = MapperTarget::Kind(NodeKind::Button);
        register_mapper(ui, button, MappedProperty::Text, extend, |context| {
            context.view.setToolTip(Some(ns_string!("added")));
        });
        register_mapper(ui, key("count"), MappedProperty::Text, replace, |context| {
            let words = format!("drawn my way: {}", context.node.text.as_deref().unwrap_or(""));
            let label = context.view.downcast_ref::<NSTextField>().expect("a label");
            label.setStringValue(&NSString::from_str(&words));
        });
        register_mapper(ui, key("count"), MappedProperty::Style, replace, |_| ());
        register_mapper(ui, key("shy"), MappedProperty::Visibility, replace, |_| ());
        register_mapper(ui, key("told"), MappedProperty::Accessibility, extend, |context| {
            let label = context.view.downcast_ref::<NSTextField>().expect("a label");
            let cell = label.cell().expect("its cell");
            cell.setAccessibilityHelp(Some(ns_string!("more")));
        });
    };
    shown(view, before, |harness, _, _| {
        let tip = harness.native::<NSButton>("b0").toolTip();
        assert_eq!(tip.map(|tip| tip.to_string()).as_deref(), Some("added"));
        let count = harness.native::<NSTextField>("count");
        assert_eq!(count.stringValue().to_string(), "drawn my way: 0");
        presses(harness, 0);
        assert_eq!(count.stringValue().to_string(), "drawn my way: 1", "on an update too");
        assert_eq!(
            count.textColor(),
            Some(objc2_app_kit::NSColor::labelColor()),
            "the style is the application's to apply"
        );
        assert!(!harness.outer("shy").isHidden());
        let told = super::accessibility::element_of(&harness.native::<NSTextField>("told"));
        assert_eq!(told.accessibilityHelp().map(|help| help.to_string()).as_deref(), Some("more"));
        assert_eq!(crate::active_mappers().len(), 5);
    });
}
