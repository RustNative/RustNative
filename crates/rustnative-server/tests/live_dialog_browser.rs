//! The library's `Dialog` in a live subtree, in a real browser: its Cancel
//! button and the Escape key reach the component that performs the command,
//! on the server. And its bars there, by the keyboard.

#![allow(clippy::unwrap_used, reason = "tests")]

use std::sync::Arc;
use std::time::Duration;

use rustnative_components::{Dialog, DialogProps, Toolbar, ToolbarProps};
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, CalendarDate, Command, CommandId, Component,
    ComponentContext, Event, KeyCode, KeyModifiers, LayoutStyle, Node, NodeId, Shortcut,
};
use rustnative_server::{MethodRouter, ServerApp, get};
use rustnative_sync::live::{LiveApp, LiveServer};
use rustnative_web::live::{Live, LiveProps};
use rustnative_web::{Head, Page};
use rustnative_web_testing::browser_with_or_skip;
use serde_json::{Value, json};

const DELETE: CommandId = CommandId::new("test.delete");
const KEEP: [CommandId; 2] = [CommandId::new("test.keep"), CommandId::new("test.stay")];

const RENAME: CommandId = CommandId::new("test.rename");
const LEAVE: CommandId = CommandId::new("test.leave");

/// A note, and up to two dialogs about it, one over the other.
#[derive(Default)]
struct Note {
    open: usize,
    /// The dialog that destroys nothing, if it is open, and whether what it
    /// confirms is enabled.
    rename: Option<bool>,
    /// How often that was opened.
    opened: u32,
    heard: Vec<&'static str>,
    text: String,
}

impl Component for Note {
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
        Node::column("note", [])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { target } if target == NodeId::from_key("ask") => {
                self.open = (self.open + 1).min(KEEP.len());
            }
            // Or the session puts the field back to what it was.
            Event::TextChanged { value, .. } => self.text = value,
            Event::Click { target } => {
                self.rename = Some(target == NodeId::from_key("rename"));
                self.opened += 1;
            }
            Event::Command { id } => {
                self.heard.push(id.name());
                if [RENAME, LEAVE].contains(&id) {
                    self.rename = None;
                } else {
                    self.open -= 1;
                }
            }
            _ => {}
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        for id in [DELETE, LEAVE].into_iter().chain(KEEP) {
            context.command(Command::new(id, "Answer"));
        }
        context.command(Command::new(RENAME, "Rename").enabled(self.rename != Some(false)));
        let shown = [
            Node::label("heard", self.heard.join(" ")),
            Node::text_input("text", self.text.clone()),
            Node::button("ask", "Delete…"),
            Node::label("opened", self.opened.to_string()),
            Node::button("rename", "Rename…"),
            Node::button("locked", "Rename what is locked…"),
        ];
        let dialogs = (0..self.open).map(|level| {
            let props = DialogProps {
                title: "Delete the note?".into(),
                message: "It cannot be brought back.".into(),
                confirm: (DELETE, "Delete".into()),
                cancel: (KEEP[level], "Keep".into()),
                destructive: true,
            };
            context.child_with_props::<Dialog, _>(format!("dialog-{level}"), props, Dialog::new)
        });
        let mut inside = shown.into_iter().chain(dialogs).collect::<Vec<_>>();
        if self.rename.is_some() {
            let props = DialogProps {
                title: "Rename the note?".into(),
                confirm: (RENAME, "Rename".into()),
                cancel: (LEAVE, "Leave it".into()),
                ..DialogProps::default()
            };
            inside.push(context.child_with_props::<Dialog, _>("renames", props, Dialog::new));
        }
        // One on a screen that is hidden is not on top, though it comes last.
        let away = AccessibilityInfo::new(AccessibilityRole::Dialog).name("Away");
        let away = Node::column("away", []).with_accessibility(away);
        inside.push(Node::column("screen", [away]).hidden(true));
        Node::column("note", inside)
    }
}

struct Notes;

impl LiveApp for Notes {
    type Root = Note;
    fn root(&self, _: Option<Value>) -> Note {
        Note::new(())
    }
}

/// The page a live component is on.
struct Desk<C>(std::marker::PhantomData<C>);

