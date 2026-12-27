//! Virtual lists on GTK (Milestone 28's claims, Phase 5): a hundred
//! thousand items realize a screenful of widgets, scrolling inside a range
//! renders nothing, crossing one renders once, rows recycle their widgets,
//! insertion above the viewport leaves the visible rows still, and
//! estimated items are measured.
//!
//! Scrolling is the list's `GtkScrolledWindow` adjustment moving — where a
//! wheel, a scrollbar drag, a keyboard scroll, or an assistive technology's
//! scroll all end up.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, Axis, ColumnStyle, Component,
    ComponentContext, Constraints, Event, ItemExtent, LayoutDirection, LayoutStyle, Node, NodeId,
    Overflow, RowStyle, Size, SizeMode, VirtualListStyle, VirtualRange, Window, WindowId,
};

use super::testing::{Harness, on_gtk};

const ROW: u32 = 20;
const OVERSCAN: usize = 1;

#[derive(Clone, PartialEq)]
struct Props {
    renders: Rc<Cell<u32>>,
    ranges: Rc<RefCell<Vec<VirtualRange>>>,
}

/// A list of `count` items, of which only `range` is ever rendered.
struct Rows {
    props: Props,
    count: usize,
    range: VirtualRange,
    inserted_above: usize,
    estimated: bool,
    row_height: u32,
}

impl Rows {
    fn datum(&self, index: usize) -> String {
        match index.checked_sub(self.inserted_above) {
            Some(datum) => datum.to_string(),
            None => format!("-{}", self.inserted_above - index),
        }
    }
}

impl Component for Rows {
    type Props = Props;
    type Message = ();

    fn new(props: Props) -> Self {
        Self {
            props,
            count: 100_000,
            range: VirtualRange::EMPTY,
            inserted_above: 0,
            estimated: false,
            row_height: 20,
        }
    }
    fn props(&self) -> &Props {
        &self.props
    }
    fn set_props(&mut self, props: Props) {
        self.props = props;
    }

    fn view(&self) -> Node {
        let extent =
            if self.estimated { ItemExtent::Estimated(ROW) } else { ItemExtent::Fixed(ROW) };
        let rows = self.range.indices().map(|index| {
            Node::column_with_layout(
                format!("row-{}", self.datum(index)),
                [],
                LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(self.row_height)),
                ColumnStyle::new(),
            )
            .with_item_index(index)
        });
        Node::column(
            "root",
            [
                Node::button_with_layout(
                    "insert",
                    "Insert above",
                    LayoutStyle::new().height(SizeMode::Fixed(24)),
                ),
                Node::button_with_layout(
                    "measure",
                    "Estimate",
                    LayoutStyle::new().height(SizeMode::Fixed(24)),
                ),
                Node::virtual_list_with_layout(
                    "list",
                    VirtualListStyle::new(self.count, extent).overscan(OVERSCAN),
                    LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(210)),
                    rows,
                ),
            ],
        )
    }

    fn render(&mut self, _context: &mut ComponentContext<'_, ()>) -> Node {
        self.props.renders.set(self.props.renders.get() + 1);
        self.view()
    }

    fn update(&mut self, event: Event) {
        match event {
            Event::VisibleRangeChanged { range, .. } => {
                self.props.ranges.borrow_mut().push(range);
                self.range = range;
            }
            Event::Click { target } if target == NodeId::from_key("insert") => {
                self.inserted_above += 10;
                self.count += 10;
            }
            Event::Click { target } if target == NodeId::from_key("measure") => {
                self.estimated = true;
                self.row_height = 50;
            }
            _ => {}
        }
    }
}

struct Fixture {
    renders: Rc<Cell<u32>>,
    ranges: Rc<RefCell<Vec<VirtualRange>>>,
}

impl Fixture {
    fn new() -> Self {
        Self { renders: Rc::new(Cell::new(0)), ranges: Rc::new(RefCell::new(Vec::new())) }
    }

    fn application(&self) -> Application {
        Application::new(
            Rows::new(Props { renders: self.renders.clone(), ranges: self.ranges.clone() }),
            Window::new("virtual list", Size::new(320, 400)),
        )
    }

