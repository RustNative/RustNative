//! What a window shows of what is in it: where the focus scrolls, what a
//! container lets past its edge, and where a list stands when it changes.

use rustnative_core::{
    ColumnStyle, Component, Event, ItemExtent, KeyCode, KeyModifiers, LayoutDirection, LayoutStyle,
    Node, NodeId, Overflow, Rect, RowStyle, ScrollOffset, Size, SizeMode, VirtualListStyle,
    VirtualRange, Window, WindowId,
};
use rustnative_headless::{HeadlessApp, Query, QueryError, RealizedNode};

/// A screen that shows what `view` returns and hears nothing.
struct Still(fn() -> Node);

impl Component for Still {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(|| Node::column("root", []))
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        (self.0)()
    }
    fn update(&mut self, _: Event) {}
}

fn show(view: fn() -> Node) -> HeadlessApp {
    HeadlessApp::launch(Window::new("viewport", Size::new(300, 240)), move || Still(view))
}

fn node<'a>(app: &'a HeadlessApp, key: &str) -> Result<&'a RealizedNode, QueryError> {
    app.find(&Query::key(key))
}

fn scrolled(app: &HeadlessApp, key: &str) -> Result<ScrollOffset, QueryError> {
    Ok(node(app, key)?.scroll)
}

/// The focused node's key, and whether all of it is seen.
fn focus(app: &HeadlessApp) -> (Option<String>, bool) {
    let focused = app.realized().focused().and_then(|id| app.realized().get(id));
    (
        focused.and_then(|node| node.key.clone()),
        focused.is_some_and(|node| node.visible_rect == node.window_rect),
    )
}

fn back(app: &mut HeadlessApp) {
    app.press(KeyCode::Tab, KeyModifiers { shift: true, ..KeyModifiers::default() });
}

fn high(height: u32) -> LayoutStyle {
    LayoutStyle::new().height(SizeMode::Fixed(height))
}

/// Twenty buttons of 32 with nothing between them, in a list of 160 below
/// 200 of something else, on a page of 240.
fn lists() -> Node {
    let scrolls = ColumnStyle::new()
        .gap(0)
        .padding(rustnative_core::EdgeInsets::all(0))
        .overflow(Overflow::Scroll);
    let rows =
        (0..20).map(|n| Node::button_with_layout(format!("row-{n}"), format!("Row {n}"), high(32)));
    Node::column_with_layout(
        "page",
        [
            Node::label_with_layout("above", "Above", high(200)),
            Node::column_with_layout("list", rows, high(160), scrolls),
        ],
        LayoutStyle::new().height(SizeMode::Fill),
        scrolls,
    )
}

// A4: Tab moved the focus to a control nobody could see.
#[test]
fn tab_scrolls_every_container_around_the_control_by_the_least_that_shows_it()
-> Result<(), QueryError> {
    let mut app = show(lists);
    app.tab();
    assert_eq!(focus(&app), (Some("row-0".into()), true));
    assert_eq!(scrolled(&app, "list")?.y, 0);
    assert_eq!(scrolled(&app, "page")?.y, 0, "it stands at 200 to 232 of 240: seen already");
    for _ in 0..5 {
        app.tab();
    }
    // The sixth row ends at 192 of a list that shows 160, and the list ends
    // at 360 of a page that shows 240.
    assert_eq!(focus(&app), (Some("row-5".into()), true));
    assert_eq!((scrolled(&app, "list")?.y, scrolled(&app, "page")?.y), (32, 120));
    back(&mut app);
    assert_eq!(focus(&app), (Some("row-4".into()), true));
    assert_eq!((scrolled(&app, "list")?.y, scrolled(&app, "page")?.y), (32, 120), "seen already");
    Ok(())
}

// U51c review 9: with one stop, Tab goes to where the focus is, and moves
// nothing.
#[test]
fn a_tab_that_leaves_the_focus_where_it_is_scrolls_nothing() -> Result<(), QueryError> {
    let mut app = show(|| {
        let children = [Node::button("only", "Only"), Node::label_with_layout("l", "L", high(900))];
        Node::column_with_layout(
            "page",
            children,
            LayoutStyle::new(),
            ColumnStyle::new().overflow(Overflow::Scroll),
        )
    });
    app.tab();
    app.scroll(&Query::key("page"), 400)?;
    assert_eq!(focus(&app), (Some("only".into()), false));
    let before = scrolled(&app, "page")?;
    app.tab();
    assert_eq!(focus(&app), (Some("only".into()), false));
    assert_eq!(scrolled(&app, "page")?, before);
    Ok(())
}