impl<C: Component<Props = ()>> Component for Desk<C> {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(std::marker::PhantomData)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("desk", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let props = LiveProps::server("/live", ());
        Node::column("desk", [context.child_with_props::<Live<C>, _>("live", props, Live::new)])
    }
}

/// A toolbar, and a tab bar that shows its tab.
struct Bars(usize);

impl Component for Bars {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(1)
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("bars", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::TabSelected { index, .. } = event {
            self.0 = index;
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let tools = [DELETE, RENAME, LEAVE];
        for id in tools {
            context.command(Command::new(id, "Do"));
        }
        let props = ToolbarProps { items: tools.map(|id| (id, id.name().to_owned())).into() };
        let toolbar = context.child_with_props::<Toolbar, _>("tools", props, Toolbar::new);
        let tabs = Node::tab_bar("tabs", ["One", "Two", "Three"], self.0, LayoutStyle::new());
        let shown = Node::label("shown", self.0.to_string());
        Node::column(
            "bars",
            [
                Node::button("before", "Before"),
                toolbar,
                tabs,
                Node::button("after", "After"),
                shown,
            ],
        )
    }
}

struct Barred;

impl LiveApp for Barred {
    type Root = Bars;
    fn root(&self, _: Option<Value>) -> Bars {
        Bars::new(())
    }
}

/// Gives another's Rename the key Enter, and is no dialog.
struct Asker(u32);

impl Component for Asker {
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
        let count = Node::label("clicks", self.0.to_string());
        let terms = Node::multiline_text("terms", "None.");
        let info = terms.accessibility().clone().read_only(true);
        let terms = terms.with_accessibility(info);
        let line = Node::text_input("line", "");
        Node::column("asker", [Node::button("go", "Go"), line, terms, count])
    }
    fn update(&mut self, event: Event) {
        self.0 += u32::from(matches!(event, Event::Click { .. }));
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.bind_shortcut(RENAME, Shortcut::ENTER);
        self.view()
    }
}

/// A dialog to write in, that gives another's Leave the keys Ctrl+Enter.
struct Memo;

impl Component for Memo {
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
        let info = AccessibilityInfo::new(AccessibilityRole::Dialog).name("Memo");
        Node::column("memo", [Node::multiline_text("lines", "")]).with_accessibility(info)
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.bind_shortcut(LEAVE, Shortcut::ctrl(KeyCode::Enter));
        self.view()
    }
}

/// An [`Asker`], and a [`Memo`] once it is asked for.
#[derive(Default)]
struct Keys {
    writes: bool,
    heard: Vec<&'static str>,
}

impl Component for Keys {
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
        Node::column("keys", [])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Command { id } => self.heard.push(id.name()),
            Event::Click { .. } => self.writes = true,
            _ => {}
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        for id in [RENAME, LEAVE] {
            context.command(Command::new(id, "Do"));
        }
        let mut inside = vec![
            Node::label("heard", self.heard.join(" ")),
            Node::button("write", "Write"),
            context.child_with_props::<Asker, _>("asker", (), Asker::new),
        ];
        if self.writes {
            inside.push(context.child_with_props::<Memo, _>("memo", (), Memo::new));
        }
        Node::column("keys", inside)
    }
}

struct Keyed;

impl LiveApp for Keyed {
    type Root = Keys;
    fn root(&self, _: Option<Value>) -> Keys {
        Keys::new(())
    }
}

/// A dialog with a day to choose, that gives another's Rename the key Enter and
/// its Leave Escape.
struct Due;

impl Component for Due {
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
        let info = AccessibilityInfo::new(AccessibilityRole::Dialog).name("Due");
        let day = CalendarDate::new(2026, 12, 31).unwrap();
        Node::column("due", [Node::date_picker("day", day)]).with_accessibility(info)
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.bind_shortcut(RENAME, Shortcut::ENTER);
        context.bind_shortcut(LEAVE, Shortcut::new(KeyCode::Escape, KeyModifiers::default()));
        self.view()
    }
}

