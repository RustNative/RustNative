//! Real controls carried from one rendering to the next: what a control
//! that is kept, recycled, or restyled still shows of what it was before.

use std::cell::RefCell;
use std::rc::Rc;

use rustnative_core::environment::keys;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Application, ColorScheme, ColumnStyle, Component,
    ComponentStyle, Composition, Control, ControlState, Event, InputInterest, ItemExtent,
    LayoutStyle, Node, NodeId, Size, SizeMode, Theme, VirtualListStyle, Window, WindowId, classes,
};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{COMPLEXREGION, GetUpdateRect, RGN_ERROR};
use windows_sys::Win32::UI::Controls::{EM_CANUNDO, EM_GETPASSWORDCHAR};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ES_PASSWORD, GWL_STYLE, GetWindowLongPtrW, InternalGetWindowText, LB_GETITEMHEIGHT,
    LB_GETTOPINDEX, LB_SETTOPINDEX, WM_CHAR, WM_GETFONT, WS_VISIBLE,
};

use super::harness::NativeHarness;
use super::rendering::shape::{CLIPPED, region_kind};
use super::user_data::BackgroundColorSlot;
use super::util::{client_rect, focus_window, focused_window, is_window, window_text};

/// A component that shows `view` of a stage, and moves on by one at each
/// click of its button.
pub(super) struct Stages {
    props: Props,
    stage: usize,
}

#[derive(Clone)]
pub(super) struct Props {
    view: fn(usize) -> Node,
    pub(super) log: Rc<RefCell<Vec<Event>>>,
}

impl PartialEq for Props {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.log, &other.log)
    }
}

impl Component for Stages {
    type Props = Props;
    type Message = ();

    fn new(props: Props) -> Self {
        Self { props, stage: 0 }
    }

    fn props(&self) -> &Props {
        &self.props
    }

    fn set_props(&mut self, props: Props) {
        self.props = props;
    }

    fn view(&self) -> Node {
        Node::column("root", [Node::button("next", "Next"), (self.props.view)(self.stage)])
    }

    fn update(&mut self, event: Event) {
        if matches!(&event, Event::Click { .. }) {
            self.stage += 1;
        }
        self.props.log.borrow_mut().push(event);
    }
}

pub(super) fn application(view: fn(usize) -> Node) -> (Application, Props) {
    let props = Props { view, log: Rc::default() };
    let window = Window::new("stages", Size::new(320, 320));
    (Application::new(Stages::new(props.clone()), window), props)
}

fn control(harness: &NativeHarness, key: &str) -> HWND {
    harness.expect_control(WindowId::PRIMARY, key)
}

fn next(harness: &mut NativeHarness) {
    harness.click(WindowId::PRIMARY, "next");
    harness.pump();
}

/// Three rows of a list, three further on at each stage.
fn rows(stage: usize, row: fn(String, usize) -> Node) -> Node {
    Node::virtual_list_with_layout(
        "list",
        VirtualListStyle::new(100, ItemExtent::Fixed(20)),
        LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(60)),
        (stage * 3..stage * 3 + 3)
            .map(|index| row(format!("row-{index}"), index).with_item_index(index)),
    )
}

/// Clears the registered mappers when a test ends, also when it fails.
struct Mappers;

impl Drop for Mappers {
    fn drop(&mut self) {
        crate::clear_mappers();
    }
}

// U42: a recycled row was written by the built-in text code, past any
// mapper registered to replace it, until its next update.
#[test]
fn a_recycled_control_is_written_by_its_text_mapper() {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetWindowTextW;
    crate::clear_mappers();
    let _mappers = Mappers;
    let (mut application, _) =
        application(|stage| rows(stage, |key, index| Node::label(key, format!("{index}"))));
    crate::register_mapper(
        application.ui_thread(),
        crate::MapperTarget::Kind(rustnative_core::NodeKind::Label),
        crate::MappedProperty::Text,
        crate::MapperMode::Replace,
        |context| {
            let text = super::util::wide(format!("[{}]", context.node.text.as_deref().unwrap()));
            // SAFETY: the mapper is handed a live control's `HWND`.
            unsafe { SetWindowTextW(context.hwnd as HWND, text.as_ptr()) };
        },
    );
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let before: Vec<HWND> = (0..3).map(|row| control(&harness, &format!("row-{row}"))).collect();
    next(&mut harness);
    for row in 3..6 {
        let label = control(&harness, &format!("row-{row}"));
        assert!(before.contains(&label), "the row's window is recycled");
        assert_eq!(window_text(label), format!("[{row}]"));
    }
}

/// A column with a text in it, `height` high, with round corners or without.
fn card(key: String, height: u32, round: bool) -> Node {
    let layout = LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fixed(height));
    let text = Node::label(format!("{key}-text"), "Card");
    let card = Node::column_with_layout(key, [text], layout, ColumnStyle::default());
    if round { card.with_class(classes!("rounded-lg")) } else { card }
}

// Each time a container was styled and each time its size changed, Windows was
// told to take away a region it never had.
#[test]
fn only_a_container_that_was_round_has_its_region_taken_away() {
    let (mut application, _) = application(|stage| {
        let (height, round) =
            [(40, false), (60, false), (60, true), (60, false), (80, false)][stage];
        card("card".to_owned(), height, round)
    });
    CLIPPED.set(0);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let card = control(&harness, "card");
    let height = || client_rect(card).expect("a live window").bottom;
    let first = height();
    assert_eq!((CLIPPED.get(), region_kind(card)), (0, RGN_ERROR), "made without");

    next(&mut harness);
    assert!(height() > first, "its size changed");
    assert_eq!((CLIPPED.get(), region_kind(card)), (0, RGN_ERROR), "another size");

    next(&mut harness);
    assert_eq!(region_kind(card), COMPLEXREGION, "round corners");

    CLIPPED.set(0);
    next(&mut harness);
    assert_eq!((CLIPPED.get(), region_kind(card)), (1, RGN_ERROR), "its corners are square again");

    CLIPPED.set(0);
    let second = height();
    next(&mut harness);
    assert!(height() > second, "its size changed");
    assert_eq!((CLIPPED.get(), region_kind(card)), (0, RGN_ERROR), "and it has none to lose");
    assert_eq!(control(&harness, "card"), card, "the same window all the time");
}