/// `control`, of which the first 10 pixels show at the end of a page.
fn cut_off(control: Node) -> Node {
    let around = |key: &str, height| Node::label_with_layout(key, "Around", high(height));
    Node::column_with_layout(
        "page",
        [around("above", 230), control, around("below", 600)],
        LayoutStyle::new().height(SizeMode::Fill),
        ColumnStyle::new()
            .gap(0)
            .padding(rustnative_core::EdgeInsets::all(0))
            .overflow(Overflow::Scroll),
    )
}

// U51c review 9: only Tab scrolled; a control the keyboard or a program goes
// to in another way was left as it stood.
#[test]
fn a_focus_moved_without_a_press_scrolls_to_the_control() -> Result<(), QueryError> {
    use rustnative_core::Control;
    let it = Query::key("it");
    let mut app = show(|| cut_off(Node::text_input("it", "")));
    app.type_text(&it, "a")?;
    assert_eq!(focus(&app), (Some("it".into()), true));
    let mut app = show(|| cut_off(Node::text_input("it", "")));
    app.set_text(&it, "a")?;
    assert_eq!(focus(&app), (Some("it".into()), true));
    let mut app =
        show(|| cut_off(Node::control("it", Control::Slider { value: 1, min: 0, max: 9 })));
    app.set_value(&it, 5)?;
    assert_eq!(focus(&app), (Some("it".into()), true));
    // A press is where the pointer is.
    let mut app = show(|| cut_off(Node::checkbox("it", "It", false)));
    app.toggle(&it)?;
    assert_eq!(focus(&app), (Some("it".into()), false));
    assert_eq!(scrolled(&app, "page")?, ScrollOffset::default());
    Ok(())
}

// U51c review 9: the focus is in one window, and what is behind a modal one
// stays where it is, though its nodes have the same names.
#[test]
fn the_focus_in_a_modal_window_scrolls_nothing_behind_it() -> Result<(), QueryError> {
    let mut app = show(lists);
    let window = Window::new("modal", Size::new(300, 240));
    let modal = app.application_mut().open_window(Still(lists), window, Some(WindowId::PRIMARY));
    app.settle();
    app.focus_window(modal);
    for _ in 0..12 {
        app.tab();
    }
    assert_eq!(focus(&app), (Some("row-11".into()), true));
    assert!(scrolled(&app, "list")?.y > 0 && scrolled(&app, "page")?.y > 0);
    app.focus_window(WindowId::PRIMARY);
    let zero = ScrollOffset::default();
    assert_eq!((scrolled(&app, "list")?, scrolled(&app, "page")?), (zero, zero));
    Ok(())
}

// A4: what is pressed must not move from under the pointer.
#[test]
fn a_click_scrolls_nothing() -> Result<(), QueryError> {
    let mut app = show(lists);
    app.scroll(&Query::key("list"), 12)?;
    app.scroll(&Query::key("page"), 100)?;
    let before = (scrolled(&app, "list")?, scrolled(&app, "page")?);
    let row = node(&app, "row-0")?;
    assert_eq!(row.visible_rect.height, 20, "the rest of it is scrolled away");
    app.click(&Query::key("row-0"))?;
    assert_eq!((scrolled(&app, "list")?, scrolled(&app, "page")?), before);
    Ok(())
}

// A4: a container that only clips does not scroll, on this backend as on a
// native one.
#[test]
fn a_container_that_clips_is_not_scrolled_by_the_focus() -> Result<(), QueryError> {
    let mut app = show(|| {
        let rows = (0..20).map(|n| Node::button(format!("row-{n}"), format!("Row {n}")));
        Node::column("root", [Node::column_with_layout("box", rows, high(60), ColumnStyle::new())])
    });
    back(&mut app);
    assert_eq!(focus(&app), (Some("row-19".into()), false));
    assert_eq!(scrolled(&app, "box")?, ScrollOffset::default());
    Ok(())
}