/// A [`Due`], and which of its commands were run.
#[derive(Default)]
struct Plan(Vec<&'static str>);

impl Component for Plan {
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
        Node::column("plan", [])
    }
    fn update(&mut self, event: Event) {
        if let Event::Command { id } = event {
            self.0.push(id.name());
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        for id in [RENAME, LEAVE] {
            context.command(Command::new(id, "Do"));
        }
        let heard = Node::label("heard", self.0.join(" "));
        Node::column("plan", [heard, context.child_with_props::<Due, _>("dialog", (), Due::new)])
    }
}

struct Planned;

impl LiveApp for Planned {
    type Root = Plan;
    fn root(&self, _: Option<Value>) -> Plan {
        Plan::new(())
    }
}

fn serve() -> String {
    serve_live::<Note, _>(Notes)
}

fn serve_live<C, A>(app: A) -> String
where
    C: Component<Props = ()>,
    A: LiveApp<Root = C>,
{
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let live = LiveServer::new(app, Duration::from_secs(30));
    live.set_browser_encoding(Arc::new(rustnative_web::live::encode));
    let page = || async {
        Page::new::<Desk<C>>(Head::new("Desk", "A dialog, for its tests."), ()).lang("en")
    };
    let app = ServerApp::new().prefix("/app").route("/", get(page).public());
    let app = live.mount::<()>(app, "/live", MethodRouter::public);
    let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        runtime.block_on(app.into_service().serve(listener, std::future::pending()))
    });
    format!("http://localhost:{port}/app/")
}

const WAIT: Duration = Duration::from_secs(20);

#[test]
fn a_live_dialogs_cancel_and_escape_reach_who_performs_them_in_a_browser() {
    let Some(browser) = browser_with_or_skip(
        "a_live_dialogs_cancel_and_escape_reach_who_performs_them_in_a_browser",
        &["Input.imeSetComposition"],
    ) else {
        return;
    };
    let origin = serve();
    let page = browser.page().unwrap();
    page.goto(&origin).unwrap();
    let runtime = rustnative_web::runtime::runtime_url("/app/_rn/");
    let live = format!("(await import('{runtime}')).islands[0]");
    page.wait_until(&format!("(async () => {live}?.frames > 0)()"), WAIT).unwrap();

    let open = |count: usize| {
        let shown =
            format!("document.querySelectorAll('dialog:not([hidden] *)').length === {count}");
        page.wait_until(&shown, WAIT).unwrap();
        // The keys the session answers came with it, or right after: Escape,
        // and Enter, which does nothing.
        let keys = format!(
            "(async () => ({live}.shortcuts ?? []).length === {})()",
            if count > 0 { 2 } else { 0 }
        );
        page.wait_until(&keys, WAIT).unwrap();
    };
    let heard = || page.eval("document.getElementById('i0-heard').textContent").unwrap();

    page.click("#i0-ask").unwrap();
    open(1);
    page.click("dialog button[id$=cancel]").unwrap();
    open(0);
    assert_eq!(heard(), "test.keep", "the button");

    // Second pass, C3: Enter pressed the button under the dialog again. This one
    // destroys, so Enter does nothing; then there would be two.
    page.focus("#i0-ask").unwrap();
    page.press("Enter").unwrap();
    open(1);
    page.press("Enter").unwrap();
    page.press("Escape").unwrap();
    open(0);
    assert_eq!(heard(), "test.keep test.keep", "nothing but Escape");

    // Pressed in the page under both, as nothing took the focus from there.
    page.click("#i0-ask").unwrap();
    open(1);
    page.click("#i0-ask").unwrap();
    open(2);
    page.press("Escape").unwrap();
    open(1);
    assert_eq!(heard(), "test.keep test.keep test.stay", "Escape closes the one on top");

    // While a word is composed the key is the input method's.
    page.focus("#i0-text").unwrap();
    page.call(
        "Input.imeSetComposition",
        json!({ "text": "にほ", "selectionStart": 2, "selectionEnd": 2 }),
    )
    .unwrap();
    page.press("Escape").unwrap();
    page.call("Input.insertText", json!({ "text": "日本" })).unwrap();
    page.wait_until("document.getElementById('i0-text').value === '日本'", WAIT).unwrap();
    page.press("Escape").unwrap();
    open(0);
    assert_eq!(heard(), "test.keep test.keep test.stay test.keep", "once, and not for the word");

    // Enter confirms at the button alone, and in no field of the page.
    page.click("#i0-ask").unwrap();
    open(1);
    page.focus("#i0-text").unwrap();
    page.press("Enter").unwrap();
    page.focus("dialog button[id$=confirm]").unwrap();
    page.press("Enter").unwrap();
    open(0);
    let all = "test.keep test.keep test.stay test.keep test.delete";
    assert_eq!(heard(), all, "once, at the button");
}

