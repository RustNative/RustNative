//! The GTK backend against real widgets on a real display server.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use rustnative_conformance::refusal::a_refused_start_leaves_it_unstarted;
use rustnative_conformance::walk::{Step, Walk, steps, turns};
use rustnative_core::{
    Alignment, Application, Axis, ColumnStyle, Component, ComponentContext, EdgeInsets, Event,
    LayoutDirection, LayoutStyle, MenuBar, MenuItem, Node, NodeId, Overflow, Platform as _, Size,
    SizeMode, Window, WindowId,
};

use super::layout_widget::{self, from_right};
use super::testing::{Harness, on_gtk, pump_until};

/// A counter: a label, a button, and a field.
struct Counter {
    count: u32,
    text: String,
}

impl Component for Counter {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { count: 0, text: String::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column(
            "root",
            [
                Node::label("count", format!("Count: {}", self.count)),
                Node::button("increment", "Increment"),
                Node::text_input("field", self.text.clone()),
                Node::label("echo", format!("Typed: {}", self.text)),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } if target == NodeId::from_key("increment") => self.count += 1,
            Event::TextChanged { target, value } if target == NodeId::from_key("field") => {
                self.text = value;
            }
            _ => {}
        }
    }
}

#[test]
fn each_node_kind_is_realized_as_the_mapped_widget() {
    on_gtk(|| {
        let mut application =
            Application::new(Counter::new(()), Window::new("Counter", Size::new(320, 240)));
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        assert_eq!(harness.expect("root").type_().name(), "RnLayout");
        assert_eq!(harness.expect("count").type_().name(), "GtkLabel");
        assert_eq!(harness.expect("increment").type_().name(), "GtkButton");
        assert_eq!(harness.expect("field").type_().name(), "GtkEntry");
        let label = harness.expect_as::<gtk::Label>("count");
        assert_eq!(label.text(), "Count: 0");
        assert_eq!(
            harness.gtk_window(WindowId::PRIMARY).and_then(|w| w.title()).as_deref(),
            Some("Counter")
        );
    });
}

#[test]
fn a_click_reaches_the_component_and_is_realized() {
    on_gtk(|| {
        let mut application =
            Application::new(Counter::new(()), Window::new("Counter", Size::new(320, 240)));
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application) };
        harness.click("increment");
        harness.click("increment");
        assert_eq!(harness.expect_as::<gtk::Label>("count").text(), "Count: 2");
    });
}

#[test]
fn typing_reports_each_change_and_the_render_does_not_echo() {
    on_gtk(|| {
        let mut application =
            Application::new(Counter::new(()), Window::new("Counter", Size::new(320, 240)));
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application) };
        let entry = harness.expect_as::<gtk::Entry>("field");
        entry.set_text("hi");
        harness.pump();
        assert_eq!(harness.expect_as::<gtk::Label>("echo").text(), "Typed: hi");
        // The render set the entry's text to what it already was, which
        // must not have moved the caret or reported a change.
        assert_eq!(entry.text(), "hi");
    });
}

#[test]
fn widgets_are_placed_where_the_layout_engine_put_them() {
    on_gtk(|| {
        let mut application =
            Application::new(Counter::new(()), Window::new("Counter", Size::new(320, 240)));
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application) };
        let placed = harness.with_registry(|registry| {
            registry.windows[&WindowId::PRIMARY].renderer.placed_rects().clone()
        });
        for key in ["count", "increment", "field"] {
            let widget = harness.expect(key);
            let rect = placed[&NodeId::from_key(key)];
            let parent = widget.parent().expect("placed in a container");
            // The border box in the container's coordinates: what the
            // container allocated (a widget's own `width()` is its content
            // box, inside the theme's padding).
            let bounds = || widget.compute_bounds(&parent).expect("same tree");
            #[allow(clippy::cast_precision_loss, reason = "small pixel coordinates")]
            let expected = (rect.x as f32, rect.y as f32, rect.width as f32, rect.height as f32);
            let actual = || {
                let bounds = bounds();
                (bounds.x(), bounds.y(), bounds.width(), bounds.height())
            };
            pump_until(&format!("{key} allocated at {rect:?}"), Duration::from_secs(2), || {
                actual() == expected
            });
        }
    });
}

/// Opens a second window, modal to the first.
struct Opener {
    dialogs: Rc<RefCell<u32>>,
}

impl Component for Opener {
    type Props = Rc<RefCell<u32>>;
    type Message = ();
    fn new(dialogs: Self::Props) -> Self {
        Self { dialogs }
    }
    fn props(&self) -> &Self::Props {
        &self.dialogs
    }
    fn set_props(&mut self, dialogs: Self::Props) {
        self.dialogs = dialogs;
    }
    fn view(&self) -> Node {
        Node::button("open", "Open")
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let _ = context;
        self.view()
    }
}

#[test]
fn a_second_window_opens_and_closes_through_the_application() {
    on_gtk(|| {
        let mut application = Application::new(
            Opener::new(Rc::new(RefCell::new(0))),
            Window::new("Main", Size::new(200, 120)),
        );
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application) };
        let second = harness.with_registry(|registry| {
            registry.with_application(|application| {
                application.open_window(
                    Counter::new(()),
                    Window::new("Second", Size::new(200, 150)),
                    None,
                )
            })
        });
        harness.with_registry(super::registry::WindowRegistry::sync).expect("sync");
        harness.settle();
        assert_eq!(harness.live_windows().len(), 2);
        assert_eq!(harness.gtk_window(second).and_then(|w| w.title()).as_deref(), Some("Second"));
        harness.with_registry(|registry| {
            registry.with_application(|application| application.close_window(second))
        });
        harness.with_registry(super::registry::WindowRegistry::sync).expect("sync");
        harness.pump();
        assert_eq!(harness.live_windows(), vec![WindowId::PRIMARY]);
    });
}

// L6-F42: a window that closed is released, not kept for the life of the
// run.
#[test]
fn a_closed_window_leaves_nothing_in_the_backend() {
    on_gtk(|| {
        let mut application = opener();
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let mut roots = Vec::new();
        for _ in 0..3 {
            let id = harness.with_registry(|registry| {
                let id = registry.with_application(|application| {
                    application.open_window(
                        Counter::new(()),
                        Window::new("Second", Size::new(200, 150)),
                        Some(WindowId::PRIMARY),
                    )
                });
                registry.sync().expect("opened");
                roots.push(registry.windows[&id].root.downgrade());
                id
            });
            harness.settle();
            let main = harness.gtk_window(WindowId::PRIMARY).expect("open");
            assert!(!main.is_sensitive(), "a modal window is open over it");
            super::backend::post(super::backend::Work::CloseRequested(id));
            harness.pump();
            assert!(main.is_sensitive(), "the parent answers again");
        }
        assert_eq!(harness.live_windows(), [WindowId::PRIMARY]);
        pump_until("the closed windows' widgets to go", Duration::from_secs(10), || {
            roots.iter().all(|root| root.upgrade().is_none())
        });
    });
}

/// Three fields, of which a link says what became of the second, and a menu
/// whose command opens a dialog.
struct Form {
    second: String,
    heard: Rc<RefCell<Vec<Event>>>,
    windows: Option<rustnative_core::WindowRequests>,
}

impl Component for Form {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { second: String::new(), heard: Rc::default(), windows: None }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let is = |what: &str| self.second == what;
        let second = if is("larger") {
            Node::multiline_text("second", "some words")
        } else if is("date") {
            let date = rustnative_core::CalendarDate::new(2026, 5, 20).expect("a date");
            Node::date_picker("second", date)
        } else {
            Node::text_input("second", "some words")
        };
        let second = second.disabled(is("disabled")).hidden(is("hidden"));
        let third = if is("gone before lines") {
            Node::multiline_text("third", "")
        } else {
            Node::text_input("third", "")
        };
        let fields = [
            Some(Node::text_input("first", "")),
            (!self.second.starts_with("gone")).then_some(second),
            Some(third),
        ];
        Node::column("form", fields.into_iter().flatten())
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.windows = Some(context.windows());
        self.view()
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::DeepLink { url } => self.second = url,
            Event::MenuAction { .. } => {
                let windows = self.windows.as_ref().expect("it was rendered");
                let dialog = Window::new("Dialog", Size::new(200, 150));
                windows.open(Self::new(()), dialog, Some(WindowId::PRIMARY));
            }
            Event::FocusGained { .. } | Event::FocusLost { .. } => {
                self.heard.borrow_mut().push(event);
            }
            _ => {}
        }
    }
}

