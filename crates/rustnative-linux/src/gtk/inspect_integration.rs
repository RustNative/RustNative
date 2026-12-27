//! Inspection on GTK (Phase 7): the realized widgets as the inspector sees
//! them, the lifetime census, and the overlay.

use gtk::prelude::*;
use rustnative_core::inspect::{InspectBackend, OverlayMode};
use rustnative_core::{Application, Component, Event, Node, Size, Window, WindowId, perf};

use super::inspect::GtkInspect;
use super::testing::{Harness, on_gtk};

struct Form;

impl Component for Form {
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
        Node::column("root", [Node::label("title", "Title"), Node::button("save", "Save")])
    }
    fn update(&mut self, _event: Event) {}
}

#[test]
fn the_inspector_sees_each_node_s_widget_and_the_census_balances() {
    on_gtk(|| {
        let mut application = Application::new(Form, Window::new("Inspect", Size::new(320, 240)));
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let (realized, lifetimes, rects, live) = harness.with_registry(|registry| {
            let runtime = &registry.windows[&WindowId::PRIMARY];
            let inspect = GtkInspect { runtime };
            (
                inspect.realized(WindowId::PRIMARY),
                inspect.lifetimes(),
                inspect.rects(WindowId::PRIMARY).map(|rects| rects.len()),
                runtime.renderer.registry.len(),
            )
        });
        let save = realized
            .iter()
            .find(|object| object.key.as_deref() == Some("save"))
            .expect("the button");
        assert_eq!(save.host_type, "GtkButton");
        assert!(save.handle.is_some() && save.rect.is_some_and(|rect| rect[2] > 0));
        assert_eq!(lifetimes.live, live as u64, "every live widget is counted once");
        assert_eq!(rects, Some(3));
        assert_eq!(harness.expect("save").type_().name(), "GtkButton");
    });
}

// L6-F43 (2): every render asked every widget for its place in the window,
// for an overlay that nobody had opened.
#[test]
fn an_overlay_asks_where_the_widgets_are_only_while_it_shows() {
    on_gtk(|| {
        let mut application = Application::new(Form, Window::new("Overlay", Size::new(320, 240)));
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        // Whether it shows then, and how many widgets were asked.
        let show = |mode: Option<OverlayMode>| {
            harness.with_registry(|registry| {
                let mut runtime = registry.windows.remove(&WindowId::PRIMARY).expect("open");
                let asked = registry.with_application(|application| {
                    application.set_overlay(mode);
                    let _before = perf::take_visits();
                    super::inspect::sync_overlay(&mut runtime, application);
                    perf::take_visits()
                });
                let shows = runtime.overlay.is_some();
                registry.windows.insert(WindowId::PRIMARY, runtime);
                (shows, asked)
            })
        };
        assert_eq!(show(None), (false, 0), "never opened");
        assert_eq!(show(Some(OverlayMode::Layout)), (true, 3), "each of the three once");
        assert_eq!(show(None), (false, 0), "closed again");
    });
}