    fn last_range(&self) -> VirtualRange {
        self.ranges.borrow().last().copied().expect("a range was reported")
    }
}

fn list() -> NodeId {
    NodeId::from_key("list")
}

/// Each realized row's item index and widget.
fn rows(harness: &Harness) -> Vec<(usize, gtk::Widget)> {
    harness.with_registry(|registry| {
        let runtime = &registry.windows[&WindowId::PRIMARY];
        runtime
            .renderer
            .snapshot
            .children_of(list())
            .map(|child| {
                let index = child.item_index.expect("every row declares its item index");
                (index, runtime.renderer.widget(child.id).expect("realized").clone())
            })
            .collect()
    })
}

/// Scrolls the list to `offset` pixels, as anything that scrolls it does.
fn scroll_to(harness: &Harness, offset: f64) {
    let scrolled = harness.expect_as::<gtk::ScrolledWindow>("list");
    scrolled.vadjustment().set_value(offset);
    harness.pump();
    // GTK moves the content to the new offset at its next layout.
    super::testing::wait_frames(&scrolled, 2);
    harness.pump();
}

#[test]
fn a_hundred_thousand_items_realize_only_a_screenful_of_widgets() {
    on_gtk(|| {
        let fixture = Fixture::new();
        let mut application = fixture.application();
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        assert_eq!(fixture.last_range(), VirtualRange { first: 0, last_exclusive: 12 });
        assert_eq!(rows(&harness).len(), 12, "12 widgets for 100,000 items, and only those");
        // The scrollable length is the whole list's.
        let scrolled = harness.expect_as::<gtk::ScrolledWindow>("list");
        assert!(
            scrolled.vadjustment().upper() >= f64::from(100_000 * ROW),
            "{}",
            scrolled.vadjustment().upper()
        );
    });
}

// L3-F43: past 2^31 pixels every row was at `i32::MAX`, and past 2^24 GTK
// drew them a pixel or more off.
#[test]
fn rows_past_two_to_the_31_pixels_are_where_they_are_scrolled_to() {
    on_gtk(|| {
        let fixture = Fixture::new();
        let mut component =
            Rows::new(Props { renders: fixture.renders.clone(), ranges: fixture.ranges.clone() });
        component.count = 200_000_000;
        let window = Window::new("a long virtual list", Size::new(320, 400));
        let mut application = Application::new(component, window);
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application) };
        let scrolled = harness.expect_as::<gtk::ScrolledWindow>("list");
        let adjustment = scrolled.vadjustment();
        assert!((adjustment.upper() - 4_000_000_000.0).abs() < f64::EPSILON, "all of it");
        let end = 4_000_000_000.0 - adjustment.page_size();
        for offset in [16_777_217.0, 3_000_000_007.0, end] {
            scroll_to(&harness, offset);
            assert!((adjustment.value() - offset).abs() < f64::EPSILON, "{offset}");
            let rows = rows(&harness);
            assert!(rows.len() >= 11, "a screenful is realized: {}", rows.len());
            for (index, widget) in rows {
                let index = f64::from(u32::try_from(index).expect("in range"));
                let expected = index * f64::from(ROW) - offset;
                let y = f64::from(widget.compute_bounds(&scrolled).expect("placed").y());
                assert!((y - expected).abs() < 0.01, "row {index} is at {y}, not {expected}");
            }
        }
        assert_eq!(fixture.last_range().last_exclusive, 200_000_000, "the end is reached");
    });
}

/// A list of so many buttons 40 high, five of which show, and one of which is
/// always realized.
struct Buttons(VirtualRange, usize, usize);

impl Component for Buttons {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(VirtualRange::EMPTY, 100, 0)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let size = LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(40));
        let kept = self.2;
        let rows = self.0.indices().filter(|index| *index != kept).chain([kept]).map(|index| {
            Node::button_with_layout(format!("row-{index}"), "Row", size).with_item_index(index)
        });
        Node::column(
            "root",
            [Node::virtual_list_with_layout(
                "list",
                VirtualListStyle::new(self.1, ItemExtent::Fixed(40)).overscan(3),
                LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(200)),
                rows,
            )],
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::VisibleRangeChanged { range, .. } = event {
            self.0 = range;
        }
    }
}