/// Catches: the keyboard elsewhere after a dialog than where it was before, so
/// that a person starts again at the first control; in a control that can no
/// longer be typed in, or beside the text in it, where no letter arrives; a
/// field whose text is all selected by it.
// U51k review 6.
#[test]
fn the_keyboard_is_back_where_it_was_after_a_dialog() {
    use super::backend::{Work, post};

    const MENU: bool = true;
    // Whether the menu bar has the keyboard as the dialogs open, how many do,
    // what becomes of the field meanwhile, and where a Tab goes if it cannot
    // have the keyboard back.
    let cases: [(bool, usize, &[&str], Option<&str>); 10] = [
        (!MENU, 1, &[""], None),
        (MENU, 1, &[""], None),
        (!MENU, 2, &[""], None),
        (!MENU, 1, &["larger"], None),
        (MENU, 1, &["larger"], None),
        (!MENU, 1, &["gone", ""], None),
        (!MENU, 1, &["gone"], Some("third")),
        (!MENU, 1, &["gone before lines"], Some("third")),
        (!MENU, 1, &["hidden"], Some("third")),
        (!MENU, 1, &["disabled"], Some("first")),
    ];
    on_gtk(move || {
        for (from_menu, dialogs, links, tab) in cases {
            let case = format!("{links:?}, {dialogs}, from the menu: {from_menu}");
            let form = Form::new(());
            let heard = Rc::clone(&form.heard);
            let file = MenuItem::submenu("file", "File", [MenuItem::action("delete", "Delete")]);
            let window = Window::new("Main", Size::new(320, 240)).with_menu(MenuBar::new([file]));
            let mut application = Application::new(form, window);
            // SAFETY: `application` outlives `harness`, declared after it.
            let harness = unsafe { Harness::attach(&mut application) };
            let main = harness.gtk_window(WindowId::PRIMARY).expect("open");
            // The field whose own text has the keyboard: a letter typed while
            // the widget around it has it arrives nowhere.
            let focused = || {
                let focus = gtk::prelude::GtkWindowExt::focus(&main)?;
                assert!(focus.is::<gtk::Text>() || focus.is::<gtk::TextView>(), "{focus:?}");
                ["first", "second", "third"].into_iter().find(|key| {
                    let field = harness.widget(WindowId::PRIMARY, key);
                    field.is_some_and(|field| focus.is_ancestor(&field))
                })
            };
            let field = harness.expect("second");
            assert!(field.grab_focus());
            let text = field.clone().dynamic_cast::<gtk::Editable>().expect("a field");
            text.select_region(2, 4);
            harness.pump();
            assert_eq!(focused(), Some("second"), "{case}: before");
            heard.borrow_mut().clear();

            let (action, bar) = harness.with_registry(|registry| {
                let menu = registry.window_menu(WindowId::PRIMARY).expect("realized");
                let action = menu.action_of(NodeId::from_key("delete")).expect("declared");
                (action, menu.widget().clone())
            });
            if from_menu {
                // As GTK has it until the command of an open menu has run.
                let item = bar.first_child().expect("the File menu");
                gtk::prelude::GtkWindowExt::set_focus(&main, Some(&item));
                harness.pump();
                assert_eq!(gtk::prelude::GtkWindowExt::focus(&main), Some(item), "{case}");
            }
            for _ in 0..dialogs {
                action.activate(None);
                harness.pump();
            }
            harness.settle();
            for link in links {
                let url = (*link).to_owned();
                post(Work::Event(WindowId::PRIMARY, Event::DeepLink { url }));
                harness.pump();
            }
            let open = harness.live_windows().split_off(1);
            assert_eq!(open.len(), dialogs, "{case}");
            for dialog in open {
                assert!(!main.is_sensitive(), "{case}: a dialog is open over it");
                post(Work::CloseRequested(dialog));
                harness.pump();
            }
            harness.settle();
            assert!(main.is_sensitive(), "{case}: the parent answers again");

            let target = NodeId::from_key("second");
            let lost = Event::FocusLost { target };
            if let Some(tab) = tab {
                assert_eq!(focused(), None, "{case}: nothing else is given the keyboard");
                assert_eq!(*heard.borrow(), [lost], "{case}");
                harness.with_registry(|registry| registry.tab(WindowId::PRIMARY, false));
                assert_eq!(focused(), Some(tab), "{case}: Tab");
            } else {
                assert_eq!(focused(), Some("second"), "{case}: after");
                assert_eq!(*heard.borrow(), [lost, Event::FocusGained { target }], "{case}");
            }
            if *links == [""] {
                assert_eq!(text.selection_bounds(), Some((2, 4)), "{case}: the selection");
            }
        }
    });
}

/// Catches: the keyboard, after a dialog that a chosen date opens, in the
/// calendar GTK has closed behind it, where no key does anything.
// U51k review 6.
#[test]
fn the_keyboard_is_on_a_date_once_its_calendar_is_closed_behind_a_dialog() {
    on_gtk(|| {
        let mut form = Form::new(());
        form.second = "date".to_owned();
        let edit = MenuItem::submenu("file", "File", [MenuItem::action("delete", "Delete")]);
        let window = Window::new("Main", Size::new(320, 240)).with_menu(MenuBar::new([edit]));
        let mut application = Application::new(form, window);
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let main = harness.gtk_window(WindowId::PRIMARY).expect("open");
        // GTK shows a popover that closes by itself to somebody with a
        // keyboard or a pointer, and a headless Weston has neither.
        if gtk::prelude::WidgetExt::display(&main).default_seat().is_none() {
            crate::skip::skip("no calendar opens on a display without input devices");
            return;
        }
        let date = harness.expect_as::<gtk::MenuButton>("second");
        let popover = date.popover().expect("a popover");
        let calendar = popover.child().expect("a calendar");
        popover.popup();
        pump_until("the calendar to open", Duration::from_secs(10), || calendar.is_mapped());
        assert!(calendar.grab_focus());
        harness.pump();
        let focused = || gtk::prelude::GtkWindowExt::focus(&main).expect("somewhere");
        let in_calendar =
            |widget: &gtk::Widget| *widget == calendar || widget.is_ancestor(&calendar);
        assert!(in_calendar(&focused()), "before: {:?}", focused());

        let action = harness.with_registry(|registry| {
            let menu = registry.window_menu(WindowId::PRIMARY).expect("realized");
            menu.action_of(NodeId::from_key("delete")).expect("declared")
        });
        action.activate(None);
        harness.pump();
        harness.settle();
        pump_until("GTK to close it", Duration::from_secs(10), || !calendar.is_mapped());
        let dialog = harness.live_windows()[1];
        super::backend::post(super::backend::Work::CloseRequested(dialog));
        harness.pump();
        harness.settle();
        let after = focused();
        assert!(
            after.is_ancestor(&date) || after == *date.upcast_ref::<gtk::Widget>(),
            "{after:?}"
        );
        assert!(after.is_mapped() && !in_calendar(&after), "{after:?}");
    });
}

/// Keeps its window open while its work is unsaved, and quits when told the
/// work may go.
struct Editor {
    windows: Option<rustnative_core::WindowRequests>,
    unsaved: bool,
}

impl Component for Editor {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { windows: None, unsaved: true }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::button("discard", "Discard")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.windows = Some(context.windows());
        self.view()
    }
    fn update(&mut self, event: Event) {
        let Some(windows) = &self.windows else { return };
        match event {
            Event::WindowCloseRequested { window } if self.unsaved => windows.keep_open(window),
            Event::Click { .. } => {
                self.unsaved = false;
                windows.quit();
            }
            _ => {}
        }
    }
}

