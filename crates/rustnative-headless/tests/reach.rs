//! The driver does what a person could do on a host, and says why where a
//! person could not.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a failed expectation is the test failing"
)]

use std::cell::RefCell;
use std::rc::Rc;

use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AccessibleAction, AccessibleActionKind, CalendarDate,
    ColumnStyle, Component, ComponentContext, Control, EdgeInsets, Event, InputInterest,
    InputRequests, KeyCode, KeyModifiers, LayoutStyle, Node, NodeId, Overflow, Size, SizeMode,
    Window, WindowId,
};
use rustnative_headless::{HeadlessApp, Query, QueryError};

/// One of each control, and how many inputs reached the component.
struct Everything {
    heard: usize,
}

fn date() -> CalendarDate {
    CalendarDate::new(2026, 12, 28).unwrap()
}

impl Component for Everything {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { heard: 0 }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let options = ["One".to_owned(), "Two".to_owned()].to_vec();
        let tall = LayoutStyle::new().height(SizeMode::Fixed(900));
        Node::column_with_layout(
            "page",
            [
                Node::label("heard", format!("heard {}", self.heard)),
                Node::button("button", "Button"),
                Node::checkbox("check", "Check", false),
                Node::slider("slider", 5, 0, 10),
                Node::control("select", Control::Select { options, selected: None }),
                Node::control("date", Control::DatePicker { date: date() }),
                Node::text_input("text", ""),
                Node::tab_bar("tabs", ["One", "Two"], 0, LayoutStyle::default()),
                Node::label_with_layout("tall", "tall", tall),
            ],
            LayoutStyle::new().height(SizeMode::Fixed(600)),
            ColumnStyle::new().overflow(Overflow::Scroll),
        )
    }
    fn update(&mut self, event: Event) {
        let input = matches!(
            event,
            Event::Click { .. }
                | Event::Toggled { .. }
                | Event::ValueChanged { .. }
                | Event::SelectionChanged { .. }
                | Event::DateChanged { .. }
                | Event::TextChanged { .. }
                | Event::TabSelected { .. }
                | Event::KeyDown { .. }
                | Event::FocusGained { .. }
        );
        self.heard += usize::from(input);
    }
}

fn everything() -> HeadlessApp {
    let window = Window::new("Main", Size::new(400, 600));
    HeadlessApp::launch(window, || Everything::new(()))
}

fn refusal(result: Result<(), QueryError>) -> String {
    match result {
        Err(QueryError::NotInteractable { reason, .. }) => reason,
        other => format!("not refused: {other:?}"),
    }
}

type Act = fn(&mut HeadlessApp) -> Result<(), QueryError>;

const ACTS: [(&str, Act); 11] = [
    ("click", |app| app.click(&Query::key("button"))),
    ("click_point", |app| {
        let point = app.find(&Query::key("button"))?.center();
        app.click_point(point)
    }),
    ("select_tab", |app| app.select_tab(&Query::key("tabs"), 1)),
    ("toggle", |app| app.toggle(&Query::key("check"))),
    ("set_value", |app| app.set_value(&Query::key("slider"), 7)),
    ("choose", |app| app.choose(&Query::key("select"), 1)),
    ("pick_date", |app| app.pick_date(&Query::key("date"), date())),
    ("type_text", |app| app.type_text(&Query::key("text"), "a")),
    ("set_text", |app| app.set_text(&Query::key("text"), "a")),
    ("scroll", |app| app.scroll(&Query::key("page"), 40)),
    ("perform", |app| app.perform(&Query::key("button"), AccessibleAction::Invoke)),
];

/// A person reaches nothing in a window while a dialog is open over it, so a
/// test that forgot to answer the dialog passed here and hung on a host.
#[test]
fn nothing_reaches_a_window_behind_a_dialog() {
    for (name, act) in ACTS {
        let mut app = everything();
        let window = Window::new("Delete it?", Size::new(200, 600));
        let dialog =
            app.application_mut().open_window(Everything::new(()), window, Some(WindowId::PRIMARY));
        app.settle();
        let before = app.golden();
        let reason = refusal(act(&mut app));
        assert!(reason.contains("the dialog \"Delete it?\" is open"), "{name}: {reason}");
        assert_eq!(app.golden(), before, "{name}: nothing happened");

        app.focus_window(dialog);
        act(&mut app).unwrap_or_else(|error| panic!("{name} in the dialog: {error}"));
        app.application_mut().close_window(dialog);
        app.settle();
        app.focus_window(WindowId::PRIMARY);
        act(&mut app).unwrap_or_else(|error| panic!("{name} once it is closed: {error}"));
    }
}

