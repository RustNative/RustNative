//! Animation on real GTK widgets (Phase 5): transitions and explicit
//! animations timed by a manual clock, frames applied by the same path the
//! frame clock drives, read back from what GTK was told.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AnimatedProperty, AnimatedValue, Animation,
    AnimationRequests, ColumnStyle, Component, ComponentContext, Easing, Event, ItemExtent,
    LayoutStyle, ManualFrameClock, MotionPreference, Node, NodeId, Point, Size, SizeMode,
    Transition, VirtualListStyle, VirtualRange, Window, WindowId,
};

use super::testing::{Harness, on_gtk};

#[derive(Clone, PartialEq)]
struct Props {
    log: Rc<RefCell<Vec<String>>>,
    renders: Rc<Cell<u32>>,
}

struct Mover {
    props: Props,
    expanded: bool,
    faded: bool,
    told: bool,
    animations: Option<AnimationRequests>,
}

fn fixed(width: u32, height: u32) -> LayoutStyle {
    LayoutStyle::new().width(SizeMode::Fixed(width)).height(SizeMode::Fixed(height))
}

fn linear() -> Transition {
    Transition::new(Duration::from_millis(100)).easing(Easing::Linear)
}

impl Component for Mover {
    type Props = Props;
    type Message = ();
    fn new(props: Props) -> Self {
        Self { props, expanded: false, faded: false, told: false, animations: None }
    }
    fn props(&self) -> &Props {
        &self.props
    }
    fn set_props(&mut self, props: Props) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column(
            "root",
            [
                Node::column_with_layout(
                    "spacer",
                    [],
                    fixed(100, if self.expanded { 80 } else { 0 }),
                    ColumnStyle::new(),
                ),
                Node::column_with_layout("panel", [], fixed(100, 40), ColumnStyle::new())
                    .with_transition(AnimatedProperty::Position, linear())
                    .with_transition(AnimatedProperty::Opacity, linear())
                    .with_opacity(if self.faded { 0.5 } else { 1.0 })
                    .with_accessibility(
                        AccessibilityInfo::new(AccessibilityRole::Group)
                            .description(if self.told { "told" } else { "" }),
                    ),
                Node::button("go", "Go"),
                Node::button("fade", "Fade"),
                Node::button("slide", "Slide"),
                Node::button("pulse", "Pulse"),
                Node::button("tell", "Tell"),
            ],
        )
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.props.renders.set(self.props.renders.get() + 1);
        self.animations = Some(context.animations());
        self.view()
    }
    fn update(&mut self, event: Event) {
        match &event {
            Event::Click { target } if *target == NodeId::from_key("go") => {
                self.expanded = !self.expanded;
            }
            Event::Click { target } if *target == NodeId::from_key("fade") => {
                self.faded = !self.faded;
            }
            Event::Click { target } if *target == NodeId::from_key("slide") => {
                if let Some(animations) = &self.animations {
                    animations.animate(
                        "panel",
                        Animation::new(
                            AnimatedProperty::Translation,
                            AnimatedValue::Offset(Point::new(50, 0)),
                            linear(),
                        )
                        .from(AnimatedValue::Offset(Point::new(0, 0))),
                    );
                }
            }
            Event::Click { target } if *target == NodeId::from_key("pulse") => {
                if let Some(animations) = &self.animations {
                    let low = AnimatedValue::opacity(0.0);
                    animations
                        .animate("panel", Animation::new(AnimatedProperty::Opacity, low, linear()));
                }
            }
            Event::Click { target } if *target == NodeId::from_key("tell") => self.told = true,
            Event::AnimationFinished { property, .. } => {
                self.props.log.borrow_mut().push(format!("finished {property:?}"));
            }
            _ => {}
        }
    }
}

fn launch() -> (Application, Props) {
    let props = Props { log: Rc::default(), renders: Rc::default() };
    (
        Application::new(Mover::new(props.clone()), Window::new("Animation", Size::new(240, 320))),
        props,
    )
}

