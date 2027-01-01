//! Animation, virtual lists, canvas, native surfaces, and host content on a
//! real device (Phase 5).

use std::time::Duration;

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AnimatedProperty, Application, Color, ColumnStyle,
    Component, ComponentContext, DrawList, Event, HostContent, ItemExtent, LayoutStyle, Node,
    NodeKind, Paint, Rect, RectF, Size, SizeMode, Transition, VirtualElement, VirtualListStyle,
    VirtualRange, Window, WindowId, WindowRequests,
};

use raw_window_handle::HasWindowHandle as _;

use super::harness::{Harness, Instrumentation, java, keep, on_main, with_kept};
use crate::jni_host::{Arg, Class, call};

/// A box whose opacity transitions when clicked.
struct Fader {
    faded: bool,
}

impl Component for Fader {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { faded: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "root",
            [
                Node::button("fade", "Fade"),
                Node::label("box", "Fading")
                    .with_opacity(if self.faded { 0.0 } else { 1.0 })
                    .with_transition(
                        AnimatedProperty::Opacity,
                        Transition::new(Duration::from_millis(600)),
                    ),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.faded = !self.faded;
        }
    }
}

/// A panel under a button, which a press takes down, and which moves there.
struct Lowered(bool);

impl Component for Lowered {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(false)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let fixed =
            |height| LayoutStyle::new().width(SizeMode::Fixed(80)).height(SizeMode::Fixed(height));
        let above = if self.0 { 96 } else { 0 };
        Node::column(
            "root",
            [
                Node::button("move", "Move"),
                Node::column_with_layout("space", [], fixed(above), ColumnStyle::new()),
                Node::column_with_layout("panel", [], fixed(32), ColumnStyle::new())
                    .with_transition(
                        AnimatedProperty::Position,
                        Transition::new(Duration::from_secs(5)),
                    ),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        self.0 |= matches!(event, Event::Click { .. });
    }
}

// Android attaches an activity before it gives it a size. The layout made
// then, at none or at the last activity's, is seen by nobody, and what
// declares a motion moved from there when the window opened.
pub(super) fn nothing_moves_as_a_window_opens(_: &Instrumentation) {
    on_main(|| {
        keep(Harness::launch(Application::new(
            Lowered::new(()),
            Window::new("Lowered", Size::new(300, 300)),
        )));
        with_kept(|harness| {
            let moves = || {
                harness.with_registry(|registry| {
                    registry.windows[&WindowId::PRIMARY].animation.timeline.is_active()
                })
            };
            assert!(!moves(), "the first activity opens with the panel at its place");
            let place = harness.frame("panel");
            let before = harness.placed("panel").expect("placed").y;

            // The next activity, in place of one that Android took back: it
            // has no size yet, and the window still has the last one's.
            let root = harness.root().expect("the window has a root");
            let [left, top, width, height] = crate::rendering::controls::frame(&root);
            let lay_out = |edges: [i32; 4]| {
                call(&root, "layout", "(IIII)V", &edges.map(Arg::Int)).expect("laid out");
            };
            harness
                .with_registry(|registry| {
                    registry.activity_gone(WindowId::PRIMARY);
                    lay_out([0; 4]);
                    let window = registry.windows.get_mut(&WindowId::PRIMARY).expect("the window");
                    window.size = Size::new(40, 900);
                    let activity = super::harness::test_activity();
                    registry.attach_activity(WindowId::PRIMARY, activity, root.clone(), None)
                })
                .expect("attached again");
            harness.pump();
            let y = |harness: &Harness| harness.placed("panel").expect("placed").y;
            assert_ne!(y(harness), before, "it is laid out for the last one");
            lay_out([left, top, left + width, top + height]);
            harness.pump();
            assert!(!moves(), "the next activity opens with the panel at its place");
            assert_eq!(y(harness), before);
            assert_eq!(harness.frame("panel"), place, "where it is drawn");

            harness.click("move");
            assert!(moves(), "what a person sees move still does");
        });
    });
}

/// Opens [`Lowered`] in a window of its own.
struct Opens(Option<WindowRequests>);

impl Component for Opens {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(None)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::button("open", "Open")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.0 = Some(context.windows());
        self.view()
    }
    fn update(&mut self, event: Event) {
        if let (Event::Click { .. }, Some(windows)) = (event, &self.0) {
            windows.open(Lowered::new(()), Window::new("Lowered", Size::new(300, 300)), None);
        }
    }
}

// The same where Android itself makes the activity, attaches it and then
// gives it its size, as it does at each launch.
pub(super) fn nothing_moves_in_an_activity_android_opens(instrumentation: &Instrumentation) {
    /// Whether the second window is there, and at a size; whether it moves.
    fn second() -> Option<(bool, bool)> {
        with_kept(|harness| {
            harness.with_registry(|registry| {
                let mut others =
                    registry.windows.iter().filter(|(id, _)| **id != WindowId::PRIMARY);
                let (_, runtime) = others.next()?;
                let shown = runtime.renderer.as_ref().is_some_and(|renderer| {
                    renderer.placed.len() > 1 && runtime.size.width > 0 && runtime.size.height > 0
                });
                Some((shown, runtime.animation.timeline.is_active()))
            })
        })
    }
    on_main(|| {
        keep(Harness::launch(Application::new(
            Opens::new(()),
            Window::new("Opens", Size::new(300, 300)),
        )));
        with_kept(|harness| harness.click("open"));
    });
    let soon = Duration::from_secs(10);
    instrumentation.wait_for("the second window at its size", soon, || {
        second().is_some_and(|(shown, _)| shown)
    });
    // The motion takes five seconds: one that began is still going.
    let moves = on_main(|| second().is_some_and(|(_, moves)| moves));
    on_main(|| {
        with_kept(|harness| {
            harness.with_registry(|registry| {
                let ids = registry.with_application(|application| application.window_ids());
                let second = ids.into_iter().find(|id| *id != WindowId::PRIMARY);
                registry.close_requested(second.expect("the second window")).expect("closed");
            });
        });
    });
    instrumentation.wait_for("the window to go", soon, || second().is_none());
    instrumentation.bring_to_front();
    assert!(!moves, "it opens with the panel at its place");
}

fn alpha(key: &'static str) -> f32 {
    on_main(move || {
        with_kept(|harness| {
            let view = harness.expect(key);
            java(Class::Probe, "style", "(Landroid/view/View;)[F", &[Arg::Obj(&view)]).floats()[6]
        })
    })
}

pub(super) fn a_transition_runs_across_frames_and_settles(instrumentation: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Fader::new(()),
            Window::new("Fader", Size::new(300, 300)),
        ));
        harness.click("fade");
        keep(harness);
    });
    // The main looper runs Choreographer's frames while this thread samples
    // the view's alpha. A fixed sleep before one sample was flaky on a
    // loaded emulator (the frames had not started, or had all run); every
    // sample is kept instead, and one of them must be partway.
    let active = || {
        on_main(|| {
            with_kept(|harness| {
                harness.with_registry(|registry| {
                    registry.windows[&WindowId::PRIMARY].animation.timeline.is_active()
                })
            })
        })
    };
    let mut samples = Vec::new();
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < until {
        let sample = alpha("box");
        samples.push(sample);
        if sample < 0.01 && !active() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    instrumentation.wait_for("the transition to end", Duration::from_secs(5), move || {
        with_kept(|harness| {
            harness.with_registry(|registry| {
                !registry.windows[&WindowId::PRIMARY].animation.timeline.is_active()
            })
        })
    });
    assert!(
        samples.iter().any(|value| *value > 0.02 && *value < 0.98),
        "a frame partway through the transition: {samples:?}"
    );
    assert!(alpha("box") < 0.01, "it settled at its target");
}

// Review of core: the way to invisible ran on, and the box was back at its end.
pub(super) fn a_transition_turned_back_at_once_does_not_run(instrumentation: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Fader::new(()),
            Window::new("Fader", Size::new(300, 300)),
        ));
        harness.click("fade");
        harness.click("fade");
        keep(harness);
    });
    // As long as the transition takes, and more. No time passes for certain
    // between the clicks, or a little: it may have begun to fade.
    let mut lowest = 1.0_f32;
    for _ in 0..80 {
        lowest = lowest.min(alpha("box"));
        std::thread::sleep(Duration::from_millis(10));
    }
    instrumentation.wait_for("the transition to end", Duration::from_secs(5), move || {
        with_kept(|harness| {
            harness.with_registry(|registry| {
                !registry.windows[&WindowId::PRIMARY].animation.timeline.is_active()
            })
        })
    });
    assert!(lowest > 0.5, "it faded to {lowest}");
    assert!(alpha("box") > 0.99, "it is as it was");
}