#[test]
fn a_recycled_container_has_the_corners_its_row_asks_for() {
    let (mut application, _) =
        application(|stage| rows(stage, |key, index| card(key, 20, index / 3 % 2 == 0)));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let before: Vec<HWND> = (0..3).map(|row| control(&harness, &format!("row-{row}"))).collect();
    for (stage, kind) in [(0, COMPLEXREGION), (1, RGN_ERROR), (2, COMPLEXREGION)] {
        if stage > 0 {
            CLIPPED.set(0);
            next(&mut harness);
        }
        for row in stage * 3..stage * 3 + 3 {
            let card = control(&harness, &format!("row-{row}"));
            assert!(before.contains(&card), "the row's window is recycled");
            assert_eq!(region_kind(card), kind, "row {row}");
        }
        if kind == RGN_ERROR {
            assert_eq!(CLIPPED.get(), 3, "each row's region is taken away once");
        }
    }
}

// A container is seen through its content's window. Taking a region away that
// was not there may have been all that had it drawn in its new colour.
#[test]
fn a_container_of_another_colour_is_drawn_in_it() {
    let (mut application, _) = application(|_| {
        Node::column("box", [Node::label("text", "Text")])
            .with_class(classes!("bg-white dark:bg-black"))
    });
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    harness.pump();
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        let object = runtime.renderer.registry.get(NodeId::from_key("box")).expect("the box");
        let content = object.content_hwnd().expect("a container");
        // SAFETY: a live window; no rectangle is asked for.
        let waits = || unsafe { GetUpdateRect(content, std::ptr::null_mut(), 0) != 0 };
        assert!(!waits(), "it is drawn");
        runtime.with_application(|application| {
            application.set_environment(&keys::COLOR_SCHEME, ColorScheme::Dark);
        });
        runtime.render().expect("it renders");
        assert_eq!(BackgroundColorSlot::get(content), 0, "it is black now");
        assert!(waits(), "what is seen of it is to be drawn again");
    });
}

// L6-F27: the font a control was given is freed with the last style that
// uses it; the control must have been given another by then.
#[test]
fn a_control_that_loses_its_font_names_the_systems_own() {
    fn check(key: impl AsRef<str>, stage: usize) -> Node {
        let label = "Check".into();
        let node = Node::control(key, Control::Checkbox { label, checked: false });
        if stage == 0 { node.with_class(classes!("font-mono font-bold")) } else { node }
    }
    let (mut application, _) = application(|stage| {
        Node::column(
            "both",
            [check("kept", stage), rows(stage, |key, index| check(key, index / 3))],
        )
    });
    // The default theme gives every control a font; this one gives none.
    application.set_theme(Theme::default().with_button(ComponentStyle::default()));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let kept = control(&harness, "kept");
    let recycled = control(&harness, "row-0");
    for hwnd in [kept, recycled] {
        assert_ne!(harness.send(hwnd, WM_GETFONT, 0, 0), 0, "styled with a font");
    }
    next(&mut harness);
    assert_eq!(control(&harness, "kept"), kept);
    assert!((3..6).any(|row| control(&harness, &format!("row-{row}")) == recycled));
    for hwnd in [kept, recycled] {
        assert_eq!(harness.send(hwnd, WM_GETFONT, 0, 0), 0, "back to the system's font");
    }
}

fn is_enabled(hwnd: HWND) -> bool {
    // SAFETY: a live control.
    unsafe { IsWindowEnabled(hwnd) != 0 }
}

/// Whether the control itself is shown, whatever it is in.
fn is_shown(hwnd: HWND) -> bool {
    // SAFETY: `hwnd` is a live control; `GWL_STYLE` is always valid.
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
    style & isize::try_from(WS_VISIBLE).unwrap() != 0
}

fn replace(
    ui: &rustnative_core::UiThread,
    property: crate::MappedProperty,
    mapper: impl Fn(&crate::MapperContext<'_>) + 'static,
) {
    let labels = crate::MapperTarget::Kind(rustnative_core::NodeKind::Label);
    crate::register_mapper(ui, labels, property, crate::MapperMode::Replace, mapper);
}

// Review B1: a Replace mapper runs instead of the code that gives a
// recycled control its new row's state, and of the code that takes the last
// row's font off before it is freed.
#[test]
fn a_recycled_control_whose_style_a_mapper_replaces_names_no_freed_font() {
    use windows_sys::Win32::Graphics::Gdi::{GetObjectType, OBJ_FONT};
    crate::clear_mappers();
    let _mappers = Mappers;
    let (mut application, _) = application(|stage| {
        rows(stage, |key, index| {
            Node::label(key, format!("{index}")).with_class(classes!("font-mono font-bold"))
        })
    });
    replace(application.ui_thread(), crate::MappedProperty::Style, |_| ());
    replace(application.ui_thread(), crate::MappedProperty::Text, |_| ());
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let before: Vec<HWND> = (0..3).map(|row| control(&harness, &format!("row-{row}"))).collect();
    // Styled past the mapper, as hovering, a new DPI and a changed system
    // setting do.
    harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        for row in 0..3 {
            let id = NodeId::from_key(&format!("row-{row}"));
            runtime.renderer.set_control_state(id, ControlState::Hovered);
        }
    });
    assert_ne!(harness.send(before[0], WM_GETFONT, 0, 0), 0, "styled with a font");
    next(&mut harness);
    for row in 3..6 {
        let label = control(&harness, &format!("row-{row}"));
        assert!(before.contains(&label), "the row's window is recycled");
        let font = harness.send(label, WM_GETFONT, 0, 0);
        // SAFETY: any value may be asked about.
        let live = font == 0
            || unsafe { GetObjectType(font as *mut _) } == u32::try_from(OBJ_FONT).unwrap();
        assert!(live, "row {row} names a font that is gone");
        assert_eq!(font, 0, "and none of the last row's");
        assert_eq!(window_text(label), "", "nor does it show the last row's text");
    }
}

