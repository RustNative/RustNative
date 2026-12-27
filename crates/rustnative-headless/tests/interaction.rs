//! Component, interaction, and golden tests through the headless backend's
//! real input path.

use std::time::Duration;

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Alignment, ColumnStyle, Component, ComponentContext,
    EdgeInsets, Event, ItemExtent, KeyCode, KeyModifiers, LayoutDirection, LayoutStyle, Locale,
    Node, NodeId, Size, SizeMode, VirtualListStyle, VirtualRange, Window,
};
use rustnative_headless::{HeadlessApp, Query, QueryError, assert_golden};

#[derive(Default)]
struct Form {
    name: String,
    submitted: Option<String>,
    tab: usize,
    presses: u32,
}

impl Component for Form {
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
        Node::column(
            "form",
            [
                Node::label("caption", "Your name"),
                Node::text_input("name", self.name.clone()).with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::TextInput)
                        .labelled_by("caption")
                        .focusable(true),
                ),
                Node::button("submit", "Submit").disabled(self.name.is_empty()),
                Node::label(
                    "result",
                    self.submitted.as_ref().map_or_else(
                        || "Not submitted".to_owned(),
                        |name| format!("Hello, {name}"),
                    ),
                ),
                Node::tab_bar("tabs", ["One", "Two"], self.tab, LayoutStyle::new()),
                Node::label("presses", format!("Keys: {}", self.presses)),
            ],
        )
    }

    fn update(&mut self, event: Event) {
        match event {
            Event::TextChanged { value, .. } => self.name = value,
            Event::Click { target } if target == NodeId::from_key("submit") => {
                self.submitted = Some(self.name.clone());
            }
            Event::TabSelected { index, .. } => self.tab = index,
            Event::KeyDown { key: KeyCode::Character(_), .. } => self.presses += 1,
            _ => {}
        }
    }
}

fn form() -> HeadlessApp {
    HeadlessApp::launch(Window::new("Form", Size::new(400, 400)), Form::new_default)
}

impl Form {
    fn new_default() -> Self {
        Self::new(())
    }
}

#[test]
fn a_disabled_button_cannot_be_clicked_until_its_condition_holds() -> Result<(), QueryError> {
    let mut app = form();
    let submit = Query::role(AccessibilityRole::Button).name("Submit");
    assert!(matches!(app.click(&submit), Err(QueryError::NotInteractable { .. })));

    app.type_text(&Query::label("Your name"), "Ada")?;
    app.click(&submit)?;
    assert!(app.find(&Query::text("Hello, Ada")).is_ok());
    Ok(())
}

#[test]
fn typing_moves_focus_and_reports_each_keystroke_as_a_host_edit_control_does()
-> Result<(), QueryError> {
    let mut app = form();
    app.type_text(&Query::label("Your name"), "Al")?;
    let field = app.find(&Query::label("Your name"))?;
    assert!(field.focused);
    assert_eq!(field.text.as_deref(), Some("Al"));
    Ok(())
}

#[test]
fn tab_traversal_follows_tree_order_and_skips_disabled_controls() -> Result<(), QueryError> {
    let mut app = form();
    app.tab();
    assert!(app.find(&Query::label("Your name"))?.focused, "first focusable control");
    app.tab();
    // Submit is disabled (the name is empty), so Tab skips it.
    assert!(app.find(&Query::role(AccessibilityRole::TabList))?.focused);
    app.press(KeyCode::Tab, KeyModifiers { shift: true, ..KeyModifiers::default() });
    assert!(app.find(&Query::label("Your name"))?.focused);
    Ok(())
}

/// Rows of buttons; Delete removes the focused one.
struct Deletable(Vec<&'static str>);

impl Component for Deletable {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(vec!["a", "b", "c", "d"])
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("rows", self.0.iter().map(|key| Node::button(*key, *key)))
    }
    fn update(&mut self, event: Event) {
        if let Event::KeyDown { target: Some(target), key: KeyCode::Delete, .. } = event {
            self.0.retain(|key| target != NodeId::from_key(key));
        }
    }
}