#[test]
#[should_panic(expected = "the dialog \"Delete it?\" is open over it")]
fn a_key_does_not_reach_a_window_behind_a_dialog() {
    let mut app = everything();
    let window = Window::new("Delete it?", Size::new(200, 600));
    app.application_mut().open_window(Everything::new(()), window, Some(WindowId::PRIMARY));
    app.settle();
    app.press(KeyCode::Tab, KeyModifiers::default());
}

/// Disables or removes the button that takes the focus.
struct Shy {
    remove: bool,
    focused: bool,
    clicks: usize,
}

impl Component for Shy {
    type Props = bool;
    type Message = ();
    fn new(remove: bool) -> Self {
        Self { remove, focused: false, clicks: 0 }
    }
    fn props(&self) -> &bool {
        &self.remove
    }
    fn set_props(&mut self, remove: bool) {
        self.remove = remove;
    }
    fn view(&self) -> Node {
        let button = Node::button("button", "Button").disabled(self.focused);
        let button = (!(self.focused && self.remove)).then_some(button);
        let clicks = Node::label("clicks", format!("{} clicks", self.clicks));
        Node::column("root", std::iter::once(clicks).chain(button))
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::FocusGained { target } if target == NodeId::from_key("button") => {
                self.focused = true;
            }
            Event::Click { .. } => self.clicks += 1,
            _ => {}
        }
    }
}

/// The press gives the focus, and the release clicks what is there by then.
#[test]
fn a_button_that_goes_as_it_takes_the_focus_is_not_clicked() {
    for (remove, why) in [(false, "disabled"), (true, "removed")] {
        let window = Window::new("Shy", Size::new(300, 200));
        let mut app = HeadlessApp::launch(window, move || Shy::new(remove));
        let reason = refusal(app.click(&Query::key("button")));
        assert!(reason.contains(why), "{reason}");
        assert!(app.find(&Query::text("0 clicks")).is_ok());
    }
}

/// A field that the letter `.` ends: it is disabled, removed, made read-only, or
/// covered by a dialog.
struct Ends {
    how: &'static str,
    value: String,
}

impl Component for Ends {
    type Props = &'static str;
    type Message = ();
    fn new(how: &'static str) -> Self {
        Self { how, value: String::new() }
    }
    fn props(&self) -> &&'static str {
        &self.how
    }
    fn set_props(&mut self, how: &'static str) {
        self.how = how;
    }
    fn view(&self) -> Node {
        let ended = self.value.ends_with('.');
        let field = Node::text_input("text", &self.value).disabled(ended && self.how == "disabled");
        let field = read_only(field, ended && self.how == "read-only");
        let field = (!(ended && self.how == "removed")).then_some(field);
        let holds = Node::label("holds", format!("holds {}", self.value));
        Node::column("root", std::iter::once(holds).chain(field))
    }
    fn update(&mut self, event: Event) {
        if let Event::TextChanged { value, .. } = event {
            self.value = value;
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if self.value.ends_with('.') && self.how == "dialog" {
            self.how = "";
            let dialog = Window::new("Send it?", Size::new(200, 100));
            context.windows().open(Shy::new(false), dialog, Some(WindowId::PRIMARY));
        }
        self.view()
    }
}