// Review B1, the other way round: what a mapper did only that mapper can
// undo, so a window goes to no row the same mappers do not run for.
#[test]
fn a_control_goes_to_no_row_with_other_mappers() {
    crate::clear_mappers();
    let _mappers = Mappers;
    let (mut application, _) = application(|stage| {
        rows(stage, |key, index| {
            let last = stage_of(index) == 0;
            Node::label(key, "row").disabled(last).hidden(last)
        })
    });
    let ui = application.ui_thread().clone();
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let first = control(&harness, "row-0");
    assert!(!is_enabled(first) && !is_shown(first));
    // From now on nothing built in enables or shows a row.
    replace(&ui, crate::MappedProperty::Style, |_| ());
    replace(&ui, crate::MappedProperty::Visibility, |_| ());
    next(&mut harness);
    for row in 3..6 {
        let label = control(&harness, &format!("row-{row}"));
        assert!(is_enabled(label) && is_shown(label), "row {row} is as the last one was");
    }

    // And one row customised by its key.
    crate::clear_mappers();
    crate::register_mapper(
        &ui,
        crate::MapperTarget::Key("row-6".to_owned()),
        crate::MappedProperty::Style,
        crate::MapperMode::Extend,
        |_| (),
    );
    next(&mut harness);
    let customised = control(&harness, "row-6");
    next(&mut harness);
    for row in 9..12 {
        assert_ne!(control(&harness, &format!("row-{row}")), customised, "row {row}");
    }
}

/// The stage that shows row `index` of [`rows`].
const fn stage_of(index: usize) -> usize {
    index / 3
}

// Review B5: the next row's field showed the last one's secret, or gave it
// back by Undo.
#[test]
fn a_recycled_field_keeps_nothing_of_the_last_rows_text() {
    crate::clear_mappers();
    let _mappers = Mappers;
    let (mut application, _) = application(|stage| {
        rows(stage, |key, index| Node::text_input(key, "hunter2").masked(stage_of(index) == 0))
    });
    // Nothing writes the fields but their creation.
    crate::register_mapper(
        application.ui_thread(),
        crate::MapperTarget::Kind(rustnative_core::NodeKind::TextInput),
        crate::MappedProperty::Text,
        crate::MapperMode::Replace,
        |_| (),
    );
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let before: Vec<HWND> = (0..3).map(|row| control(&harness, &format!("row-{row}"))).collect();
    for field in &before {
        harness.send(*field, WM_CHAR, usize::from(b'x'), 0);
        assert_ne!(harness.send(*field, EM_CANUNDO, 0, 0), 0, "there is something to undo");
    }
    next(&mut harness);
    for row in 3..6 {
        let field = control(&harness, &format!("row-{row}"));
        assert!(before.contains(&field), "the row's window is recycled");
        assert!(!is_masked(&mut harness, field));
        assert_eq!(window_text(field), "", "row {row}");
        assert_eq!(harness.send(field, EM_CANUNDO, 0, 0), 0, "row {row}");
    }
}

// Re-review R2: the nodes inside a row were taken for no list's, so each
// scroll destroyed and created their controls.
#[test]
fn scrolling_rows_of_several_controls_creates_none() {
    const PARTS: [&str; 5] = ["", "-name", "-open", "-done", "-note"];
    let (mut application, _) = application(|stage| {
        rows(stage, |key, index| {
            let part = |name: &str| format!("{key}{name}");
            let parts = [
                Node::label(part("-name"), format!("name {index}")),
                Node::button(part("-open"), format!("open {index}")),
                Node::checkbox(part("-done"), "Done", index % 2 == 0),
                Node::text_input(part("-note"), format!("note {index}")),
            ];
            Node::row(&key, parts)
        })
    });
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let mut created = std::collections::HashSet::new();
    for stage in 0..5 {
        for row in stage * 3..stage * 3 + 3 {
            let [_, name, open, done, note] = PARTS.map(|part| {
                let hwnd = control(&harness, &format!("row-{row}{part}"));
                created.insert(hwnd);
                hwnd
            });
            assert_eq!(window_text(name), format!("name {row}"));
            assert_eq!(window_text(open), format!("open {row}"));
            assert_eq!(super::rendering::native_controls::is_checked(done), row % 2 == 0);
            assert_eq!(window_text(note), format!("note {row}"));
        }
        next(&mut harness);
    }
    assert_eq!(created.len(), 3 * PARTS.len(), "the windows of the first three rows, and no more");
}

// Re-review R3: the next row had the focus, and got the rest of what was
// being typed into the last one.
#[test]
fn a_control_the_keyboard_is_in_goes_to_no_other_row() {
    let (mut application, _) = application(|stage| {
        rows(stage, |key, index| Node::text_input(key, format!("text {index}")))
    });
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let before: Vec<HWND> = (0..3).map(|row| control(&harness, &format!("row-{row}"))).collect();
    let window = harness.hwnd(WindowId::PRIMARY);
    // The loop looks where the focus is after each message.
    let focused = |harness: &mut NativeHarness| {
        harness.post(window, 0, 0, 0);
        harness.with_runtime(WindowId::PRIMARY, |runtime| runtime.focused)
    };
    focus_window(before[1]);
    assert_eq!(focused(&mut harness), Some(NodeId::from_key("row-1")));
    harness.send(before[1], WM_CHAR, usize::from(b'x'), 0);
    next(&mut harness);
    let after: Vec<HWND> = (3..6).map(|row| control(&harness, &format!("row-{row}"))).collect();
    assert!(!after.contains(&before[1]), "another row has the field that was typed into");
    assert!(!is_window(before[1]), "it went with its row");
    assert!(after.contains(&before[0]) && after.contains(&before[2]), "the others are recycled");
    assert_eq!(focused_window(), window, "the window has the keyboard");
    assert_eq!(focused(&mut harness), None, "and no node");
}