// L6-F38: closing asks, and a component's `quit` (no inspector attached)
// closes as the person would.
#[test]
fn a_component_keeps_its_window_open_and_then_quits() {
    on_gtk(|| {
        let mut application =
            Application::new(Editor::new(()), Window::new("Editor", Size::new(200, 120)));
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        harness.gtk_window(WindowId::PRIMARY).expect("open").close();
        harness.pump();
        assert!(!harness.finished(), "unsaved work keeps the window");
        assert!(harness.gtk_window(WindowId::PRIMARY).is_some_and(|window| window.is_visible()));

        harness.click("discard");
        pump_until("the application to quit", Duration::from_secs(10), || harness.finished());
        assert_eq!(harness.live_windows(), [] as [WindowId; 0]);
        assert!(harness.take_error().is_none());
    });
}

/// Keeps its window open and quits, each time it is asked to close. Counts
/// the questions since the test last set the count back.
struct Undecided {
    windows: Option<rustnative_core::WindowRequests>,
    asked: Rc<RefCell<u32>>,
}

impl Component for Undecided {
    type Props = Rc<RefCell<u32>>;
    type Message = ();
    fn new(asked: Self::Props) -> Self {
        Self { windows: None, asked }
    }
    fn props(&self) -> &Self::Props {
        &self.asked
    }
    fn set_props(&mut self, asked: Self::Props) {
        self.asked = asked;
    }
    fn view(&self) -> Node {
        Node::button("quit", "Quit")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.windows = Some(context.windows());
        self.view()
    }
    fn update(&mut self, event: Event) {
        let Some(windows) = &self.windows else { return };
        match event {
            Event::WindowCloseRequested { window } => {
                let mut asked = self.asked.borrow_mut();
                *asked += 1;
                // Bounded, so that a loop that never ends fails the test.
                assert!(*asked < 1_000, "asked again without the main loop turning");
                windows.keep_open(window);
                windows.quit();
            }
            Event::Click { .. } => windows.quit(),
            _ => {}
        }
    }
}

// U43 review B2: the queue was asked for more while it drained, for ever.
#[test]
fn a_component_that_quits_whenever_it_is_closed_does_not_hold_the_loop() {
    on_gtk(|| {
        let asked = Rc::new(RefCell::new(0));
        let mut application = Application::new(
            Undecided::new(Rc::clone(&asked)),
            Window::new("Undecided", Size::new(200, 120)),
        );
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let click = || {
            super::backend::post(super::backend::Work::Event(
                WindowId::PRIMARY,
                Event::Click { target: NodeId::from_key("quit") },
            ));
        };
        // Twice before the loop turns: the person is asked once.
        click();
        click();
        assert_eq!(*asked.borrow(), 0, "not from within the event");
        pump_until("the question", Duration::from_secs(5), || *asked.borrow() > 0);
        assert_eq!(*asked.borrow(), 1);
        // One question a turn of the loop, and it paints between them.
        let window = harness.gtk_window(WindowId::PRIMARY).expect("kept open");
        // Counted from each turn on: how many turns fit in a frame is the
        // machine's (over 1 000 in five frames on a fast one).
        let turn = Rc::clone(&asked);
        let turns = glib::timeout_add_local(
            Duration::from_millis(1),
            super::callbacks::callback!(
                "test turns",
                None,
                || glib::ControlFlow::Break,
                move || {
                    turn.replace(0);
                    glib::ControlFlow::Continue
                }
            ),
        );
        super::testing::wait_frames(&window, 5);
        turns.remove();
        assert_eq!(harness.take_error().map(|error| error.to_string()), None);
        assert!(!harness.finished());
    });
}

/// Moves a field between containers, one of which goes as it leaves, or
/// changes the kind of what holds the keyboard.
struct Mover {
    step: usize,
}

impl Component for Mover {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { step: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let field = Node::text_input("field", "some text");
        let button = Node::button("next", "Next");
        let children = match self.step {
            0 => vec![Node::column("first", [Node::label("title", "Title"), field]), button],
            // Out of a container that is removed in the same render.
            1 => vec![Node::column("second", [field]), button],
            // Out of one that stays, into a new one deeper down.
            2 => vec![
                Node::column("second", [Node::column("third", [field])]),
                Node::label("more", "More"),
                button,
            ],
            _ => vec![button],
        };
        Node::column("root", children)
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.step += 1;
        }
    }
}

// U43 fix round 1 (found by U42): a node that stays keeps its widget, the
// keyboard and the caret, wherever the render moves it.
#[test]
fn a_field_that_moves_out_of_a_removed_container_keeps_the_keyboard() {
    on_gtk(|| {
        let mut application =
            Application::new(Mover::new(()), Window::new("Mover", Size::new(300, 200)));
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let field = harness.expect_as::<gtk::Entry>("field");
        field.grab_focus();
        field.select_region(2, 4);
        harness.pump();
        let window = harness.gtk_window(WindowId::PRIMARY).expect("open");
        let focus = || gtk::prelude::GtkWindowExt::focus(&window);
        let focused = focus();
        assert!(focused.as_ref().is_some_and(|widget| widget.is_ancestor(&field)));
        for step in 1..=2 {
            harness.click("next");
            super::testing::wait_frames(&window, 3);
            assert_eq!(harness.expect_as::<gtk::Entry>("field"), field, "step {step}");
            assert_eq!(focus(), focused, "step {step}");
            assert_eq!(field.selection_bounds(), Some((2, 4)), "step {step}");
        }
        // Removed, it gives the keyboard up.
        harness.click("next");
        super::testing::wait_frames(&window, 3);
        assert_ne!(focus(), focused);
    });
}

/// A node that is hidden in the window, and in a box that is hidden and
/// disabled at first one that is hidden and one that is disabled.
struct Nested {
    shut: bool,
}

impl Component for Nested {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { shut: true }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let inside = [
            Node::label("gone", "Gone").hidden(true),
            Node::button("off", "Off").disabled(true),
            Node::button("on", "On"),
        ];
        Node::column(
            "root",
            [
                Node::button("open", "Open"),
                Node::label("away", "Away").hidden(true),
                Node::column("box", inside).hidden(self.shut).disabled(self.shut),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.shut = false;
        }
    }
}

// What a widget is by itself was read as what it is with its parents, so a
// node first realized inside something hidden or disabled was neither once
// that was shown: a window before it opens is such a thing.
#[test]
fn a_node_first_seen_in_something_hidden_and_disabled_stays_so_itself() {
    on_gtk(|| {
        let mut application =
            Application::new(Nested::new(()), Window::new("Nested", Size::new(200, 200)));
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        assert!(!harness.expect("away").is_visible());
        harness.click("open");
        assert!(harness.expect("on").is_visible() && harness.expect("on").is_sensitive());
        assert!(!harness.expect("gone").is_visible());
        assert!(!harness.expect("off").is_sensitive());
    });
}

type Log = Rc<RefCell<Vec<String>>>;

/// Spawns a task on its first render whose output is its message.
struct TaskRunner {
    props: (Log, bool),
    spawned: bool,
}

impl Component for TaskRunner {
    type Props = (Log, bool);
    type Message = String;
    fn new(props: Self::Props) -> Self {
        Self { props, spawned: false }
    }
    fn props(&self) -> &Self::Props {
        &self.props
    }
    fn set_props(&mut self, props: Self::Props) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::label("status", format!("{} messages", self.props.0.borrow().len()))
    }
    fn update(&mut self, _event: Event) {}
    fn message(&mut self, message: String) {
        self.props.0.borrow_mut().push(message);
    }
    fn render(&mut self, context: &mut ComponentContext<'_, String>) -> Node {
        if !self.spawned {
            self.spawned = true;
            if self.props.1 {
                // `Rc` is `!Send`: this future can only run on the GTK thread.
                let marker = Rc::new("local-task-completed".to_owned());
                context.spawn_local(async move { (*marker).clone() });
            } else {
                // Lands after this render, so the wake is what delivers it.
                let delay = context.sleep(Duration::from_millis(20));
                context.spawn(async move {
                    delay.await;
                    "task-completed".to_owned()
                });
            }
        }
        self.view()
    }
}