// Review of U20c: a row's bounds are where it was allocated, and were added
// to where the list has been scrolled since.
#[test]
fn a_row_that_takes_the_focus_is_scrolled_to_before_the_next_allocation_too() {
    on_gtk(|| {
        let window = Window::new("buttons", Size::new(320, 400));
        let mut application = Application::new(Buttons::new(()), window);
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let scrolled = harness.expect_as::<gtk::ScrolledWindow>("list");
        super::testing::wait_frames(&scrolled, 2);
        harness.pump();
        // Row 1, at 40, is above the viewport; no frame is drawn yet.
        scrolled.vadjustment().set_value(100.0);
        assert!(harness.expect("row-1").grab_focus());
        let value = scrolled.vadjustment().value();
        assert!((value - 40.0).abs() < 0.01, "scrolled to {value}, not to the row");
    });
}

// Review of U20c: a row kept realized further off than a coordinate says is
// placed at the edge of what is, and was scrolled to there.
#[test]
fn a_row_kept_realized_far_away_is_scrolled_to_where_it_is() {
    on_gtk(|| {
        let window = Window::new("buttons", Size::new(320, 400));
        let mut buttons = Buttons::new(());
        (buttons.1, buttons.2) = (100_000_000, 60_000_000);
        let mut application = Application::new(buttons, window);
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let scrolled = harness.expect_as::<gtk::ScrolledWindow>("list");
        super::testing::wait_frames(&scrolled, 2);
        harness.pump();
        // No whole number of the 64 pixels an `f32` counts by out there.
        scroll_to(&harness, 13.0);
        assert!(harness.expect("row-60000000").grab_focus());
        let value = scrolled.vadjustment().value();
        let seen = 60_000_001.0 * 40.0 - scrolled.vadjustment().page_size();
        assert!((value - seen).abs() < 0.01, "scrolled to {value}, not to {seen}");
        harness.pump();
        super::testing::wait_frames(&scrolled, 2);
        harness.pump();
        let row = harness.expect("row-60000000").compute_bounds(&scrolled).expect("placed");
        assert!((f64::from(row.y()) - 160.0).abs() < 0.01, "it shows, at {}", row.y());
    });
}

/// From right to left: a list that runs sideways, of items 50 wide, and
/// under it a row that scrolls, twice as wide as it shows.
struct Sideways {
    range: VirtualRange,
    count: usize,
}