/// A hundred thousand rows, of which only the visible range is rendered.
struct Rows {
    range: VirtualRange,
    renders: u32,
}

impl Component for Rows {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { range: VirtualRange::EMPTY, renders: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let rows = self.range.indices().map(|index| {
            Node::column_with_layout(
                format!("row-{index}"),
                [Node::label(format!("label-{index}"), format!("Row {index}"))],
                LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(40)),
                ColumnStyle::new(),
            )
            .with_item_index(index)
        });
        Node::virtual_list_with_layout(
            "list",
            VirtualListStyle::new(100_000, ItemExtent::Fixed(40)).overscan(2),
            LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(400)),
            rows,
        )
    }
    fn render(&mut self, _context: &mut ComponentContext<'_, ()>) -> Node {
        self.renders += 1;
        self.view()
    }
    fn update(&mut self, event: Event) {
        if let Event::VisibleRangeChanged { range, .. } = event {
            self.range = range;
        }
    }
}

pub(super) fn a_hundred_thousand_rows_realize_a_screenful_and_recycle(_: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Rows::new(()),
            Window::new("Rows", Size::new(360, 600)),
        ));
        let realized = harness.realized();
        assert!(realized < 60, "a screenful of rows, not a hundred thousand ({realized} views)");
        assert!(harness.view("label-0").is_some(), "the first row is realized");
        let (created, _) = harness.census();
        let list = harness.expect("list");
        let density = harness.density();
        // Far down the list: rows recycle their views.
        java(
            Class::Views,
            "scrollTo",
            "(Landroid/view/View;II)V",
            &[Arg::Obj(&list), Arg::Int(0), Arg::Int(crate::units::to_px(40 * 50_000, density))],
        );
        harness.pump();
        assert!(harness.view("label-50000").is_some(), "row 50 000 is realized after the scroll");
        assert!(harness.view("label-0").is_none(), "row 0 is gone");
        let (after, _) = harness.census();
        assert!(
            after - created < 40,
            "the new rows reused the old rows' views ({} made)",
            after - created
        );
        assert!(harness.realized() < 60);
    });
}

/// A list that ninety million rows are put before when it is told.
struct Prepended {
    range: VirtualRange,
    before: usize,
}

impl Component for Prepended {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { range: VirtualRange::EMPTY, before: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        // Named by its place after the rows put before it, so that a row is
        // the same one after as before.
        let rows = self.range.indices().map(|index| {
            let (side, name) = if index < self.before {
                ("before", self.before - index)
            } else {
                ("row", index - self.before)
            };
            Node::column_with_layout(
                format!("{side}-{name}"),
                [Node::label(format!("label-{side}-{name}"), format!("Row {name}"))],
                LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(40)),
                ColumnStyle::new(),
            )
            .with_item_index(index)
        });
        let list = Node::virtual_list_with_layout(
            "list",
            VirtualListStyle::new(self.before + 1_000, ItemExtent::Fixed(40)).overscan(2),
            LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(400)),
            rows,
        );
        Node::column("window", [Node::button("prepend", "Prepend"), list])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::VisibleRangeChanged { range, .. } => self.range = range,
            Event::Click { .. } => {
                self.before += 90_000_000;
                self.range.first += 90_000_000;
                self.range.last_exclusive += 90_000_000;
            }
            _ => {}
        }
    }
}

// L3-F43: past 2^31 dp every row was at `i32::MAX`, and no view is that long.
pub(super) fn rows_past_two_to_the_31_dp_are_where_they_are_scrolled_to(_: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Prepended::new(()),
            Window::new("Prepended", Size::new(360, 600)),
        ));
        let list = harness.expect("list");
        let scrolled = || {
            java(Class::Views, "scrollOffset", "(Landroid/view/View;)[I", &[Arg::Obj(&list)]).ints()
                [1]
        };
        let scroll_by = |dp: i32| {
            let y = scrolled() + crate::units::to_px(dp, harness.density());
            java(
                Class::Views,
                "scrollTo",
                "(Landroid/view/View;II)V",
                &[Arg::Obj(&list), Arg::Int(0), Arg::Int(y)],
            );
            harness.pump();
        };
        let shown_at = |row: &str| harness.frame(row)[1] - scrolled();
        scroll_by(40 * 20);
        let before = shown_at("row-22");
        harness.click("prepend");
        harness.pump();
        let after = shown_at("row-22");
        assert!((after - before).abs() <= 1, "row 22 went from {before} to {after}");
        scroll_by(40 * 100);
        let moved = shown_at("row-122");
        assert!((moved - before).abs() <= 1, "row 122 is at {moved}, not {before}");
        scroll_by(-40 * 125);
        assert!(harness.view("before-3").is_some(), "the rows put before are reached");
        // The list's end, which is within one view of here.
        scroll_by(40 * 1_000);
        assert!(harness.view("row-999").is_some(), "the last row is reached");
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
                    .with_transition(
                        AnimatedProperty::Position,
                        Transition::new(Duration::from_millis(600)),
                    )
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

/// Launches [`Stepped`] scrolled to just before its rows count from
/// elsewhere, and keeps it.
fn before_the_step() {
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Stepped::new(()),
            Window::new("Stepped", Size::new(360, 600)),
        ));
        scroll_list(&harness, (1 << 21) - 100);
        keep(harness);
    });
}

/// Where the view of the list stands, in pixels.
fn list_stands(harness: &Harness) -> i32 {
    let list = harness.expect("list");
    java(Class::Views, "scrollOffset", "(Landroid/view/View;)[I", &[Arg::Obj(&list)]).ints()[1]
}

/// Scrolls the list by `dp`, as its view scrolls.
fn scroll_list(harness: &Harness, dp: i32) {
    let list = harness.expect("list");
    let y = list_stands(harness) + crate::units::to_px(dp, harness.density());
    let args = [Arg::Obj(&list), Arg::Int(0), Arg::Int(y)];
    java(Class::Views, "scrollTo", "(Landroid/view/View;II)V", &args);
    harness.settle();
}

/// How far under the top of the list row `key` is, in pixels.
fn under_the_top(harness: &Harness, key: &str) -> i32 {
    harness.frame(key)[1] - list_stands(harness)
}

/// `expected` of a view that [`under_the_top`] says is at `at`, give or take
/// the pixel each of two lengths is rounded by.
fn assert_near(at: i32, expected: i32, what: &str) {
    assert!((at - expected).abs() <= 2, "{what}: at {at}, not {expected}");
}

// Review of U20c, P2-2: more than 250 ms after the last scroll that a scroll
// view was told to run, the call that ends one starts one, which pulled the
// list back to where it was at the step for the next 250 ms.
pub(super) fn a_scroll_made_after_a_step_of_the_origin_stays(instrumentation: &Instrumentation) {
    before_the_step();
    for back in [false, true] {
        // The looper runs, and frames with it.
        std::thread::sleep(Duration::from_millis(400));
        let expected = on_main(move || {
            with_kept(|harness| {
                let (step, more) = if back { (-200, -40) } else { (200, 40) };
                scroll_list(harness, step);
                let row = under_the_top(harness, "row-52431");
                scroll_list(harness, more);
                let moved = under_the_top(harness, "row-52431");
                let more = crate::units::to_px(more, harness.density());
                assert_near(moved, row - more, "row 52431, scrolled on");
                moved
            })
        });
        std::thread::sleep(Duration::from_millis(400));
        instrumentation.wait_idle();
        let after = on_main(|| with_kept(|harness| under_the_top(harness, "row-52431")));
        assert_near(after, expected, "row 52431, frames later");
    }
}

// A finger goes by how far it moved: the step is not a movement of its own.
pub(super) fn a_finger_drags_a_list_on_past_a_step_of_its_origin(_: &Instrumentation) {
    // `MotionEvent` actions.
    const DOWN: i32 = 0;
    const MOVE: i32 = 2;
    const CANCEL: i32 = 3;
    before_the_step();
    on_main(|| {
        with_kept(|harness| {
            let list = harness.expect("list");
            let px = |dp: i32| crate::units::to_px(dp, harness.density());
            let touch = |action: i32, y: i32, millis: i64| {
                #[allow(clippy::cast_precision_loss, reason = "a few hundred pixels")]
                let y = px(y) as f32;
                let taken = java(
                    Class::Probe,
                    "touch",
                    "(Landroid/view/View;FFIJJ)Z",
                    &[
                        Arg::Obj(&list),
                        Arg::Float(20.0),
                        Arg::Float(y),
                        Arg::Int(action),
                        Arg::Long(1_000),
                        Arg::Long(1_000 + millis),
                    ],
                );
                assert!(taken.bool(), "the list takes touch {action}");
                harness.settle();
            };
            touch(DOWN, 390, 0);
            // Past the distance under which a touch may still be a tap.
            touch(MOVE, 340, 16);
            let row = under_the_top(harness, "row-52433");
            // Over the step, and on.
            touch(MOVE, 240, 32);
            assert_near(under_the_top(harness, "row-52433"), row - px(100), "over the step");
            touch(MOVE, 180, 48);
            assert_near(under_the_top(harness, "row-52433"), row - px(160), "and on");
            touch(CANCEL, 180, 64);
        });
    });
}