// A container goes with its focused child, or is replaced: the child is let
// go of first, and the window, not the container around, has the keyboard.
#[test]
fn a_container_removed_with_its_focused_child_leaves_the_keyboard_to_the_window() {
    fn boxed() -> Node {
        Node::column("outer", [Node::column("box", [Node::text_input("field", "text")])])
    }
    let gone: [fn(usize) -> Node; 2] = [
        |stage| if stage == 0 { boxed() } else { Node::column("outer", Vec::<Node>::new()) },
        |stage| {
            if stage == 0 { boxed() } else { Node::column("outer", [Node::label("box", "gone")]) }
        },
    ];
    for view in gone {
        let (mut application, _) = application(view);
        // SAFETY: `application` outlives `harness`.
        let mut harness = unsafe { NativeHarness::attach(&mut application) };
        let field = control(&harness, "field");
        focus_window(field);
        assert_eq!(focused_window(), field);
        next(&mut harness);
        assert!(!is_window(field));
        assert_eq!(focused_window(), harness.hwnd(WindowId::PRIMARY));
    }
}

// A node that stays while its container goes, or is replaced, was destroyed
// with it: Windows destroys what is inside.
#[test]
fn a_focused_field_outlives_the_container_it_leaves() {
    fn field() -> Node {
        Node::text_input("field", "text")
    }
    let left: [fn(usize) -> Node; 2] = [
        |stage| if stage == 0 { Node::column("box", [field()]) } else { field() },
        |stage| {
            let (inside, outside) = if stage == 0 {
                (Node::column("box", [field()]), Node::label("after", "after"))
            } else {
                (Node::label("box", "a label now"), field())
            };
            Node::column("outer", [inside, outside])
        },
    ];
    for view in left {
        let (mut application, _) = application(view);
        // SAFETY: `application` outlives `harness`.
        let mut harness = unsafe { NativeHarness::attach(&mut application) };
        let before = control(&harness, "field");
        focus_window(before);
        assert_eq!(focused_window(), before);
        next(&mut harness);
        assert_eq!(control(&harness, "field"), before);
        assert!(is_window(before), "destroyed with the container it left");
        assert_eq!(window_text(before), "text");
        assert_eq!(focused_window(), before, "it keeps the keyboard");
    }
}

/// What is heard when a focused editor moves from one column to the other,
/// `composing` "ni" or nothing: before any later message is handled, and
/// with the next one, when the loop looks where the focus is.
fn heard_of_a_move(view: fn(usize) -> Node, composing: bool) -> (Vec<Event>, Vec<Event>) {
    let (mut application, props) = application(view);
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let window = harness.hwnd(WindowId::PRIMARY);
    let editor = control(&harness, "editor");
    focus_window(editor);
    harness.post(window, 0, 0, 0);
    let id = NodeId::from_key("editor");
    if composing {
        // As `ime::handle` says it: no input method is guaranteed here.
        let composition = Composition::Updated { text: "ni".to_owned(), cursor: 2 };
        let said = Event::Composition { target: Some(id), composition };
        harness.with_runtime_mut(WindowId::PRIMARY, |runtime| runtime.dispatch(said)).unwrap();
    }
    props.log.borrow_mut().clear();
    let at_once = harness.with_runtime_mut(WindowId::PRIMARY, |runtime| {
        runtime.dispatch(Event::Click { target: NodeId::from_key("next") }).unwrap();
        let parent = runtime.renderer.snapshot.get(id).and_then(|node| node.parent);
        assert_eq!(parent, Some(NodeId::from_key("b")), "it moved");
        props.log.take()
    });
    assert_eq!(control(&harness, "editor"), editor, "the same window");
    harness.post(window, 0, 0, 0);
    (at_once, props.log.take())
}

fn editor_beside(stage: usize, second: fn(Node) -> Node) -> Node {
    let editor = Node::column("editor", [])
        .with_accessibility(AccessibilityInfo::new(AccessibilityRole::TextInput).focusable(true));
    let (a, b) = if stage == 0 { (vec![editor], vec![]) } else { (vec![], vec![editor]) };
    Node::column("both", [Node::column("a", a), second(Node::column("b", b))])
}

// Windows takes the keyboard from a window it moves into another, which
// discards what is composed: core kept the session until the next one.
#[test]
fn text_composed_in_an_editor_that_moves_is_committed_there_at_once() {
    let step =
        |composition| Event::Composition { target: Some(NodeId::from_key("editor")), composition };
    let click = Event::Click { target: NodeId::from_key("next") };
    let committed = [
        click.clone(),
        step(Composition::Committed { text: "ni".to_owned() }),
        Event::TextInput { target: Some(NodeId::from_key("editor")), text: "ni".to_owned() },
    ];
    let moved = heard_of_a_move(|stage| editor_beside(stage, |node| node), true);
    assert_eq!(moved, (committed.to_vec(), vec![]), "once, and it keeps the keyboard");
    // A node that takes no text any more has none committed to it.
    let disabled = heard_of_a_move(|stage| editor_beside(stage, |node| node.disabled(true)), true);
    let lost = Event::FocusLost { target: NodeId::from_key("editor") };
    assert_eq!(disabled, (vec![click, step(Composition::Cancelled)], vec![lost]));
}

#[test]
fn an_editor_that_moves_with_nothing_composed_hears_nothing_and_keeps_the_keyboard() {
    let heard = heard_of_a_move(|stage| editor_beside(stage, |node| node), false);
    assert_eq!(heard, (vec![Event::Click { target: NodeId::from_key("next") }], vec![]));
}