impl Component for Sideways {
    type Props = usize;
    type Message = ();
    fn new(count: usize) -> Self {
        Self { range: VirtualRange::EMPTY, count }
    }
    fn props(&self) -> &usize {
        &self.count
    }
    fn set_props(&mut self, count: usize) {
        self.count = count;
    }
    fn view(&self) -> Node {
        let side = LayoutStyle::new().width(SizeMode::Fixed(400)).height(SizeMode::Fixed(40));
        let item = LayoutStyle::new().width(SizeMode::Fixed(50)).height(SizeMode::Fixed(20));
        let block =
            |key: String, layout| Node::column_with_layout(key, [], layout, ColumnStyle::new());
        let items = self
            .range
            .indices()
            .map(|index| block(format!("item-{index}"), item).with_item_index(index));
        let style = VirtualListStyle::new(self.count, ItemExtent::Fixed(50))
            .axis(Axis::Horizontal)
            .overscan(2);
        let wide = LayoutStyle::new().width(SizeMode::Fixed(400)).height(SizeMode::Fixed(20));
        let padding = rustnative_core::EdgeInsets::all(0);
        Node::column_with_layout(
            "root",
            [
                Node::virtual_list_with_layout("list", style, side, items),
                Node::row_with_layout(
                    "row",
                    [block("start".into(), wide), block("end".into(), wide)],
                    side,
                    RowStyle::new().padding(padding).gap(0).overflow(Overflow::Scroll),
                ),
            ],
            LayoutStyle::new().direction(LayoutDirection::Rtl),
            ColumnStyle::new(),
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::VisibleRangeChanged { range, .. } = event {
            self.range = range;
        }
    }
}

// At offset zero a mirrored list showed its far end, and had realized its
// first items.
#[test]
fn a_sideways_list_from_right_to_left_starts_at_the_right_and_scrolls_to_the_left() {
    on_gtk(|| {
        let window = Window::new("sideways", Size::new(500, 200));
        let mut application = Application::new(Sideways::new(100_000_000), window);
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let scrolled = harness.expect_as::<gtk::ScrolledWindow>("list");
        let adjustment = scrolled.hadjustment();
        super::testing::wait_frames(&scrolled, 2);
        harness.pump();
        let end = 5_000_000_000.0 - 400.0;
        // GTK's own numbers: the start is at the right end.
        assert!((adjustment.value() - end).abs() < f64::EPSILON, "{}", adjustment.value());
        for offset in [0.0, 10_000.0, 3_000_000_000.0, end] {
            adjustment.set_value(end - offset);
            harness.pump();
            super::testing::wait_frames(&scrolled, 2);
            harness.pump();
            let mut shown = 0;
            for (index, widget) in rows(&harness) {
                let index = f64::from(u32::try_from(index).expect("in range"));
                let expected = 400.0 - (index * 50.0 - offset) - 50.0;
                let x = f64::from(widget.compute_bounds(&scrolled).expect("placed").x());
                assert!((x - expected).abs() < 0.01, "item {index} is at {x}, not {expected}");
                shown += i32::from((0.0..=350.0).contains(&expected));
            }
            assert_eq!(shown, 8, "a viewport full of items at {offset}");
        }
    });
}

#[test]
fn a_row_from_right_to_left_that_scrolls_starts_at_its_right_edge() {
    on_gtk(|| {
        let window = Window::new("sideways", Size::new(500, 200));
        let mut application = Application::new(Sideways::new(10), window);
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application) };
        let row = harness.expect_as::<gtk::ScrolledWindow>("row");
        super::testing::wait_frames(&row, 2);
        let x = |key: &str| {
            let widget = harness.expect_as::<gtk::Widget>(key);
            widget.compute_bounds(&row).expect("placed").x()
        };
        assert!((x("start") - 0.0).abs() < 0.01, "the first child is shown: {}", x("start"));
        assert!((x("end") + 400.0).abs() < 0.01, "the second is left of it: {}", x("end"));
    });
}

#[test]
fn scrolling_inside_a_range_never_renders_and_crossing_one_renders_once() {
    on_gtk(|| {
        let fixture = Fixture::new();
        let mut application = fixture.application();
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application) };
        let settled = fixture.renders.get();
        let first = fixture.last_range();
        scroll_to(&harness, 5.0);
        assert_eq!(fixture.renders.get(), settled, "a scroll inside the range must not rerender");
        assert_eq!(fixture.last_range(), first);
        scroll_to(&harness, 45.0);
        assert_eq!(fixture.renders.get(), settled + 1, "crossing a boundary renders exactly once");
        assert!(fixture.last_range().first > first.first, "and it moved down the list");
    });
}

#[test]
fn rows_recycle_their_widgets_as_the_range_moves() {
    on_gtk(|| {
        let fixture = Fixture::new();
        let mut application = fixture.application();
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application) };
        let before = rows(&harness);
        scroll_to(&harness, 40.0);
        let after = rows(&harness);
        assert_ne!(
            after.first().map(|(index, _)| *index),
            before.first().map(|(index, _)| *index),
            "the range moved"
        );
        let reused =
            after.iter().filter(|(_, widget)| before.iter().any(|(_, old)| old == widget)).count();
        let growth = after.len().saturating_sub(before.len());
        assert_eq!(after.len() - reused, growth, "only growth creates widgets");
        for (index, widget) in &after {
            if let Some((_, previous)) = before.iter().find(|(old, _)| old == index) {
                assert_eq!(widget, previous, "row {index} stayed realized and kept its widget");
            }
        }
    });
}