// A4: sideways, and from right to left, where a row begins at its right.
#[test]
fn tab_scrolls_a_row_sideways_in_either_direction() {
    fn row(direction: LayoutDirection) -> Node {
        let cells = (0..12).map(|n| Node::button(format!("cell-{n}"), format!("Cell {n}")));
        let layout = LayoutStyle::new().width(SizeMode::Fill).direction(direction);
        let style = RowStyle::new().overflow(Overflow::Scroll);
        Node::column("root", [Node::row_with_layout("row", cells, layout, style)])
    }
    for view in [|| row(LayoutDirection::Ltr), || row(LayoutDirection::Rtl)] {
        let mut app = show(view);
        for n in 0..12 {
            app.tab();
            assert_eq!(focus(&app), (Some(format!("cell-{n}")), true));
        }
        for n in (0..11).rev() {
            back(&mut app);
            assert_eq!(focus(&app), (Some(format!("cell-{n}")), true));
        }
    }
}

// A4 on U20c: and where the row reads the other way than what is around it,
// which scrolls sideways too.
#[test]
fn tab_scrolls_a_row_sideways_in_a_container_that_reads_the_other_way() -> Result<(), QueryError> {
    fn rows(around: LayoutDirection, inside: LayoutDirection) -> Node {
        let scrolls = RowStyle::new()
            .gap(0)
            .padding(rustnative_core::EdgeInsets::all(0))
            .overflow(Overflow::Scroll);
        let wide = |width| LayoutStyle::new().width(SizeMode::Fixed(width));
        let cells = (0..6)
            .map(|n| Node::button_with_layout(format!("cell-{n}"), format!("Cell {n}"), wide(80)));
        let inner = Node::row_with_layout("inner", cells, wide(150).direction(inside), scrolls);
        let before = Node::label_with_layout("before", "Before", wide(400));
        let after = Node::label_with_layout("after", "After", wide(400));
        let layout = LayoutStyle::new().width(SizeMode::Fill).direction(around);
        let outer = Node::row_with_layout("outer", [before, inner, after], layout, scrolls);
        Node::column("root", [outer])
    }
    for view in [
        || rows(LayoutDirection::Ltr, LayoutDirection::Rtl),
        || rows(LayoutDirection::Rtl, LayoutDirection::Ltr),
    ] {
        let mut app = show(view);
        for n in 0..6 {
            app.tab();
            assert_eq!(focus(&app), (Some(format!("cell-{n}")), true));
        }
        for n in (0..5).rev() {
            back(&mut app);
            assert_eq!(focus(&app), (Some(format!("cell-{n}")), true));
        }
        assert!(scrolled(&app, "outer")?.x > 0, "the outer row had to scroll");
    }
    Ok(())
}

// U51c fifth review 2: from right to left it was shown from its end, and in a
// row of no width the offset was one button too far.
#[test]
fn tab_shows_the_start_of_a_control_wider_than_its_row() -> Result<(), QueryError> {
    fn row(direction: LayoutDirection, width: u32) -> Node {
        let wide = |width| LayoutStyle::new().width(SizeMode::Fixed(width));
        let button = |key: &str, length| Node::button_with_layout(key, "", wide(length));
        let style = RowStyle::new()
            .gap(0)
            .padding(rustnative_core::EdgeInsets::all(0))
            .overflow(Overflow::Scroll);
        let cells = [button("wide", 300), button("next", 50)];
        let row = Node::row_with_layout("row", cells, wide(width).direction(direction), style);
        Node::column("root", [row])
    }
    for (view, next) in [
        ((|| row(LayoutDirection::Ltr, 100)) as fn() -> Node, 250),
        (|| row(LayoutDirection::Rtl, 100), 250),
        (|| row(LayoutDirection::Ltr, 0), 300),
        (|| row(LayoutDirection::Rtl, 0), 300),
    ] {
        let mut app = show(view);
        app.tab();
        assert_eq!(scrolled(&app, "row")?.x, 0, "its start shows already");
        app.tab();
        assert_eq!(scrolled(&app, "row")?.x, next);
        back(&mut app);
        assert_eq!(scrolled(&app, "row")?.x, 0, "and back to its start");
    }
    Ok(())
}

/// A list of `count` buttons, of which those in view are rendered.
struct Rows {
    range: VirtualRange,
    count: usize,
}