// U36 M9: hosts disagreed on where Tab goes once the focused node is gone.
#[test]
fn tab_after_the_focused_row_was_deleted_goes_to_its_neighbour() {
    for (backwards, neighbour) in [(false, "d"), (true, "b")] {
        let window = Window::new("rows", Size::new(300, 200));
        let mut app = HeadlessApp::launch(window, || Deletable::new(()));
        for _ in 0..3 {
            app.tab();
        }
        app.press(KeyCode::Delete, KeyModifiers::default());
        assert_eq!(app.realized().focused(), None, "`c` had it");
        app.press(KeyCode::Tab, KeyModifiers { shift: backwards, ..KeyModifiers::default() });
        assert_eq!(app.realized().focused(), Some(NodeId::from_key(neighbour)));
    }
}

#[test]
fn enter_activates_a_focused_button() -> Result<(), QueryError> {
    let mut app = form();
    app.type_text(&Query::label("Your name"), "Bo")?;
    app.tab(); // to Submit, now enabled
    assert!(app.find(&Query::role(AccessibilityRole::Button))?.focused);
    app.press(KeyCode::Enter, KeyModifiers::default());
    assert!(app.find(&Query::text("Hello, Bo")).is_ok());
    Ok(())
}

#[test]
fn tabs_are_selected_through_the_tab_bar() -> Result<(), QueryError> {
    let mut app = form();
    app.select_tab(&Query::role(AccessibilityRole::TabList), 1)?;
    let bar = app.find(&Query::role(AccessibilityRole::TabList))?;
    assert_eq!(bar.tabs.as_ref().map(rustnative_core::Tabs::selected), Some(1));
    Ok(())
}

#[test]
fn a_failed_query_lists_what_the_tree_contains() {
    let app = form();
    let error = app.find(&Query::role(AccessibilityRole::Button).name("Cancel")).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("no node matches `role=Button name=\"Cancel\"`"), "{message}");
    assert!(message.contains("Button \"Submit\""), "{message}");
    assert!(message.contains("TextInput \"Your name\""), "{message}");
}

#[test]
fn the_realized_form_matches_its_golden() {
    let app = form();
    assert_golden!("form-initial", app.golden());
}

// ---------------------------------------------------------------------
// Scrolling: a viewport change, and a virtual list's range change.
// ---------------------------------------------------------------------

struct Rows {
    range: VirtualRange,
    renders: std::rc::Rc<std::cell::Cell<u32>>,
}

thread_local! {
    static RENDERS: std::rc::Rc<std::cell::Cell<u32>> = std::rc::Rc::new(std::cell::Cell::new(0));
}

impl Component for Rows {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        // The range a host would compute for the list's first frame.
        let style = VirtualListStyle::new(10_000, ItemExtent::Fixed(32));
        let extents = rustnative_core::ExtentCache::new(style.item_count, style.extent);
        Self {
            range: VirtualRange::compute(0, 330, &extents, style.overscan),
            renders: RENDERS.with(Clone::clone),
        }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        // Inside a column, so the list gets the fixed height it asks for (a
        // window root always fills the window).
        Node::column(
            "root",
            [Node::virtual_list_with_layout(
                "rows",
                VirtualListStyle::new(10_000, ItemExtent::Fixed(32)),
                LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(330)),
                self.range.indices().map(|index| {
                    Node::label(format!("row-{index}"), format!("Row {index}"))
                        .with_item_index(index)
                }),
            )],
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::VisibleRangeChanged { range, .. } = event {
            self.range = range;
        }
    }
    fn render(&mut self, _context: &mut ComponentContext<'_, ()>) -> Node {
        self.renders.set(self.renders.get() + 1);
        self.view()
    }
}

#[test]
fn scrolling_a_virtual_list_renders_only_when_its_range_moves() -> Result<(), QueryError> {
    let mut app = HeadlessApp::launch(Window::new("Rows", Size::new(300, 400)), || Rows::new(()));
    let renders = RENDERS.with(Clone::clone);
    let before = renders.get();

    // A few pixels: the realized window already covers them (overscan).
    app.scroll(&Query::key("rows"), 4)?;
    assert_eq!(
        renders.get(),
        before,
        "scrolling within a range is a viewport change, not a render"
    );

    // Far enough that different items are needed.
    app.scroll(&Query::key("rows"), 32 * 100)?;
    assert!(renders.get() > before, "a moved range asks the component for new items");
    assert!(app.find(&Query::text("Row 101")).is_ok());
    Ok(())
}