/// The counts a list of 40 dp rows is tried with: more than Android's
/// content view holds, and more than a coordinate reaches.
const FAR: [usize; 2] = [1_000_000, 250_000_000];

/// A list that keeps its first and its last row realized wherever it is
/// scrolled, as it keeps the one that has the focus.
struct Ends {
    range: VirtualRange,
    count: usize,
    axis: rustnative_core::Axis,
    direction: rustnative_core::LayoutDirection,
    /// What a row is said to be long, and is.
    extent: (ItemExtent, u32),
    /// What the last row, a field, holds. A button without it.
    typed: Option<String>,
    /// In a container that scrolls, with this much above it.
    under: Option<u32>,
    /// The last row is this high instead, with a button, `end`, at its end.
    tall: Option<u32>,
}

impl Ends {
    fn of(count: usize) -> Self {
        Self {
            range: VirtualRange::EMPTY,
            count,
            axis: rustnative_core::Axis::Vertical,
            direction: rustnative_core::LayoutDirection::Ltr,
            extent: (ItemExtent::Fixed(40), 40),
            typed: None,
            under: None,
            tall: None,
        }
    }

    /// Shows it, and the keys of its first and its last row.
    fn show(self, instrumentation: &Instrumentation) -> [String; 2] {
        let ends = [0, self.count - 1].map(|index| format!("row-{index}"));
        on_main(move || {
            keep(Harness::launch(Application::new(
                self,
                Window::new("both ends of a list", Size::new(360, 600)),
            )));
        });
        instrumentation.wait_idle();
        ends
    }
}

impl Component for Ends {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self::of(FAR[0])
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let end = self.count - 1;
        let down = self.axis == rustnative_core::Axis::Vertical;
        let long = SizeMode::Fixed(self.extent.1);
        let layout = if down {
            LayoutStyle::new().width(SizeMode::Fill).height(long)
        } else {
            LayoutStyle::new().width(long).height(SizeMode::Fill)
        };
        let high = |key: &str, dp| {
            let layout = LayoutStyle::new().height(SizeMode::Fixed(dp));
            Node::column_with_layout(key, [], layout, ColumnStyle::new())
        };
        let between = self.range.indices().filter(|index| (1..end).contains(index));
        let rows = std::iter::once(0).chain(between).chain([end]).map(|index| {
            let key = format!("row-{index}");
            match &self.typed {
                Some(typed) if index == end => {
                    Node::text_input_with_layout(key, typed.clone(), layout)
                }
                _ if index == end && self.tall.is_some() => {
                    let tall = self.tall.unwrap_or_default();
                    let button = Node::button_with_layout("end", "End", layout);
                    let children = [high("before-the-end", tall - self.extent.1), button];
                    let layout = LayoutStyle::new().width(SizeMode::Fill);
                    let layout = layout.height(SizeMode::Fixed(tall));
                    Node::column_with_layout(key, children, layout, ColumnStyle::new())
                }
                _ => Node::button_with_layout(key, "Row", layout),
            }
            .with_item_index(index)
        });
        let list = Node::virtual_list_with_layout(
            "list",
            VirtualListStyle::new(self.count, self.extent.0).axis(self.axis).overscan(1),
            // No wider than a phone of 320 dp leaves it: a narrower list ends
            // sooner, and so does its last row.
            LayoutStyle::new().width(SizeMode::Fixed(240)).height(SizeMode::Fixed(if down {
                400
            } else {
                60
            })),
            rows,
        );
        let (children, layout, style) = match self.under {
            Some(dp) => (
                vec![high("above", dp), list, high("below", 2_000)],
                LayoutStyle::new().height(SizeMode::Fixed(500)),
                ColumnStyle::new().overflow(rustnative_core::Overflow::Scroll),
            ),
            None => (vec![list], LayoutStyle::new(), ColumnStyle::new()),
        };
        Node::column_with_layout("around", children, layout.direction(self.direction), style)
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::VisibleRangeChanged { range, .. } => self.range = range,
            Event::TextChanged { value, .. } => self.typed = Some(value),
            _ => {}
        }
    }
}

/// How far row `key` begins from where the list does as it is read, in
/// pixels: along its axis, from the right end when that is right to left.
fn from_the_start(harness: &Harness, key: &str, across: bool, rtl: bool) -> i32 {
    if !across {
        return under_the_top(harness, key);
    }
    let list = harness.expect("list");
    let stands =
        java(Class::Views, "scrollOffset", "(Landroid/view/View;)[I", &[Arg::Obj(&list)]).ints()[0];
    let [left, _, width, _] = harness.frame(key);
    let left = left - stands;
    if rtl { harness.frame("list")[2] - (left + width) } else { left }
}

/// Sees that row `key` is where `expected` dp from the start of the list
/// are, after `what`, and stays there: a scroll that still ran would take it
/// away.
fn comes_to(
    instrumentation: &Instrumentation,
    key: &str,
    (across, rtl): (bool, bool),
    expected: i32,
    what: &str,
) {
    // Where it was each time says what took it elsewhere.
    let mut seen = Vec::new();
    let mut end = 0;
    for wait in [0, 50, 50, 100, 200, 400] {
        std::thread::sleep(Duration::from_millis(wait));
        instrumentation.wait_idle();
        let row = key.to_owned();
        let at = on_main(move || {
            with_kept(|harness| {
                harness.settle();
                let end = crate::units::to_px(expected, harness.density());
                (from_the_start(harness, &row, across, rtl), end)
            })
        });
        seen.push(at.0);
        end = at.1;
    }
    for at in &seen[1..] {
        assert_near(*at, end, &format!("{key} after {what}, seen at {seen:?}"));
    }
}

/// Whether view `key` has the focus (main thread).
fn has_focus(key: &str) -> bool {
    with_kept(|harness| call(&harness.expect(key), "isFocused", "()Z", &[]))
        .is_ok_and(crate::jni_host::Ret::bool)
}

/// Gives view `key` the focus, as the application does (main thread).
fn take_focus(key: &str) {
    with_kept(|harness| {
        let taken = call(&harness.expect(key), "requestFocus", "()Z", &[]);
        assert!(taken.is_ok_and(crate::jni_host::Ret::bool), "{key} takes the focus");
    });
}

/// Tab from the first row back to the last one and on to the first again,
/// twice: `end` is where the last one begins in the list then, in dp.
fn tab_from_end_to_end(
    instrumentation: &Instrumentation,
    [first, last]: &[String; 2],
    along: (bool, bool),
    end: i32,
) {
    /// `KeyEvent.META_SHIFT_ON` and `META_SHIFT_LEFT_ON`.
    const SHIFT: i32 = 0x41;
    // Out of touch mode a button takes the focus, and the keys are not for
    // what an earlier test typed in.
    let _keys = (instrumentation.touch_mode(false), instrumentation.past_keyboard());
    let key = first.clone();
    on_main(move || take_focus(&key));
    comes_to(instrumentation, first, along, 0, "it is shown");
    for (meta, row, at) in [(SHIFT, last, end), (0, first, 0), (SHIFT, last, end)] {
        instrumentation.tab(meta);
        let key = row.clone();
        instrumentation
            .wait_for("the row with the focus", Duration::from_secs(5), move || has_focus(&key));
        comes_to(instrumentation, row, along, at, "a Tab");
    }
}

/// Whether the row `before` the last one of `count` is realized, and where
/// it is under the top of the list, in pixels.
fn row_before_the_last(count: usize, before: usize) -> i32 {
    let key = format!("row-{}", count - 1 - before);
    on_main(move || with_kept(|harness| under_the_top(harness, &key)))
}

// OWED 201 (U20c, U51c's A4): Android scrolls to what has the focus no
// further than its content view is long, and a row past what a coordinate
// reaches is held nearer than it lies.
pub(super) fn the_focus_scrolls_to_a_row_no_coordinate_reaches(instrumentation: &Instrumentation) {
    for count in FAR {
        let ends = Ends::of(count).show(instrumentation);
        tab_from_end_to_end(instrumentation, &ends, (false, false), 360);
        // The rows it lies among are there too.
        let px = on_main(|| with_kept(|harness| crate::units::to_px(40, harness.density())));
        for before in 1..=9 {
            let at = row_before_the_last(count, before);
            assert_near(at, px * (9 - i32::try_from(before).unwrap_or(0)), "a row before it");
        }
    }
}

