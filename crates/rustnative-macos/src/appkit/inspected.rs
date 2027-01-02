//! What the inspector sees of an application, and draws over it.

use objc2_app_kit::NSButton;
use objc2_foundation::{NSPoint, NSSize};
use rustnative_apple::runtime::Inspected;
use rustnative_core::inspect::{InspectBackend as _, OverlayMode};
use rustnative_core::{Application, Component, Event, Node, NodeId, Size, Window, WindowId, perf};

use super::overlay::RnOverlay;
use super::person;
use super::testing::{Harness, on_main};

struct Form(bool);

impl Component for Form {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(true)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let mut children = vec![Node::button("save", "Save")];
        children.extend(self.0.then(|| Node::label("title", "Title")));
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        if event.target() == Some(NodeId::from_key("save")) {
            self.0 = !self.0;
        }
    }
}

const ID: WindowId = WindowId::PRIMARY;

/// What is over the window's content, if something is.
fn overlay(harness: &Harness) -> Option<objc2::rc::Retained<RnOverlay>> {
    let content = harness.window(ID)?.contentView()?;
    content.subviews().lastObject()?.downcast().ok()
}

#[test]
fn the_inspector_sees_each_node_s_view_and_the_census_balances() {
    on_main(|main| {
        let mut application = Application::new(Form(true), Window::new("F", Size::new(320, 240)));
        // SAFETY: the application is declared before the harness.
        let harness = unsafe { Harness::attach(&mut application, main) };
        let see = || {
            harness.with_registry(|registry| {
                let toolkit = registry.toolkit();
                let inspected = Inspected { runtime: &registry.windows[&ID], toolkit: &**toolkit };
                (inspected.realized(ID), inspected.lifetimes(), inspected.rects(ID))
            })
        };
        let (realized, lifetimes, rects) = see();
        let of = |key: &str| {
            let mut all = realized.iter();
            all.find(|object| object.key.as_deref() == Some(key)).expect("a node's view").clone()
        };
        let (save, title) = (of("save"), of("title"));
        assert_eq!((&*save.host_type, &*title.host_type), ("RustNativeButton", "NSTextField"));
        let button = harness.native::<NSButton>("save");
        let address = objc2::rc::Retained::as_ptr(&button).addr();
        assert_eq!(save.handle, Some(format!("{address:#x}")));
        let ([_, y, width, height], [_, below, ..]) =
            (save.rect.expect("placed"), title.rect.expect("placed"));
        assert!(width > 0 && below >= y + height, "{save:?} {title:?}");
        assert_eq!((lifetimes.live, rects.map(|rects| rects.len())), (3, Some(3)));

        // SAFETY: nobody reads the sender.
        unsafe { button.performClick(None) };
        harness.pump();
        let (realized, lifetimes, _) = see();
        assert_eq!((realized.len(), lifetimes.live), (2, 2), "the label is gone: {lifetimes:?}");
        assert_eq!((lifetimes.created, lifetimes.destroyed), (3, 1));
    });
}

#[test]
fn the_overlay_is_in_front_of_everything_and_in_nobody_s_way() {
    on_main(|main| {
        let mut application = Application::new(Form(true), Window::new("F", Size::new(320, 240)));
        // SAFETY: the application is declared before the harness.
        let harness = unsafe { Harness::attach(&mut application, main) };
        let show = |mode: Option<OverlayMode>| {
            harness.with_registry(|registry| {
                registry.with_application(|application| application.set_overlay(mode));
                let _before = perf::take_visits();
                registry.follow_overlay(ID);
                perf::take_visits()
            });
            overlay(&harness)
        };
        assert!(show(None).is_none());
        let shown = show(Some(OverlayMode::Layout)).expect("shown");
        assert_eq!(shown.frame().size, NSSize::new(320.0, 240.0));
        assert_eq!(shown.lines(), 3, "one around each node");

        // It follows what is under it, and lets the mouse through.
        let button = harness.native::<NSButton>("save");
        person::click(&button, [0.5, 0.5]);
        harness.pump();
        let after = overlay(&harness).expect("still in front");
        assert!(std::ptr::eq(&raw const *after, &raw const *shown), "and the same one");
        assert_eq!(after.lines(), 2, "the label is gone");

        // A window of another size has it all over too.
        let window = harness.window(ID).expect("open");
        window.setContentSize(NSSize::new(400.0, 300.0));
        harness.pump();
        assert_eq!(after.frame().size, NSSize::new(400.0, 300.0));
        assert_eq!(after.frame().origin, NSPoint::ZERO);
        assert!(show(None).is_none(), "and it goes");
    });
}

// Asking every view where it is walks the whole tree.
#[test]
fn an_overlay_asks_where_the_views_are_only_while_it_shows() {
    on_main(|main| {
        let mut application = Application::new(Form(true), Window::new("F", Size::new(320, 240)));
        // SAFETY: the application is declared before the harness.
        let harness = unsafe { Harness::attach(&mut application, main) };
        let asked = |mode: Option<OverlayMode>| {
            harness.with_registry(|registry| {
                registry.with_application(|application| application.set_overlay(mode));
                let _before = perf::take_visits();
                registry.follow_overlay(ID);
                perf::take_visits()
            })
        };
        assert_eq!(asked(None), 0, "never opened");
        assert_eq!(asked(Some(OverlayMode::Layout)), 3, "each of the three once");
        assert_eq!(asked(None), 0, "closed again");
    });
}