impl Component for Rows {
    type Props = usize;
    type Message = ();
    fn new(count: usize) -> Self {
        Self { range: VirtualRange { first: 0, last_exclusive: 0 }, count }
    }
    fn props(&self) -> &usize {
        &self.count
    }
    fn set_props(&mut self, count: usize) {
        self.count = count;
    }
    fn view(&self) -> Node {
        let rows = self.range.indices().map(|index| {
            Node::button(format!("row-{index}"), format!("Row {index}")).with_item_index(index)
        });
        let style = VirtualListStyle::new(self.count, ItemExtent::Fixed(32));
        Node::virtual_list("rows", style, rows)
    }
    fn update(&mut self, event: Event) {
        if let Event::VisibleRangeChanged { range, .. } = event {
            self.range = range;
        }
    }
}

// A4: the next row of a virtual list is one that is not in view, and the one
// after it is not rendered until that one is.
#[test]
fn tab_walks_down_a_virtual_list_past_the_rows_it_had_rendered() {
    let window = Window::new("rows", Size::new(300, 240));
    let mut app = HeadlessApp::launch(window, || Rows::new(1_000));
    for index in 0..60 {
        app.tab();
        assert_eq!(focus(&app), (Some(format!("row-{index}")), true));
    }
    for index in (0..59).rev() {
        back(&mut app);
        assert_eq!(focus(&app), (Some(format!("row-{index}")), true));
    }
}

// A4: and past where a coordinate ends.
#[test]
fn tab_walks_a_virtual_list_beyond_two_thousand_million_pixels() -> Result<(), QueryError> {
    let window = Window::new("rows", Size::new(300, 240));
    let mut app = HeadlessApp::launch(window, || Rows::new(200_000_000));
    // Past it, and short of the end at 6.4 thousand million.
    for _ in 0..2 {
        app.scroll(&Query::key("rows"), i32::MAX)?;
    }
    app.tab();
    let (Some(first), true) = focus(&app) else { panic!("{:?}", focus(&app)) };
    let first: usize = first.trim_start_matches("row-").parse().unwrap_or_default();
    assert!(first > 1 << 26, "{first}");
    for index in first + 1..first + 20 {
        app.tab();
        assert_eq!(focus(&app), (Some(format!("row-{index}")), true));
    }
    Ok(())
}

/// [`Rows`] that keeps its first and its last row rendered, wherever it is
/// scrolled.
struct Ends(Rows);

impl Component for Ends {
    type Props = usize;
    type Message = ();
    fn new(count: usize) -> Self {
        Self(Rows::new(count))
    }
    fn props(&self) -> &usize {
        self.0.props()
    }
    fn set_props(&mut self, count: usize) {
        self.0.set_props(count);
    }
    fn view(&self) -> Node {
        let last = self.0.count - 1;
        let between = self.0.range.indices().filter(|index| (1..last).contains(index));
        let rows = std::iter::once(0).chain(between).chain([last]).map(|index| {
            Node::button(format!("row-{index}"), format!("Row {index}")).with_item_index(index)
        });
        let style = VirtualListStyle::new(self.0.count, ItemExtent::Fixed(32));
        Node::virtual_list("rows", style, rows)
    }
    fn update(&mut self, event: Event) {
        self.0.update(event);
    }
}

// A4 on U20c: a row that no coordinate reaches from where the list is
// scrolled is held nearer than it lies, and the focus scrolled to where it is
// held.
#[test]
fn the_focus_scrolls_to_a_row_no_coordinate_reaches() -> Result<(), QueryError> {
    let window = Window::new("rows", Size::new(300, 240));
    let mut app = HeadlessApp::launch(window, || Ends::new(200_000_000));
    let end = node(&app, "rows")?.scroll_range.height;
    assert!(end > 6_000_000_000, "{end}");
    back(&mut app);
    assert_eq!(focus(&app), (Some("row-199999999".to_owned()), true));
    assert_eq!(node(&app, "rows")?.scroll.y, end, "from the start to the last row");
    app.tab();
    assert_eq!(focus(&app), (Some("row-0".to_owned()), true));
    assert_eq!(node(&app, "rows")?.scroll.y, 0, "and from the end to the first");
    Ok(())
}