pub(super) fn the_focus_scrolls_to_a_far_row_of_a_list_that_runs_sideways(
    instrumentation: &Instrumentation,
) {
    use rustnative_core::LayoutDirection::{Ltr, Rtl};
    for (count, direction) in [(FAR[0], Ltr), (FAR[1], Ltr), (FAR[0], Rtl), (FAR[1], Rtl)] {
        let list = Ends { axis: rustnative_core::Axis::Horizontal, direction, ..Ends::of(count) };
        let ends = list.show(instrumentation);
        tab_from_end_to_end(instrumentation, &ends, (true, direction == Rtl), 200);
    }
}

// The row is seen through every container around it, and not through its
// list alone.
pub(super) fn the_focus_scrolls_to_a_far_row_in_a_list_that_is_itself_scrolled(
    instrumentation: &Instrumentation,
) {
    for count in FAR {
        let list = Ends { under: Some(900), ..Ends::of(count) };
        let ends = list.show(instrumentation);
        tab_from_end_to_end(instrumentation, &ends, (false, false), 360);
        the_list_ends_in_sight("a Tab");
    }
}

/// Sees that the container around the list shows its last row, 40 dp high,
/// after `what`, and says where it stands, in pixels. Below the list is more
/// than the container shows: scrolled as far as it goes, it is past the row.
fn the_list_ends_in_sight(what: &str) -> i32 {
    let (stands, seen, high, row) = on_main(|| {
        with_kept(|harness| {
            let around = harness.expect("around");
            let args = [Arg::Obj(&around)];
            let stands =
                java(Class::Views, "scrollOffset", "(Landroid/view/View;)[I", &args).ints()[1];
            let bottom = harness.frame("list")[1] + harness.frame("list")[3] - stands;
            let row = crate::units::to_px(40, harness.density());
            (stands, bottom, harness.frame("around")[3], row)
        })
    });
    let whole = row - 2..=high + 2;
    assert!(whole.contains(&seen), "the list ends at {seen} of {high} after {what}");
    stands
}

// What a list was told its rows are long is not what they are: those around
// the far one are measured only once it is there.
pub(super) fn the_focus_scrolls_to_a_far_row_among_rows_never_measured(
    instrumentation: &Instrumentation,
) {
    for count in FAR {
        let list = Ends { extent: (ItemExtent::Estimated(40), 60), ..Ends::of(count) };
        let ends = list.show(instrumentation);
        tab_from_end_to_end(instrumentation, &ends, (false, false), 340);
    }
}

/// Composes `text` in the field `key`, unless it is empty: what it composes
/// (main thread).
fn composes(key: &str, text: &str) -> String {
    with_kept(|harness| {
        let field = harness.expect(key);
        let args = [Arg::Obj(&field), Arg::Str(text)];
        let signature = "(Landroid/view/View;Ljava/lang/String;)Ljava/lang/String;";
        java(Class::Probe, "composing", signature, &args).string().unwrap_or_default()
    })
}

/// Scrolls the list a long way up, as a person does who leaves its field
/// `key`, and sees that nothing brings it back.
fn leave(instrumentation: &Instrumentation, key: &str) {
    for _ in 0..6 {
        on_main(|| with_kept(|harness| scroll_list(harness, -1_500_000)));
        instrumentation.wait_idle();
    }
    std::thread::sleep(Duration::from_millis(400));
    instrumentation.wait_idle();
    let row = key.to_owned();
    let (at, far) = on_main(move || {
        with_kept(|harness| {
            harness.settle();
            assert!(has_focus(&row), "it keeps the focus");
            (under_the_top(harness, &row), crate::units::to_px(1_000_000, harness.density()))
        })
    });
    assert!(at > far, "the list stays where the person scrolled it: the field is {at} px down");
}

/// Asks for row `key` to be shown, as a screen reader does (main thread).
fn show_on_screen(key: &str) {
    /// `android.R.id.accessibilityActionShowOnScreen`.
    const SHOW_ON_SCREEN: i32 = 0x0102_0036;
    with_kept(|harness| {
        let args = [Arg::Int(SHOW_ON_SCREEN), Arg::Null];
        let signature = "(ILandroid/os/Bundle;)Z";
        call(&harness.expect(key), "performAccessibilityAction", signature, &args)
            .expect("the action");
    });
}

// Android brings what is typed in and what a screen reader asks for into
// view by itself, and no further than its content view is long either.
pub(super) fn a_far_field_comes_back_when_it_is_typed_in_or_asked_for(
    instrumentation: &Instrumentation,
) {
    for count in FAR {
        let [_, last] =
            Ends { typed: Some(String::new()), ..Ends::of(count) }.show(instrumentation);
        let key = last.clone();
        on_main(move || take_focus(&key));
        comes_to(instrumentation, &last, (false, false), 360, "the application gave it the focus");
        let key = last.clone();
        assert_eq!(on_main(move || composes(&key, "ab")), "ab");
        comes_to(instrumentation, &last, (false, false), 360, "typing in sight");

        leave(instrumentation, &last);
        let key = last.clone();
        assert_eq!(on_main(move || composes(&key, "")), "ab", "and what is composed in it");
        let key = last.clone();
        assert_eq!(on_main(move || composes(&key, "abc")), "abc");
        comes_to(instrumentation, &last, (false, false), 360, "typing out of sight");
        let key = last.clone();
        let (composed, focused) = on_main(move || (composes(&key, ""), has_focus(&key)));
        assert_eq!((composed.as_str(), focused), ("abc", true), "typed in where it was");

        leave(instrumentation, &last);
        let key = last.clone();
        on_main(move || show_on_screen(&key));
        comes_to(instrumentation, &last, (false, false), 360, "a screen reader asked for it");
    }
}

// What is shown is what was asked for, and not the start of the row it is in: a
// row longer than its list has it out of sight then.
pub(super) fn a_screen_reader_comes_to_the_end_of_a_far_row_longer_than_its_list(
    instrumentation: &Instrumentation,
) {
    for count in FAR {
        let estimated = (ItemExtent::Estimated(40), 40);
        let shown = Ends { extent: estimated, tall: Some(700), ..Ends::of(count) };
        let [_, last] = shown.show(instrumentation);
        on_main(|| show_on_screen("end"));
        // The row ends where the list, 400 dp high, does.
        comes_to(instrumentation, &last, (false, false), -300, "its end was asked for");
    }
}

// Each scroll view around a field that is typed in is told where the field is
// before the one within it has scrolled: the container, which showed the end of
// its list all along, went as far as it goes, and not all the way back.
pub(super) fn a_far_field_that_is_typed_in_comes_back_in_a_list_that_is_itself_scrolled(
    instrumentation: &Instrumentation,
) {
    for count in FAR {
        let [_, last] = Ends { typed: Some(String::new()), under: Some(900), ..Ends::of(count) }
            .show(instrumentation);
        let key = last.clone();
        on_main(move || take_focus(&key));
        comes_to(instrumentation, &last, (false, false), 360, "the application gave it the focus");
        let stood = the_list_ends_in_sight("the focus");
        leave(instrumentation, &last);
        let key = last.clone();
        assert_eq!(on_main(move || composes(&key, "ab")), "ab");
        comes_to(instrumentation, &last, (false, false), 360, "typing out of sight");
        assert_eq!(the_list_ends_in_sight("typing"), stood, "the container need not move");
        // Android asks once more after typing, when the field is back. For a
        // screen reader it asks once.
        for away in [false, true] {
            leave(instrumentation, &last);
            let key = last.clone();
            on_main(move || {
                if away {
                    with_kept(|harness| {
                        let args = [Arg::Obj(&harness.expect("around")), Arg::Int(0), Arg::Int(0)];
                        java(Class::Views, "scrollTo", "(Landroid/view/View;II)V", &args);
                    });
                }
                show_on_screen(&key);
            });
            let what = format!("a screen reader asked for it, the container away: {away}");
            comes_to(instrumentation, &last, (false, false), 360, &what);
            // Android has scrolled the container by then, as far as it goes.
            the_list_ends_in_sight(&what);
        }
    }
}