#[test]
fn inserting_items_above_the_viewport_leaves_the_visible_rows_stationary() {
    on_gtk(|| {
        let fixture = Fixture::new();
        let mut application = fixture.application();
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application) };
        scroll_to(&harness, 200.0);
        let window = harness.gtk_window(WindowId::PRIMARY).expect("a window");
        let first = fixture.last_range().first;
        // The datum, by its row's key: a recycled widget may realize another
        // row after the render, so the widget is looked up again by node.
        let key = harness.with_registry(|registry| {
            let snapshot = &registry.windows[&WindowId::PRIMARY].renderer.snapshot;
            snapshot
                .children_of(list())
                .find(|child| child.item_index.is_some_and(|index| index > first + 2))
                .map(|child| child.id)
                .expect("a row in view")
        });
        let position = || {
            let widget = harness.with_registry(|registry| {
                registry.windows[&WindowId::PRIMARY].renderer.widget(key).cloned()
            });
            widget.expect("still realized").compute_bounds(&window).expect("placed").y()
        };
        let before = position();
        harness.click("insert");
        // GTK moves the scrolled content to the new offset at its next frame.
        super::testing::wait_frames(&window, 2);
        let after = position();
        assert!((after - before).abs() < 0.5, "the row moved from {before} to {after}");
    });
}

#[test]
fn estimated_items_are_measured_and_move_the_offsets_after_them() {
    on_gtk(|| {
        let fixture = Fixture::new();
        let mut application = fixture.application();
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application) };
        harness.click("measure");
        let (extent, next) = harness.with_registry(|registry| {
            let extents =
                &registry.windows[&WindowId::PRIMARY].renderer.virtual_lists.extents()[&list()];
            (extents.extent_of(0), extents.offset_of(1))
        });
        assert_eq!((extent, next), (50, 50), "measured at 50 px, and the next row starts there");
    });
}

/// A list and a column that scroll, from right to left: the first button
/// gives both another role, the second has both be a label or a container
/// that scrolls, by turns, and the third gives both another role and has all
/// read the other way.
struct Anew {
    range: VirtualRange,
    named: bool,
    away: bool,
    turned: bool,
}

impl Component for Anew {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { range: VirtualRange::EMPTY, named: false, away: false, turned: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let layout = LayoutStyle::new();
        let port = layout.width(SizeMode::Fixed(200)).height(SizeMode::Fixed(100));
        let block = |key, layout| Node::column_with_layout(key, [], layout, ColumnStyle::new());
        let rows = self.range.indices().map(|index| {
            let layout = layout.width(SizeMode::Fixed(100)).height(SizeMode::Fixed(ROW));
            block(format!("row-{index}"), layout).with_item_index(index)
        });
        // Wider than the column too: no width but the least one is kept there.
        let tall = layout.height(SizeMode::Fixed(2_000));
        let tall = tall.constraints(Constraints::new().with_min_width(1_000));
        let style = VirtualListStyle::new(1_000, ItemExtent::Fixed(ROW)).overscan(OVERSCAN);
        let list = Node::virtual_list_with_layout("list", style, port, rows);
        let column = Node::column_with_layout(
            "column",
            [Node::button("held", "Held"), block("tall".into(), tall)],
            port,
            ColumnStyle::new().overflow(Overflow::Scroll),
        );
        let role = |node: Node| {
            if self.named {
                node.with_accessibility(AccessibilityInfo::new(AccessibilityRole::List))
            } else {
                node
            }
        };
        let (list, column) = if self.away {
            (Node::label("list", "Away"), Node::label("column", "Away"))
        } else {
            (role(list), role(column))
        };
        let direction = if self.turned { LayoutDirection::Ltr } else { LayoutDirection::Rtl };
        let [name, away, turn] = ["name", "away", "turn"].map(|key| Node::button(key, key));
        Node::column_with_layout(
            "root",
            [name, away, turn, list, column],
            LayoutStyle::new().direction(direction),
            ColumnStyle::new(),
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::VisibleRangeChanged { range, .. } => self.range = range,
            Event::Click { target } if target == NodeId::from_key("name") => {
                self.named = !self.named;
            }
            Event::Click { target } if target == NodeId::from_key("away") => {
                self.away = !self.away;
            }
            Event::Click { target } if target == NodeId::from_key("turn") => {
                self.named = !self.named;
                self.turned = !self.turned;
            }
            _ => {}
        }
    }
}