// Finding 9: Enter did nothing in a dialog, but on the button with the focus.
#[test]
fn enter_confirms_a_live_dialog_once_for_each_press_in_a_browser() {
    let Some(browser) = browser_with_or_skip(
        "enter_confirms_a_live_dialog_once_for_each_press_in_a_browser",
        &["Input.imeSetComposition"],
    ) else {
        return;
    };
    let origin = serve();
    let page = browser.page().unwrap();
    page.goto(&origin).unwrap();
    let runtime = rustnative_web::runtime::runtime_url("/app/_rn/");
    let live = format!("(await import('{runtime}')).islands[0]");
    page.wait_until(&format!("(async () => {live}?.frames > 0)()"), WAIT).unwrap();

    let open = |is: bool| {
        // With the keys the session answers, which come with it or right after.
        let shown = format!(
            "(async () => document.querySelectorAll('dialog:not([hidden] *)').length === {count} && ({live}.given ?? []).length === {keys})()",
            count = u8::from(is),
            keys = if is { 2 } else { 0 },
        );
        page.wait_until(&shown, WAIT).unwrap();
    };
    let text =
        |key: &str| page.eval(&format!("document.getElementById('i0-{key}').textContent")).unwrap();
    // Enter with no text of its own: held down, or the input method's.
    let enter = |repeats: bool| {
        page.call(
            "Input.dispatchKeyEvent",
            json!({
                "type": "rawKeyDown", "key": "Enter", "code": "Enter",
                "windowsVirtualKeyCode": 13, "autoRepeat": repeats,
            }),
        )
        .unwrap();
    };

    // The Enter that opened it, held on, is no answer to it.
    page.focus("#i0-rename").unwrap();
    page.press("Enter").unwrap();
    open(true);
    for _ in 0..3 {
        enter(true);
    }
    page.press("Escape").unwrap();
    open(false);
    assert_eq!(text("heard"), "test.leave", "only Escape");
    assert_eq!(text("opened"), "1", "nor did it press the button under the dialog");

    // Pressed again it confirms, wherever the focus is in the page under it.
    page.press("Enter").unwrap();
    open(true);
    page.press("Enter").unwrap();
    open(false);
    assert_eq!(text("heard"), "test.leave test.rename");
    assert_eq!(text("opened"), "2");

    // But the button of the dialog that has the focus keeps it.
    page.press("Enter").unwrap();
    open(true);
    page.focus("dialog button[id$=cancel]").unwrap();
    page.press("Enter").unwrap();
    open(false);
    assert_eq!(text("heard"), "test.leave test.rename test.leave");

    // Enter that ends a composition writes the word, and no more.
    page.click("#i0-rename").unwrap();
    open(true);
    page.focus("#i0-text").unwrap();
    page.call(
        "Input.imeSetComposition",
        json!({ "text": "にほ", "selectionStart": 2, "selectionEnd": 2 }),
    )
    .unwrap();
    enter(false);
    page.call("Input.insertText", json!({ "text": "日本" })).unwrap();
    page.wait_until("document.getElementById('i0-text').value === '日本'", WAIT).unwrap();
    page.press("Escape").unwrap();
    open(false);
    assert_eq!(text("heard"), "test.leave test.rename test.leave test.leave", "only Escape");

    // What cannot be confirmed now is not, and the button under it, which has
    // the focus, is not pressed either.
    page.focus("#i0-locked").unwrap();
    page.press("Enter").unwrap();
    open(true);
    let opened = text("opened");
    page.press("Enter").unwrap();
    page.press("Escape").unwrap();
    open(false);
    assert_eq!(
        text("heard"),
        "test.leave test.rename test.leave test.leave test.leave",
        "only Escape"
    );
    assert_eq!(text("opened"), opened);
}