// What is animated is told in the numbers of its list.
pub(super) fn rows_move_on_from_where_they_are_when_their_list_counts_from_elsewhere(
    _: &Instrumentation,
) {
    before_the_step();
    on_main(|| {
        with_kept(|harness| {
            // The suites run on the main looper, so Choreographer calls
            // nothing until they return: its frames are run here.
            let frame = || {
                harness
                    .with_registry(|registry| {
                        crate::animation::frame(registry, WindowId::PRIMARY, 0)
                    })
                    .expect("a frame");
                harness.settle();
            };
            let px = |dp: i32| crate::units::to_px(dp, harness.density());
            let moving = |what: &str| {
                let moved =
                    under_the_top(harness, "row-52433") - under_the_top(harness, "row-52432");
                assert!((px(40) - 2..=px(120) + 2).contains(&moved), "{what}: {moved} further on");
                moved
            };
            harness.click("swap");
            harness.pump();
            std::thread::sleep(Duration::from_millis(100));
            frame();
            let halfway = moving("on its way");
            scroll_list(harness, 200);
            assert_near(moving("as the step is made"), halfway, "it stays where it is");
            let row = under_the_top(harness, "row-52432");
            assert_near(under_the_top(harness, "late"), row + px(80), "it takes the other's place");
            frame();
            assert!(moving("a frame later") >= halfway - 2, "it goes on");
            assert_near(under_the_top(harness, "late"), row + px(80), "and is not animated");
            std::thread::sleep(Duration::from_millis(700));
            frame();
            assert_near(moving("at the end"), px(120), "two rows further on");
        });
    });
}

/// From right to left: a list that runs sideways, of items 50 wide.
struct Sideways {
    range: VirtualRange,
    width: u32,
}

impl Component for Sideways {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { range: VirtualRange::EMPTY, width: 300 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let side = LayoutStyle::new().width(SizeMode::Fixed(50)).height(SizeMode::Fixed(40));
        let items = self.range.indices().map(|index| {
            Node::column_with_layout(format!("item-{index}"), [], side, ColumnStyle::new())
                .with_item_index(index)
        });
        let list = Node::virtual_list_with_layout(
            "list",
            VirtualListStyle::new(100_000_000, ItemExtent::Fixed(50))
                .axis(rustnative_core::Axis::Horizontal)
                .overscan(2),
            LayoutStyle::new().width(SizeMode::Fixed(self.width)).height(SizeMode::Fixed(40)),
            items,
        );
        Node::column_with_layout(
            "window",
            [Node::button("narrower", "Narrower"), list],
            LayoutStyle::new().direction(rustnative_core::LayoutDirection::Rtl),
            ColumnStyle::new(),
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::VisibleRangeChanged { range, .. } => self.range = range,
            Event::Click { .. } => self.width = 200,
            _ => {}
        }
    }
}

// At offset zero a mirrored list showed its far end, and had realized its
// first items.
pub(super) fn a_sideways_list_from_right_to_left_starts_at_the_right(_: &Instrumentation) {
    on_main(|| {
        let harness = Harness::launch(Application::new(
            Sideways::new(()),
            Window::new("Sideways", Size::new(360, 600)),
        ));
        let list = harness.expect("list");
        let px = |dp: i32| crate::units::to_px(dp, harness.density());
        let position = || {
            java(Class::Views, "scrollOffset", "(Landroid/view/View;)[I", &[Arg::Obj(&list)]).ints()
                [0]
        };
        // How far left of the list's right edge the item's right edge is.
        let along = |item: &str| {
            let [left, _, width, _] = harness.frame(item);
            harness.frame("list")[2] - (left + width - position())
        };
        let near = |item: &str, dp: i32| {
            let at = along(item);
            assert!((at - px(dp)).abs() <= 2, "{item} is {at} from the start, not {}", px(dp));
        };
        harness.pump();
        near("item-0", 0);
        near("item-5", 250);
        // To the left, past where the content view is laid anew.
        let scroll_by = |dp: i32| {
            java(
                Class::Views,
                "scrollTo",
                "(Landroid/view/View;II)V",
                &[Arg::Obj(&list), Arg::Int(position() - px(dp)), Arg::Int(0)],
            );
            harness.pump();
        };
        scroll_by(1_000);
        near("item-20", 0);
        near("item-25", 250);
        scroll_by(3_000_000);
        near("item-60020", 0);
        scroll_by(-1_000);
        near("item-60000", 0);
        // Twice: the first stops where the content view begins.
        scroll_by(-4_000_000);
        scroll_by(-4_000_000);
        near("item-0", 0);
        // At the start it stays there when the list is made narrower.
        harness.click("narrower");
        harness.pump();
        near("item-0", 0);
        near("item-3", 150);
    });
}

/// A canvas of known colours.
struct Picture;

impl Component for Picture {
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
        let list = DrawList::new()
            .fill_rect(RectF::new(0.0, 0.0, 50.0, 50.0), Paint::color(Color::rgb(255, 0, 0)))
            .push_clip(RectF::new(50.0, 0.0, 25.0, 50.0))
            .fill_rect(RectF::new(50.0, 0.0, 50.0, 50.0), Paint::color(Color::rgb(0, 0, 255)))
            .push(rustnative_core::DrawCommand::Pop);
        Node::canvas(
            "picture",
            list,
            LayoutStyle::new().width(SizeMode::Fixed(100)).height(SizeMode::Fixed(50)),
        )
    }
    fn update(&mut self, _event: Event) {}
}

pub(super) fn a_canvas_draws_its_list(_: &Instrumentation) {
    on_main(|| {
        let harness =
            Harness::launch(Application::new(Picture, Window::new("Picture", Size::new(300, 200))));
        let view = harness.expect("picture");
        let density = harness.density();
        let (width, height) = (crate::units::to_px(100, density), crate::units::to_px(50, density));
        let pixels = java(
            Class::Canvas,
            "render",
            "(Landroid/view/View;II)[I",
            &[Arg::Obj(&view), Arg::Int(width), Arg::Int(height)],
        )
        .ints();
        let at = |x: i32, y: i32| {
            u32::from_ne_bytes(pixels[usize::try_from(y * width + x).unwrap_or(0)].to_ne_bytes())
        };
        let mid_y = height / 2;
        assert_eq!(at(crate::units::to_px(25, density), mid_y), 0xffff_0000, "the red square");
        assert_eq!(
            at(crate::units::to_px(60, density), mid_y),
            0xff00_00ff,
            "the blue square, inside the clip"
        );
        assert_eq!(
            at(crate::units::to_px(90, density), mid_y) >> 24,
            0,
            "outside the clip, nothing is drawn"
        );
    });
}

/// A native surface.
struct Surfaced {
    reported: Option<(rustnative_core::SurfaceId, Size)>,
}