#[test]
fn a_task_finishing_on_another_thread_wakes_the_loop() {
    on_gtk(|| {
        for (local, expected) in [(false, "task-completed"), (true, "local-task-completed")] {
            let log: Log = Rc::default();
            let mut application = Application::new(
                TaskRunner::new((log.clone(), local)),
                Window::new("Tasks", Size::new(200, 100)),
            );
            // SAFETY: `application` outlives `harness`.
            let harness = unsafe { Harness::attach(&mut application) };
            pump_until("the task's message", Duration::from_secs(5), || !log.borrow().is_empty());
            assert_eq!(*log.borrow(), vec![expected.to_owned()]);
            harness.pump();
            assert_eq!(harness.expect_as::<gtk::Label>("status").text(), "1 messages");
        }
    });
}

/// Panics from `update`, to drive the panic boundary.
struct Exploder;

impl Component for Exploder {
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
        Node::button("boom", "Boom")
    }
    fn update(&mut self, event: Event) {
        if let Event::Click { .. } = event {
            panic!("component panicked on purpose");
        }
    }
}

#[test]
fn a_panicking_component_is_caught_and_ends_the_run_with_its_message() {
    on_gtk(|| {
        let mut application =
            Application::new(Exploder::new(()), Window::new("Panic", Size::new(200, 100)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        harness.click("boom");
        std::panic::set_hook(previous);
        assert!(harness.finished(), "the default policy ends the run");
        let error = harness.take_error().expect("the panic is the run's failure").to_string();
        assert!(error.contains("component panicked on purpose"), "{error}");
    });
}

#[test]
fn labels_measure_their_text_and_wrap_within_a_width() {
    on_gtk(|| {
        use rustnative_core::{IntrinsicMeasurer, NodeKind};
        let prototypes = super::measure::Prototypes::default();
        let styles = RefCell::new(super::rendering::styling::StyleSheet::install());
        let measurer = super::measure::GtkMeasurer::new(&prototypes, &styles);
        let short = measurer.measure(NodeKind::Label, Some("Hi"), None);
        let long = measurer.measure(NodeKind::Label, Some("Hello there, a longer sentence"), None);
        assert!(long.width > short.width, "{short:?} vs {long:?}");
        assert!(short.height > 0);
        let wrapped =
            measurer.measure(NodeKind::Label, Some("Hello there, a longer sentence"), Some(60));
        assert!(wrapped.width <= 60, "{wrapped:?}");
        assert!(wrapped.height > long.height, "wrapping adds lines: {wrapped:?} vs {long:?}");
        let button = measurer.measure(NodeKind::Button, Some("Hi"), None);
        assert!(
            button.width > short.width && button.height > short.height,
            "a button's chrome: {button:?}"
        );
        styles.borrow().uninstall();
    });
}

/// Sixty rows in a scroll container.
struct Scroller;

impl Component for Scroller {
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
        let rows = (0..60).map(|index| {
            Node::label_with_layout(
                format!("row-{index}"),
                format!("Row {index}"),
                LayoutStyle::new().height(SizeMode::Fixed(24)),
            )
        });
        Node::column_with_layout(
            "list",
            rows,
            LayoutStyle::new().height(SizeMode::Fill),
            ColumnStyle::new().overflow(Overflow::Scroll),
        )
    }
    fn update(&mut self, _event: Event) {}
}

#[test]
fn a_scroll_container_is_a_scrolled_window_over_its_whole_content() {
    on_gtk(|| {
        let mut application =
            Application::new(Scroller::new(()), Window::new("Scroll", Size::new(200, 200)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let scrolled = harness.expect_as::<gtk::ScrolledWindow>("list");
        let adjustment = scrolled.vadjustment();
        pump_until("the content size to reach GTK", Duration::from_secs(2), || {
            adjustment.upper() >= 60.0 * 24.0
        });
        assert!(
            adjustment.page_size() < adjustment.upper(),
            "the list is taller than its viewport"
        );
        adjustment.set_value(300.0);
        harness.pump();
        assert!((adjustment.value() - 300.0).abs() < f64::EPSILON, "GTK scrolls its own viewport");
    });
}

/// The rows of [`Scroller`] below a button, which scroll, or do not, by
/// turns: each click takes them to the next of [`Self::TURNS`].
struct Stops(usize);

impl Stops {
    const TURNS: [Overflow; 5] =
        [Overflow::Scroll, Overflow::Visible, Overflow::Scroll, Overflow::Clip, Overflow::Scroll];
}

impl Component for Stops {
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
        let high = |height| LayoutStyle::new().height(SizeMode::Fixed(height));
        let rows = (0..60)
            .map(|n| Node::label_with_layout(format!("row-{n}"), format!("Row {n}"), high(24)));
        let style =
            ColumnStyle::new().padding(EdgeInsets::all(0)).gap(0).overflow(Self::TURNS[self.0]);
        let list = Node::column_with_layout("list", rows, high(100), style);
        Node::column("root", [Node::button("next", "Next"), list])
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.0 += 1;
        }
    }
}

/// Found in U51c, on hosts that keep the offset themselves: a container that
/// no longer scrolls is at its start, and there when it scrolls again.
#[test]
fn a_container_that_no_longer_scrolls_is_at_its_start() {
    on_gtk(|| {
        let mut application =
            Application::new(Stops::new(()), Window::new("Stops", Size::new(200, 300)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let first_is_at = |y: f32, turn: usize| {
            super::testing::wait_frames(&harness.expect("root"), 2);
            harness.pump();
            let bounds = harness.expect("row-0").compute_bounds(&harness.expect("list"));
            let at = bounds.expect("placed").y();
            assert!((at - y).abs() < 0.5, "the first row is at {at}, not {y}, turn {turn}");
        };
        for (turn, overflow) in Stops::TURNS.into_iter().enumerate() {
            if turn > 0 {
                harness.click("next");
            }
            first_is_at(0.0, turn);
            let scrolled = harness.expect("list").downcast::<gtk::ScrolledWindow>();
            assert_eq!(scrolled.is_ok(), overflow == Overflow::Scroll, "turn {turn}");
            if let Ok(scrolled) = scrolled {
                scrolled.vadjustment().set_value(300.0);
                first_is_at(-300.0, turn);
            }
        }
    });
}

#[test]
fn a_canvas_node_is_an_rn_canvas_drawing_its_list() {
    struct Sketch;
    impl Component for Sketch {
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
            use rustnative_core::{Color, DrawList, LayoutStyle, Paint, RectF, SizeMode};
            let list = DrawList::new()
                .fill_rect(RectF::new(0.0, 0.0, 30.0, 30.0), Paint::color(Color::rgb(255, 0, 0)));
            Node::column(
                "root",
                [Node::canvas(
                    "sketch",
                    list,
                    LayoutStyle::new().width(SizeMode::Fixed(60)).height(SizeMode::Fixed(60)),
                )],
            )
        }
        fn update(&mut self, _: Event) {}
    }
    on_gtk(|| {
        let mut application =
            Application::new(Sketch::new(()), Window::new("Canvas", Size::new(200, 120)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let canvas = harness.expect("sketch");
        assert_eq!(canvas.type_().name(), "RnCanvas");
        pump_until("the canvas allocation", Duration::from_secs(2), || canvas.width() > 0);
        // What GTK paints for the widget: the list's red square.
        let paintable = gtk::WidgetPaintable::new(Some(&canvas));
        let snapshot = gtk::Snapshot::new();
        paintable.snapshot(&snapshot, 60.0, 60.0);
        let node = snapshot.to_node().expect("the canvas draws");
        let renderer = canvas.native().and_then(|native| native.renderer()).expect("a renderer");
        let texture = renderer.render_texture(&node, None);
        let mut downloader = gtk::gdk::TextureDownloader::new(&texture);
        downloader.set_format(gtk::gdk::MemoryFormat::R8g8b8a8);
        let (bytes, stride) = downloader.download_bytes();
        let pixel = |x: usize, y: usize| &bytes[y * stride + x * 4..y * stride + x * 4 + 4];
        assert_eq!(pixel(10, 10), [255, 0, 0, 255], "inside the drawn square");
    });
}

#[test]
fn foreign_widgets_and_media_are_adopted_and_laid_out() {
    struct Host;
    impl Component for Host {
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
            use rustnative_core::{HostContent, LayoutStyle};
            Node::column(
                "root",
                [
                    Node::foreign("picker", "test.spinner", LayoutStyle::new()),
                    Node::foreign(
                        "clip",
                        HostContent::Media { source: "/nonexistent.mp4".into() }.kind(),
                        LayoutStyle::new(),
                    ),
                ],
            )
        }
        fn update(&mut self, _: Event) {}
    }
    on_gtk(|| {
        let made: Rc<RefCell<Option<gtk::Widget>>> = Rc::default();
        let kept = Rc::clone(&made);
        crate::register_foreign("test.spinner", Size::new(40, 30), move || {
            let widget: gtk::Widget = gtk::Spinner::new().upcast();
            *kept.borrow_mut() = Some(widget.clone());
            Some(crate::ForeignWidget { widget, ownership: crate::Ownership::Borrowed })
        });
        let mut application =
            Application::new(Host::new(()), Window::new("Foreign", Size::new(600, 500)));
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        let picker = harness.expect("picker");
        assert_eq!(Some(&picker), made.borrow().as_ref(), "the factory's own widget");
        // A column stretches its children across; the preferred height
        // stands.
        pump_until("the picker at its preferred height", Duration::from_secs(2), || {
            picker.height() == 30
        });
        assert_eq!(harness.expect("clip").type_().name(), "GtkVideo", "media is GTK's own player");
    });
}

/// A mapper extends every button and replaces one label's text, and the
/// inspector lists both (`C24`).
#[test]
fn mappers_extend_and_replace_what_the_backend_applies() {
    use crate::{MappedProperty, MapperMode, MapperTarget, register_mapper};
    use rustnative_core::NodeKind;
    on_gtk(|| {
        let mut application =
            Application::new(Counter::new(()), Window::new("Mappers", Size::new(320, 240)));
        register_mapper(
            application.ui_thread(),
            MapperTarget::Kind(NodeKind::Button),
            MappedProperty::Text,
            MapperMode::Extend,
            |context| {
                context.widget.set_tooltip_text(Some("added by a mapper"));
            },
        );
        register_mapper(
            application.ui_thread(),
            MapperTarget::Key("count".into()),
            MappedProperty::Text,
            MapperMode::Replace,
            |context| {
                if let Some(label) = context.widget.downcast_ref::<gtk::Label>() {
                    label.set_text("drawn my way");
                }
            },
        );
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        assert_eq!(
            harness.expect("increment").tooltip_text().as_deref(),
            Some("added by a mapper")
        );
        harness.click("increment");
        assert_eq!(
            harness.expect_as::<gtk::Label>("count").text(),
            "drawn my way",
            "replaced, also on update"
        );
        let listed = harness.with_registry(|registry| {
            use rustnative_core::inspect::InspectBackend as _;
            super::inspect::GtkInspect { runtime: &registry.windows[&WindowId::PRIMARY] }
                .mappers()
                .len()
        });
        assert_eq!(listed, 2);
        crate::clear_mappers();
    });
}

/// Two fields, and what was reported of them.
struct Fields {
    log: Rc<RefCell<Vec<(String, String)>>>,
    count: u32,
}

impl Component for Fields {
    type Props = Rc<RefCell<Vec<(String, String)>>>;
    type Message = ();
    fn new(log: Self::Props) -> Self {
        Self { log, count: 0 }
    }
    fn props(&self) -> &Self::Props {
        &self.log
    }
    fn set_props(&mut self, log: Self::Props) {
        self.log = log;
    }
    fn view(&self) -> Node {
        let notes = rustnative_core::Control::MultilineText { value: format!("n{}", self.count) };
        Node::column(
            "root",
            [
                Node::text_input("name", format!("v{}", self.count)),
                Node::control("notes", notes),
                Node::button("next", "Next"),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { .. } => self.count += 1,
            Event::TextChanged { target, value } => {
                self.log.borrow_mut().push((target.local_key().unwrap_or_default(), value));
            }
            _ => {}
        }
    }
}

/// The text of a multi-line field is reported once it has settled, which was
/// after the click that saves it, when that came first.
#[test]
fn what_is_typed_in_a_notes_field_is_heard_before_the_click_after_it() {
    struct Notes {
        text: String,
        saved: Rc<RefCell<Vec<String>>>,
    }
    impl Component for Notes {
        type Props = Rc<RefCell<Vec<String>>>;
        type Message = ();
        fn new(saved: Self::Props) -> Self {
            Self { text: String::new(), saved }
        }
        fn props(&self) -> &Self::Props {
            &self.saved
        }
        fn set_props(&mut self, saved: Self::Props) {
            self.saved = saved;
        }
        fn view(&self) -> Node {
            let notes = rustnative_core::Control::MultilineText { value: self.text.clone() };
            Node::column("root", [Node::control("notes", notes), Node::button("save", "Save")])
        }
        fn update(&mut self, event: Event) {
            match event {
                Event::TextChanged { value, .. } => {
                    self.text = value;
                    self.saved.borrow_mut().push("a change".to_owned());
                }
                Event::Click { .. } => self.saved.borrow_mut().push(self.text.clone()),
                _ => {}
            }
        }
    }
    on_gtk(|| {
        let saved = Rc::default();
        let mut application = Application::new(
            Notes::new(Rc::clone(&saved)),
            Window::new("Notes", Size::new(320, 240)),
        );
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let view = harness
            .expect_as::<gtk::ScrolledWindow>("notes")
            .child()
            .and_downcast::<gtk::TextView>()
            .expect("a text view");
        let save = harness.expect_as::<gtk::Button>("save");
        // Both in one turn of the main loop, as when the person is quicker
        // than a busy application.
        view.buffer().insert_at_cursor("draft");
        save.emit_clicked();
        view.buffer().set_text("final");
        save.emit_clicked();
        harness.pump();
        assert_eq!(*saved.borrow(), ["a change", "draft", "a change", "final"]);
    });
}

/// L6-F21 on GTK: what a text mapper writes was reported as the person's, as
/// the field was made and at each update.
#[test]
fn what_a_mapper_writes_is_not_reported_as_the_persons() {
    use crate::{MappedProperty, MapperMode, MapperTarget, register_mapper};
    on_gtk(|| {
        let log = Rc::default();
        let mut application = Application::new(
            Fields::new(Rc::clone(&log)),
            Window::new("Fields", Size::new(320, 240)),
        );
        for (key, mode) in [("name", MapperMode::Extend), ("notes", MapperMode::Replace)] {
            register_mapper(
                application.ui_thread(),
                MapperTarget::Key(key.into()),
                MappedProperty::Text,
                mode,
                |context| {
                    let value = context.node.text.clone().unwrap_or_default();
                    if let Some(entry) = context.widget.downcast_ref::<gtk::Entry>() {
                        entry.set_text(&format!("<{value}>"));
                    }
                    let scrolled = context.widget.downcast_ref::<gtk::ScrolledWindow>();
                    if let Some(view) = scrolled
                        .and_then(gtk::ScrolledWindow::child)
                        .and_downcast::<gtk::TextView>()
                    {
                        view.buffer().set_text("by the mapper");
                    }
                },
            );
        }
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        harness.pump();
        assert!(log.borrow().is_empty(), "as the fields were made: {log:?}");
        harness.click("next");
        harness.pump();
        crate::clear_mappers();
        assert!(log.borrow().is_empty(), "at an update: {log:?}");
        let entry = harness.expect_as::<gtk::Entry>("name");
        assert_eq!(entry.text(), "<v1>", "written all the same");
        // The person's own is still heard.
        entry.insert_text("!", &mut 4);
        harness.pump();
        assert_eq!(*log.borrow(), [("name".to_owned(), "<v1>!".to_owned())]);
    });
}

/// Two fixed-width labels in a row.
struct TwoInARow;

impl Component for TwoInARow {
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
        use rustnative_core::{LayoutStyle, SizeMode};
        let fixed = LayoutStyle::new().width(SizeMode::Fixed(80));
        Node::row(
            "row",
            [
                Node::label_with_layout("first", "First", fixed),
                Node::label_with_layout("second", "Second", fixed),
            ],
        )
    }
    fn update(&mut self, _event: Event) {}
}

/// A right-to-left locale mirrors the row once — the engine places, GTK
/// draws each widget's inside right-to-left — and switching back at run
/// time restores it on the same widgets.
///
/// Catches: mirroring applied twice (the engine's rectangles flipped *and*
/// GTK mirroring the container), or not at all.
#[test]
fn a_right_to_left_locale_mirrors_the_window() {
    on_gtk(|| {
        let mut application = Application::new(TwoInARow, Window::new("rtl", Size::new(320, 120)));
        // SAFETY: `application` outlives `harness`, declared after it.
        let harness = unsafe { Harness::attach(&mut application) };
        let set_locale = |tag: &'static str| {
            harness.with_registry(|registry| {
                registry.with_application(|application| {
                    application.set_locale(rustnative_core::Locale::new(tag));
                });
                registry.render(WindowId::PRIMARY).expect("re-render after the locale change");
            });
            harness.pump();
            // GTK allocates at its next frame.
            super::testing::pump_for(Duration::from_millis(50));
        };
        // The desktop's locale is in the environment; the application's
        // own choice overrides it.
        set_locale("ar-EG");
        let window = harness.gtk_window(WindowId::PRIMARY).expect("a window");
        let left = |key: &str| harness.expect(key).compute_bounds(&window).expect("placed").x();
        let first = harness.expect("first");
        assert_eq!(first.direction(), gtk::TextDirection::Rtl, "GTK draws it right-to-left");
        assert!(left("first") > left("second"), "in right-to-left the first item is on the right");

        set_locale("en-GB");
        assert_eq!(harness.expect("first"), first, "the same widget");
        assert_eq!(first.direction(), gtk::TextDirection::Ltr);
        assert!(left("first") < left("second"), "left-to-right again");
    });
}

// ---------------------------------------------------------------------
// L3-F6, L6-F12: one guarded entry, one crash record (Task 6.1 step 3).
// Crash capture is process-wide, so each case runs in a child copy of
// this test binary.
// ---------------------------------------------------------------------

const CRASH_DIRECTORY: &str = "RUSTNATIVE_GTK_CRASH_DIRECTORY";

/// Under `policy`, with crash capture on: a component panics twice from a
/// click, and a virtual function's body panics once.
fn panic_in_callbacks_under(policy: rustnative_core::PanicPolicy) {
    let Some(directory) = std::env::var_os(CRASH_DIRECTORY) else { return };
    rustnative_core::crash::install_in(directory.into(), "1.0.0")
        .expect("the parent names a private directory");
    on_gtk(move || {
        let mut application =
            Application::new(Exploder::new(()), Window::new("Panic", Size::new(200, 100)));
        application.set_panic_policy(policy);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        harness.click("boom");
        if !harness.finished() {
            harness.click("boom");
            let answered = super::backend::guarded(
                "a virtual function",
                None,
                || 7,
                || -> i32 { panic!("a virtual function panicked on purpose") },
            );
            assert_eq!(answered, 7, "the host gets the fallback");
            assert!(!harness.finished(), "the policy kept the run going");
        }
    });
}

#[test]
fn child_contains_gtk_callback_panics() {
    panic_in_callbacks_under(rustnative_core::PanicPolicy::ReportAndContinue);
}

#[test]
fn child_ends_on_a_gtk_callback_panic() {
    panic_in_callbacks_under(rustnative_core::PanicPolicy::Terminate);
}

/// Panics at every event it is told.
struct Failing;

impl Component for Failing {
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
        Node::label("failing", "Failing")
    }
    fn update(&mut self, event: Event) {
        if let Event::DeepLink { .. } | Event::Lifecycle(_) = event {
            panic!("it panics at {event:?}");
        }
    }
}

#[test]
fn child_panics_and_panics_again_as_its_run_ends() {
    let Some(directory) = std::env::var_os(CRASH_DIRECTORY) else { return };
    rustnative_core::crash::install_in(directory.into(), "1.0.0")
        .expect("the parent names a private directory");
    on_gtk(|| {
        let mut application =
            Application::new(Failing::new(()), Window::new("Panic", Size::new(200, 100)));
        let options =
            crate::toolkit::RunOptions { launch_url: Some("panic://now".to_owned()), app_id: None };
        let ready = super::app::prepare(&application, &options).expect("a display").expect("alone");
        let session = crate::desktop::Session::detect();
        let ended = super::app::run_application(&mut application, ready, &options, &session);
        assert!(matches!(ended, Err(crate::Error::ComponentPanicked { .. })), "{ended:?}");
    });
}

/// Set in the child below, which has no display.
const NO_DISPLAY: &str = "RUSTNATIVE_TEST_NO_DISPLAY";

/// Only does something as the child of the test below.
#[test]
fn child_starts_gtk_twice_without_a_display() {
    if std::env::var_os(NO_DISPLAY).is_none() {
        return;
    }
    for attempt in ["the first", "a later one"] {
        let started = super::app::init();
        assert!(matches!(started, Err(crate::Error::NoDisplay { .. })), "{attempt}: {started:?}");
    }
    // A run gives the application back, for a terminal, say.
    let refused = a_refused_start_leaves_it_unstarted(|application| {
        crate::LinuxPlatform::new().run(application)
    });
    assert!(matches!(refused, crate::Error::NoDisplay { .. }), "{refused:?}");
}

// GTK answers the second attempt as if there were a display, and the first
// widget then ended the process with a segmentation fault.
#[test]
fn starting_again_without_a_display_is_refused_again() {
    let output = std::process::Command::new(std::env::current_exe().expect("the test binary"))
        .args(["gtk::integration::child_starts_gtk_twice_without_a_display", "--exact"])
        .env(NO_DISPLAY, "1")
        .env("GDK_BACKEND", "x11")
        .env_remove("DISPLAY")
        .output()
        .expect("the child runs");
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && said.contains("1 passed"), "{said}");
}