// U41b: the component hears from core what an editor that goes was in the
// middle of. What Windows says of the same afterwards is nobody's: neither
// the component's a second time, nor the editor's that gets the keyboard.
#[test]
fn what_a_removed_editor_was_in_the_middle_of_is_told_once_and_to_no_other() {
    use super::input::ime;

    type View = fn(usize) -> Node;
    fn editor(key: &str) -> Node {
        Node::column(key, []).with_accessibility(
            AccessibilityInfo::new(AccessibilityRole::TextInput).focusable(true),
        )
    }
    let gone: [(&str, View); 3] = [
        ("removed", |stage| {
            let first = (stage == 0).then(|| editor("editor"));
            Node::column("both", first.into_iter().chain([editor("other")]))
        }),
        ("removed with its container", |stage| {
            let first = (stage == 0).then(|| Node::column("box", [editor("editor")]));
            Node::column("both", first.into_iter().chain([editor("other")]))
        }),
        ("a label now", |stage| {
            let first = if stage == 0 { editor("editor") } else { Node::label("editor", "gone") };
            Node::column("both", [first, editor("other")])
        }),
    ];
    let (id, other) = (NodeId::from_key("editor"), NodeId::from_key("other"));
    let click = Event::Click { target: NodeId::from_key("next") };
    let said = |composition| Event::Composition { target: Some(id), composition };
    for (case, view) in gone {
        for composing in [true, false] {
            let (mut application, props) = application(view);
            // SAFETY: `application` outlives `harness`.
            let mut harness = unsafe { NativeHarness::attach(&mut application) };
            let window = harness.hwnd(WindowId::PRIMARY);
            let removed = control(&harness, "editor");
            focus_window(removed);
            harness.post(window, 0, 0, 0);
            if composing {
                harness.send(removed, ime::WM_IME_STARTCOMPOSITION, 0, 0);
                // As `ime::handle` says it: no input method is guaranteed here.
                let step = said(Composition::Updated { text: "ni".to_owned(), cursor: 2 });
                harness
                    .with_runtime_mut(WindowId::PRIMARY, |runtime| runtime.dispatch(step))
                    .unwrap();
            }
            props.log.borrow_mut().clear();
            harness
                .with_runtime_mut(WindowId::PRIMARY, |runtime| runtime.dispatch(click.clone()))
                .unwrap();
            // The loop looks where the keyboard is; the end of the word may
            // come late, to whatever window has it by then.
            harness.post(window, 0, 0, 0);
            harness.send(focused_window(), ime::WM_IME_ENDCOMPOSITION, 0, 0);
            harness.post(window, 0, 0, 0);
            let mut expected = vec![click.clone()];
            if composing && case == "a label now" {
                // Still a node, so its word ends as at any loss of the focus.
                expected.push(said(Composition::Committed { text: "ni".to_owned() }));
                expected.push(Event::TextInput { target: Some(id), text: "ni".to_owned() });
            } else if composing {
                expected.push(said(Composition::Cancelled));
            }
            expected.push(Event::FocusLost { target: id });
            assert_eq!(props.log.take(), expected, "{case}, composing: {composing}");

            focus_window(control(&harness, "other"));
            harness.post(window, 0, 0, 0);
            harness.send(focused_window(), ime::WM_IME_ENDCOMPOSITION, 0, 0);
            harness.post(window, 0, 0, 0);
            let heard = props.log.take();
            assert_eq!(heard, [Event::FocusGained { target: other }], "{case}: {composing}");
        }
    }
}

// U44: what had the keyboard kept it out of sight or disabled, or nobody had
// it, and shortcuts and Tab went nowhere.
#[test]
fn the_window_has_the_keyboard_when_a_node_can_no_longer_use_it() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_TAB;
    fn field() -> Node {
        Node::text_input("field", "text")
    }
    fn beside(first: Vec<Node>, second: Vec<Node>, change: fn(Node) -> Node) -> Node {
        Node::column("both", [Node::column("a", first), change(Node::column("b", second))])
    }
    type View = fn(usize) -> Node;
    let cases: [(&str, View); 6] = [
        ("moved into a hidden container", |stage| match stage {
            0 => beside(vec![field()], vec![], |node| node.hidden(true)),
            _ => beside(vec![], vec![field()], |node| node.hidden(true)),
        }),
        ("moved into a disabled container", |stage| match stage {
            0 => beside(vec![field()], vec![], |node| node.disabled(true)),
            _ => beside(vec![], vec![field()], |node| node.disabled(true)),
        }),
        ("hidden", |stage| Node::column("box", [field().hidden(stage > 0)])),
        ("disabled", |stage| Node::column("box", [field().disabled(stage > 0)])),
        ("in what is hidden", |stage| Node::column("box", [field()]).hidden(stage > 0)),
        ("in what is disabled", |stage| Node::column("box", [field()]).disabled(stage > 0)),
    ];
    for (case, view) in cases {
        let (mut application, props) = application(view);
        // SAFETY: `application` outlives `harness`.
        let mut harness = unsafe { NativeHarness::attach(&mut application) };
        let window = harness.hwnd(WindowId::PRIMARY);
        let field = control(&harness, "field");
        focus_window(field);
        // The loop looks where the focus is after each message.
        harness.post(window, 0, 0, 0);
        props.log.borrow_mut().clear();
        next(&mut harness);
        harness.post(window, 0, 0, 0);
        assert_eq!(control(&harness, "field"), field, "{case}");
        assert_eq!(focused_window(), window, "{case}");
        let focus: Vec<Event> = props
            .log
            .borrow()
            .iter()
            .filter(|event| matches!(event, Event::FocusLost { .. } | Event::FocusGained { .. }))
            .cloned()
            .collect();
        assert_eq!(focus, [Event::FocusLost { target: NodeId::from_key("field") }], "{case}");
        // Tab still arrives, and passes the field by.
        for _ in 0..2 {
            harness.press_key(WindowId::PRIMARY, VK_TAB.into());
            assert_eq!(focused_window(), control(&harness, "next"), "{case}");
        }
    }
}

// The same where the keyboard is in the control's companion.
#[test]
fn a_disabled_spinners_arrows_give_the_keyboard_to_the_window() {
    let (mut application, _) = application(|stage| {
        Node::control("count", Control::Spinner { value: 3, min: 0, max: 10 }).disabled(stage > 0)
    });
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let arrows = arrows_of(&harness, "count");
    focus_window(arrows);
    assert_eq!(focused_window(), arrows);
    next(&mut harness);
    assert_eq!(focused_window(), harness.hwnd(WindowId::PRIMARY));
}