impl Component for Surfaced {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { reported: None }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let text = self.reported.map_or_else(
            || "none".to_owned(),
            |(id, size)| format!("{} {}x{}", id.raw(), size.width, size.height),
        );
        Node::column(
            "root",
            [
                Node::native_surface(
                    "surface",
                    LayoutStyle::new().width(SizeMode::Fixed(120)).height(SizeMode::Fixed(80)),
                ),
                Node::label("reported", text),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::SurfaceResized { surface, size, .. } = event {
            self.reported = Some((surface, size));
        }
    }
}

pub(super) fn a_native_surface_is_a_live_window_the_size_of_its_node(
    instrumentation: &Instrumentation,
) {
    on_main(|| {
        keep(Harness::launch(Application::new(
            Surfaced::new(()),
            Window::new("Surface", Size::new(300, 300)),
        )));
    });
    instrumentation.wait_for("the surface", Duration::from_secs(10), || {
        on_main(|| with_kept(|harness| harness.text("reported").is_some_and(|text| text != "none")))
    });
    let (raw, size, frame) = on_main(|| {
        with_kept(|harness| {
            let text = harness.text("reported").unwrap_or_default();
            let (raw, size) = text.split_once(' ').unwrap_or_default();
            (raw.parse::<u64>().unwrap_or(0), size.to_owned(), harness.frame("surface"))
        })
    });
    // Its edges are rounded to pixels where it sits, so the size is its
    // view's, which may differ from 120 dp × density by a pixel.
    assert_eq!(
        size,
        format!("{}x{}", frame[2], frame[3]),
        "the surface is its node's size in device pixels"
    );
    let handle = crate::native_surface(rustnative_core::SurfaceId::from_raw(raw))
        .expect("a live surface has a handle");
    assert!(handle.window_handle().is_ok(), "the handle is live");
    // L6-F69: out of sight, Android takes the surface: the application hears
    // of it, and of the new one when it is back.
    let shows = |gone: bool| {
        move || {
            with_kept(|harness| {
                harness.text("reported").is_some_and(|text| text.ends_with(" 0x0") == gone)
            })
        }
    };
    instrumentation.shell("input keyevent KEYCODE_HOME");
    instrumentation.wait_for("the lost surface", Duration::from_secs(10), shows(true));
    assert!(handle.window_handle().is_err(), "a lost surface's handle reports it");
    instrumentation.bring_to_front();
    instrumentation.wait_for("the new surface", Duration::from_secs(10), shows(false));
    let handle = crate::native_surface(rustnative_core::SurfaceId::from_raw(raw))
        .expect("the new surface has a handle");
    on_main(super::harness::stop_running);
    instrumentation.wait_idle();
    assert!(handle.window_handle().is_err(), "a released surface's handle reports it");
}

/// What [`Watching`] heard.
static TOLD: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// A native surface, which is hidden once its component has heard of the end,
/// and all that the component hears.
struct Watching {
    ending: bool,
}

impl Component for Watching {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { ending: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let size = (SizeMode::Fixed(120), SizeMode::Fixed(80));
        let layout = LayoutStyle::new().width(size.0).height(size.1);
        Node::column("root", [Node::native_surface("surface", layout).hidden(self.ending)])
    }
    fn update(&mut self, event: Event) {
        self.ending |= matches!(event, Event::Lifecycle(rustnative_core::Lifecycle::Terminating));
        TOLD.lock().unwrap().push(format!("{event:?}"));
    }
}

// "Nothing comes after it", says the session suite, which shows no surface:
// the surface of a window that closed was told to be 0 x 0 after the end, and
// what a component changes in answer to that is not saved.
pub(super) fn nothing_is_told_after_the_end(instrumentation: &Instrumentation) {
    use crate::backend::Work;
    for closed_by_the_person in [true, false] {
        TOLD.lock().unwrap().clear();
        on_main(|| {
            keep(Harness::launch(Application::new(
                Watching::new(()),
                Window::new("Watching", Size::new(300, 300)),
            )));
        });
        instrumentation.wait_for("the surface", Duration::from_secs(10), || {
            TOLD.lock().unwrap().iter().any(|event| event.starts_with("SurfaceResized"))
        });
        let ended = on_main(move || {
            with_kept(|harness| {
                let primary = rustnative_core::WindowId::PRIMARY;
                let activity = harness.with_registry(|all| all.windows[&primary].activity_id);
                if closed_by_the_person {
                    crate::backend::post(Work::CloseRequested(primary));
                } else {
                    crate::backend::lifecycle(activity, crate::protocol::LC_DESTROY_FINISHING, 0);
                }
                harness.pump();
                harness.ended()
            })
        });
        assert_eq!(ended, (true, None));
        on_main(super::harness::stop_running);
        let told = TOLD.lock().unwrap().clone();
        assert_eq!(told.last().map(String::as_str), Some("Lifecycle(Terminating)"), "{told:?}");
    }
}

/// A web page, from the suite's own server.
struct Page {
    port: u16,
}

impl Component for Page {
    type Props = u16;
    type Message = ();
    fn new(port: u16) -> Self {
        Self { port }
    }
    fn props(&self) -> &u16 {
        &self.port
    }
    fn set_props(&mut self, port: u16) {
        self.port = port;
    }
    fn view(&self) -> Node {
        let content = HostContent::Web { url: format!("http://127.0.0.1:{}/", self.port) };
        Node::foreign(
            "page",
            content.kind(),
            LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(200)),
        )
    }
    fn update(&mut self, _event: Event) {}
}

/// Shows one piece of host content.
struct Shown(HostContent);

impl Component for Shown {
    type Props = HostContent;
    type Message = ();
    fn new(content: HostContent) -> Self {
        Self(content)
    }
    fn props(&self) -> &HostContent {
        &self.0
    }
    fn set_props(&mut self, content: HostContent) {
        self.0 = content;
    }
    fn view(&self) -> Node {
        Node::foreign(
            "shown",
            self.0.kind(),
            LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(200)),
        )
    }
    fn update(&mut self, _event: Event) {}
}

fn show(content: HostContent) -> String {
    on_main(move || {
        let harness = Harness::launch(Application::new(
            Shown(content),
            Window::new("Shown", Size::new(360, 400)),
        ));
        let class = harness.class_of("shown");
        keep(harness);
        class
    })
}

pub(super) fn a_media_file_is_ready_to_play_in_a_video_view(instrumentation: &Instrumentation) {
    // One second of silence: 8,000 samples of one byte.
    let mut wav = b"RIFF\x64\x1f\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
    wav.extend(b"\x40\x1f\0\0\x40\x1f\0\0\x01\0\x08\0data\x40\x1f\0\0");
    wav.resize(44 + 8_000, 0x80);
    let file = crate::services::cache_dir().expect("a cache directory").join("suite.wav");
    std::fs::write(&file, wav).expect("written");
    let class = show(HostContent::Media { source: file.to_string_lossy().into_owned() });
    assert_eq!(class, "android.widget.VideoView");
    instrumentation.wait_for("the player to be ready", Duration::from_secs(15), || {
        with_kept(|harness| {
            let length = call(&harness.expect("shown"), "getDuration", "()I", &[]);
            length.is_ok_and(|length| (900..=1_100).contains(&length.int()))
        })
    });
}

pub(super) fn an_allowed_camera_is_previewed(instrumentation: &Instrumentation) {
    let package = super::services::package();
    instrumentation.shell(&format!("pm grant {package} android.permission.CAMERA"));
    let has = instrumentation.shell("pm list features").contains("android.hardware.camera");
    // The context the answer comes from is the main thread's.
    let claimed = on_main(|| {
        crate::capabilities::current().supports(rustnative_core::Capability::CameraPreview)
    });
    assert_eq!(claimed, has, "claimed exactly where the device has one it may use");
    if has {
        let preview = show(HostContent::Camera { device: 0 });
        assert_eq!(preview, "dev.rustnative.android.RnHost$Preview");
    }
}

// Android opens a camera in a later turn: a preview that had gone by then left
// it on, or ended the application over a texture that was released.
pub(super) fn a_camera_goes_with_its_preview(instrumentation: &Instrumentation) {
    let package = super::services::package();
    instrumentation.shell(&format!("pm grant {package} android.permission.CAMERA"));
    if !instrumentation.shell("pm list features").contains("android.hardware.camera") {
        super::harness::skip("the device has no camera");
    }
    let probe = |name: &'static str| on_main(move || java(Class::Probe, name, "()V", &[]));
    let texture = |there| {
        java(Class::Probe, "texture", "(Z)V", &[Arg::Bool(there)]);
    };
    let take = |take| {
        on_main(move || {
            let args = [Arg::Obj(&super::harness::test_activity()), Arg::Bool(take)];
            java(Class::Probe, "takeCamera", "(Landroid/app/Activity;Z)V", &args);
        });
    };
    let on = || on_main(|| java(Class::Probe, "cameraOn", "()Z", &[]).bool());
    let comes = |wanted: bool| {
        instrumentation.wait_for("the camera", Duration::from_secs(10), move || {
            java(Class::Probe, "cameraOn", "()Z", &[]).bool() == wanted
        });
    };
    on_main(|| {
        let args = [Arg::Obj(&super::harness::test_activity())];
        java(Class::Probe, "previews", "(Landroid/app/Activity;)V", &args);
    });
    std::thread::sleep(Duration::from_secs(1));
    assert!(!on(), "nobody has a camera");

    // Gone before the camera came, and with another in its place.
    on_main(move || {
        texture(true);
        texture(false);
    });
    std::thread::sleep(Duration::from_secs(3));
    assert!(!on(), "the camera stays on with nothing to show it");
    let takings = || on_main(|| java(Class::Probe, "takings", "()I", &[]).int());
    takings();
    on_main(move || {
        texture(true);
        texture(false);
        texture(true);
    });
    comes(true);
    std::thread::sleep(Duration::from_secs(1));
    assert!(on(), "it shows on the texture that came");
    assert_eq!(takings(), 1, "the camera on its way is the one that is shown");
    on_main(move || texture(false));
    comes(false);

    // Taken by another application, and there again once that is done.
    on_main(move || texture(true));
    comes(true);
    take(true);
    instrumentation.wait_for("the taker", Duration::from_secs(10), || {
        java(Class::Probe, "tookCamera", "()Z", &[]).bool()
    });
    take(false);
    comes(false);
    probe("inFront");
    comes(true);
    on_main(move || texture(false));
    comes(false);
}