// Found by U20c: a scrolled container whose role changes is another widget on
// GTK alone, which was at its start; and a list's was not listened to, so that
// scrolling it brought no rows.
#[test]
fn a_scrolled_container_whose_widget_is_made_anew_stays_where_it_is() {
    on_gtk(|| {
        let window = Window::new("anew", Size::new(320, 400));
        let mut application = Application::new(Anew::new(()), window);
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let settle = |widget: &gtk::ScrolledWindow| {
            super::testing::wait_frames(widget, 2);
            harness.pump();
        };
        let first = || rows(&harness).first().map(|(index, _)| *index);
        let column = harness.expect_as::<gtk::ScrolledWindow>("column");
        let list = harness.expect_as::<gtk::ScrolledWindow>("list");
        settle(&column);
        let place = |key: &str, within: &gtk::ScrolledWindow| {
            let bounds = harness.expect(key).compute_bounds(within).expect("placed");
            (bounds.x(), bounds.y())
        };
        let start = place("tall", &column);
        // From its start, which is at the right.
        let across = column.hadjustment();
        across.set_value(across.value() - 300.0);
        column.vadjustment().set_value(700.0);
        scroll_to(&harness, 4_000.0);
        settle(&column);
        let before = place("tall", &column);
        assert_eq!((before.0 - start.0, before.1 - start.1), (300.0, -700.0));
        assert_eq!(first(), Some(199));

        harness.click("name");
        let anew = harness.expect_as::<gtk::ScrolledWindow>("column");
        assert_ne!(anew, column, "another role is another widget");
        assert_ne!(harness.expect_as::<gtk::ScrolledWindow>("list"), list);
        settle(&anew);
        assert_eq!(place("tall", &anew), before, "the column is where it was");
        let list = harness.expect_as::<gtk::ScrolledWindow>("list");
        assert!((list.vadjustment().value() - 4_000.0).abs() < 0.01, "and so is the list");
        assert!(place("row-200", &list).1.abs() < 0.01);
        scroll_to(&harness, 8_000.0);
        assert_eq!(first(), Some(399), "whose rows come as it scrolls on");

        // With the keyboard in it too, out of sight: that comes back, and GTK
        // does not scroll to it, not even later.
        let held = harness.expect("held");
        assert!(held.grab_focus());
        super::testing::pump_for(Duration::from_millis(300));
        assert_ne!(place("tall", &anew), before, "GTK scrolls to what takes the keyboard");
        anew.hadjustment().set_value(across.upper() - across.page_size() - 300.0);
        anew.vadjustment().set_value(700.0);
        settle(&anew);
        assert_eq!(place("tall", &anew), before);
        harness.click("name");
        let column = harness.expect_as::<gtk::ScrolledWindow>("column");
        assert_ne!(column, anew);
        super::testing::pump_for(Duration::from_millis(300));
        assert_eq!(place("tall", &column), before, "the keyboard moves nothing");
        assert_eq!(column.root().and_then(|root| RootExt::focus(&root)), Some(held));

        // One that turns round in the same render is as far from its start,
        // which is at the left now.
        harness.click("turn");
        let turned = harness.expect_as::<gtk::ScrolledWindow>("column");
        assert_ne!(turned, column);
        settle(&turned);
        assert_eq!(place("tall", &turned), (200.0 - before.0 - 1_000.0, before.1));
        harness.click("turn");

        // What did not scroll in between begins again, and its rows come too.
        harness.click("away");
        harness.click("away");
        let anew = harness.expect_as::<gtk::ScrolledWindow>("column");
        settle(&anew);
        assert_eq!(place("tall", &anew), start, "at its start");
        scroll_to(&harness, 6_000.0);
        assert_eq!(first(), Some(299));
    });
}