// A6 (U45): content of a container that lets it past its edge was seen past
// the edge of the container around that one too.
#[test]
fn content_let_past_one_container_is_still_clipped_by_the_one_around_it() -> Result<(), QueryError>
{
    let app = show(|| {
        let tall = [Node::button_with_layout("tall", "Tall", high(200))];
        let open = ColumnStyle::new()
            .padding(rustnative_core::EdgeInsets::all(0))
            .overflow(Overflow::Visible);
        let shut = ColumnStyle::new()
            .padding(rustnative_core::EdgeInsets::all(0))
            .overflow(Overflow::Clip);
        let inner = Node::column_with_layout("open", tall, high(30), open);
        Node::column("root", [Node::column_with_layout("shut", [inner], high(80), shut)])
    });
    let (shut, open, tall) = (node(&app, "shut")?, node(&app, "open")?, node(&app, "tall")?);
    assert_eq!(open.window_rect.height, 30);
    assert_eq!(tall.visible_rect.height, 80, "past the edge of `open`, to that of `shut`");
    let below = rustnative_core::Point::new(tall.window_rect.x + 1, shut.window_rect.y + 90);
    assert_ne!(app.realized().hit_test(below), Some(NodeId::from_key("tall")));
    Ok(())
}

// A6: and a container scrolled out of view is not seen, whatever it does
// with its content.
#[test]
fn a_container_scrolled_out_of_view_is_not_seen() -> Result<(), QueryError> {
    let mut app = show(|| {
        let open = Node::column_with_layout(
            "open",
            [Node::label("inside", "Inside")],
            LayoutStyle::new(),
            ColumnStyle::new().overflow(Overflow::Visible),
        );
        Node::column_with_layout(
            "page",
            [open, Node::label_with_layout("rest", "Rest", high(900))],
            LayoutStyle::new(),
            ColumnStyle::new().overflow(Overflow::Scroll),
        )
    });
    app.scroll(&Query::key("page"), 500)?;
    for key in ["open", "inside"] {
        let Rect { width, height, .. } = node(&app, key)?.visible_rect;
        assert_eq!((width, height), (0, 0), "{key}");
    }
    Ok(())
}

/// A box of 80 around ten rows of 32, below something else: each click on
/// `next` shows it the next of the ways it is given.
struct Ways {
    ways: &'static [Way],
    at: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Way {
    Down(Overflow),
    Across(Overflow),
    List,
}

impl Component for Ways {
    type Props = &'static [Way];
    type Message = ();
    fn new(ways: &'static [Way]) -> Self {
        Self { ways, at: 0 }
    }
    fn props(&self) -> &&'static [Way] {
        &self.ways
    }
    fn set_props(&mut self, ways: &'static [Way]) {
        self.ways = ways;
    }
    fn view(&self) -> Node {
        let row =
            |n: usize| Node::button_with_layout(format!("row-{n}"), format!("Row {n}"), high(32));
        let none = rustnative_core::EdgeInsets::all(0);
        let layout = high(80).width(SizeMode::Fixed(200));
        let shown = match self.ways[self.at] {
            Way::Down(overflow) => {
                let style = ColumnStyle::new().gap(0).padding(none).overflow(overflow);
                Node::column_with_layout("box", (0..10).map(row), layout, style)
            }
            Way::Across(overflow) => {
                let style = RowStyle::new().gap(0).padding(none).overflow(overflow);
                Node::row_with_layout("box", (0..10).map(row), layout, style)
            }
            Way::List => {
                let style = VirtualListStyle::new(10, ItemExtent::Fixed(32));
                Node::virtual_list_with_layout("box", style, layout, (0..10).map(row))
            }
        };
        Node::column("root", [Node::button("next", "Next"), shown])
    }
    fn update(&mut self, event: Event) {
        if event == (Event::Click { target: NodeId::from_key("next") }) {
            self.at += 1;
        }
    }
}