pub(super) fn web_content_loads_in_a_web_view(instrumentation: &Instrumentation) {
    // The page then tries to leave for another application's scheme, which
    // `RnBridge.nativeSource` refuses (L6-F44): the page stays.
    let port = super::services::loopback(|_| {
        super::services::answer(
            "200 OK",
            "Content-Type: text/html\r\n",
            "<title>Rust Native</title><p>Hello\
             <meta http-equiv=refresh content='0;url=rustnativetest://x'>",
        )
    });
    on_main(move || {
        keep(Harness::launch(Application::new(
            Page::new(port),
            Window::new("Page", Size::new(360, 400)),
        )));
    });
    instrumentation.wait_for("the page's title", Duration::from_secs(20), || {
        on_main(|| {
            with_kept(|harness| {
                java(
                    Class::Host,
                    "webTitle",
                    "(Landroid/view/View;)Ljava/lang/String;",
                    &[Arg::Obj(&harness.expect("page"))],
                )
                .string()
                .as_deref()
                    == Some("Rust Native")
            })
        })
    });
    std::thread::sleep(Duration::from_secs(1));
    let title = on_main(|| {
        with_kept(|harness| {
            java(
                Class::Host,
                "webTitle",
                "(Landroid/view/View;)Ljava/lang/String;",
                &[Arg::Obj(&harness.expect("page"))],
            )
            .string()
        })
    });
    assert_eq!(title.as_deref(), Some("Rust Native"), "a refused navigation leaves the page");
    // What is not the web, a document, or a path makes no view.
    for (method, source) in
        [("web", "file:///system/build.prop"), ("media", "file:///system/x.mp4")]
    {
        let made = on_main(move || {
            java(
                Class::Host,
                method,
                "(Landroid/app/Activity;Ljava/lang/String;)Landroid/view/View;",
                &[Arg::Obj(&super::harness::test_activity()), Arg::Str(source)],
            )
            .obj()
            .is_some()
        });
        assert!(!made, "{method} opened {source}");
    }
}

/// A page that asks its server for itself again and again, until a click
/// takes it away.
struct Ticking {
    port: u16,
    there: bool,
}

impl Component for Ticking {
    type Props = u16;
    type Message = ();
    fn new(port: u16) -> Self {
        Self { port, there: true }
    }
    fn props(&self) -> &u16 {
        &self.port
    }
    fn set_props(&mut self, port: u16) {
        self.port = port;
    }
    fn view(&self) -> Node {
        let mut children = vec![Node::button("away", "Away")];
        if self.there {
            children.push(Page { port: self.port }.view());
        }
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        self.there &= !matches!(event, Event::Click { .. });
    }
}

/// Shows a [`Ticking`] page whose server answers with `head` in it, and
/// counts what it is asked for.
fn tick(head: &'static str) -> std::sync::Arc<std::sync::atomic::AtomicU32> {
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let count = std::sync::Arc::clone(&asked);
    let port = super::services::loopback(move |path| {
        if path == "/" {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        super::services::answer("200 OK", "Content-Type: text/html\r\n", head)
    });
    on_main(move || {
        keep(Harness::launch(Application::new(
            Ticking::new(port),
            Window::new("Ticking", Size::new(360, 400)),
        )));
    });
    asked
}

fn until_asked(asked: &std::sync::atomic::AtomicU32, times: u32) {
    let until = std::time::Instant::now() + Duration::from_secs(20);
    while asked.load(std::sync::atomic::Ordering::SeqCst) < times {
        assert!(std::time::Instant::now() < until, "asked {asked:?} times of {times}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

// A page out of the tree went on, with its sound and its timers, until the
// collector came.
pub(super) fn a_page_ends_with_its_view(_: &Instrumentation) {
    let asked = tick("<meta http-equiv=refresh content=1><p>Again");
    until_asked(&asked, 3);
    on_main(|| {
        with_kept(|harness| {
            harness.click("away");
            harness.settle();
        });
    });
    // What it was at may still arrive.
    std::thread::sleep(Duration::from_secs(1));
    let then = asked.load(std::sync::atomic::Ordering::SeqCst);
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), then, "it goes on");
}

// Android ends the process that draws a page to have its memory back, and
// with it an application that does not answer for that.
pub(super) fn a_page_whose_process_is_gone_comes_back(instrumentation: &Instrumentation) {
    fn end(crash: bool) {
        on_main(move || {
            with_kept(|harness| {
                let page = harness.expect("page");
                let signature = "(Landroid/view/View;Z)V";
                java(Class::Probe, "endPage", signature, &[Arg::Obj(&page), Arg::Bool(crash)]);
            });
        });
    }
    fn is_titled() -> bool {
        with_kept(|harness| {
            let page = harness.expect("page");
            let signature = "(Landroid/view/View;)Ljava/lang/String;";
            java(Class::Host, "webTitle", signature, &[Arg::Obj(&page)]).string().as_deref()
                == Some("Still here")
        })
    }
    let titled =
        || instrumentation.wait_for("the page's title", Duration::from_secs(20), is_titled);
    let asked = tick("<title>Still here</title><p>Page");
    titled();
    let cover = |covered: bool| {
        on_main(move || {
            let args = [Arg::Obj(&super::harness::test_activity()), Arg::Bool(covered)];
            java(Class::Probe, "cover", "(Landroid/app/Activity;Z)V", &args);
        });
        instrumentation.wait_for("the focus to move", Duration::from_secs(10), move || {
            let activity = super::harness::test_activity();
            let focused = call(&activity, "hasWindowFocus", "()Z", &[]);
            focused.is_ok_and(crate::jni_host::Ret::bool) != covered
        });
    };
    // One that is alive stays as it is, with what was typed in it.
    cover(true);
    cover(false);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1, "loaded anew for nothing");
    end(false);
    until_asked(&asked, 2);
    titled();
    // One that crashes in sight is not asked for again at once.
    let crash = |times: u32| {
        end(true);
        let again = std::sync::Arc::clone(&asked);
        instrumentation.wait_for("the page to crash", Duration::from_secs(30), move || {
            !is_titled() || again.load(std::sync::atomic::Ordering::SeqCst) != times
        });
        std::thread::sleep(Duration::from_secs(3));
        let now = asked.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(now, times, "it would crash for ever");
    };
    crash(2);
    instrumentation.shell("input keyevent KEYCODE_HOME");
    std::thread::sleep(Duration::from_secs(1));
    instrumentation.bring_to_front();
    until_asked(&asked, 3);
    titled();
    // Android hides a window a while after the person left it: one who is
    // back before that took only the focus away.
    crash(3);
    cover(true);
    cover(false);
    until_asked(&asked, 4);
    titled();
}

/// A surface a click takes out of sight, moves, or takes out of the tree.
struct Fleeting {
    step: u32,
    /// Each size reported, and whether, when a component heard of 0x0, the
    /// handle was gone and Android still had the surface.
    heard: Vec<String>,
}

thread_local! {
    /// The surface's view, for its component to look at.
    static SURFACE: std::cell::RefCell<Option<crate::jni_host::JavaRef>> =
        const { std::cell::RefCell::new(None) };
}

/// Whether Android has a surface for the view in [`SURFACE`].
fn android_has_it() -> bool {
    let view = SURFACE.with(|view| view.borrow().clone()).expect("the surface's view");
    java(
        Class::Surface,
        "surface",
        "(Landroid/view/View;)Landroid/view/Surface;",
        &[Arg::Obj(&view)],
    )
    .obj()
    .is_some()
}

impl Component for Fleeting {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { step: 0, heard: Vec::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let surface = Node::native_surface(
            "surface",
            LayoutStyle::new().width(SizeMode::Fixed(120)).height(SizeMode::Fixed(80)),
        );
        let next = Node::button("next", "Next");
        let heard = Node::label("heard", self.heard.join("\n"));
        let children = match self.step {
            // Also once more after it was hidden.
            0 | 3 => vec![next, heard, Node::column("box", [surface])],
            // Its container goes; it stays.
            1 => vec![next, heard, surface],
            // It is hidden by what it is in, and shown again.
            2 => vec![next, heard, Node::column("box", [surface]).hidden(true)],
            _ => vec![next, heard],
        };
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { .. } => self.step += 1,
            Event::SurfaceResized { surface, size, .. } => {
                let live = crate::native_surface(surface).is_some();
                self.heard.push(if size == Size::new(0, 0) {
                    format!("lost, handle {live}, Android's {}", android_has_it())
                } else {
                    format!("drawn, handle {live}")
                });
            }
            _ => {}
        }
    }
}

fn fleeting(instrumentation: &Instrumentation) {
    on_main(|| {
        keep(Harness::launch(Application::new(
            Fleeting::new(()),
            Window::new("Fleeting", Size::new(300, 300)),
        )));
        with_kept(|harness| {
            SURFACE.with(|view| *view.borrow_mut() = Some(harness.expect("surface")));
        });
    });
    instrumentation.wait_for("the surface", Duration::from_secs(10), || {
        with_kept(|harness| harness.text("heard").is_some_and(|heard| heard.contains("drawn")))
    });
}

/// The identity of `key`'s view.
fn identity(harness: &Harness, key: &str) -> i32 {
    java(Class::Probe, "identity", "(Landroid/view/View;)I", &[Arg::Obj(&harness.expect(key))])
        .int()
}