// Re-review R2: rows whose lists hold the same items kept the last one's
// scroll position.
#[test]
fn a_recycled_list_is_at_its_top() {
    let (mut application, _) = application(|stage| {
        rows(stage, |key, _| {
            let items = (0..100).map(|item| format!("item {item}")).collect();
            Node::control(key, Control::ListBox { items, selected: None })
        })
    });
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let before: Vec<HWND> = (0..3).map(|row| control(&harness, &format!("row-{row}"))).collect();
    for list in &before {
        harness.send(*list, LB_SETTOPINDEX, 50, 0);
        assert_eq!(harness.send(*list, LB_GETTOPINDEX, 0, 0), 50);
    }
    next(&mut harness);
    for row in 3..6 {
        let list = control(&harness, &format!("row-{row}"));
        assert!(before.contains(&list), "the row's window is recycled");
        assert_eq!(harness.send(list, LB_GETTOPINDEX, 0, 0), 0, "row {row}");
    }
}

// A list is filled before it has a height, and Windows then scrolled past
// what is chosen in it: it opened without the entry it was given.
#[test]
fn a_list_opens_with_its_chosen_entry_in_sight() {
    for chosen in [None, Some(0), Some(1), Some(60), Some(99)] {
        let view: fn(usize) -> Node = match chosen {
            None => |_| list_of_a_hundred(None),
            Some(0) => |_| list_of_a_hundred(Some(0)),
            Some(1) => |_| list_of_a_hundred(Some(1)),
            Some(60) => |_| list_of_a_hundred(Some(60)),
            Some(_) => |_| list_of_a_hundred(Some(99)),
        };
        let (mut application, _) = application(view);
        // SAFETY: `application` outlives `harness`.
        let mut harness = unsafe { NativeHarness::attach(&mut application) };
        let list = control(&harness, "entries");
        assert_eq!(super::rendering::native_controls::selection(list, true), chosen);
        let top = harness.send(list, LB_GETTOPINDEX, 0, 0);
        let height = super::util::client_rect(list).expect("a live window").bottom;
        let fit =
            isize::try_from(height).expect("a height") / harness.send(list, LB_GETITEMHEIGHT, 0, 0);
        assert!((2..90).contains(&fit), "{fit} entries fit");
        let chosen = isize::try_from(chosen.unwrap_or(0)).expect("an entry");
        assert!((top..top + fit).contains(&chosen), "{chosen} of {top} and the {fit} from it on");
        assert!(chosen > 1 || top == 0, "{chosen} is seen from the top: {top}");
    }
}

fn list_of_a_hundred(selected: Option<usize>) -> Node {
    let items = (0..100).map(|item| format!("item {item}")).collect();
    Node::control("entries", Control::ListBox { items, selected })
}

// Re-review R3, where the keyboard is in the control's companion.
#[test]
fn a_spinner_whose_arrows_have_the_keyboard_goes_to_no_other_row() {
    let (mut application, _) = application(|stage| {
        rows(stage, |key, _| Node::control(key, Control::Spinner { value: 3, min: 0, max: 10 }))
    });
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let field = control(&harness, "row-1");
    let arrows = arrows_of(&harness, "row-1");
    focus_window(arrows);
    assert_eq!(focused_window(), arrows);
    next(&mut harness);
    assert!((3..6).all(|row| control(&harness, &format!("row-{row}")) != field));
    assert!(!is_window(field) && !is_window(arrows));
    assert_eq!(focused_window(), harness.hwnd(WindowId::PRIMARY));
}

/// The arrows of the spinner `key`.
pub(super) fn arrows_of(harness: &NativeHarness, key: &str) -> HWND {
    let arrows = harness.with_runtime(WindowId::PRIMARY, |runtime| {
        match runtime.renderer.registry.get(NodeId::from_key(key)) {
            Some(super::registry::NativeObject::Control { companion, .. }) => *companion,
            _ => None,
        }
    });
    arrows.expect("a spinner has arrows")
}

// Review B8: a disabled spinner's arrows still changed it, and a hidden
// one's stayed on the screen.
#[test]
fn a_spinners_arrows_are_disabled_and_hidden_with_its_field() {
    let (mut application, _) = application(|stage| {
        Node::control("count", Control::Spinner { value: 3, min: 0, max: 10 })
            .disabled(stage == 1)
            .hidden(stage == 2)
    });
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    for stage in 0..4 {
        let arrows = arrows_of(&harness, "count");
        // As rendered, and once more after the field is moved alone.
        for _ in 0..2 {
            assert_eq!(is_enabled(arrows), stage != 1, "stage {stage}");
            assert_eq!(is_shown(arrows), stage != 2, "stage {stage}");
            super::rendering::native_controls::realign(control(&harness, "count"), arrows);
        }
        next(&mut harness);
    }
}

// U42: the pool knew a native control only as one, and gave a slider the
// window of a check box.
#[test]
fn a_recycled_native_control_is_of_the_class_its_row_asks_for() {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW;
    let (mut application, _) = application(|stage| {
        rows(stage, |key, index| {
            let label = "Check".into();
            let control = match (index / 3, index % 3) {
                (0, _) | (_, 0) => Control::Checkbox { label, checked: false },
                _ => Control::Slider { value: 3, min: 0, max: 10 },
            };
            Node::control(key, control)
        })
    });
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    next(&mut harness);
    let classes: Vec<String> = (3..6)
        .map(|row| {
            let mut name = [0_u16; 64];
            let hwnd = control(&harness, &format!("row-{row}"));
            // SAFETY: a live control and a buffer of the length given.
            let length = unsafe { GetClassNameW(hwnd, name.as_mut_ptr(), 64) };
            String::from_utf16_lossy(&name[..usize::try_from(length).unwrap()]).to_lowercase()
        })
        .collect();
    assert_eq!(classes, ["button", "msctls_trackbar32", "msctls_trackbar32"]);
}

