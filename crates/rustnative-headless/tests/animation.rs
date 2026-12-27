//! Animation on the headless model, frame by frame on the virtual clock
//! (Task 3.7): what is drawn, what a component hears, and what never
//! changes — the realized tree, and what the component renders.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use rustnative_core::{
    AnimatedProperty, AnimatedValue, Animation, AnimationRequests, ColumnStyle, Component,
    ComponentContext, Easing, Event, ItemExtent, LayoutStyle, MotionPreference, Node, NodeId,
    NodeOverrides, Overflow, Point, Rect, RowStyle, Size, SizeMode, Transition, VirtualListStyle,
    VirtualRange, Window,
};
use rustnative_headless::{FRAME, HeadlessApp, Query};

/// Ten frames.
const MOTION: Duration = Duration::from_nanos(166_666_670);

#[derive(Default)]
struct Mover {
    renders: Rc<Cell<u32>>,
    lowered: bool,
    swapped: bool,
    gone: bool,
    ended: u32,
    animations: Option<AnimationRequests>,
}

fn linear() -> Transition {
    Transition::new(MOTION).easing(Easing::Linear)
}

fn sized(key: &str, width: u32, height: u32) -> Node {
    let size = LayoutStyle::new().width(SizeMode::Fixed(width)).height(SizeMode::Fixed(height));
    Node::column_with_layout(key, [], size, ColumnStyle::new())
}

impl Component for Mover {
    type Props = Rc<Cell<u32>>;
    type Message = ();
    fn new(renders: Self::Props) -> Self {
        Self { renders, ..Self::default() }
    }
    fn props(&self) -> &Self::Props {
        &self.renders
    }
    fn set_props(&mut self, renders: Self::Props) {
        self.renders = renders;
    }
    fn view(&self) -> Node {
        let above = if self.lowered { 100 } else { 0 };
        let mut nodes = vec![sized("space", 80, above)];
        if !self.gone {
            nodes.push(
                sized("panel", 80, 30)
                    .with_transition(AnimatedProperty::Position, linear())
                    .with_transition(AnimatedProperty::Opacity, linear())
                    .with_opacity(if self.lowered { 0.0 } else { 1.0 }),
            );
        }
        nodes.push(if self.swapped {
            sized("large", 140, 30)
                .with_shared_id("photo")
                .with_transition(AnimatedProperty::Position, linear())
        } else {
            sized("small", 40, 30).with_shared_id("photo")
        });
        nodes.extend(
            ["move", "swap", "slide", "remove"].map(|key| Node::button(key, key.to_owned())),
        );
        nodes.push(Node::label("ended", self.ended.to_string()));
        Node::column("root", nodes)
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.renders.set(self.renders.get() + 1);
        self.animations = Some(context.animations());
        self.view()
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } if target == NodeId::from_key("move") => {
                self.lowered = !self.lowered;
            }
            Event::Click { target } if target == NodeId::from_key("swap") => self.swapped = true,
            Event::Click { target } if target == NodeId::from_key("remove") => self.gone = true,
            Event::Click { target } if target == NodeId::from_key("slide") => {
                let slide = Animation::new(
                    AnimatedProperty::Translation,
                    AnimatedValue::Offset(Point::new(50, 0)),
                    linear(),
                );
                self.animations.as_ref().unwrap().animate("panel", slide);
            }
            Event::AnimationFinished { property: AnimatedProperty::Translation, .. } => {
                self.ended += 1;
            }
            _ => {}
        }
    }
}

/// A panel in a row scrolled past it, in another that is too, and a button
/// that slides it to the left.
#[derive(Default)]
struct Far(Option<AnimationRequests>);

impl Component for Far {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self::default()
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let row = |key: &str, first| {
            let far = sized(&format!("{key}-far"), 1_500_000_000, 30);
            let end = Node::button(format!("{key}-end"), "slide");
            let layout = LayoutStyle::new().width(SizeMode::Fixed(300));
            let style = RowStyle::new().overflow(Overflow::Scroll);
            Node::row_with_layout(key, [first, far, end], layout, style)
        };
        row("outer", row("inner", sized("panel", 80, 30)))
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.0 = Some(context.animations());
        self.view()
    }
    fn update(&mut self, event: Event) {
        if let Event::Click { .. } = event {
            let left = AnimatedValue::Offset(Point::new(-50, 0));
            let slide = Animation::new(AnimatedProperty::Translation, left, linear());
            self.0.as_ref().unwrap().animate("panel", slide);
        }
    }
}

fn launch() -> (HeadlessApp, Rc<Cell<u32>>) {
    let renders = Rc::new(Cell::new(0));
    let props = Rc::clone(&renders);
    let window = Window::new("animation", Size::new(300, 500));
    (HeadlessApp::launch(window, move || Mover::new(Rc::clone(&props))), renders)
}

fn drawn(app: &HeadlessApp, key: &str) -> Rect {
    app.drawn_rect(&Query::key(key)).unwrap()
}

fn click(app: &mut HeadlessApp, key: &str) {
    app.click(&Query::key(key)).unwrap();
}