#[test]
fn an_application_is_named_by_its_window_and_without_a_title_by_its_id() {
    for (title, name) in [("Notes", "Notes"), (" ", "com.example.notes")] {
        let application =
            Application::new(Exploder::new(()), Window::new(title, Size::new(200, 100)));
        assert_eq!(super::app::known_as(&application, "com.example.notes"), name);
    }
}

/// The application id whose instance hangs, in the child below.
const HUNG_INSTANCE: &str = "RUSTNATIVE_TEST_HUNG_INSTANCE";

/// Only does something as the child of the test below: a launch of an
/// application whose running instance does not answer.
#[test]
fn child_launches_beside_an_instance_that_hangs() {
    fn texts(widget: &gtk::Widget, into: &mut Vec<String>) {
        if let Some(label) = widget.downcast_ref::<gtk::Label>() {
            into.push(label.text().to_string());
        }
        let mut child = widget.first_child();
        while let Some(one) = child {
            texts(&one, into);
            child = one.next_sibling();
        }
    }
    let Ok(app_id) = std::env::var(HUNG_INSTANCE) else { return };
    on_gtk(move || {
        // The person: reads what is on the screen, and closes it.
        let read = Rc::new(RefCell::new(Vec::new()));
        let reading = Rc::clone(&read);
        let person = gtk::glib::timeout_add_local(
            Duration::from_millis(50),
            super::callbacks::callback!(
                @unbound "test person",
                None,
                || gtk::glib::ControlFlow::Break,
                move || {
                    for window in gtk::Window::list_toplevels() {
                        if let Some(window) = window.downcast_ref::<gtk::Window>() && window.is_mapped() {
                                texts(window.upcast_ref(), &mut reading.borrow_mut());
                                window.close();
                            }
                    }
                    gtk::glib::ControlFlow::Continue
                }
            ),
        );
        // Refused, not failed: it is told by the title of the application,
        // which comes back unstarted.
        let refused = a_refused_start_leaves_it_unstarted(|application| {
            crate::LinuxPlatform::new().with_app_id(&app_id).expect("a good id").run(application)
        });
        person.remove();
        assert!(
            matches!(&refused, crate::Error::InstanceNotAnswering { app_id: of } if *of == app_id),
            "{refused:?}"
        );
        let read = read.borrow();
        assert!(
            read.iter()
                .any(|text| text.starts_with("Refused is") && text.contains("does not answer")),
            "nothing on the screen said so: {read:?}"
        );
    });
}