// The component heard of a surface its own render hid only after Android
// had taken it, from a queue that waits for the render.
pub(super) fn a_surface_is_given_back_before_a_render_hides_it(instrumentation: &Instrumentation) {
    fleeting(instrumentation);
    let click = || {
        on_main(|| {
            with_kept(|harness| {
                harness.click("next");
                harness.text("heard").unwrap_or_default()
            })
        })
    };
    let lost = |heard: &str| heard.matches("lost").count();
    // Moved out of a container that goes, it is the same surface.
    let id = on_main(|| with_kept(|harness| surface_of(harness, "surface")));
    let handle = crate::native_surface(id).expect("a live surface has a handle");
    assert_eq!(lost(&click()), 0, "a surface that moved was lost");
    instrumentation.wait_idle();
    assert!(handle.window_handle().is_ok(), "a surface that moved is the same one");
    // Hidden: told while Android has it, with its handle already gone.
    let (heard, late, withheld) = on_main(move || {
        with_kept(|harness| {
            harness.click("next");
            let heard = harness.text("heard").unwrap_or_default();
            // That Android made it, heard of only now: not told while hidden.
            let activity =
                harness.with_registry(|registry| registry.windows[&WindowId::PRIMARY].activity_id);
            let tag = i32::try_from(id.raw() & 0xffff_ffff).expect("a tag");
            let created = crate::surface::CREATED;
            let event = crate::protocol::EV_SURFACE;
            crate::backend::view_event(activity, tag, event, created, (1 << 32) | 1, None);
            harness.pump();
            let late = harness.text("heard").unwrap_or_default();
            (heard, late, crate::native_surface(id).is_none())
        })
    });
    assert!(heard.ends_with("lost, handle false, Android's true"), "{heard}");
    assert_eq!(late, heard, "a hidden node was given a surface");
    assert!(withheld, "a hidden surface has a handle");
    assert!(handle.window_handle().is_err());
    // Shown again at once, or after Android made another: drawn again.
    click();
    instrumentation.wait_for("the surface again", Duration::from_secs(10), || {
        with_kept(|harness| {
            harness.text("heard").is_some_and(|heard| heard.ends_with("drawn, handle true"))
        })
    });
    // Taken out of the tree: that is the notice, and the handle is gone.
    let id = on_main(|| with_kept(|harness| surface_of(harness, "surface")));
    let handle = crate::native_surface(id).expect("a live surface has a handle");
    let before = lost(&on_main(|| with_kept(|harness| harness.text("heard").unwrap_or_default())));
    assert_eq!(lost(&click()), before);
    assert!(handle.window_handle().is_err(), "a removed surface's handle reports it");
}

/// The id a component knows `key`'s surface by.
fn surface_of(harness: &Harness, key: &str) -> rustnative_core::SurfaceId {
    let node = harness.node(key).expect("the node");
    harness.with_registry(|registry| {
        let runtime = &registry.windows[&WindowId::PRIMARY];
        let object = runtime.renderer.as_ref().and_then(|renderer| renderer.registry.get(node));
        crate::surface::surface_id(runtime.activity_id, object.expect("a view").tag)
    })
}

// `surfaceDestroyed` can arrive while Rust is at work; Android frees the
// surface when it returns.
pub(super) fn a_surface_android_takes_is_released_while_rust_is_busy(
    instrumentation: &Instrumentation,
) {
    fleeting(instrumentation);
    on_main(|| {
        with_kept(|harness| {
            let id = surface_of(harness, "surface");
            assert!(crate::native_surface(id).is_some());
            harness.with_registry(|registry| {
                let activity = registry.windows[&WindowId::PRIMARY].activity_id;
                // The low half is the tag.
                let tag = i32::try_from(id.raw() & 0xffff_ffff).expect("a tag");
                let destroyed = crate::surface::DESTROYED;
                crate::backend::view_event(
                    activity,
                    tag,
                    crate::protocol::EV_SURFACE,
                    destroyed,
                    0,
                    None,
                );
                assert!(crate::native_surface(id).is_none(), "released before Android has it");
            });
            harness.pump();
            assert!(harness.text("heard").is_some_and(|heard| heard.contains("lost")));
        });
    });
}

/// A list whose rows are labels, each with a text of its own. What row 3 says
/// to a service keeps its view from being handed on.
struct Labels(VirtualRange);

impl Component for Labels {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(VirtualRange::EMPTY)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let rows = self.0.indices().map(|index| {
            let row =
                Node::label(format!("row-{index}"), format!("text {index}")).with_item_index(index);
            if index != 3 {
                return row;
            }
            row.with_accessibility(AccessibilityInfo::new(AccessibilityRole::Label).element(
                VirtualElement::new(
                    "part",
                    AccessibilityInfo::new(AccessibilityRole::Image).name("Part"),
                    Rect::new(0, 0, 10, 10),
                ),
            ))
        });
        Node::virtual_list_with_layout(
            "list",
            VirtualListStyle::new(1_000, ItemExtent::Fixed(50)).overscan(0),
            LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(400)),
            rows,
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::VisibleRangeChanged { range, .. } = event {
            self.0 = range;
        }
    }
}

/// The mappers a test registers, gone when it ends however it ends.
struct Mappers;

impl Drop for Mappers {
    fn drop(&mut self) {
        crate::clear_mappers();
    }
}

/// Scrolls [`Labels`] from its first rows to row 500.
fn scroll_on(harness: &Harness) {
    java(
        Class::Views,
        "scrollTo",
        "(Landroid/view/View;II)V",
        &[
            Arg::Obj(&harness.expect("list")),
            Arg::Int(0),
            Arg::Int(crate::units::to_px(50 * 500, harness.density())),
        ],
    );
    harness.pump();
}

// Review B2: what was in a row was left there where a mapper, and not the
// framework, writes the next row's text.
pub(super) fn a_row_whose_text_a_mapper_writes_is_handed_on_empty(_: &Instrumentation) {
    on_main(|| {
        let _mappers = Mappers;
        let application = Application::new(Labels::new(()), Window::new("L", Size::new(360, 600)));
        // Writes nothing, so what is left is seen.
        crate::register_mapper(
            application.ui_thread(),
            crate::MapperTarget::Kind(NodeKind::Label),
            crate::MappedProperty::Text,
            crate::MapperMode::Replace,
            |_| {},
        );
        let harness = Harness::launch(application);
        let first: Vec<_> = (0..7).map(|row| identity(&harness, &format!("row-{row}"))).collect();
        scroll_on(&harness);
        let mut handed_on = 0;
        for key in (501..508).map(|row| format!("row-{row}")) {
            if first.contains(&identity(&harness, &key)) {
                handed_on += 1;
                assert_eq!(harness.text(&key).as_deref(), Some(""), "{key}");
            }
        }
        assert!(handed_on > 0, "a view is handed on");
    });
}

// L6-F38: a row's view went to another row with what was put on it.
pub(super) fn a_row_is_handed_on_with_nothing_of_the_last_one(_: &Instrumentation) {
    on_main(|| {
        let _mappers = Mappers;
        let application = Application::new(Labels::new(()), Window::new("L", Size::new(360, 600)));
        crate::register_mapper(
            application.ui_thread(),
            crate::MapperTarget::Key("row-0".into()),
            crate::MappedProperty::Style,
            crate::MapperMode::Extend,
            |context| {
                crate::jni_host::best_effort(
                    Class::Views,
                    "setTooltip",
                    "(Landroid/view/View;Ljava/lang/String;)V",
                    &[Arg::Obj(&context.view.0), Arg::Str("row 0's")],
                );
            },
        );
        // As an application does that wants to hear of a tap by itself.
        crate::register_mapper(
            application.ui_thread(),
            crate::MapperTarget::Kind(NodeKind::Label),
            crate::MappedProperty::Text,
            crate::MapperMode::Extend,
            |context| {
                if context.node.text.as_deref() == Some("text 2") {
                    call(&context.view.0, "setClickable", "(Z)V", &[Arg::Bool(true)])
                        .expect("a label is made clickable");
                }
            },
        );
        let harness = Harness::launch(application);
        let rows = |from: i32| {
            (from..from + 7)
                .map(|row| identity(&harness, &format!("row-{row}")))
                .collect::<Vec<_>>()
        };
        let first = rows(0);
        // The focus is in row 1.
        let row = harness.expect("row-1");
        call(&row, "setFocusableInTouchMode", "(Z)V", &[Arg::Bool(true)]).expect("it takes it");
        java(Class::Views, "focus", "(Landroid/view/View;)V", &[Arg::Obj(&row)]);
        scroll_on(&harness);
        let second = rows(501);
        assert!(!second.contains(&first[0]), "the view a mapper of row 0 alone ran on");
        assert!(!second.contains(&first[1]), "the view the focus is in");
        assert!(!second.contains(&first[2]), "the view a mapper made clickable");
        assert!(!second.contains(&first[3]), "the view whose elements a service may know");
        assert!(second.iter().any(|row| first.contains(row)), "the others are handed on");
        for row in 501..508 {
            let text = harness.text(&format!("row-{row}"));
            assert_eq!(text, Some(format!("text {row}")));
        }
    });
}