/// It typed on into a field that had gone, been disabled, or been covered,
/// and the application heard letters no person could have typed.
#[test]
fn typing_stops_where_the_field_stops_taking_text() {
    for how in ["disabled", "removed", "read-only", "dialog"] {
        let window = Window::new("Ends", Size::new(300, 200));
        let mut app = HeadlessApp::launch(window, move || Ends::new(how));
        let reason = refusal(app.type_text(&Query::key("text"), "ab.cd"));
        assert!(reason.contains(how), "{how}: {reason}");
        assert!(reason.ends_with("3 of 5 characters were typed"), "{how}: {reason}");
        assert!(app.find(&Query::text("holds ab.")).is_ok(), "{how}: {}", app.golden());
        assert!(app.set_text(&Query::key("text"), "x").is_err(), "{how}");
        assert!(app.find(&Query::text("holds ab.")).is_ok(), "{how}: nothing was written");
    }
    let mut app = HeadlessApp::launch(Window::new("Ends", Size::new(300, 200)), || Ends::new(""));
    app.type_text(&Query::key("text"), "ab.cd").unwrap();
    assert!(app.find(&Query::text("holds ab.cd")).is_ok());
}

/// Every control that a key works on, and what the application heard.
struct Keys {
    heard: Vec<String>,
    checked: bool,
    text: String,
}