// Review of `dialog-enter`: Ctrl+Enter was taken for Enter, which a text of
// several lines keeps; and where no dialog is open, a button with the focus
// lost its Enter to what another component gives that key.
#[test]
fn enter_is_kept_by_a_control_in_a_browser_as_core_says() {
    const CTRL: u8 = 2;
    let Some(browser) = browser_with_or_skip(
        "enter_is_kept_by_a_control_in_a_browser_as_core_says",
        &["Input.dispatchKeyEvent"],
    ) else {
        return;
    };
    let origin = serve_live::<Keys, _>(Keyed);
    let page = browser.page().unwrap();
    page.goto(&origin).unwrap();
    let runtime = rustnative_web::runtime::runtime_url("/app/_rn/");
    let live = format!("(await import('{runtime}')).islands[0]");
    let given = |ctrl: bool| {
        let one = format!(
            "(async () => {{ const given = {live}?.given ?? []; return given.length === 1 && given[0][1].ctrl === {ctrl}; }})()"
        );
        page.wait_until(&one, WAIT).unwrap();
    };
    let says = |key: &str, text: &str| {
        let is = format!("document.querySelector('[id$={key}]').textContent === '{text}'");
        page.wait_until(&is, WAIT).unwrap();
    };
    given(false);
    page.focus("button[id$=go]").unwrap();
    page.press("Enter").unwrap();
    says("clicks", "1");
    page.focus("input[id$=line]").unwrap();
    page.press("Enter").unwrap();
    says("heard", "test.rename");
    page.focus("textarea[readonly]").unwrap();
    page.press("Enter").unwrap();
    says("heard", "test.rename test.rename");

    page.click("#i0-write").unwrap();
    // The Enter of the page under it is not given any more.
    given(true);
    page.focus("textarea[id$=lines]").unwrap();
    page.press_with("Enter", CTRL).unwrap();
    says("heard", "test.rename test.rename test.leave");
    says("clicks", "1");
}

// Review of the hosts: on GTK a key that closed an open list, held on, answered
// the dialog behind it. A browser keeps the press to its list of days, and gives
// the page the rest.
#[test]
fn a_key_that_closed_a_list_in_a_live_dialog_and_is_held_on_answers_nothing_in_a_browser() {
    const ALT: u8 = 1;
    let Some(browser) = browser_with_or_skip(
        "a_key_that_closed_a_list_in_a_live_dialog_and_is_held_on_answers_nothing_in_a_browser",
        // A WebDriver server is given each press whole: it holds no key.
        &["Input.dispatchKeyEvent with autoRepeat"],
    ) else {
        return;
    };
    let origin = serve_live::<Plan, _>(Planned);
    let page = browser.page().unwrap();
    page.goto(&origin).unwrap();
    let runtime = rustnative_web::runtime::runtime_url("/app/_rn/");
    let live = format!("(await import('{runtime}')).islands[0]");
    page.wait_until(&format!("(async () => {live}?.given?.length === 2)()"), WAIT).unwrap();
    page.eval(
        "{ globalThis.pressed = []; \
           addEventListener('keydown', (event) => pressed.push([event.key, event.repeat])); }",
    )
    .unwrap();
    let day = "input[type=date]";
    for (key, number) in [("Enter", 13), ("Escape", 27)] {
        page.focus(day).unwrap();
        page.press_with("ArrowDown", ALT).unwrap();
        page.wait_until(&format!("document.querySelector('{day}').matches(':open')"), WAIT)
            .unwrap();
        page.eval("pressed.length = 0").unwrap();
        let send = |kind: &str, repeats: bool| {
            let event = json!({
                "type": kind, "key": key, "code": key, "windowsVirtualKeyCode": number,
                "autoRepeat": repeats,
            });
            page.call("Input.dispatchKeyEvent", event).unwrap();
        };
        send("rawKeyDown", false);
        page.wait_until(&format!("!document.querySelector('{day}').matches(':open')"), WAIT)
            .unwrap();
        for _ in 0..3 {
            send("rawKeyDown", true);
        }
        send("keyUp", false);
        let rest = json!([[key, true], [key, true], [key, true]]);
        assert_eq!(page.eval("pressed").unwrap(), rest, "the page has the rest of {key}");
    }
    // Pressed anew it does, and what came before would be told before it.
    page.press("Escape").unwrap();
    page.wait_until("document.querySelector('[id$=heard]').textContent !== ''", WAIT).unwrap();
    let heard = page.eval("document.querySelector('[id$=heard]').textContent").unwrap();
    assert_eq!(heard, "test.leave");
}