// L6-F56: a second launch beside a hung instance ended with success after
// five seconds, and nothing was seen to happen.
#[test]
fn a_launch_beside_an_instance_that_hangs_says_so_and_fails() {
    use crate::desktop::single_instance::{Claim, claim};
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
        crate::skip::skip("no session bus (run under tools/linux-session.sh)");
        return;
    }
    let app_id = format!("dev.rustnative.Hung{}", std::process::id());
    gtk::glib::MainContext::new()
        .with_thread_default(|| {
            // It has the name, and its main loop does not turn.
            let hung = claim(&app_id, |_| {});
            assert!(matches!(hung, Claim::First(_)), "{hung:?}");
            let mut child =
                std::process::Command::new(std::env::current_exe().expect("the test binary"));
            child
                .args(["gtk::integration::child_launches_beside_an_instance_that_hangs"])
                .args(["--exact", "--test-threads=1"])
                .env(HUNG_INSTANCE, &app_id);
            let output = super::testing::alone_on_the_display(child);
            let said = String::from_utf8_lossy(&output.stdout);
            let errors = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success() && said.contains("1 passed"), "{said}\n{errors}");
        })
        .expect("a free context");
}

fn reports_of(child: &str) -> Vec<rustnative_core::crash::CrashReport> {
    let directory =
        std::env::temp_dir().join(format!("rustnative-gtk-crashes-{child}-{}", std::process::id()));
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&directory);
    let mut process = std::process::Command::new(std::env::current_exe().expect("the test binary"));
    process
        .args([&format!("gtk::integration::{child}"), "--exact", "--test-threads=1"])
        .env(CRASH_DIRECTORY, &directory);
    let output = super::testing::alone_on_the_display(process);
    assert!(
        output.status.success(),
        "the child survived its panics: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reports = rustnative_core::crash::reports(&directory);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "best-effort cleanup: the path may already be gone"
    )]
    let _ = std::fs::remove_dir_all(&directory);
    reports
}