// Found in U51c: a container kept its offset when it no longer scrolled, and
// drew its content over what is above it.
#[test]
fn a_container_that_no_longer_scrolls_is_at_its_start() -> Result<(), QueryError> {
    const DOWN: Way = Way::Down(Overflow::Scroll);
    const WAYS: &[Way] = &[
        DOWN,
        Way::Down(Overflow::Visible),
        DOWN,
        Way::Down(Overflow::Clip),
        DOWN,
        Way::Across(Overflow::Scroll),
        DOWN,
        Way::Across(Overflow::Visible),
        Way::List,
        Way::Down(Overflow::Visible),
        Way::List,
        Way::Down(Overflow::Clip),
        Way::List,
    ];
    let window = Window::new("ways", Size::new(400, 300));
    let mut app = HeadlessApp::launch(window, || Ways { ways: WAYS, at: 0 });
    for (at, way) in WAYS.iter().enumerate() {
        let (shown, first) = (node(&app, "box")?, node(&app, "row-0")?);
        assert_eq!(shown.scroll, ScrollOffset::default(), "way {at}");
        assert_eq!(first.window_rect.y, shown.window_rect.y, "way {at}");
        if matches!(way, Way::Down(Overflow::Scroll) | Way::List) {
            app.scroll(&Query::key("box"), 100)?;
            assert_eq!(scrolled(&app, "box")?.y, 100, "way {at}");
            assert_eq!(node(&app, "row-0")?.window_rect.y, node(&app, "box")?.window_rect.y - 100);
        } else {
            assert_eq!(shown.scroll_range.height, 0, "way {at}");
        }
        if at + 1 < WAYS.len() {
            app.click(&Query::key("next"))?;
        }
    }
    Ok(())
}

/// Items twice as high as the list guesses, and as many `newer` ones before
/// item 0 as were asked for.
struct Feed {
    range: VirtualRange,
    newer: usize,
}

impl Component for Feed {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { range: VirtualRange { first: 0, last_exclusive: 0 }, newer: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let items = self.range.indices().map(|index| {
            let name = match index.checked_sub(self.newer) {
                Some(number) => format!("item-{number}"),
                None => format!("newer-{}", self.newer - index),
            };
            Node::label_with_layout(name.clone(), name, high(48)).with_item_index(index)
        });
        let style = VirtualListStyle::new(200 + self.newer, ItemExtent::Estimated(24));
        Node::virtual_list("feed", style, items)
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::VisibleRangeChanged { range, .. } => self.range = range,
            Event::Click { .. } => self.newer += 1,
            _ => {}
        }
    }
}

fn feed() -> HeadlessApp {
    HeadlessApp::launch(Window::new("feed", Size::new(300, 240)), || Feed::new(()))
}

/// The items in view, each with where it is drawn.
fn in_view(app: &HeadlessApp) -> Vec<(String, i32)> {
    app.realized()
        .nodes()
        .filter(|node| node.item_index.is_some() && node.visible_rect.height > 0)
        .filter_map(|node| Some((node.key.clone()?, node.window_rect.y)))
        .collect()
}

/// How far the items in view `before` and now moved down.
fn moved_down(before: &[(String, i32)], app: &HeadlessApp) -> i32 {
    let now = in_view(app);
    let mut moves = now.iter().filter_map(|(item, y)| {
        before.iter().find(|(before, _)| before == item).map(|(_, before)| y - before)
    });
    let Some(first) = moves.next() else { panic!("no item stayed: {before:?} to {now:?}") };
    assert!(moves.all(|by| by == first), "from {before:?} to {now:?}");
    first
}

// A5 (U45 review R12): an item inserted above the viewport moved it.
#[test]
fn an_item_inserted_above_the_viewport_does_not_move_it() -> Result<(), QueryError> {
    let mut app = feed();
    app.scroll(&Query::key("feed"), 700)?;
    let before = in_view(&app);
    for _ in 0..3 {
        app.dispatch(Event::Click { target: NodeId::from_key("feed") });
        assert_eq!(moved_down(&before, &app), 0);
    }
    Ok(())
}

// A5 (U45 review R12): items measured for the first time above the viewport
// moved everything in it.
#[test]
fn scrolling_up_into_items_never_measured_moves_by_the_scroll_alone() -> Result<(), QueryError> {
    let mut app = feed();
    // Past items that are never rendered on the way.
    app.scroll(&Query::key("feed"), 3_000)?;
    let mut steps = 0;
    while scrolled(&app, "feed")?.y > 40 {
        let before = in_view(&app);
        app.scroll(&Query::key("feed"), -40)?;
        assert_eq!(moved_down(&before, &app), 40, "after {steps}");
        steps += 1;
        assert!(steps < 400, "the top is reached");
    }
    assert!(steps > 50, "{steps}");
    Ok(())
}