// Review of the components, 10: each tool was a stop of Tab, and the tabs that
// were not chosen could be reached by no key.
#[test]
fn a_toolbar_and_a_tab_bar_are_one_stop_each_in_a_browser() {
    const SHIFT: u8 = 8;
    let Some(browser) = browser_with_or_skip(
        "a_toolbar_and_a_tab_bar_are_one_stop_each_in_a_browser",
        &["Input.dispatchKeyEvent"],
    ) else {
        return;
    };
    let origin = serve_live::<Bars, _>(Barred);
    let page = browser.page().unwrap();
    page.goto(&origin).unwrap();
    let runtime = rustnative_web::runtime::runtime_url("/app/_rn/");
    let live = format!("(await import('{runtime}')).islands[0]");
    page.wait_until(&format!("(async () => {live}?.frames > 0)()"), WAIT).unwrap();
    page.focus("#i0-before").unwrap();
    for (key, modifiers, text) in [
        ("Tab", 0, "test.delete"),
        ("ArrowDown", 0, "test.delete"),
        ("ArrowRight", 0, "test.rename"),
        ("ArrowLeft", 0, "test.delete"),
        ("ArrowLeft", 0, "test.leave"),
        ("Tab", 0, "Two"),
        ("ArrowRight", 0, "Three"),
        ("ArrowDown", 0, "One"),
        ("ArrowUp", 0, "Three"),
        ("ArrowRight", 0, "One"),
        ("Tab", 0, "After"),
        ("Tab", SHIFT, "One"),
        ("Tab", SHIFT, "test.delete"),
        ("ArrowRight", 0, "test.rename"),
        ("Tab", SHIFT, "Before"),
    ] {
        page.press_with(key, modifiers).unwrap();
        if key != "Tab" && !text.starts_with("test.") {
            let tab = ["One", "Two", "Three"].iter().position(|tab| *tab == text).unwrap();
            let is_shown = format!("document.getElementById('i0-shown').textContent === '{tab}'");
            page.wait_until(&is_shown, WAIT).unwrap();
        }
        let at = page.eval("document.activeElement.textContent").unwrap();
        assert_eq!(at, text, "after {key} ({modifiers})");
    }
    // Only Tab comes to the bar's stop. Who comes back to the window is where
    // they were, and a tool that is given the focus has it.
    let third = "[...document.querySelectorAll('[role=toolbar] button')][2]";
    let text = || page.eval("document.activeElement.textContent").unwrap();
    page.eval(&format!("{third}.focus()")).unwrap();
    assert_eq!(text(), "test.leave");
    page.eval(&format!("{{ {third}.blur(); {third}.focus(); }}")).unwrap();
    assert_eq!(text(), "test.leave");
    // Also at once after a Tab that went elsewhere.
    let away = "document.getElementById('i0-before').focus()";
    let tab = "dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab' }))";
    page.eval(&format!("{{ {tab}; {away}; {third}.focus(); }}")).unwrap();
    assert_eq!(text(), "test.leave");
    // An arrow that moved the focus itself moves it no further.
    let moves = format!("{third}.addEventListener('keydown', () => {away}, {{ once: true }})");
    page.eval(&moves).unwrap();
    page.press("ArrowLeft").unwrap();
    assert_eq!(text(), "Before");

    // The bar itself takes no focus: what it is given is its chosen tab's.
    let focus =
        format!("import('{runtime}').then((rn) => rn.perform(rn.islands[0], 'focus', ['tabs']))");
    page.eval(&focus).unwrap();
    page.wait_until("document.activeElement.textContent === 'One'", WAIT).unwrap();
}