#[test]
fn contained_gtk_callback_panics_leave_one_bounded_report() {
    let reports = reports_of("child_contains_gtk_callback_panics");
    assert_eq!(reports.len(), 1, "three panics within the interval, one report: {reports:#?}");
    assert!(reports[0].contained, "{:#?}", reports[0]);
    assert!(reports[0].message.contains("component panicked on purpose"), "{:#?}", reports[0]);
}

#[test]
fn a_gtk_callback_panic_that_ends_the_run_leaves_one_crash_report() {
    let reports = reports_of("child_ends_on_a_gtk_callback_panic");
    assert_eq!(reports.len(), 1, "{reports:#?}");
    assert!(!reports[0].contained, "{:#?}", reports[0]);
}

// Found by reading, in a second pass over the hosts.
#[test]
fn a_panic_that_ends_the_run_and_one_at_its_end_leave_one_crash_report() {
    let reports = reports_of("child_panics_and_panics_again_as_its_run_ends");
    let (contained, crashes): (Vec<_>, Vec<_>) =
        reports.iter().partition(|report| report.contained);
    assert_eq!(crashes.len(), 1, "{reports:#?}");
    assert!(crashes[0].message.contains("DeepLink"), "the first: {reports:#?}");
    assert_eq!(contained.len(), 1, "{reports:#?}");
    assert!(contained[0].message.contains("the end of the run"), "{reports:#?}");
}

// N1 (U07 re-review): `CloseWindow` closes the window whose widget
// panicked, once, and only once GTK's callback has returned.

/// A primary window and a second one, under `policy`.
fn two_windows(application: &mut Application) -> WindowId {
    application.set_panic_policy(rustnative_core::PanicPolicy::CloseWindow);
    application.open_window(Counter::new(()), Window::new("Second", Size::new(200, 150)), None)
}

fn opener() -> Application {
    Application::new(
        Opener::new(Rc::new(RefCell::new(0))),
        Window::new("Main", Size::new(200, 120)),
    )
}

fn panic_in(window: Option<WindowId>) -> i32 {
    super::backend::guarded(
        "a virtual function",
        window,
        || 0,
        || -> i32 { panic!("a virtual function panicked on purpose") },
    )
}

#[test]
fn a_panicking_virtual_function_closes_its_own_window_under_close_window() {
    on_gtk(|| {
        let mut application = opener();
        let second = two_windows(&mut application);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        harness.settle();
        let root = harness.with_registry(|registry| registry.windows[&second].root.clone());
        let window = super::registry::window_of(&root);
        assert_eq!(window, Some(second), "a widget knows its window");

        assert_eq!(panic_in(window), 0, "the host gets the fallback");
        // Re-review 3, finding 1: a window that panics again before its
        // close runs is closed once, and the run goes on.
        assert_eq!(panic_in(window), 0);
        assert_eq!(harness.live_windows().len(), 2, "nothing closes inside GTK's callback");
        // A synchronous `post` (a signal GTK emits during allocation) drains
        // the queue: the close is not in it yet (re-review 2, finding 8).
        super::backend::post(super::backend::Work::ListScrolled(WindowId::PRIMARY));
        assert_eq!(harness.live_windows().len(), 2, "nor inside a synchronous drain");

        harness.pump();
        harness.settle();
        assert_eq!(harness.live_windows(), vec![WindowId::PRIMARY], "the panicking window closed");
        assert!(!harness.finished(), "the other window keeps running: {:?}", harness.take_error());
    });
}

// Re-review 3, finding 7: the wiring, not only the guard. The second
// window's own `size_allocate` panics, and closes that window.
#[test]
fn a_panic_in_a_real_virtual_function_closes_its_window() {
    on_gtk(|| {
        let mut application = opener();
        let second = two_windows(&mut application);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        harness.settle();
        let root = harness.with_registry(|registry| registry.windows[&second].root.clone());
        root.on_allocated(|_, _| panic!("an allocation panicked on purpose"));
        root.queue_allocate();
        pump_until("the second window to close", Duration::from_secs(10), || {
            harness.live_windows() == vec![WindowId::PRIMARY]
        });
        assert!(!harness.finished(), "the primary keeps running: {:?}", harness.take_error());
    });
}

// Re-review 3, finding 2 (and re-review 4, finding 4): a callback nested in
// a piece of work for the second window, which resolved `CloseWindow`, but
// serving the primary, ends the run: the primary cannot close. Retargeting
// the work's action to the primary would contain it and close nothing.
#[test]
fn a_nested_callback_in_the_primary_window_ends_the_run_under_close_window() {
    on_gtk(|| {
        let mut application = opener();
        let second = two_windows(&mut application);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        harness.settle();
        let answered = super::backend::answer(second, |_| {
            panic_in(Some(WindowId::PRIMARY));
            Ok(())
        });
        assert_eq!(answered, Some(()), "the work itself did not panic");
        assert!(harness.finished(), "the nested panic in the primary ends the run");
        let error = harness.take_error().map(|error| error.to_string()).unwrap_or_default();
        assert!(error.contains("panicked on purpose"), "{error}");
    });
}