fn is_masked(harness: &mut NativeHarness, hwnd: HWND) -> bool {
    // SAFETY: `hwnd` is a live control; `GWL_STYLE` is always valid.
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
    let secret = style & isize::try_from(ES_PASSWORD).unwrap() != 0;
    assert_eq!(secret, harness.send(hwnd, EM_GETPASSWORDCHAR, 0, 0) != 0);
    secret
}

// L6-F28: `ES_PASSWORD` is what makes Windows draw dots, refuse Copy, and
// refuse the text to other processes.
#[test]
fn a_masked_field_is_a_password_field_for_as_long_as_it_is_masked() {
    let (mut application, props) = application(|stage| {
        Node::column(
            "both",
            [
                // Masked, shown, masked again.
                Node::text_input("secret", "hunter2").masked(stage != 1),
                // Rows trade masked and plain between them.
                rows(stage, |key, index| {
                    Node::text_input(key, format!("text {index}")).masked(index / 3 != 1)
                }),
            ],
        )
    });
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let secret = control(&harness, "secret");
    for stage in 0..3 {
        assert_eq!(is_masked(&mut harness, secret), stage != 1, "stage {stage}");
        assert_eq!(window_text(secret), "hunter2", "the field keeps the value itself");
        for index in stage * 3..stage * 3 + 3 {
            let row = control(&harness, &format!("row-{index}"));
            assert_eq!(is_masked(&mut harness, row), index / 3 != 1, "row {index}");
            assert_eq!(window_text(row), format!("text {index}"));
        }
        next(&mut harness);
    }
    assert_eq!(control(&harness, "secret"), secret, "revealing it keeps the control");

    // The component gets what is typed, not dots.
    harness.send(secret, WM_CHAR, usize::from(b'x'), 0);
    harness.pump();
    let typed = props.log.borrow().iter().any(|event| {
        matches!(event, Event::TextChanged { target, value }
            if *target == NodeId::from_key("secret") && value.contains("hunter2") && value.contains('x'))
    });
    assert!(typed, "{:?}", props.log.borrow());
}

/// The caption the system keeps of a window, which `GetWindowText` answers
/// any process without asking the window.
fn kept_caption(hwnd: HWND) -> String {
    let mut text = [0_u16; 64];
    // SAFETY: a live control and a buffer of the length given.
    let length = unsafe { InternalGetWindowText(hwnd, text.as_mut_ptr(), 64) };
    String::from_utf16_lossy(&text[..usize::try_from(length).unwrap()])
}

// L6-F28: the text a field was created with stayed its window's caption, for
// every process to read, masked or not.
#[test]
fn no_field_leaves_its_text_in_its_windows_caption() {
    let (mut application, _) = application(|stage| {
        let secret = |key: &str| Node::text_input(key, "hunter2");
        Node::column(
            "all",
            [
                secret("masked").masked(true),
                secret("masked later").masked(stage > 0),
                secret("shown between").masked(stage != 1),
                // Each kind is a window of its own.
                match stage {
                    0 => Node::label("remade", "a label"),
                    2 => Node::control(
                        "remade",
                        Control::MultilineText { value: "hunter2".to_owned() },
                    ),
                    _ => secret("remade").masked(true),
                },
                rows(stage, |key, _| Node::text_input(key, "hunter2").masked(true)),
            ],
        )
    });
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    for stage in 0..4 {
        let rows = (stage * 3..stage * 3 + 3).map(|row| format!("row-{row}"));
        let fields = ["masked", "masked later", "shown between", "remade"].map(ToOwned::to_owned);
        for key in fields.into_iter().chain(rows) {
            let field = control(&harness, &key);
            if (stage, key.as_str()) == (0, "remade") {
                assert_eq!(kept_caption(field), "a label", "a caption can be read");
                continue;
            }
            assert_eq!(window_text(field), "hunter2", "{key} at stage {stage} has its text");
            assert_eq!(kept_caption(field), "", "{key} at stage {stage}");
        }
        next(&mut harness);
    }
}

// L6-F28: what a screen reader, or any other client, may learn of it.
#[test]
#[ignore = "a UI Automation client's call sends real input to the desktop it is on: run it on a desktop of its own; CI runs it with --ignored"]
fn a_masked_field_tells_assistive_technology_it_is_one_and_nothing_else() {
    use windows::Win32::UI::Accessibility::{
        IUIAutomationValuePattern, UIA_ValuePatternId, UIA_ValueValuePropertyId,
    };
    let (mut application, props) = application(|stage| {
        Node::text_input("secret", if stage == 0 { "hunter2" } else { "correct horse" })
            .masked(true)
    });
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let hwnd = control(&harness, "secret") as usize;
    for stage in 0..2 {
        let (password, name, value, property, set) =
            super::uia_integration::with_client(&mut harness, move |automation| {
                let field = super::uia_integration::element(automation, hwnd);
                // SAFETY: (whole block) reads and one pattern call on a live
                // element.
                unsafe {
                    let pattern = field
                        .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                        .expect("a field offers Value");
                    (
                        field.CurrentIsPassword().unwrap().as_bool(),
                        field.CurrentName().unwrap().to_string(),
                        pattern.CurrentValue().map(|value| value.to_string()).unwrap_or_default(),
                        field
                            .GetCurrentPropertyValue(UIA_ValueValuePropertyId)
                            .map(|value| value.to_string())
                            .unwrap_or_default(),
                        pattern.SetValue(&windows::core::BSTR::from("typed for me")).is_ok(),
                    )
                }
            });
        assert!(password, "it says what it is");
        for told in [name, value, property] {
            assert!(!told.contains("hunter2") && !told.contains("horse"), "stage {stage}: {told}");
        }
        assert!(set, "a password manager can still fill it");
        next(&mut harness);
    }
    assert!(props.log.borrow().iter().any(|event| {
        matches!(event, Event::TextChanged { value, .. } if value == "typed for me")
    }));
}