impl Component for Keys {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { heard: Vec::new(), checked: false, text: String::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let link = Control::Link { text: "Help".to_owned() };
        Node::column(
            "root",
            [
                Node::label("heard", self.heard.join(" ")),
                Node::checkbox("check", "Check", self.checked),
                Node::control("switch", Control::Toggle { label: "Switch".into(), on: true }),
                Node::control("link", link),
                Node::text_input("line", &self.text),
                Node::multiline_text("lines", &self.text),
                Node::slider("slider", 5, 0, 10),
                Node::tab_bar("tabs", ["One", "Two"], 0, LayoutStyle::default()),
                Node::button("button", "Button"),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        self.heard.push(match event {
            Event::Toggled { on, .. } => {
                self.checked = on;
                format!("toggled:{on}")
            }
            Event::Click { .. } => "click".to_owned(),
            Event::TextChanged { value, .. } => {
                self.text = value;
                format!("text:{:?}", self.text)
            }
            Event::TextInput { text, .. } => format!("input:{text}"),
            _ => return,
        });
    }
}

fn keys(focus: &str) -> HeadlessApp {
    let mut app = HeadlessApp::launch(Window::new("Keys", Size::new(400, 600)), || Keys::new(()));
    while app.realized().focused() != Some(NodeId::from_key(focus)) {
        app.tab();
    }
    app
}

/// Space on a focused check box, Enter on a link and a letter in a field did
/// nothing here, so a test that nothing happens passed.
#[test]
fn a_key_does_what_the_focused_control_does_with_it() {
    use KeyCode::{Backspace, Character, Enter, Space};
    let cases: [(&str, &[KeyCode], &str); 7] = [
        ("check", &[Space, Space], "toggled:true toggled:false"),
        ("switch", &[Space], "toggled:false"),
        ("link", &[Enter], "click"),
        ("button", &[Enter, Space], "click click"),
        ("button", &[Character('A')], "input:a"),
        (
            "line",
            &[Character('a'), Space, Backspace, Enter, Backspace, Backspace],
            r#"text:"a" text:"a " text:"a" text:"""#,
        ),
        ("lines", &[Character('a'), Enter], r#"text:"a" text:"a\n""#),
    ];
    for (focus, pressed, heard) in cases {
        let mut app = keys(focus);
        for key in pressed {
            app.press(*key, KeyModifiers::default());
        }
        let label = app.find(&Query::key("heard")).unwrap().text.clone();
        assert_eq!(label.as_deref(), Some(heard), "{focus}: {pressed:?}");
    }
    let mut app = keys("line");
    app.press(Character('a'), KeyModifiers { shift: true, ..KeyModifiers::default() });
    assert_eq!(app.find(&Query::key("line")).unwrap().text.as_deref(), Some("A"));
}

/// Held down, a key types on, and presses and turns over nothing again.
#[test]
fn a_key_that_is_held_acts_on_a_control_once() {
    use KeyCode::{Character, Enter, Space};
    for (focus, key, heard) in [
        ("button", Enter, "click"),
        ("link", Enter, "click"),
        ("check", Space, "toggled:true"),
        ("line", Character('a'), r#"text:"a" text:"aa""#),
    ] {
        let mut app = keys(focus);
        app.press(key, KeyModifiers::default());
        app.hold(key, KeyModifiers::default());
        let label = app.find(&Query::key("heard")).unwrap().text.clone();
        assert_eq!(label.as_deref(), Some(heard), "{focus}: {key:?}");
    }
}

/// What the driver does not do, or hosts do differently, fails the test that
/// asks for it.
#[test]
fn a_key_that_is_not_acted_on_is_refused() {
    use KeyCode::{ArrowRight, Backspace, Character, Enter, Space};
    let none = KeyModifiers::default();
    let ctrl = KeyModifiers { ctrl: true, ..none };
    let shift = KeyModifiers { shift: true, ..none };
    let cases = [
        ("check", Enter, none, "press Space"),
        ("link", Space, none, "press Enter"),
        ("slider", ArrowRight, none, "use set_value"),
        ("tabs", ArrowRight, none, "use select_tab"),
        ("line", Character('v'), ctrl, "use set_text"),
        ("line", Backspace, ctrl, "use set_text"),
        ("line", Character('1'), shift, "use type_text"),
    ];
    for (focus, key, modifiers, instead) in cases {
        let mut app = keys(focus);
        let pressed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            app.press(key, modifiers);
        }));
        let message = pressed.unwrap_err().downcast::<String>().unwrap();
        assert!(message.contains(instead), "{focus}: {message}");
    }
    // What does nothing on a host is no error.
    for (focus, key) in [("check", Character('x')), ("button", ArrowRight), ("line", ArrowRight)] {
        keys(focus).press(key, none);
    }
}

/// Controls that are read-only, or that become so as they take the focus, but
/// for the radio button `open`; and what the application heard.
struct Held {
    late: bool,
    focused: bool,
    heard: Vec<&'static str>,
}

fn read_only(node: Node, read_only: bool) -> Node {
    let info = node.accessibility().clone().read_only(read_only);
    node.with_accessibility(info)
}

impl Component for Held {
    type Props = bool;
    type Message = ();
    fn new(late: bool) -> Self {
        Self { late, focused: false, heard: Vec::new() }
    }
    fn props(&self) -> &bool {
        &self.late
    }
    fn set_props(&mut self, late: bool) {
        self.late = late;
    }
    fn view(&self) -> Node {
        let held = !self.late || self.focused;
        let options = ["One".to_owned(), "Two".to_owned()].to_vec();
        let radios = [
            Node::radio("open", "Open", true),
            read_only(Node::radio("kept", "Kept", false), held),
        ];
        Node::column(
            "root",
            [
                Node::label("heard", self.heard.join(" ")),
                read_only(Node::checkbox("check", "Check", false), held),
                read_only(Node::text_input("line", "ab"), held),
                read_only(Node::multiline_text("lines", "ab"), held),
                read_only(Node::slider("slider", 5, 0, 10), held),
                read_only(
                    Node::control("select", Control::Select { options, selected: None }),
                    held,
                ),
                Node::column("radios", radios),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        let heard = match event {
            Event::FocusGained { target } => {
                self.focused = target != NodeId::from_key("open");
                return;
            }
            Event::KeyDown { .. } => "key",
            Event::Toggled { .. }
            | Event::TextChanged { .. }
            | Event::TextInput { .. }
            | Event::ValueChanged { .. }
            | Event::SelectionChanged { .. }
            | Event::Click { .. } => "change",
            _ => return,
        };
        self.heard.push(heard);
    }
}

fn held(late: bool) -> HeadlessApp {
    let window = Window::new("Held", Size::new(400, 600));
    HeadlessApp::launch(window, move || Held::new(late))
}

fn heard(app: &HeadlessApp) -> String {
    app.find(&Query::key("heard")).unwrap().text.clone().unwrap_or_default()
}

/// A person can press the key all the same: the application hears of it, and
/// of no change.
#[test]
fn no_key_changes_a_read_only_control() {
    use KeyCode::{ArrowDown, ArrowRight, Backspace, Character, Enter, Space};
    let cases: [(&str, &[KeyCode]); 5] = [
        ("check", &[Space, Enter]),
        ("line", &[Character('c'), Space, Backspace, Enter]),
        ("lines", &[Character('c'), Enter, Backspace]),
        ("slider", &[ArrowRight]),
        ("select", &[ArrowDown, Character('t')]),
    ];
    for (key, pressed) in cases {
        let mut app = held(false);
        while app.realized().focused() != Some(NodeId::from_key(key)) {
            app.tab();
        }
        for pressed in pressed {
            app.press(*pressed, KeyModifiers::default());
        }
        assert_eq!(heard(&app), vec!["key"; pressed.len()].join(" "), "{key}: {pressed:?}");
        if key.starts_with("line") {
            let text = app.find(&Query::key(key)).unwrap().text.clone();
            assert_eq!(text.as_deref(), Some("ab"), "what the driver itself puts there: {key}");
        }
    }
    for late in [false, true] {
        let mut app = held(late);
        while app.realized().focused() != Some(NodeId::from_key("open")) {
            app.tab();
        }
        app.press(ArrowDown, KeyModifiers::default());
        assert_eq!(app.realized().focused(), Some(NodeId::from_key("kept")), "gone to");
        assert_eq!(heard(&app), "key", "and not chosen, made read-only late: {late}");
    }
}

/// One that is read-only already is refused before anything happens: it does
/// not take the focus either.
#[test]
fn a_read_only_control_is_refused_before_it_takes_the_focus() {
    let acts: [(&str, Act); 6] = [
        ("click", |app| app.click(&Query::key("check"))),
        ("toggle", |app| app.toggle(&Query::key("check"))),
        ("set_value", |app| app.set_value(&Query::key("slider"), 7)),
        ("choose", |app| app.choose(&Query::key("select"), 1)),
        ("set_text", |app| app.set_text(&Query::key("line"), "c")),
        ("type_text", |app| app.type_text(&Query::key("lines"), "c")),
    ];
    for (name, act) in acts {
        let mut app = held(false);
        let before = app.realized().focused();
        assert_eq!(refusal(act(&mut app)), "it is read-only", "{name}");
        assert_eq!(app.realized().focused(), before, "{name} moved the focus");
        assert_eq!(heard(&app), "", "{name}");
    }
}

/// Two radio buttons, or two tabs, of which the application takes the second
/// out of use as it gets the focus.
struct Taken {
    how: &'static str,
    gone: bool,
    chosen: bool,
}

impl Component for Taken {
    type Props = &'static str;
    type Message = ();
    fn new(how: &'static str) -> Self {
        Self { how, gone: false, chosen: false }
    }
    fn props(&self) -> &&'static str {
        &self.how
    }
    fn set_props(&mut self, how: &'static str) {
        self.how = how;
    }
    fn view(&self) -> Node {
        let is = |how| self.gone && self.how == how;
        let tabs = self.how.starts_with("tab");
        let one = |key: &str, on| {
            if tabs {
                let info = AccessibilityInfo::new(AccessibilityRole::Tab).name(key).selected(on);
                Node::button(key, key).with_accessibility(info.focusable(true))
            } else {
                Node::radio(key, key, on)
            }
        };
        let second = one("second", false).disabled(is("disabled") || is("tab disabled"));
        let second = read_only(second, self.how == "tab read-only");
        let second = (!is("removed")).then_some(second);
        let first = one("first", true);
        let chosen = Node::label("chosen", self.chosen.to_string());
        let group = Node::column("group", std::iter::once(first).chain(second));
        let list = AccessibilityInfo::new(AccessibilityRole::TabList).name("Tabs");
        let group = if tabs { group.with_accessibility(list) } else { group };
        Node::column("root", [chosen, group])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::FocusGained { target } => self.gone = target == NodeId::from_key("second"),
            Event::Toggled { .. } | Event::Click { .. } => self.chosen = true,
            _ => {}
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if self.gone && self.how == "dialog" {
            self.how = "";
            let dialog = Window::new("Sure?", Size::new(200, 100));
            context.windows().open(Shy::new(false), dialog, Some(WindowId::PRIMARY));
        }
        self.view()
    }
}

/// Behind a dialog the driver chose it all the same, which no host should do.
/// The other cases the core refuses.
#[test]
fn an_arrow_does_not_choose_a_radio_button_taken_out_of_use_as_it_gets_the_focus() {
    for (how, chosen) in [
        ("", "true"),
        ("disabled", "false"),
        ("removed", "false"),
        ("dialog", "false"),
        ("tab", "true"),
        ("tab disabled", "false"),
        // It holds no value.
        ("tab read-only", "true"),
    ] {
        let window = Window::new("Taken", Size::new(300, 200));
        let mut app = HeadlessApp::launch(window, move || Taken::new(how));
        app.tab();
        app.press(KeyCode::ArrowDown, KeyModifiers::default());
        let label = app.find(&Query::key("chosen")).unwrap().text.clone();
        assert_eq!(label.as_deref(), Some(chosen), "{how:?}");
    }
}

/// The press gives the focus, and the application answers that first.
#[test]
fn a_control_made_read_only_as_it_takes_the_focus_is_not_changed() {
    let acts: [(&str, Act); 5] = [
        ("click", |app| app.click(&Query::key("check"))),
        ("toggle", |app| app.toggle(&Query::key("check"))),
        ("set_value", |app| app.set_value(&Query::key("slider"), 7)),
        ("choose", |app| app.choose(&Query::key("select"), 1)),
        ("set_text", |app| app.set_text(&Query::key("line"), "c")),
    ];
    for (name, act) in acts {
        let mut app = held(true);
        assert_eq!(refusal(act(&mut app)), "it is read-only", "{name}");
        assert_eq!(heard(&app), "", "{name}");
    }
}

/// Pads that take pointer events and assistive actions, each with something
/// in its way, and the actions and clicks the application heard of.
struct Pads {
    heard: Vec<String>,
}

fn pad(key: &str, children: impl IntoIterator<Item = Node>) -> Node {
    let info = AccessibilityInfo::new(AccessibilityRole::Slider)
        .action(AccessibleActionKind::Invoke)
        .action(AccessibleActionKind::SetValue)
        .action(AccessibleActionKind::Toggle);
    let size = LayoutStyle::new().width(SizeMode::Fixed(80)).height(SizeMode::Fixed(40));
    // Without the usual padding: what is in it covers all of it.
    let style = ColumnStyle::new().padding(EdgeInsets::all(0));
    Node::column_with_layout(key, children, size, style)
        .with_input(InputInterest::new().pointer())
        .with_accessibility(info)
}

/// What assistive technology may select.
fn chosen(key: &str, role: AccessibilityRole) -> Node {
    let info = AccessibilityInfo::new(role).action(AccessibleActionKind::Select);
    Node::column(key, []).with_accessibility(info)
}

impl Component for Pads {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { heard: Vec::new() }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        let full = LayoutStyle::new().width(SizeMode::Fixed(80)).height(SizeMode::Fixed(40));
        let label = || Node::label_with_layout("label", "Label", full);
        Node::column_with_layout(
            "page",
            [
                Node::label("heard", self.heard.join(" ")),
                pad("free", []),
                pad("labelled", [label()]),
                pad("covered", [pad("inner", [])]),
                pad("disabled", []).disabled(true),
                Node::column("group", [pad("grouped", [])]).disabled(true),
                pad("hidden", []).hidden(true),
                read_only(pad("held", []), true),
                Node::button("button", "Button"),
                Node::checkbox("check", "Check", false),
                Node::label_with_layout(
                    "tall",
                    "tall",
                    LayoutStyle::new().height(SizeMode::Fixed(900)),
                ),
                pad("below", []),
                read_only(chosen("row", AccessibilityRole::ListItem), true),
                read_only(chosen("radio", AccessibilityRole::RadioButton), true),
            ],
            LayoutStyle::new().height(SizeMode::Fixed(600)),
            ColumnStyle::new().overflow(Overflow::Scroll),
        )
    }
    fn update(&mut self, event: Event) {
        self.heard.push(match event {
            Event::AccessibilityAction { action, .. } => format!("{:?}", action.kind()),
            Event::Click { .. } => "click".to_owned(),
            Event::FocusGained { .. } => "focus".to_owned(),
            _ => return,
        });
    }
}

fn pads() -> HeadlessApp {
    HeadlessApp::launch(Window::new("Pads", Size::new(400, 600)), || Pads::new(()))
}

/// A test that hovered or dragged on such a node passed, or failed with
/// nothing said, where a person's pointer never reaches it.
#[test]
fn a_pointer_reaches_only_what_it_can_on_a_host() {
    let mut app = pads();
    for key in ["free", "labelled", "inner", "held"] {
        let id = app.pointed_at(&Query::key(key)).map(|node| node.id);
        assert_eq!(id, Ok(NodeId::from_key(key)), "{key}");
    }
    let unseen = "it is disabled, hidden, or has no visible area";
    for (key, why) in [
        ("covered", "it is covered by Slider (key \"inner\")"),
        ("disabled", unseen),
        ("grouped", unseen),
        ("below", unseen),
        ("button", "it takes no pointer events"),
    ] {
        let reason = refusal(app.pointed_at(&Query::key(key)).map(drop));
        assert_eq!(reason, why, "{key}");
    }
    let hidden = app.pointed_at(&Query::key("hidden")).map(drop);
    assert!(matches!(hidden, Err(QueryError::NotFound { .. })), "{hidden:?}");
    app.scroll(&Query::key("page"), 900).unwrap();
    assert_eq!(refusal(app.pointed_at(&Query::key("below")).map(drop)), "not refused: Ok(())");
}

/// Assistive technology goes by the tree, not by the screen, and does what a
/// person may.
#[test]
fn assistive_technology_acts_only_where_a_person_may() {
    let set = || AccessibleAction::SetValue("7".to_owned());
    for (key, action, heard) in [
        ("free", AccessibleAction::Invoke, "Invoke"),
        ("free", set(), "SetValue"),
        ("covered", AccessibleAction::Toggle, "Toggle"),
        ("below", AccessibleAction::Invoke, "Invoke"),
        ("held", AccessibleAction::Invoke, "Invoke"),
        ("button", AccessibleAction::Invoke, "click"),
        // To select a row is no change of what it holds.
        ("row", AccessibleAction::Select, "Select"),
    ] {
        let mut app = pads();
        app.perform(&Query::key(key), action).unwrap();
        assert_eq!(self::heard(&app), heard, "{key}: once, and no focus moved");
    }
    for (key, action, why) in [
        ("disabled", AccessibleAction::Invoke, "it is disabled or hidden"),
        ("grouped", AccessibleAction::Invoke, "it is disabled or hidden"),
        ("held", set(), "it is read-only"),
        ("held", AccessibleAction::Toggle, "it is read-only"),
        ("radio", AccessibleAction::Select, "it is read-only"),
        ("free", AccessibleAction::Expand, "it does not declare the action Expand"),
        ("check", AccessibleAction::Expand, "it does not declare the action Expand"),
    ] {
        let mut app = pads();
        let reason = refusal(app.perform(&Query::key(key), action));
        assert!(reason.starts_with(why), "{key}: {reason}");
        assert_eq!(self::heard(&app), "", "{key}");
    }
    let hidden = pads().perform(&Query::key("hidden"), AccessibleAction::Invoke);
    assert!(matches!(hidden, Err(QueryError::NotFound { .. })), "{hidden:?}");
}

/// Two buttons, in as many windows as are opened; and how each asks for the
/// focus.
struct Pair(Rc<RefCell<Vec<InputRequests>>>, bool);

impl Component for Pair {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(Rc::default(), false)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("pair", [Node::button("one", "One"), Node::button("two", "Two")])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        self.0.borrow_mut().push(context.input());
        if std::mem::take(&mut self.1) {
            let other = Self(Rc::clone(&self.0), false);
            context.windows().open(other, Window::new("Other", Size::new(200, 100)), None);
        }
        self.view()
    }
}

/// Found in review: of what components in two windows asked for, only the last
/// was kept, and dropped if its window was not the one in use.
#[test]
fn a_window_not_in_use_takes_no_focus_from_the_one_that_is() {
    let asks = Rc::new(RefCell::new(Vec::new()));
    let given = Rc::clone(&asks);
    let window = Window::new("Pair", Size::new(300, 200));
    let mut app = HeadlessApp::launch(window, move || Pair(Rc::clone(&given), true));
    app.settle();
    let asks = asks.take();
    assert_eq!(asks.len(), 2, "both windows are there");
    for ask in &asks {
        ask.focus("two");
    }
    app.settle();
    assert_eq!(app.realized().focused(), Some(NodeId::from_key("two")));
}