/// Two hundred million rows of 32 pixels, which is past 2^31 three times
/// over, each of which slides to a new place.
struct Endless(VirtualRange);

impl Component for Endless {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(VirtualRange { first: 0, last_exclusive: 13 })
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let slide = rustnative_core::Transition::new(Duration::from_secs(1));
        Node::column(
            "root",
            [Node::virtual_list_with_layout(
                "rows",
                VirtualListStyle::new(200_000_000, ItemExtent::Fixed(32)),
                LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(330)),
                self.0.indices().map(|index| {
                    Node::label(format!("row-{index}"), format!("Row {index}"))
                        .with_item_index(index)
                        .with_transition(rustnative_core::AnimatedProperty::Position, slide)
                }),
            )],
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::VisibleRangeChanged { range, .. } = event {
            self.0 = range;
        }
    }
}

fn endless() -> HeadlessApp {
    HeadlessApp::launch(Window::new("Endless", Size::new(300, 400)), || Endless::new(()))
}

// L3-F43: an offset stopped at 2^31 pixels, a third of the way down.
#[test]
fn the_last_row_of_a_list_longer_than_a_coordinate_is_reached_by_scrolling()
-> Result<(), QueryError> {
    let mut app = endless();
    let rows = Query::key("rows");
    for _ in 0..3 {
        app.scroll(&rows, i32::MAX)?;
    }
    let list = app.find(&rows)?;
    assert_eq!(list.scroll.y, 200_000_000 * 32 - 330);
    let bottom = list.window_rect.y + list.window_rect.height;
    let row = app.find(&Query::text("Row 199999999"))?;
    assert_eq!(row.window_rect.y + row.window_rect.height, bottom, "to the pixel");
    let above = app.find(&Query::text("Row 199999998"))?;
    assert_eq!(above.window_rect.y, row.window_rect.y - 32);

    // And one pixel at a time from there.
    app.scroll(&rows, -1)?;
    assert_eq!(app.find(&Query::text("Row 199999998"))?.window_rect.y, bottom - 63);
    Ok(())
}

#[test]
fn rows_do_not_slide_when_only_the_place_they_are_counted_from_moves() -> Result<(), QueryError> {
    let mut app = endless();
    let (rows, row) = (Query::key("rows"), Query::text("Row 65540"));
    app.scroll(&rows, (1 << 21) - 200)?;
    assert_eq!(app.find(&rows)?.origin.y, 0);
    let before = app.find(&row)?.window_rect.y;
    app.scroll(&rows, 300)?;
    assert_ne!(app.find(&rows)?.origin.y, 0, "the list counts from further down now");
    assert_eq!(app.find(&row)?.window_rect.y, before - 300);
    assert_eq!(app.drawn_rect(&row)?.y, before - 300, "drawn where it is at once");
    Ok(())
}

/// A list that runs sideways, of items 50 wide in a view 400 wide: the one
/// the browser test `a_right_to_left_list_shows_the_items_it_is_scrolled_to`
/// scrolls.
struct Sideways {
    props: (LayoutDirection, usize),
    range: VirtualRange,
}

impl Component for Sideways {
    type Props = (LayoutDirection, usize);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self { props, range: VirtualRange::EMPTY }
    }
    fn props(&self) -> &Self::Props {
        &self.props
    }
    fn set_props(&mut self, props: Self::Props) {
        self.props = props;
    }
    fn view(&self) -> Node {
        let (direction, count) = self.props;
        let item = LayoutStyle::new().width(SizeMode::Fixed(50)).height(SizeMode::Fixed(20));
        Node::column(
            "root",
            [Node::virtual_list_with_layout(
                "items",
                VirtualListStyle::new(count, ItemExtent::Fixed(50))
                    .axis(rustnative_core::Axis::Horizontal)
                    .overscan(2),
                LayoutStyle::new()
                    .width(SizeMode::Fixed(400))
                    .height(SizeMode::Fixed(20))
                    .direction(direction),
                self.range.indices().map(|index| {
                    Node::label_with_layout(format!("item-{index}"), format!("{index}"), item)
                        .with_item_index(index)
                }),
            )],
        )
    }
    fn update(&mut self, event: Event) {
        if let Event::VisibleRangeChanged { range, .. } = event {
            self.range = range;
        }
    }
}

