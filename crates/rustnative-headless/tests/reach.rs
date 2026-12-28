//! The driver does what a person could do on a host, and says why where a
//! person could not.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a failed expectation is the test failing"
)]

use rustnative_core::{
    CalendarDate, ColumnStyle, Component, ComponentContext, Control, Event, KeyCode, KeyModifiers,
    LayoutStyle, Node, NodeId, Overflow, Size, SizeMode, Window, WindowId,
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

const ACTS: [(&str, Act); 10] = [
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

/// A field that the letter `.` ends: it is disabled, removed, or covered by a
/// dialog.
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
    for how in ["disabled", "removed", "dialog"] {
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