// U07 re-review 2, finding 1: the primary window cannot close on its own,
// so a panic in it under `CloseWindow` ends the run, even with another
// window open, instead of being answered with a close that closes nothing.
#[test]
fn a_panic_in_the_primary_window_ends_the_run_under_close_window() {
    on_gtk(|| {
        let mut application = opener();
        let _second = two_windows(&mut application);
        // SAFETY: `application` outlives `harness`.
        let harness = unsafe { Harness::attach(&mut application) };
        harness.settle();
        let root =
            harness.with_registry(|registry| registry.windows[&WindowId::PRIMARY].root.clone());
        let window = super::registry::window_of(&root);
        assert_eq!(window, Some(WindowId::PRIMARY));

        assert_eq!(panic_in(window), 0);
        // `Terminate` is applied before `guarded` returns: no pump, so no
        // other source can run first (re-review 3, finding 3).
        let error = harness.take_error().map(|error| error.to_string());
        assert!(harness.finished(), "the primary window's panic ends the run: {error:?}");
        let error = error.unwrap_or_default();
        assert!(error.contains("panicked on purpose"), "{error}");
    });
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

/// Of a container that turned, only what lies in it directly was placed
/// again, and only when it turned to the right.
#[test]
fn what_inherits_a_direction_turns_with_the_container_or_the_window_that_does() {
    on_gtk(|| {
        for (locale, base) in [("en-GB", LayoutDirection::Ltr), ("ar-EG", LayoutDirection::Rtl)] {
            let mut application =
                Application::new(Turning::new(()), Window::new("Turning", Size::new(400, 300)));
            // SAFETY: `application` outlives `harness`, declared after it.
            let harness = unsafe { Harness::attach(&mut application) };
            let check = |turn, base| {
                super::testing::wait_frames(&harness.expect("root"), 2);
                harness.pump();
                for (key, parent, x, direction) in turned(turn, base) {
                    let widget = harness.expect(key);
                    let bounds = widget.compute_bounds(&harness.expect(parent)).expect("placed");
                    #[allow(clippy::cast_possible_truncation, reason = "a whole number of pixels")]
                    let left = bounds.x().round() as i32;
                    assert_eq!(left, x, "{key}, turn {turn} in {base:?}");
                    let reads = widget.direction() == gtk::TextDirection::Rtl;
                    assert_eq!(reads, direction.is_rtl(), "{key}, turn {turn} in {base:?}");
                }
                let label = harness.expect_as::<gtk::Label>("leaf");
                let (text, _) = label.layout_offsets();
                let rtl = label.direction() == gtk::TextDirection::Rtl;
                assert_eq!(text > 20, rtl, "the text begins at {text}, turn {turn} in {base:?}");
            };
            let read = |tag: &'static str| {
                harness.with_registry(|registry| {
                    registry.with_application(|application| {
                        application.set_locale(rustnative_core::Locale::new(tag));
                    });
                    registry.render(WindowId::PRIMARY).expect("rendered");
                });
            };
            // Starting takes the desktop's.
            read(locale);
            harness.settle();
            check(0, base);
            for turn in 1..TURNS.len() {
                harness.click("turn");
                check(turn, base);
                // The window itself, there and back.
                for (tag, base) in [
                    ("he-IL", LayoutDirection::Rtl),
                    ("fr-FR", LayoutDirection::Ltr),
                    (locale, base),
                ] {
                    read(tag);
                    check(turn, base);
                }
            }
        }
    });
}

/// Where a node lies in its parent (x, y, width, height), and whether it
/// reads from the right.
type Lies = (&'static str, [i32; 4], bool);

/// What each of `walk` leaves of its nodes in one window that shows them in
/// turn, and is scrolled in between; or, of the one `alone`, in a window
/// scrolled to where the other must still be.
fn walked(walk: &[Step], alone: bool) -> Vec<Vec<Lies>> {
    let shown = Rc::new(RefCell::new(walk[0].view.clone()));
    let mut application =
        Application::new(Walk::new(Rc::clone(&shown)), Window::new("Walk", Size::new(400, 700)));
    // SAFETY: `application` outlives `harness`, declared after it.
    let harness = unsafe { Harness::attach(&mut application) };
    let lies = |(key, parent): &(&'static str, &'static str)| {
        let widget = harness.expect(key);
        let bounds = widget.compute_bounds(&harness.expect(parent)).expect("placed");
        #[allow(clippy::cast_possible_truncation, reason = "a whole number of pixels")]
        let sides = [bounds.x(), bounds.y(), bounds.width(), bounds.height()]
            .map(|side| side.round() as i32);
        (*key, sides, widget.direction() == gtk::TextDirection::Rtl)
    };
    let settle = || {
        super::testing::wait_frames(&harness.expect("root"), 2);
        harness.pump();
    };
    // Each container to as far from its start.
    let scroll_to = |places: &[(&'static str, Axis, u32)]| {
        for (key, axis, to) in places {
            let scrolled = harness.expect_as::<gtk::ScrolledWindow>(key);
            let (adjustment, from_end) = match axis {
                Axis::Vertical => (scrolled.vadjustment(), false),
                Axis::Horizontal => (scrolled.hadjustment(), from_right(&scrolled)),
            };
            layout_widget::scroll_to(&adjustment, u64::from(*to), from_end);
        }
        settle();
    };
    let mut seen = Vec::new();
    for step in walk {
        *shown.borrow_mut() = step.view.clone();
        harness.with_registry(|registry| {
            // Starting takes the desktop's.
            registry.with_application(|application| {
                application.set_locale(rustnative_core::Locale::new(step.locale));
            });
        });
        harness.click("next");
        settle();
        if alone {
            scroll_to(&step.kept);
        }
        seen.push(step.nodes.iter().map(lies).collect());
        scroll_to(&step.scrolled);
    }
    seen
}

/// Review of U20c: what a render changes is all it may leave another way
/// than a window that shows the last tree alone.
#[test]
fn a_tree_lies_and_reads_the_same_whatever_was_shown_before() {
    on_gtk(|| {
        // Of the first forty, some that between them met a control that became a
        // container, an object made anew, a node that moved into another
        // container, and one that stopped scrolling or turned while scrolled.
        for seed in [5, 11, 29] {
            leaves_nothing(&format!("seed {seed}"), &steps(seed, 8));
        }
    });
}

/// Each step of `walk` lies and reads in a window that showed the others
/// before as in one that did not.
fn leaves_nothing(name: &str, walk: &[Step]) {
    for (at, (step, seen)) in walk.iter().zip(walked(walk, false)).enumerate() {
        let fresh = walked(std::slice::from_ref(step), true).remove(0);
        assert_eq!(seen, fresh, "{name}, step {at}, in {}", step.locale);
    }
}

// Review of U20c: GTK counts how far a container is scrolled from the left
// whichever way it reads, so one that turned was as far from its other end.
#[test]
fn a_scrolled_row_that_turns_round_stays_as_far_from_its_start() {
    on_gtk(|| {
        for (by, walk) in ["itself", "its container", "the window"].iter().zip(turns()) {
            leaves_nothing(by, &walk);
        }
    });
}

// Review of U20c: another role, or an action, makes a widget anew though its
// layout stays, and nobody told the new one, or what went into it, where to
// be and how to read.
#[test]
fn a_widget_made_anew_lies_and_reads_as_the_one_before_it_did() {
    use rustnative_core::{AccessibilityInfo, AccessibilityRole, AccessibleActionKind};
    let view = |anew: bool| {
        let side = |w, h| LayoutStyle::new().width(SizeMode::Fixed(w)).height(SizeMode::Fixed(h));
        let start = |layout: LayoutStyle| layout.align_self(Alignment::Start);
        let plain = ColumnStyle::new().padding(EdgeInsets::all(10)).gap(0);
        let own = start(side(50, 20)).direction(LayoutDirection::Rtl);
        let leaf = |key: &str| Node::label_with_layout(key, "Ab", own);
        let heading = AccessibilityInfo::new(AccessibilityRole::Heading { level: 2 });
        let button =
            AccessibilityInfo::new(AccessibilityRole::Button).action(AccessibleActionKind::Invoke);
        let (mut title, mut card) = (
            leaf("title"),
            Node::column_with_layout("card", [leaf("inside")], start(side(200, 60)), plain),
        );
        if anew {
            title = title.with_accessibility(heading);
            card = card.with_accessibility(button);
        }
        let nodes = vec![("title", "root"), ("card", "root"), ("inside", "card")];
        let next = Node::button("next", "Next");
        Step {
            view: Node::column("root", [next, title, card]),
            locale: "en-GB",
            nodes,
            kept: vec![],
            scrolled: vec![],
        }
    };
    on_gtk(move || {
        let seen = walked(&[view(false), view(true), view(false)], false);
        assert_eq!(seen[0][2], ("inside", [10, 10, 50, 20], true));
        assert_eq!(seen[1], seen[0], "made anew");
        assert_eq!(seen[2], seen[0], "and back");
    });
}