use rustnative_core::Application;

/// Installs a manual clock in the primary window and returns it.
fn manual_clock(harness: &Harness) -> ManualFrameClock {
    let clock = ManualFrameClock::new();
    let installed = clock.clone();
    harness.with_registry(|registry| {
        if let Some(runtime) = registry.windows.get_mut(&WindowId::PRIMARY) {
            runtime.animation.set_clock(Box::new(installed));
        }
    });
    clock
}

/// One frame at the clock's current time, as the tick callback runs it.
fn frame(harness: &Harness) {
    harness.with_registry(|registry| registry.animation_frame(WindowId::PRIMARY)).expect("a frame");
    harness.pump();
}

/// Where the panel's widget was placed, in its container.
fn panel_y(harness: &Harness) -> i32 {
    let panel = harness.expect("panel");
    let parent = panel.parent().expect("placed");
    let layout =
        parent.downcast::<super::layout_widget::RnLayout>().expect("in a framework container");
    layout.placement(&panel).expect("placed").y
}

#[test]
fn a_transition_moves_through_frames_and_ends_where_the_tree_says() {
    on_gtk(|| {
        let (mut application, props) = launch();
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let clock = manual_clock(&harness);
        let start = panel_y(&harness);
        let renders = props.renders.get();
        harness.click("go");
        assert_eq!(panel_y(&harness), start, "pinned at its start until the first frame");
        clock.advance(Duration::from_millis(50));
        frame(&harness);
        assert_eq!(panel_y(&harness), start + 40, "halfway through a linear 80 px move");
        clock.advance(Duration::from_millis(60));
        frame(&harness);
        assert_eq!(panel_y(&harness), start + 80, "at the laid-out position");
        assert_eq!(props.renders.get(), renders + 1, "frames never render: only the click did");
    });
}

// Review of core: it went all the way to where the panel is not, and jumped
// back at the end.
#[test]
fn a_transition_turned_back_before_its_first_frame_does_not_run() {
    on_gtk(|| {
        let (mut application, _) = launch();
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let clock = manual_clock(&harness);
        let start = panel_y(&harness);
        for key in ["go", "fade", "go", "fade"] {
            harness.click(key);
        }
        harness.with_registry(|registry| {
            assert!(registry.windows[&WindowId::PRIMARY].animation.timeline.is_empty());
        });
        clock.advance(Duration::from_millis(50));
        frame(&harness);
        assert_eq!(panel_y(&harness), start);
        assert!(harness.expect("panel").opacity() > 0.99, "opaque, as it was");
    });
}

#[test]
fn a_transition_does_not_take_over_a_components_own_animation() {
    on_gtk(|| {
        let (mut application, props) = launch();
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let clock = manual_clock(&harness);
        harness.click("pulse");
        clock.advance(Duration::from_millis(25));
        frame(&harness);
        harness.click("tell");
        clock.advance(Duration::from_millis(25));
        frame(&harness);
        let midway = harness.expect("panel").opacity();
        assert!((midway - 0.5).abs() < 0.01, "halfway from 1 to 0, got {midway}");
        clock.advance(Duration::from_millis(50));
        frame(&harness);
        assert_eq!(*props.log.borrow(), ["finished Opacity"], "the component's to the end");
        assert!(harness.expect("panel").opacity() > 0.99, "and the tree's again after it");
    });
}

/// A list of rows 40 high. A click makes rows 52433 and 52435 change places,
/// and row 52434 is another node with the same shared identity once the list
/// is scrolled past 2^21, which is where its rows count from elsewhere.
struct Stepped {
    range: VirtualRange,
    swapped: bool,
}