// L6-F25: the first in the tree was chosen, whether or not a person could
// see or use it.
#[test]
fn a_hidden_or_disabled_node_takes_no_gamepad_input() {
    let (mut application, _) = application(|stage| {
        let pad = |key: &str| Node::column(key, []).with_input(InputInterest::new().gamepad());
        Node::column(
            "pads",
            [
                pad("first").hidden(stage == 1),
                Node::column("group", [pad("second")]).disabled(true),
                pad("third"),
            ],
        )
    });
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let mut chosen = Vec::new();
    for _ in 0..2 {
        chosen.push(harness.with_runtime(WindowId::PRIMARY, |runtime| {
            super::input::gamepad::first_interested(runtime)
        }));
        next(&mut harness);
    }
    assert_eq!(chosen, [Some(NodeId::from_key("first")), Some(NodeId::from_key("third"))]);
}

// L6-F29, L6-F75: these classes take `&` as the mark of a shortcut and draw
// "Save & Close" without it. Doubled, it is drawn.
#[test]
fn a_button_shows_its_ampersands_and_is_called_by_its_own_name() {
    let (mut application, _) = application(|stage| {
        let label = if stage == 0 { "Save & Close" } else { "Tom & Jerry" };
        Node::column(
            "both",
            [
                Node::button("button", label),
                Node::checkbox("check", label, false),
                Node::label("label", label),
            ],
        )
    });
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    for (escaped, label) in [("Save && Close", "Save & Close"), ("Tom && Jerry", "Tom & Jerry")] {
        assert_eq!(window_text(control(&harness, "button")), escaped);
        assert_eq!(window_text(control(&harness, "check")), escaped);
        assert_eq!(window_text(control(&harness, "label")), label, "this one has a style for it");
        for key in ["button", "check"] {
            let hwnd = control(&harness, key) as usize;
            let name = super::uia_integration::with_client(&mut harness, move |automation| {
                // SAFETY: a read of a live element.
                unsafe { super::uia_integration::element(automation, hwnd).CurrentName() }
                    .map(|name| name.to_string())
                    .unwrap_or_default()
            });
            assert_eq!(name, label, "{key}");
        }
        next(&mut harness);
    }
}

// L6-F43 (7): "busy" was an English word in the name.
#[test]
fn a_busy_control_says_so_as_a_state_not_in_its_name() {
    use rustnative_core::{AccessibilityInfo, AccessibilityRole};
    let (mut application, _) = application(|stage| {
        Node::button("save", "Save").with_accessibility(
            AccessibilityInfo::new(AccessibilityRole::Button).focusable(true).busy(stage == 1),
        )
    });
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let hwnd = control(&harness, "save") as usize;
    for (stage, state) in ["", "busy=true", ""].into_iter().enumerate() {
        let (name, told) = super::uia_integration::with_client(&mut harness, move |automation| {
            let button = super::uia_integration::element(automation, hwnd);
            // SAFETY: plain property reads on a live element.
            unsafe {
                (
                    button.CurrentName().unwrap().to_string(),
                    button.CurrentAriaProperties().unwrap().to_string(),
                )
            }
        });
        assert_eq!((name.as_str(), told.as_str()), ("Save", state), "stage {stage}");
        next(&mut harness);
    }
}

/// Shows the size class of its window, and of the pane beside a fixed one.
struct Adaptive;

impl Component for Adaptive {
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
        Node::column("root", [])
    }

    fn render(&mut self, context: &mut rustnative_core::ComponentContext<'_, ()>) -> Node {
        let window = context.env(&rustnative_core::environment::keys::SIZE_CLASS).width;
        let pane = context.container_classes("pane").map(|classes| classes.width);
        let width = |mode| LayoutStyle::new().width(mode).height(SizeMode::Fixed(40));
        Node::column(
            "root",
            [
                Node::label("said", format!("{window:?} {pane:?}")),
                Node::row(
                    "panes",
                    [
                        Node::column_with_layout(
                            "side",
                            [],
                            width(SizeMode::Fixed(200)),
                            rustnative_core::ColumnStyle::new(),
                        ),
                        Node::column_with_layout(
                            "pane",
                            [],
                            width(SizeMode::Fill),
                            rustnative_core::ColumnStyle::new(),
                        ),
                    ],
                ),
            ],
        )
    }

    fn update(&mut self, _: Event) {}
}

// Checklist row 13 (OWED, Task 1.10 round 3).
#[test]
fn a_resize_across_a_breakpoint_reaches_the_window_and_the_container_each_by_its_own_size() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos,
    };
    let mut application = Application::new(Adaptive, Window::new("adaptive", Size::new(360, 240)));
    // SAFETY: `application` outlives `harness`.
    let mut harness = unsafe { NativeHarness::attach(&mut application) };
    let said = control(&harness, "said");
    assert_eq!(window_text(said), "Compact Some(Compact)");
    let window = harness.hwnd(WindowId::PRIMARY);
    let dpi = harness.with_runtime(WindowId::PRIMARY, |runtime| runtime.renderer.scale_dpi());
    // The frame takes 16 of the width at 96 DPI, and the side 200, the
    // paddings and gaps 108: of 700 the pane has 376, compact in a medium
    // window; of 900 it would have 576, still compact (medium is from 600);
    // of 1000 it has 676, medium in an expanded one.
    for (width, expected) in [
        (700, "Medium Some(Compact)"),
        (1000, "Expanded Some(Medium)"),
        (360, "Compact Some(Compact)"),
    ] {
        let (width, height) = (super::dpi::to_device(width, dpi), super::dpi::to_device(240, dpi));
        // SAFETY: a live top-level window of this thread.
        let sized = unsafe {
            SetWindowPos(
                window,
                std::ptr::null_mut(),
                0,
                0,
                width,
                height,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
        assert_ne!(sized, 0);
        harness.pump();
        assert_eq!(window_text(said), expected, "{width} device pixels wide");
    }
}