// At offset zero a mirrored list showed its last items' places and realized
// its first: nothing was on the screen.
#[test]
fn a_sideways_list_shows_the_items_it_is_scrolled_to_in_both_directions() -> Result<(), QueryError>
{
    let items = Query::key("items");
    for (count, steps) in [(1_000, vec![0, 10_000]), (100_000_000, vec![i32::MAX, i32::MAX])] {
        for direction in [LayoutDirection::Ltr, LayoutDirection::Rtl] {
            let mut app =
                HeadlessApp::launch(Window::new("Sideways", Size::new(500, 100)), move || {
                    Sideways::new((direction, count))
                });
            for step in &steps {
                app.scroll_by(&items, *step, 0)?;
                let list = app.find(&items)?.clone();
                let (first, past) = (list.scroll.x / 50, list.scroll.x % 50);
                let past = i32::try_from(past).expect("under 50");
                for place in 0..8_i32 {
                    let index = first + u64::from(place.unsigned_abs());
                    let item = app.find(&Query::key(format!("item-{index}")))?;
                    let along = place * 50 - past;
                    let expected = if direction == LayoutDirection::Rtl {
                        list.window_rect.x + 400 - along - 50
                    } else {
                        list.window_rect.x + along
                    };
                    assert_eq!(item.window_rect.x, expected, "item {index}, {direction:?}");
                    if along >= 0 && along + 50 <= 400 {
                        assert_eq!(item.visible_rect.width, 50, "item {index}, {direction:?}");
                    }
                }
            }
            if count == 1_000 {
                // The range a browser asks for at the same offset.
                assert!(app.find(&Query::key("item-198")).is_ok());
                assert!(app.find(&Query::key("item-197")).is_err());
                assert!(app.find(&Query::key("item-209")).is_ok());
                assert!(app.find(&Query::key("item-210")).is_err());
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------
// Time: delays run on virtual time only.
// ---------------------------------------------------------------------

#[derive(Default)]
struct Delayed {
    done: bool,
    started: bool,
}

impl Component for Delayed {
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
        Node::label("status", if self.done { "done" } else { "waiting" })
    }
    fn update(&mut self, _event: Event) {}
    fn message(&mut self, (): ()) {
        self.done = true;
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if !self.started {
            self.started = true;
            let delay = context.sleep(Duration::from_secs(30));
            context.spawn(delay);
        }
        self.view()
    }
}

#[test]
fn a_thirty_second_delay_takes_no_real_time() {
    let mut app =
        HeadlessApp::launch(Window::new("Delay", Size::new(200, 100)), || Delayed::new(()));
    assert!(app.find(&Query::text("waiting")).is_ok());
    app.advance(Duration::from_secs(29));
    assert!(app.find(&Query::text("waiting")).is_ok());
    app.advance(Duration::from_secs(1));
    assert!(app.find(&Query::text("done")).is_ok());
}

#[test]
fn a_theme_change_updates_existing_objects_and_creates_none() {
    let mut app = form();
    let before = app.realized().stats();
    app.set_theme(rustnative_core::Theme::default().with_typography(rustnative_core::Typography {
        family: "Serif".into(),
        size: 20,
        weight: 700,
    }));
    let after = app.realized().stats();
    assert_eq!(after.created, before.created, "a theme change is a re-resolution, not a rebuild");
    assert_eq!(after.destroyed, before.destroyed);
}

/// A scrolling column whose content the button shortens and lengthens.
struct Shrinking {
    long: bool,
}

impl Component for Shrinking {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { long: true }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let rows = (0..if self.long { 20 } else { 2 }).map(|index| {
            Node::row_with_layout(
                format!("line-{index}"),
                [Node::label(format!("line-{index}-text"), format!("Line {index}"))],
                LayoutStyle::new().height(SizeMode::Fixed(40)),
                rustnative_core::RowStyle::new(),
            )
        });
        Node::column(
            "root",
            [
                Node::button("toggle", "Toggle"),
                Node::column_with_layout(
                    "lines",
                    rows,
                    LayoutStyle::new().height(SizeMode::Fixed(100)),
                    rustnative_core::ColumnStyle::new().overflow(rustnative_core::Overflow::Scroll),
                ),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(&event, Event::Click { target } if *target == NodeId::from_key("toggle")) {
            self.long = !self.long;
        }
    }
}

// U38 fix round 1 (review M7): realizing clamped only the node's copy of the
// offset, so the offset a shrink took away came back when the content grew.
#[test]
fn an_offset_clamped_by_shrinking_content_stays_clamped_when_it_grows_back()
-> Result<(), QueryError> {
    let mut app =
        HeadlessApp::launch(Window::new("Lines", Size::new(300, 400)), || Shrinking::new(()));
    app.scroll(&Query::key("lines"), 400)?;
    assert_eq!(app.find(&Query::key("lines"))?.scroll.y, 400, "scrolled down");
    app.click(&Query::key("toggle"))?;
    let clamped = app.find(&Query::key("lines"))?.scroll.y;
    assert!(clamped < 400, "the shorter content cannot scroll as far: {clamped}");
    app.click(&Query::key("toggle"))?;
    assert_eq!(
        app.find(&Query::key("lines"))?.scroll.y,
        clamped,
        "the viewport stays where the shrink left it"
    );
    Ok(())
}

#[derive(Default)]
struct SignIn {
    password: String,
}

impl Component for SignIn {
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
        Node::column(
            "form",
            [
                Node::text_input("password", self.password.clone()).masked(true),
                Node::label("length", self.password.len().to_string()),
            ],
        )
    }

    fn update(&mut self, event: Event) {
        if let Event::TextChanged { value, .. } = event {
            self.password = value;
        }
    }
}

/// Keeps its window until it is clicked, and then ends the application.
struct Unsaved {
    windows: Option<rustnative_core::WindowRequests>,
    saved: bool,
}

impl Component for Unsaved {
    type Props = ();
    type Message = ();

    fn new((): ()) -> Self {
        Self { windows: None, saved: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}

    fn view(&self) -> Node {
        Node::button("save", "Save")
    }
    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        self.windows = Some(context.windows());
        self.view()
    }

    fn update(&mut self, event: Event) {
        let Some(windows) = &self.windows else { return };
        match event {
            Event::WindowCloseRequested { window } if !self.saved => windows.keep_open(window),
            Event::Click { .. } => {
                self.saved = true;
                windows.quit();
            }
            _ => {}
        }
    }
}

// L6-F38
#[test]
fn a_component_refuses_a_close_and_later_ends_the_application() -> Result<(), QueryError> {
    let mut app =
        HeadlessApp::launch(Window::new("Unsaved", Size::new(400, 400)), || Unsaved::new(()));
    assert!(!app.request_close(), "unsaved work keeps the window");
    assert!(!app.take_quit_request());
    app.click(&Query::key("save"))?;
    assert!(app.take_quit_request(), "the component asked to end");
    assert!(app.request_close(), "nothing keeps it now");
    Ok(())
}

// L6-F28
#[test]
fn a_masked_field_takes_what_is_typed_and_shows_marks() -> Result<(), QueryError> {
    let mut app =
        HeadlessApp::launch(Window::new("Sign in", Size::new(400, 400)), || SignIn::new(()));
    app.type_text(&Query::key("password"), "hunter2")?;
    assert!(app.find(&Query::text("7")).is_ok(), "the component got every character");
    let field = app.find(&Query::key("password"))?;
    assert!(app.realized().is_masked(field.id));
    assert_eq!(field.text.as_deref(), Some("\u{2022}".repeat(7).as_str()));
    assert!(!app.realized().describe().contains("hunter"), "{}", app.realized().describe());
    let printed = format!("{:?}", app.realized());
    assert!(printed.contains("password") && !printed.contains("hunter"), "{printed}");
    Ok(())
}

/// A `box` that each click turns another way: `leaf` is in a container that
/// inherits its direction, `other-leaf` in one that has its own. `beside`
/// takes the window's.
struct Turning(usize);

/// What `box` says of itself, click by click.
const TURNS: [Option<LayoutDirection>; 5] = [
    Some(LayoutDirection::Ltr),
    Some(LayoutDirection::Rtl),
    Some(LayoutDirection::Ltr),
    None,
    Some(LayoutDirection::Rtl),
];

impl Component for Turning {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(0)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let side = |w, h| LayoutStyle::new().width(SizeMode::Fixed(w)).height(SizeMode::Fixed(h));
        let within = |key: &str, size: LayoutStyle, children: Vec<Node>| {
            let plain = ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0);
            Node::column_with_layout(key, children, size.align_self(Alignment::Start), plain)
        };
        let leaf = |key: &str| within(key, side(50, 20), vec![]);
        let label =
            Node::label_with_layout("leaf", "Ab", side(100, 20).align_self(Alignment::Start));
        let inner = within("inner", side(200, 30), vec![label]);
        let own = side(200, 30).direction(LayoutDirection::Ltr);
        let other = within("other", own, vec![leaf("other-leaf")]);
        let mut turned = side(300, 100);
        turned.direction = TURNS[self.0];
        within(
            "root",
            LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fill),
            vec![
                Node::button("turn", "Turn"),
                within("box", turned, vec![leaf("child"), inner, other]),
                within("beside", side(300, 20), vec![leaf("beside-leaf")]),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.0 += 1;
        }
    }
}

/// Where each node lies in its parent, and how it reads, in a window that
/// reads as `base` once `box` was clicked `turn` times.
fn turned(
    turn: usize,
    base: LayoutDirection,
) -> [(&'static str, &'static str, i32, LayoutDirection); 6] {
    let own = TURNS[turn].unwrap_or(base);
    let from = |direction: LayoutDirection, rest| if direction.is_rtl() { rest } else { 0 };
    [
        ("child", "box", from(own, 250), own),
        ("inner", "box", from(own, 100), own),
        ("leaf", "inner", from(own, 100), own),
        ("other", "box", from(own, 100), LayoutDirection::Ltr),
        ("other-leaf", "other", 0, LayoutDirection::Ltr),
        ("beside-leaf", "beside", from(base, 250), base),
    ]
}

#[test]
fn what_inherits_a_direction_turns_with_the_container_or_the_window_that_does() {
    let check = |app: &HeadlessApp, turn, base| {
        for (key, parent, x, direction) in turned(turn, base) {
            let node = app.find(&Query::key(key)).expect("realized");
            let within = app.find(&Query::key(parent)).expect("realized").window_rect.x;
            assert_eq!(node.window_rect.x - within, x, "{key}, turn {turn} in {base:?}");
            assert_eq!(node.direction, direction, "{key}, turn {turn} in {base:?}");
        }
    };
    for (locale, base) in [("en-GB", LayoutDirection::Ltr), ("ar-EG", LayoutDirection::Rtl)] {
        let window = Window::new("Turning", Size::new(400, 300));
        let mut app = HeadlessApp::launch(window, || Turning::new(()));
        app.application_mut().set_locale(Locale::new(locale));
        app.settle();
        check(&app, 0, base);
        for turn in 1..TURNS.len() {
            app.click(&Query::key("turn")).expect("a button");
            check(&app, turn, base);
            // The window itself, there and back.
            for (locale, base) in
                [("he-IL", LayoutDirection::Rtl), ("fr-FR", LayoutDirection::Ltr), (locale, base)]
            {
                app.application_mut().set_locale(Locale::new(locale));
                app.settle();
                check(&app, turn, base);
            }
        }
    }
}