impl Component for Stepped {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { range: VirtualRange::EMPTY, swapped: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let rows = self.range.indices().map(|index| {
            let size = LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(40));
            let row = |key: String| {
                Node::column_with_layout(key, [], size, ColumnStyle::new())
                    .with_item_index(index)
                    .with_transition(AnimatedProperty::Position, linear())
            };
            match index {
                52_434 if self.range.first < 52_428 => row("early".into()).with_shared_id("badge"),
                52_434 => row("late".into()).with_shared_id("badge"),
                52_433 | 52_435 if self.swapped => row(format!("row-{}", 2 * 52_434 - index)),
                _ => row(format!("row-{index}")),
            }
        });
        let list = Node::virtual_list_with_layout(
            "list",
            VirtualListStyle::new(1_000_000, ItemExtent::Fixed(40)).overscan(1),
            LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(400)),
            rows,
        );
        Node::column("root", [Node::button("swap", "Swap"), list])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::VisibleRangeChanged { range, .. } => self.range = range,
            Event::Click { .. } => self.swapped = true,
            _ => {}
        }
    }
}

// Review of U20c: what is animated is told in the numbers of its list.
#[test]
fn rows_move_on_from_where_they_are_when_their_list_counts_from_elsewhere() {
    on_gtk(|| {
        let window = Window::new("Stepped", Size::new(240, 500));
        let mut application = Application::new(Stepped::new(()), window);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let clock = manual_clock(&harness);
        let list = harness.expect_as::<gtk::ScrolledWindow>("list");
        let shown = |frames: bool| {
            if frames {
                frame(&harness);
            }
            harness.pump();
            // GTK places what was moved at its next layout.
            super::testing::wait_frames(&list, 2);
            harness.pump();
        };
        let at = |key: &str, expected: f64| {
            let y = harness.expect(key).compute_bounds(&list).expect("placed").y();
            assert!((f64::from(y) - expected).abs() < 0.01, "`{key}` is at {y}, not {expected}");
        };
        let offset = f64::from((1 << 21) - 100);
        list.vadjustment().set_value(offset);
        shown(false);
        let row = |index: u32| f64::from(index * 40) - offset;
        at("row-52433", row(52_433));
        at("early", row(52_434));
        harness.click("swap");
        clock.advance(Duration::from_millis(50));
        shown(true);
        at("row-52433", row(52_434));

        list.vadjustment().set_value(offset + 200.0);
        shown(false);
        at("row-52433", row(52_434) - 200.0);
        at("late", row(52_434) - 200.0);
        clock.advance(Duration::from_millis(25));
        shown(true);
        at("row-52433", row(52_434) + 20.0 - 200.0);
        at("late", row(52_434) - 200.0);
        clock.advance(Duration::from_millis(35));
        shown(true);
        at("row-52433", row(52_435) - 200.0);
    });
}

#[test]
fn opacity_transitions_and_explicit_animations_report_their_end() {
    on_gtk(|| {
        let (mut application, props) = launch();
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let clock = manual_clock(&harness);
        harness.click("fade");
        clock.advance(Duration::from_millis(50));
        frame(&harness);
        let halfway = harness.expect("panel").opacity();
        assert!((halfway - 0.75).abs() < 2.0 / 255.0, "halfway: {halfway}");
        clock.advance(Duration::from_millis(60));
        frame(&harness);
        assert!((harness.expect("panel").opacity() - 0.5).abs() < 1.0 / 255.0);

        harness.click("slide");
        clock.advance(Duration::from_millis(120));
        frame(&harness);
        assert_eq!(
            *props.log.borrow(),
            vec!["finished Translation".to_owned()],
            "only the component's animation"
        );
    });
}

#[test]
fn reduced_motion_arrives_immediately() {
    on_gtk(|| {
        let (mut application, _props) = launch();
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let clock = manual_clock(&harness);
        harness.with_registry(|registry| registry.set_motion_preference(MotionPreference::Reduced));
        let start = panel_y(&harness);
        harness.click("go");
        clock.advance(Duration::from_millis(1));
        frame(&harness);
        assert_eq!(panel_y(&harness), start + 80, "no motion: straight to the end");
    });
}