// U51c: it was moved on past the end of what a coordinate can say.
#[test]
fn what_is_as_far_away_as_a_coordinate_goes_is_drawn_there_while_it_moves() {
    let window = Window::new("animation", Size::new(300, 500));
    let mut app = HeadlessApp::launch(window, || Far::new(()));
    app.tab();
    app.tab();
    click(&mut app, "outer-end");
    app.advance(FRAME * 5);
    assert_eq!(app.animated(&Query::key("panel")).unwrap().translation, Some(Point::new(-25, 0)));
    assert_eq!(drawn(&app, "panel").x, i32::MIN);
}

#[test]
fn a_transition_is_drawn_frame_by_frame_and_the_realized_tree_is_where_it_ends() {
    let (mut app, renders) = launch();
    let start = drawn(&app, "panel").y;
    click(&mut app, "move");
    let rendered = renders.get();
    let end = app.find(&Query::key("panel")).unwrap().window_rect.y;
    assert_eq!(end, start + 100, "layout put it there at once");
    assert_eq!(drawn(&app, "panel").y, start, "and it is still drawn where it was");

    app.advance(FRAME * 5);
    assert_eq!(drawn(&app, "panel").y, start + 50);
    let opacity = app.animated(&Query::key("panel")).unwrap().opacity.unwrap().get();
    assert!((opacity - 0.5).abs() < 0.01, "{opacity}");

    app.advance(FRAME * 5);
    assert_eq!(drawn(&app, "panel").y, end);
    assert_eq!(app.animated(&Query::key("panel")).unwrap(), NodeOverrides::default());
    assert_eq!(renders.get(), rendered, "no frame rendered");
}

#[test]
fn reduced_motion_ends_a_transition_within_a_frame() {
    let (mut app, _) = launch();
    app.application_mut().set_motion_preference(MotionPreference::Reduced);
    let start = drawn(&app, "panel").y;
    click(&mut app, "move");
    app.advance(FRAME);
    assert_eq!(drawn(&app, "panel").y, start + 100);
    assert_eq!(app.animated(&Query::key("panel")).unwrap(), NodeOverrides::default());
}

#[test]
fn a_transition_turned_round_goes_back_from_where_it_was_drawn() {
    let (mut app, _) = launch();
    let start = drawn(&app, "panel").y;
    click(&mut app, "move");
    app.advance(FRAME * 5);
    click(&mut app, "move");
    assert_eq!(drawn(&app, "panel").y, start + 50, "it does not jump");
    app.advance(FRAME * 5);
    assert_eq!(drawn(&app, "panel").y, start + 25);
    app.advance(FRAME * 5);
    assert_eq!(drawn(&app, "panel").y, start);
}

#[test]
fn a_component_hears_once_that_its_animation_ended() {
    let (mut app, _) = launch();
    let start = drawn(&app, "panel").x;
    click(&mut app, "slide");
    app.advance(FRAME * 5);
    assert_eq!(drawn(&app, "panel").x, start + 25);
    assert!(app.find(&Query::text("0")).is_ok(), "not ended yet");
    app.advance(MOTION);
    assert_eq!(drawn(&app, "panel").x, start, "it rests where layout says");
    assert!(app.find(&Query::text("1")).is_ok(), "the component heard of the end");
}

#[test]
fn a_node_with_a_shared_identity_grows_out_of_the_one_it_replaces() {
    let (mut app, _) = launch();
    click(&mut app, "swap");
    assert_eq!(drawn(&app, "large").width, 40);
    app.advance(FRAME * 5);
    assert_eq!(drawn(&app, "large").width, 90);
    app.advance(FRAME * 5);
    assert_eq!(drawn(&app, "large").width, 140);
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
    let mut app =
        HeadlessApp::launch(Window::new("Stepped", Size::new(300, 500)), || Stepped::new(()));
    let list = Query::key("list");
    app.scroll(&list, (1 << 21) - 100).unwrap();
    assert_eq!(app.find(&list).unwrap().origin.y, 0);
    let (start, badge) = (drawn(&app, "row-52433").y, drawn(&app, "early").y);
    click(&mut app, "swap");
    app.advance(FRAME * 5);
    assert_eq!(drawn(&app, "row-52433").y, start + 40, "halfway to two rows down");

    app.scroll(&list, 200).unwrap();
    assert_ne!(app.find(&list).unwrap().origin.y, 0, "the list counts from elsewhere");
    assert_eq!(drawn(&app, "row-52433").y, start + 40 - 200);
    assert_eq!(drawn(&app, "late").y, badge - 200, "from where the one it replaces was");
    app.advance(FRAME * 2);
    assert_eq!(drawn(&app, "row-52433").y, start + 56 - 200, "on its way as it was");
    app.advance(FRAME * 3);
    assert_eq!(drawn(&app, "row-52433").y, start + 80 - 200);
    assert_eq!(drawn(&app, "late").y, badge - 200);
}

#[test]
fn a_node_removed_while_it_animates_leaves_nothing_running() {
    let (mut app, renders) = launch();
    click(&mut app, "slide");
    app.advance(FRAME);
    click(&mut app, "remove");
    let rendered = renders.get();
    app.advance(MOTION * 2);
    assert_eq!(renders.get(), rendered, "no end was reported for a node that is gone");
}
