//! One suite per input category of the [`Driver`] (L4-F8): each drives the
//! category the way a person would, reads back what reached the component
//! (and, for focus, what the host itself reports), and states the gap when
//! the backend's driver cannot reach the category ([`crate::gaps`]).

use std::time::Duration;

use rustnative_core::environment::keys;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AccessibleAction, ColumnStyle, Command, CommandId,
    Component, ComponentContext, Composition, EdgeInsets, Event, InputInterest, InputRequests,
    ItemExtent, KeyCode, KeyModifiers, LayoutStyle, Lifecycle, Node, Overflow, Shortcut, Size,
    SizeMode, VirtualListStyle, VirtualRange, Window, WindowId, WindowRequests,
};

use super::{Probe, is, run, window};
use crate::gaps;
use crate::host::{ConformanceHost, Driver, Offer, Unsupported};

const SAVE: CommandId = CommandId::new("conformance.save");

/// What a [`Recorder`] shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scene {
    /// Three focusable controls in a column.
    Focus,
    /// Eight buttons in a list lower than they are, at the end of a page
    /// lower than what it holds.
    Lists,
    /// Three radio buttons in a container, the middle one chosen, between
    /// two buttons.
    Choices,
    /// [`Scene::Choices`], where the component answers an arrow key pressed
    /// on the middle one before anything is chosen.
    Changes(Change),
    /// A virtual list of radio buttons, higher than what shows of it, the
    /// first one chosen, between two buttons.
    Rows,
    /// A field, and a Ctrl+S command.
    Shortcut,
    /// A button that opens a dialog over the page, and another over that one
    /// ([`Asking`]).
    Dialogs,
    /// A page with a dialog that asks for a name and gives its commands Enter
    /// and Escape ([`Naming`]).
    Naming,
    /// [`Scene::Naming`], where confirming destroys something and the page
    /// declares that command with Enter.
    Destroying,
    /// [`Scene::Naming`] with a drop-down in the dialog ([`Choosing`]).
    Choosing,
    /// A toolbar in a row and a tab list in a column, of three buttons each,
    /// between two buttons.
    Bars,
    /// A list of three rows between two buttons, whose component moves the
    /// focus along them itself: the current row alone takes it.
    Moves,
    /// The window's width, read from the environment.
    Width,
    /// A node that takes pointer input.
    Pointer,
    /// A field that starts with `ab`.
    Field,
    /// Two focusable containers that take text themselves.
    Editors,
    /// A button.
    Action,
    /// A button, in a window kept open until it is pressed.
    Unsaved,
    /// A button and a check box, and a command that Ctrl+Enter runs.
    Held,
    /// A button and a field; and the same disabled, hidden, in a disabled
    /// column and in a hidden one ([`INERT`]).
    Inert,
}

/// The buttons and fields of [`Scene::Inert`] that take no input.
const INERT: [(&str, &str); 4] = [
    ("off", "off-field"),
    ("away", "away-field"),
    ("in-off", "in-off-field"),
    ("in-away", "in-away-field"),
];

/// [`Scene::Inert`]'s tree. Each button's label is its key.
fn inert_scene() -> Node {
    let pair = |(button, field): (&'static str, &'static str)| {
        [Node::button(button, button), Node::text_input(field, "")]
    };
    let [off, away, in_off, in_away] = INERT.map(pair);
    let inside = |key: &'static str, nodes: [Node; 2]| Node::column(key, nodes);
    Node::column(
        "root",
        pair(("go", "field"))
            .into_iter()
            .chain(off.map(|node| node.disabled(true)))
            .chain(away.map(|node| node.hidden(true)))
            .chain([
                inside("off-column", in_off).disabled(true),
                inside("away-column", in_away).hidden(true),
            ]),
    )
}

/// What [`Scene::Inert`] records of an event: input of a person's, with the
/// node it was for.
fn heard(event: &Event) -> Option<String> {
    let of = |target: &rustnative_core::NodeId| key_of(*target);
    let focused = |target: &Option<rustnative_core::NodeId>| {
        target.map_or_else(|| "nobody".to_owned(), key_of)
    };
    Some(match event {
        Event::Click { target } => format!("click:{}", of(target)),
        Event::AccessibilityAction { target, .. } => format!("action:{}", of(target)),
        Event::TextChanged { target, value } => format!("text:{}:{value}", of(target)),
        Event::TextInput { target, text } => format!("typed:{}:{text}", focused(target)),
        // Hosts name a letter's key by either case of the letter.
        Event::KeyDown { target, key: KeyCode::Character(letter), .. } => {
            format!("key:{}:{}", focused(target), letter.to_ascii_lowercase())
        }
        Event::KeyDown { target, key, .. } => format!("key:{}:{key:?}", focused(target)),
        _ => return None,
    })
}

/// What a component does about an arrow key on a radio button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    /// Disables that one.
    Disables,
    /// Removes that one.
    Removes,
    /// Hides that one.
    Hides,
    /// Disables the one after it.
    DisablesNext,
    /// Opens a dialog over the window.
    Opens,
    /// Does nothing yet, and opens the dialog as the one after it gets the
    /// focus.
    OpensOnFocus,
}

/// The dialog of [`Change::Opens`].
struct Dialog;

impl Component for Dialog {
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
        Node::column("dialog", [Node::button("ok", "OK")])
    }
    fn update(&mut self, _: Event) {}
}

/// The commands that close the dialogs of [`Scene::Dialogs`], the lower one's
/// first. The page performs them.
const CLOSE: [CommandId; 2] =
    [CommandId::new("conformance.close-lower"), CommandId::new("conformance.close-upper")];

/// A dialog in the window: it gives Escape to the command of its button, which
/// it does not perform.
struct Asking(usize);

impl Component for Asking {
    type Props = usize;
    type Message = ();
    fn new(level: usize) -> Self {
        Self(level)
    }
    fn props(&self) -> &usize {
        &self.0
    }
    fn set_props(&mut self, level: usize) {
        self.0 = level;
    }
    fn view(&self) -> Node {
        let key = format!("no-{}", self.0);
        let button = Node::button(key, "No").with_command(CLOSE[self.0]);
        let info = AccessibilityInfo::new(AccessibilityRole::Dialog).name("Sure?");
        Node::column("asking", [button]).with_accessibility(info)
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let escape = Shortcut::new(KeyCode::Escape, KeyModifiers::default());
        context.bind_shortcut(CLOSE[self.0], escape);
        self.view()
    }
}

/// The commands of [`Scene::Naming`]: to confirm, and to cancel.
const NAME: [CommandId; 2] =
    [CommandId::new("conformance.confirm"), CommandId::new("conformance.cancel")];

/// What Enter does in a [`Naming`] that destroys something, but at its buttons.
const NOTHING: CommandId = CommandId::new("conformance.nothing");

/// A dialog in the window with a field, a check box and two buttons. Escape
/// cancels, and Enter confirms if that does not destroy something: then it
/// goes to a command that is never enabled, as in the library's `Dialog`.
struct Naming(bool);

impl Component for Naming {
    type Props = bool;
    type Message = ();
    fn new(destroys: bool) -> Self {
        Self(destroys)
    }
    fn props(&self) -> &bool {
        &self.0
    }
    fn set_props(&mut self, destroys: bool) {
        self.0 = destroys;
    }
    fn view(&self) -> Node {
        let [confirm, cancel] = NAME;
        let info = AccessibilityInfo::new(AccessibilityRole::Dialog).name("Name it");
        let asked = [
            Node::text_input("name", ""),
            Node::checkbox("all", "All of them", false),
            Node::button("no", "No").with_command(cancel),
            Node::button("yes", "Yes").with_command(confirm),
        ];
        Node::column("naming", asked).with_accessibility(info)
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        if self.0 {
            context.command(Command::new(NOTHING, "").enabled(false));
        }
        context.bind_shortcut(if self.0 { NOTHING } else { NAME[0] }, Shortcut::ENTER);
        context.bind_shortcut(NAME[1], Shortcut::new(KeyCode::Escape, KeyModifiers::default()));
        self.view()
    }
}

/// A dialog in the window with a drop-down and two buttons, which are the keys
/// Enter and Escape. It records what it hears.
struct Choosing(Probe, usize);

impl Component for Choosing {
    type Props = Probe;
    type Message = ();
    fn new(probe: Probe) -> Self {
        Self(probe, 0)
    }
    fn props(&self) -> &Probe {
        &self.0
    }
    fn set_props(&mut self, probe: Probe) {
        self.0 = probe;
    }
    fn view(&self) -> Node {
        let [confirm, cancel] = NAME;
        let info = AccessibilityInfo::new(AccessibilityRole::Dialog).name("Choose one");
        let asked = [
            Node::select("fruit", ["Apple", "Pear", "Plum"], Some(self.1)),
            Node::button("no", "No").with_command(cancel),
            Node::button("yes", "Yes").with_command(confirm),
        ];
        Node::column("choosing", asked).with_accessibility(info)
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::SelectionChanged { index: Some(index), .. } => {
                self.1 = index;
                self.0.record(format!("chose:{index}"));
            }
            Event::KeyDown { key, .. } => self.0.record(format!("key:{key:?}")),
            _ => {}
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.bind_shortcut(NAME[0], Shortcut::ENTER);
        context.bind_shortcut(NAME[1], Shortcut::new(KeyCode::Escape, KeyModifiers::default()));
        self.view()
    }
}

/// How many radio buttons [`Scene::Rows`] has, and how high each is: three
/// show at a time.
const ROWS: usize = 100;
const ROW: u32 = 48;

/// A component that records what reaches it, for the input suites.
pub(crate) struct Recorder {
    props: (Probe, Scene),
    /// Answers a close request in [`Scene::Unsaved`], and opens the dialog of
    /// [`Change::Opens`] and [`Change::OpensOnFocus`].
    windows: Option<WindowRequests>,
    /// Moves the focus in [`Scene::Moves`].
    input: Option<InputRequests>,
    /// Whether the button was pressed, so nothing keeps the window open.
    saved: bool,
    /// The radio button chosen among several.
    chosen: String,
    /// Whether the key of [`Scene::Changes`] was pressed, or the one that
    /// takes `row-1` away in [`Scene::Moves`].
    changed: bool,
    /// The rows of [`Scene::Rows`] to build.
    range: VirtualRange,
    /// How many of [`Scene::Dialogs`] are open.
    open: usize,
}

impl Recorder {
    /// Opens the dialog of `change`, if that is what is shown.
    fn opens(&self, change: Change) {
        let opens = self.props.1 == Scene::Changes(change);
        if let Some(windows) = self.windows.as_ref().filter(|_| opens) {
            let dialog = Window::new("Dialog", Size::new(160, 96));
            windows.open(Dialog, dialog, Some(WindowId::PRIMARY));
        }
    }

    /// What [`Scene::Changes`] shows.
    fn changes(&self, change: Change) -> Node {
        let did = |what| self.changed && change == what;
        let shown = |key: &&str| *key != "middle" || !did(Change::Removes);
        let radios = ["top", "middle", "bottom"].into_iter().filter(shown).map(|key| {
            let disabled = match key {
                "middle" => did(Change::Disables),
                "bottom" => did(Change::DisablesNext),
                _ => false,
            };
            Node::radio(key, key, self.chosen == key)
                .disabled(disabled)
                .hidden(key == "middle" && did(Change::Hides))
        });
        let choices = Node::column("choices", radios);
        Node::column("root", [Node::button("before", "Before"), choices])
    }

    /// What [`Scene::Rows`] shows.
    fn rows(&self) -> Node {
        let rows = self.range.indices().map(|index| {
            let key = format!("row-{index}");
            Node::radio(&key, &key, self.chosen == key).with_item_index(index)
        });
        let list = Node::virtual_list_with_layout(
            "list",
            VirtualListStyle::new(ROWS, ItemExtent::Fixed(ROW)),
            LayoutStyle::new().width(SizeMode::Fixed(160)).height(SizeMode::Fixed(3 * ROW)),
            rows,
        );
        let buttons = [("before", "Before"), ("after", "After")];
        let [before, after] = buttons.map(|(key, label)| Node::button(key, label));
        Node::column("root", [before, list, after])
    }
}

fn key_of(target: rustnative_core::NodeId) -> String {
    target.local_key().unwrap_or_default()
}

impl Component for Recorder {
    type Props = (Probe, Scene);
    type Message = ();
    fn new(props: (Probe, Scene)) -> Self {
        let chosen = match props.1 {
            Scene::Rows | Scene::Moves => "row-0",
            Scene::Bars => "tab-1",
            _ => "middle",
        };
        let chosen = chosen.to_owned();
        let range = VirtualRange::EMPTY;
        Self {
            props,
            windows: None,
            input: None,
            saved: false,
            chosen,
            changed: false,
            range,
            open: 0,
        }
    }
    fn props(&self) -> &(Probe, Scene) {
        &self.props
    }
    fn set_props(&mut self, props: (Probe, Scene)) {
        self.props = props;
    }
    fn view(&self) -> Node {
        Node::column("unused", [])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (probe, scene) = &self.props;
        probe.rendered("recorder");
        match scene {
            Scene::Focus => Node::column(
                "root",
                [
                    Node::button("first", "First"),
                    Node::text_input("second", ""),
                    Node::button("third", "Third"),
                ],
            ),
            Scene::Lists => {
                let scrolls = ColumnStyle::new().overflow(Overflow::Scroll);
                let high = |height| LayoutStyle::new().height(SizeMode::Fixed(height));
                let rows = (0..8).map(|n| {
                    Node::button_with_layout(format!("row-{n}"), format!("Row {n}"), high(32))
                });
                // Of its own height: a terminal's window may be higher than
                // everything here.
                let page = Node::column_with_layout(
                    "page",
                    [
                        Node::label_with_layout("above", "Above", high(96)),
                        Node::column_with_layout("list", rows, high(160), scrolls),
                    ],
                    high(200),
                    scrolls,
                );
                let bare = ColumnStyle::new().padding(EdgeInsets::all(0));
                Node::column_with_layout("root", [page], LayoutStyle::new(), bare)
            }
            Scene::Choices => {
                let radios = ["top", "middle", "bottom"]
                    .map(|key| Node::radio(key, key, self.chosen == key));
                Node::column(
                    "root",
                    [
                        Node::button("before", "Before"),
                        Node::column("choices", radios),
                        Node::button("after", "After"),
                    ],
                )
            }
            Scene::Changes(change) => {
                self.windows = Some(context.windows());
                self.changes(*change)
            }
            Scene::Rows => self.rows(),
            Scene::Shortcut => {
                context.command(
                    Command::new(SAVE, "Save").shortcut(Shortcut::ctrl(KeyCode::Character('s'))),
                );
                Node::column("root", [Node::text_input("body", "")])
            }
            Scene::Dialogs => {
                for close in CLOSE {
                    context.command(Command::new(close, "Close"));
                }
                let dialogs = (0..self.open).map(|level| {
                    context.child_with_props::<Asking, _>(
                        format!("ask-{level}"),
                        level,
                        Asking::new,
                    )
                });
                let button = Node::button("ask", "Ask");
                Node::column("root", std::iter::once(button).chain(dialogs).collect::<Vec<_>>())
            }
            Scene::Naming | Scene::Destroying => {
                let destroys = *scene == Scene::Destroying;
                let [confirm, cancel] = NAME.map(|id| Command::new(id, "Answer"));
                context.command(if destroys { confirm.shortcut(Shortcut::ENTER) } else { confirm });
                context.command(cancel);
                let naming = context.child_with_props::<Naming, _>("naming", destroys, Naming::new);
                Node::column("root", [Node::button("before", "Before"), naming])
            }
            Scene::Choosing => {
                for command in NAME {
                    context.command(Command::new(command, "Answer"));
                }
                let probe = probe.clone();
                let choosing =
                    context.child_with_props::<Choosing, _>("choosing", probe, Choosing::new);
                Node::column("root", [Node::button("before", "Before"), choosing])
            }
            Scene::Bars => {
                let buttons = |name: &str, role| {
                    let button = |at: usize| {
                        let key = format!("{name}-{at}");
                        let button = Node::button(&key, &key);
                        if role != AccessibilityRole::TabList {
                            return button;
                        }
                        let tab = AccessibilityInfo::new(AccessibilityRole::Tab);
                        button.with_accessibility(
                            tab.name(&key).selected(self.chosen == key).focusable(true),
                        )
                    };
                    (0..3).map(button).collect::<Vec<_>>()
                };
                let bar = |node: Node, role| {
                    node.with_accessibility(AccessibilityInfo::new(role).name("Bar"))
                };
                let (tools, tabs) = (AccessibilityRole::Toolbar, AccessibilityRole::TabList);
                Node::column(
                    "root",
                    [
                        Node::button("before", "Before"),
                        bar(Node::row("tools", buttons("tool", tools)), tools),
                        bar(Node::column("tabs", buttons("tab", tabs)), tabs),
                        Node::button("after", "After"),
                    ],
                )
            }
            Scene::Moves => {
                self.input = Some(context.input());
                let row = |at: usize| {
                    let key = format!("row-{at}");
                    let info = AccessibilityInfo::new(AccessibilityRole::ListItem).name(&key);
                    Node::button(&key, &key).with_accessibility(info.focusable(self.chosen == key))
                };
                let rows = (0..3).filter(|at| *at != 1 || !self.changed);
                let list = AccessibilityInfo::new(AccessibilityRole::List).name("Rows");
                Node::column(
                    "root",
                    [
                        Node::button("before", "Before"),
                        Node::column("list", rows.map(row)).with_accessibility(list),
                        Node::button("after", "After"),
                    ],
                )
            }
            Scene::Width => {
                let width = context.env(&keys::WINDOW_WIDTH);
                probe.record(format!("width:{width}"));
                Node::column("root", [Node::label("width", width.to_string())])
            }
            Scene::Pointer => Node::column(
                "root",
                [Node::column_with_layout(
                    "pad",
                    [],
                    LayoutStyle::new().width(SizeMode::Fixed(160)).height(SizeMode::Fixed(120)),
                    ColumnStyle::new(),
                )
                .with_input(InputInterest::new().pointer())],
            ),
            Scene::Field => Node::column("root", [Node::text_input("field", "ab")]),
            Scene::Editors => Node::column(
                "root",
                ["first", "second"].map(|key| {
                    let info = AccessibilityInfo::new(AccessibilityRole::TextInput);
                    Node::column_with_layout(
                        key,
                        [],
                        LayoutStyle::new().width(SizeMode::Fixed(160)).height(SizeMode::Fixed(32)),
                        ColumnStyle::new(),
                    )
                    .with_accessibility(info.name(key).focusable(true))
                }),
            ),
            Scene::Unsaved => {
                self.windows = Some(context.windows());
                Node::column("root", [Node::button("go", "Go")])
            }
            Scene::Action => Node::column("root", [Node::button("go", "Go")]),
            Scene::Held => {
                let send = Shortcut::ctrl(KeyCode::Enter);
                context.command(Command::new(SAVE, "Send").shortcut(send));
                let all = Node::checkbox("all", "All of them", self.saved);
                Node::column("root", [Node::button("go", "Go"), all])
            }
            Scene::Inert => inert_scene(),
        }
    }
    fn update(&mut self, event: Event) {
        let (probe, scene) = &self.props;
        if *scene == Scene::Inert {
            if let Some(heard) = heard(&event) {
                probe.record(heard);
            }
            return;
        }
        if *scene == Scene::Moves {
            match event {
                Event::FocusGained { target } => probe.record(format!("to:{}", key_of(target))),
                Event::Click { target } => probe.record(format!("click:{}", key_of(target))),
                Event::KeyDown { key: key @ (KeyCode::ArrowDown | KeyCode::ArrowUp), .. } => {
                    let at = self.chosen.trim_start_matches("row-").parse::<usize>().unwrap_or(0);
                    let down = key == KeyCode::ArrowDown;
                    let at = if down { (at + 1).min(2) } else { at.saturating_sub(1) };
                    self.chosen = format!("row-{at}");
                    if let Some(input) = &self.input {
                        input.focus(&self.chosen);
                    }
                }
                // The row with the keyboard goes, and the next one is asked for.
                Event::KeyDown { key: KeyCode::Character('x' | 'X'), .. } => {
                    self.changed = true;
                    "row-2".clone_into(&mut self.chosen);
                    if let Some(input) = &self.input {
                        input.focus(&self.chosen);
                    }
                }
                _ => {}
            }
            return;
        }
        match (*scene, &event) {
            (Scene::Held, Event::Toggled { on, .. }) => {
                self.saved = *on;
                probe.record(format!("checked:{on}"));
                return;
            }
            (Scene::Held, Event::KeyDown { key: KeyCode::Function(2), repeated, .. }) => {
                probe.record(if *repeated { "held" } else { "down" });
                return;
            }
            // What a space bar types is no act of the control.
            (Scene::Held, Event::TextInput { .. }) => return,
            _ => {}
        }
        match event {
            Event::Command { id } if id == SAVE => probe.record("command"),
            Event::Command { id } => {
                probe.record(id.name());
                self.open = self.open.saturating_sub(1);
            }
            Event::KeyDown { key: KeyCode::Escape, .. } => probe.record("key:Escape"),
            Event::TextChanged { value, .. } => probe.record(format!("text:{value}")),
            Event::KeyDown { key: KeyCode::Character(character), .. } => {
                probe.record(format!("key:{character}"));
            }
            Event::KeyDown { target: Some(target), key: KeyCode::ArrowDown, .. }
                if is(target, "middle") =>
            {
                self.changed = true;
                self.opens(Change::Opens);
            }
            Event::FocusGained { target } if is(target, "bottom") => {
                self.opens(Change::OpensOnFocus);
            }
            Event::VisibleRangeChanged { range, .. } => self.range = range,
            Event::Lifecycle(lifecycle) => probe.record(format!("lifecycle:{lifecycle:?}")),
            Event::WindowCloseRequested { window } => {
                probe.record("close");
                if let Some(windows) = self.windows.as_ref().filter(|_| !self.saved) {
                    windows.keep_open(window);
                }
            }
            Event::PointerEnter { target } => probe.record(format!("enter:{}", key_of(target))),
            Event::PointerDown { target, pointer } => {
                let at = pointer.position();
                probe.record(format!("down:{}:{},{}", key_of(target), at.x, at.y));
            }
            Event::PointerUp { target, pointer } => {
                let at = pointer.position();
                probe.record(format!("up:{}:{},{}", key_of(target), at.x, at.y));
            }
            Event::TextInput { target, text } => {
                let key = target.map(key_of).unwrap_or_default();
                probe.record(format!("typed:{key}:{text}"));
            }
            Event::Composition { target, composition: Composition::Started } => {
                probe.record(format!("started:{}", target.map(key_of).unwrap_or_default()));
            }
            Event::Composition { composition: Composition::Committed { text }, .. } => {
                probe.record(format!("committed:{text}"));
            }
            Event::AccessibilityAction { target, action, .. } => {
                probe.record(format!("action:{}:{action:?}", key_of(target)));
            }
            Event::Toggled { target, on: true } => {
                self.chosen = key_of(target);
                probe.record(format!("chose:{}", self.chosen));
            }
            Event::Click { target } if is(target, "ask") => {
                self.open = (self.open + 1).min(CLOSE.len());
            }
            Event::Click { target } if self.props.1 == Scene::Bars => {
                self.chosen = key_of(target);
                probe.record(format!("chose:{}", self.chosen));
            }
            Event::Click { target } if self.props.1 == Scene::Destroying => {
                probe.record(format!("click:{}", key_of(target)));
            }
            Event::Click { target } if is(target, "go") => {
                probe.record("click:go");
                self.saved = *scene == Scene::Unsaved;
            }
            _ => {}
        }
    }
}

/// Runs `script` on a [`Recorder`] showing `scene`; an [`Unsupported`]
/// answer ends the suite as a declared gap, and a suite that runs to the end
/// must not be declared one.
fn run_scene(
    host: &mut impl ConformanceHost,
    suite: &'static str,
    scene: Scene,
    script: impl Fn(&mut dyn Driver, &Probe) -> Result<(), Unsupported>,
) {
    let probe = Probe::default();
    let root = probe.clone();
    let name = host.name();
    let mut outcome = Ok(());
    run(host, window(), move || Recorder::new((root.clone(), scene)), &mut |driver| {
        outcome = script(driver, &probe);
    });
    match outcome {
        Ok(()) => gaps::reached(name, suite),
        Err(Unsupported) => gaps::unreachable(name, suite),
    }
}

fn texts(probe: &Probe) -> Vec<String> {
    probe.events().into_iter().filter(|event| event.starts_with("text:")).collect()
}

/// Tab moves keyboard focus through the focusable controls in order, and
/// Shift+Tab moves it back, as the host reports it.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot press
/// keys or read focus there and the gap is not declared.
pub fn tab_moves_focus_in_order(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "tab_moves_focus_in_order", Scene::Focus, |driver, _| {
        let mut seen = Vec::new();
        for _ in 0..3 {
            driver.press(KeyCode::Tab, KeyModifiers::default())?;
            seen.push(driver.focused()?.unwrap_or_default());
        }
        assert_eq!(seen, ["first", "second", "third"], "{name}: Tab follows the order");
        driver.press(KeyCode::Tab, KeyModifiers { shift: true, ..KeyModifiers::default() })?;
        assert_eq!(driver.focused()?.as_deref(), Some("second"), "{name}: Shift+Tab goes back");
        Ok(())
    });
}

/// Tab scrolls the control it moves to into view, in every container around
/// it, and leaves alone what is seen already.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot press
/// keys there and the gap is not declared.
pub fn tab_scrolls_the_focused_control_into_view(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "tab_scrolls_the_focused_control_into_view", Scene::Lists, |driver, _| {
        // Some hosts scroll to the focus over a few frames.
        let settle = Duration::from_secs(1);
        let offsets =
            |driver: &dyn Driver| (driver.scroll_offset("list"), driver.scroll_offset("page"));
        let start = offsets(driver);
        driver.press(KeyCode::Tab, KeyModifiers::default())?;
        driver.advance(settle);
        assert_eq!(offsets(driver), start, "{name}: the first control was seen already");
        for _ in 0..7 {
            driver.press(KeyCode::Tab, KeyModifiers::default())?;
        }
        driver.advance(settle);
        assert_eq!(driver.focused()?.as_deref(), Some("row-7"), "{name}: the last control");
        let end = offsets(driver);
        assert!(end.0 > start.0, "{name}: the list was scrolled to the last control");
        assert!(end.1 > start.1, "{name}: the page was scrolled to the last control");
        let back = KeyModifiers { shift: true, ..KeyModifiers::default() };
        for _ in 0..7 {
            driver.press(KeyCode::Tab, back)?;
        }
        driver.advance(settle);
        assert_eq!(driver.focused()?.as_deref(), Some("row-0"), "{name}: the first control");
        assert!(offsets(driver).0 < end.0, "{name}: the list was scrolled back to the first");
        Ok(())
    });
}

/// The radio buttons of one container are one stop of Tab, the chosen one,
/// and the arrow keys go from one to the next and choose it.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot press
/// keys or read focus there and the gap is not declared.
pub fn arrows_choose_among_radio_buttons(host: &mut impl ConformanceHost) {
    let name = host.name();
    let suite = "arrows_choose_among_radio_buttons";
    run_scene(host, suite, Scene::Choices, |driver, probe| {
        use KeyCode::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp, Tab};
        // The key, whether Shift is held, and where the keyboard is then.
        let steps = [
            (Tab, false, "before"),
            (Tab, false, "middle"),
            (ArrowDown, false, "bottom"),
            (ArrowRight, false, "top"),
            (ArrowUp, false, "bottom"),
            (ArrowLeft, false, "middle"),
            (Tab, false, "after"),
            (Tab, true, "middle"),
            (ArrowDown, false, "bottom"),
            (Tab, true, "before"),
            (Tab, false, "bottom"),
        ];
        let mut seen = Vec::new();
        for (key, shift, _) in steps {
            driver.press(key, KeyModifiers { shift, ..KeyModifiers::default() })?;
            seen.push(driver.focused()?.unwrap_or_default());
        }
        assert_eq!(
            probe.events(),
            ["bottom", "top", "bottom", "middle", "bottom"].map(|key| format!("chose:{key}")),
            "{name}: an arrow chooses the radio button it goes to, once, and Tab none"
        );
        assert_eq!(
            seen,
            steps.map(|(.., focused)| focused),
            "{name}: Tab stops at the chosen one alone, and arrows go round"
        );
        Ok(())
    });
}

/// An arrow key on a radio button goes by what its component did about the
/// key, as in a browser: from one that was disabled or removed nowhere, past
/// one that was disabled, and nowhere behind a dialog it opened. Behind one it
/// opens as the next gets the focus, that is not chosen.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot press
/// keys or read focus there and the gap is not declared.
pub fn an_arrow_key_follows_what_its_component_did(host: &mut impl ConformanceHost) {
    let name = host.name();
    let suite = "an_arrow_key_follows_what_its_component_did";
    for (change, chosen) in [
        (Change::Disables, None),
        (Change::Removes, None),
        (Change::Hides, Some("bottom")),
        (Change::DisablesNext, Some("top")),
        // Nobody sees what is chosen behind a dialog (U51k review 6).
        (Change::Opens, None),
        (Change::OpensOnFocus, None),
    ] {
        run_scene(host, suite, Scene::Changes(change), |driver, probe| {
            for _ in 0..2 {
                driver.press(KeyCode::Tab, KeyModifiers::default())?;
            }
            let entered = driver.focused()?;
            // First, so that a driver that cannot press it answers for the
            // whole suite: such a host may let Tab in elsewhere.
            driver.press(KeyCode::ArrowDown, KeyModifiers::default())?;
            assert_eq!(entered.as_deref(), Some("middle"), "{name}: Tab enters there");
            let expected: Vec<String> = chosen.iter().map(|key| format!("chose:{key}")).collect();
            assert_eq!(
                probe.events(),
                expected,
                "{name}: an arrow goes among the radio buttons as {change:?} left them"
            );
            if chosen.is_some() {
                assert_eq!(driver.focused()?.as_deref(), chosen, "{name}: {change:?}");
            }
            Ok(())
        });
    }
}

/// Among the radio buttons of a virtual list an arrow key stops at the last
/// one a person sees, whatever the list has built beyond it, and Tab enters at
/// the chosen one, or at the first in view when that one is not built.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot press
/// keys or read focus there and the gap is not declared.
pub fn arrows_stay_among_the_rows_in_view(host: &mut impl ConformanceHost) {
    let name = host.name();
    let suite = "arrows_stay_among_the_rows_in_view";
    run_scene(host, suite, Scene::Rows, |driver, probe| {
        use KeyCode::{ArrowDown, ArrowUp, Tab};
        let walk = |driver: &mut dyn Driver,
                    steps: &[(KeyCode, bool, &str)]|
         -> Result<(), Unsupported> {
            let mut seen = Vec::new();
            for (key, shift, _) in steps {
                driver.press(*key, KeyModifiers { shift: *shift, ..KeyModifiers::default() })?;
                seen.push(driver.focused()?.unwrap_or_default());
            }
            let expected: Vec<&str> = steps.iter().map(|(.., focused)| *focused).collect();
            assert_eq!(seen, expected, "{name}: Tab and the arrows keep to the rows in view");
            Ok(())
        };
        walk(
            driver,
            &[
                (Tab, false, "before"),
                (Tab, false, "row-0"),
                (ArrowDown, false, "row-1"),
                (ArrowDown, false, "row-2"),
                (ArrowDown, false, "row-2"),
                (ArrowUp, false, "row-1"),
                (ArrowUp, false, "row-0"),
                (ArrowUp, false, "row-0"),
            ],
        )?;
        // Five rows on, which every driver can do: the chosen one, which has
        // the keyboard, goes.
        driver.scroll("list", 240);
        walk(
            driver,
            &[
                (Tab, false, "row-5"),
                (ArrowDown, false, "row-6"),
                (ArrowDown, false, "row-7"),
                (ArrowDown, false, "row-7"),
                (Tab, true, "before"),
                (Tab, false, "row-7"),
                (Tab, false, "after"),
            ],
        )?;
        assert_eq!(
            probe.events(),
            [1, 2, 1, 0, 6, 7].map(|row| format!("chose:row-{row}")),
            "{name}: an arrow chooses only what it goes to, and Tab nothing"
        );
        Ok(())
    });
}

/// The buttons of a toolbar and the tabs of a tab list are one stop of Tab
/// each, and the arrow keys go along them: among tabs they choose.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot press
/// keys there and the gap is not declared.
pub fn arrows_go_along_tabs_and_tools(host: &mut impl ConformanceHost) {
    use KeyCode::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp, Tab};
    let name = host.name();
    run_scene(host, "arrows_go_along_tabs_and_tools", Scene::Bars, |driver, probe| {
        let steps = [
            (Tab, false, "before"),
            (Tab, false, "tool-0"),
            (ArrowRight, false, "tool-1"),
            (ArrowRight, false, "tool-2"),
            (ArrowRight, false, "tool-0"),
            (ArrowLeft, false, "tool-2"),
            (Tab, false, "tab-1"),
            (ArrowDown, false, "tab-2"),
            (ArrowDown, false, "tab-0"),
            (ArrowUp, false, "tab-2"),
            (Tab, false, "after"),
            (Tab, true, "tab-2"),
            (Tab, true, "tool-0"),
            (ArrowRight, false, "tool-1"),
            (Tab, true, "before"),
        ];
        let mut seen = Vec::new();
        for (key, shift, _) in steps {
            driver.press(key, KeyModifiers { shift, ..KeyModifiers::default() })?;
            seen.push(driver.focused()?.unwrap_or_default());
        }
        let expected = steps.map(|(.., focused)| focused);
        assert_eq!(seen, expected, "{name}: a bar is one stop, and the arrows go along it");
        assert_eq!(
            probe.events(),
            ["chose:tab-2", "chose:tab-0", "chose:tab-2"],
            "{name}: an arrow chooses a tab, and presses no tool"
        );
        Ok(())
    });
}

/// A component moves the focus itself ([`rustnative_core::InputRequests::focus`]):
/// an arrow key takes it to the row the component says and no further, told
/// once, and Enter and Space click that row, once, and no other. The rows are
/// one stop of Tab. A row that is deleted while it has the focus hands it to
/// the one the component says.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot press
/// these keys there and the gap is not declared.
pub fn a_component_moves_the_focus_along_its_rows(host: &mut impl ConformanceHost) {
    use KeyCode::{ArrowDown, ArrowUp, Enter, Space, Tab};
    let name = host.name();
    let suite = "a_component_moves_the_focus_along_its_rows";
    run_scene(host, suite, Scene::Moves, |driver, probe| {
        let steps: [(KeyCode, &str, &[&str]); 10] = [
            (Tab, "before", &["to:before"]),
            (Tab, "row-0", &["to:row-0"]),
            (ArrowDown, "row-1", &["to:row-1"]),
            (ArrowDown, "row-2", &["to:row-2"]),
            (Enter, "row-2", &["click:row-2"]),
            (Space, "row-2", &["click:row-2"]),
            (ArrowDown, "row-2", &[]),
            (ArrowUp, "row-1", &["to:row-1"]),
            (KeyCode::Character('x'), "row-2", &["to:row-2"]),
            (Tab, "after", &["to:after"]),
        ];
        let mut heard = 0;
        for (step, (key, focused, expected)) in steps.into_iter().enumerate() {
            driver.press(key, KeyModifiers::default())?;
            let events = probe.events();
            let what = format!("{name}: step {step}, {key:?}");
            assert_eq!(events[heard..], *expected, "{what}: once, and at the row it reached");
            assert_eq!(driver.focused()?.as_deref(), Some(focused), "{what}: where the focus is");
            heard = events.len();
        }
        Ok(())
    });
}

/// A command's shortcut, pressed in a focused field, reaches the command
/// and not the field.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot press
/// a shortcut there and the gap is not declared.
pub fn a_shortcut_reaches_its_command_before_the_focused_field(host: &mut impl ConformanceHost) {
    let name = host.name();
    let suite = "a_shortcut_reaches_its_command_before_the_focused_field";
    run_scene(host, suite, Scene::Shortcut, |driver, probe| {
        driver.type_text("body", "x");
        assert_eq!(texts(probe), ["text:x"], "{name}: the field takes typing");
        driver.press(
            KeyCode::Character('s'),
            KeyModifiers { ctrl: true, ..KeyModifiers::default() },
        )?;
        let events = probe.events();
        assert!(events.contains(&"command".to_owned()), "{name}: Ctrl+S ran Save: {events:?}");
        assert_eq!(texts(probe), ["text:x"], "{name}: the field did not take the key: {events:?}");
        // Backends report a letter key as its upper case (`KeyCode::Character('S')`),
        // so the check takes either case (U38 re-review 1: a lower-case-only
        // check let a key that went on to the field pass on Linux).
        assert!(
            !events.iter().any(|event| event.eq_ignore_ascii_case("key:s")),
            "{name}: no key reached the field: {events:?}"
        );
        Ok(())
    });
}

/// Escape closes the dialog on top, wherever the focus is: the component that
/// opened it hears so, though the dialog itself gave the command the key. With
/// none open it is a key like any other.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot press
/// Escape there and the gap is not declared.
pub fn escape_closes_the_dialog_on_top(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "escape_closes_the_dialog_on_top", Scene::Dialogs, |driver, probe| {
        let [lower, upper] = CLOSE.map(CommandId::name);
        for key in ["ask", "ask", "no-1", "no-0"] {
            driver.click(key);
        }
        assert_eq!(probe.events(), [upper, lower], "{name}: the dialogs' buttons");
        driver.click("ask");
        driver.click("ask");
        for heard in [&[upper][..], &[upper, lower], &[upper, lower, "key:Escape"]] {
            driver.press(KeyCode::Escape, KeyModifiers::default())?;
            let events = probe.events();
            assert_eq!(events[2..], *heard, "{name}: what Escape did");
        }
        Ok(())
    });
}

/// Enter confirms a dialog with the focus in a field or at a check box, also on
/// a host whose own check box answers it, and is a button's own key where one
/// has the focus.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot press
/// Enter there and the gap is not declared.
pub fn enter_confirms_the_dialog(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "enter_confirms_the_dialog", Scene::Naming, |driver, probe| {
        let [confirm, cancel] = NAME.map(CommandId::name);
        let mut heard = Vec::new();
        let presses = [("name", confirm), ("all", confirm), ("no", cancel)];
        for (key, runs) in std::iter::once(("before", "")).chain(presses) {
            driver.press(KeyCode::Tab, KeyModifiers::default())?;
            assert_eq!(driver.focused()?.as_deref(), Some(key), "{name}: Tab goes there");
            if runs.is_empty() {
                continue;
            }
            driver.press(KeyCode::Enter, KeyModifiers::default())?;
            heard.push(runs);
            assert_eq!(probe.events(), heard, "{name}: what Enter did at `{key}`");
        }
        Ok(())
    });
}

/// Enter does nothing in a dialog that destroys something but at its buttons,
/// each of which it presses once: not with the focus nowhere, on the page, in a
/// field or at a check box, though the page declares the confirming command
/// with Enter. Escape cancels from everywhere.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot press
/// Enter there and the gap is not declared.
pub fn enter_confirms_what_destroys_at_its_button_alone(host: &mut impl ConformanceHost) {
    let name = host.name();
    let suite = "enter_confirms_what_destroys_at_its_button_alone";
    run_scene(host, suite, Scene::Destroying, |driver, probe| {
        let [confirm, cancel] = NAME.map(CommandId::name);
        let mut heard = Vec::new();
        for (at, enter) in [
            (None, None),
            (Some("before"), None),
            (Some("name"), None),
            (Some("all"), None),
            (Some("no"), Some(cancel)),
            (Some("yes"), Some(confirm)),
        ] {
            // A host may go to the first control by itself at the first key.
            for _ in 0..6 {
                if at.is_none() || driver.focused()?.as_deref() == at {
                    break;
                }
                driver.press(KeyCode::Tab, KeyModifiers::default())?;
            }
            if at.is_some() {
                assert_eq!(driver.focused()?.as_deref(), at, "{name}: Tab goes there");
            }
            driver.press(KeyCode::Enter, KeyModifiers::default())?;
            heard.extend(enter);
            assert_eq!(probe.events(), heard, "{name}: what Enter did at {at:?}");
            driver.press(KeyCode::Escape, KeyModifiers::default())?;
            heard.push(cancel);
            assert_eq!(probe.events(), heard, "{name}: what Escape did at {at:?}");
        }
        Ok(())
    });
}

/// A key pressed while a drop-down's list is open is the list's alone: Escape
/// closes it and Enter chooses from it, and neither answers the dialog that it
/// is in, nor is told to the component. The next Escape is the dialog's.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot open a
/// list there and the gap is not declared.
pub fn an_open_list_takes_the_keys_before_its_dialog(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(
        host,
        "an_open_list_takes_the_keys_before_its_dialog",
        Scene::Choosing,
        |driver, probe| {
            let [_, cancel] = NAME.map(CommandId::name);
            let plain = KeyModifiers::default();
            driver.open_list("fruit")?;
            assert!(driver.list_is_open("fruit")?, "{name}: the list opens");
            let before = probe.events().len();
            driver.press(KeyCode::Escape, plain)?;
            let heard = || probe.events().split_off(before);
            assert_eq!(heard(), [""; 0], "{name}: what Escape did with the list open");
            assert!(!driver.list_is_open("fruit")?, "{name}: Escape closes the list");
            driver.press(KeyCode::Escape, plain)?;
            assert_eq!(heard(), [cancel], "{name}: the next Escape is the dialog's");

            driver.open_list("fruit")?;
            let before = probe.events().len();
            driver.press(KeyCode::ArrowDown, plain)?;
            driver.press(KeyCode::Enter, plain)?;
            let heard = probe.events().split_off(before);
            assert_eq!(heard, ["chose:1"], "{name}: what Enter did with the list open");
            assert!(!driver.list_is_open("fruit")?, "{name}: Enter closes the list");
            Ok(())
        },
    );
}

/// Enter or Space that is held down acts once, at a button, a check box and as
/// a command's shortcut: a host repeats the press, and what it asks for may be
/// to send or to delete.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot hold a
/// key down there and the gap is not declared.
pub fn a_held_enter_or_space_acts_once(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "a_held_enter_or_space_acts_once", Scene::Held, |driver, probe| {
        let none = KeyModifiers::default();
        let ctrl = KeyModifiers { ctrl: true, ..none };
        // Enter at a check box is not every host's.
        let held = [
            ("go", KeyCode::Enter, none, "click:go"),
            ("go", KeyCode::Space, none, "click:go"),
            ("all", KeyCode::Space, none, "checked:true"),
            ("all", KeyCode::Enter, ctrl, "command"),
        ];
        let mut heard = Vec::new();
        for (at, key, modifiers, did) in held {
            if driver.focused()?.as_deref() != Some(at) {
                driver.press(KeyCode::Tab, none)?;
            }
            assert_eq!(driver.focused()?.as_deref(), Some(at), "{name}: Tab goes there");
            driver.hold(key, modifiers)?;
            heard.push(did);
            assert_eq!(probe.events(), heard, "{name}: {key:?} held down at `{at}`");
        }
        Ok(())
    });
}

/// A component hears of a key that is held down again and again, and each time
/// but the first that it is held ([`Event::KeyDown`]): one that sends or deletes
/// answers the first alone.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot hold a
/// key down there and the gap is not declared.
pub fn a_key_that_is_held_down_says_so(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "a_key_that_is_held_down_says_so", Scene::Held, |driver, probe| {
        driver.press(KeyCode::Tab, KeyModifiers::default())?;
        for round in 1..=2 {
            driver.hold(KeyCode::Function(2), KeyModifiers::default())?;
            let heard = ["down", "held", "held", "held"].repeat(round);
            assert_eq!(probe.events(), heard, "{name}: F2 held down");
        }
        Ok(())
    });
}

/// Resizing the window reaches the window width every component reads.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot
/// resize the window there and the gap is not declared.
pub fn a_resize_reaches_the_window_width(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "a_resize_reaches_the_window_width", Scene::Width, |driver, probe| {
        let width = |probe: &Probe| {
            probe
                .events()
                .iter()
                .rev()
                .find_map(|event| event.strip_prefix("width:").and_then(|w| w.parse::<i64>().ok()))
                .unwrap_or(0)
        };
        let before = width(probe);
        driver.resize(Size::new(600, 300))?;
        driver.advance(Duration::from_millis(50));
        let after = width(probe);
        // Within a host unit of what was asked (a terminal's cell is 8 px).
        assert!(
            (after - 600).abs() <= 8 && after != before,
            "{name}: the window width followed the resize ({before}, then {after})"
        );
        Ok(())
    });
}

/// A lifecycle transition the host raises reaches the root component.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot raise
/// lifecycle transitions there and the gap is not declared.
pub fn a_lifecycle_change_reaches_the_root(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "a_lifecycle_change_reaches_the_root", Scene::Width, |driver, probe| {
        driver.lifecycle(Lifecycle::Suspending)?;
        driver.lifecycle(Lifecycle::Resuming)?;
        let seen: Vec<String> =
            probe.events().into_iter().filter(|event| event.starts_with("lifecycle:")).collect();
        assert_eq!(
            seen,
            ["lifecycle:Suspending", "lifecycle:Resuming"],
            "{name}: both transitions, in order"
        );
        Ok(())
    });
}

/// Asking the window to close reaches the root component as a request, and
/// closes the window when the component does not refuse.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot ask
/// the window to close there and the gap is not declared.
pub fn a_close_request_reaches_the_root(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "a_close_request_reaches_the_root", Scene::Width, |driver, probe| {
        let closed = driver.request_close()?;
        let heard = probe.events().iter().filter(|event| *event == "close").count();
        assert_eq!(heard, 1, "{name}: the root heard the close request once");
        assert!(closed, "{name}: nothing kept the window, and it closed");
        Ok(())
    });
}

/// A window its component keeps open ([`WindowRequests::keep_open`]) stays
/// and goes on taking input, and closes once the component lets it (L6-F38).
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot ask
/// the window to close there and the gap is not declared.
pub fn a_refused_close_keeps_the_window(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "a_refused_close_keeps_the_window", Scene::Unsaved, |driver, probe| {
        let closed = driver.request_close()?;
        // A terminal is asked with a key, which the component hears too.
        let heard = || {
            let mut events = probe.events();
            events.retain(|event| !event.starts_with("key:"));
            events
        };
        assert_eq!(heard(), ["close"], "{name}: the component was asked");
        assert!(!closed, "{name}: the window its component keeps stayed open");
        driver.click("go");
        assert_eq!(heard(), ["close", "click:go"], "{name}: the kept window takes input");
        assert!(driver.request_close()?, "{name}: nothing keeps the window now, and it closed");
        Ok(())
    });
}

/// A pointer moving onto a node that takes pointer input enters it.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot hover
/// there and the gap is not declared.
pub fn hovering_enters_the_node(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "hovering_enters_the_node", Scene::Pointer, |driver, probe| {
        driver.hover("pad")?;
        let events = probe.events();
        assert!(
            events.contains(&"enter:pad".to_owned()),
            "{name}: the pad was entered: {events:?}"
        );
        Ok(())
    });
}

/// A drag reports where it started and where it ended, the distance moved.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot drag
/// there and the gap is not declared.
pub fn a_drag_reports_its_movement(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "a_drag_reports_its_movement", Scene::Pointer, |driver, probe| {
        driver.drag("pad", 40, 24)?;
        let events = probe.events();
        let point = |prefix: &str| {
            events.iter().find_map(|event| {
                let (x, y) = event.strip_prefix(prefix)?.split_once(',')?;
                Some((x.parse::<i32>().ok()?, y.parse::<i32>().ok()?))
            })
        };
        let moved = point("down:pad:")
            .zip(point("up:pad:"))
            .map(|(down, up)| (up.0 - down.0, up.1 - down.1));
        assert!(
            moved.is_some_and(|(dx, dy)| (dx - 40).abs() <= 8 && (dy - 24).abs() <= 16),
            "{name}: the drag moved (40, 24), reported {moved:?} in {events:?}"
        );
        Ok(())
    });
}

/// Text composed with an input method lands in the field when committed. A
/// native field owns its input: the component hears of its new text, and of
/// nothing else.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot drive
/// an input method there and the gap is not declared.
pub fn a_composition_commits_into_the_field(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "a_composition_commits_into_the_field", Scene::Field, |driver, probe| {
        driver.compose("field", "nihon", "日本")?;
        let events = probe.events();
        assert_eq!(
            texts(probe).last().map(String::as_str),
            Some("text:ab日本"),
            "{name}: the committed text, not the composition, is in the field: {events:?}"
        );
        assert!(!events.iter().any(|event| event.contains("nihon")), "{name}: {events:?}");
        let raw = |event: &&String| {
            ["started:", "typed:", "committed:"].iter().any(|kind| event.starts_with(kind))
        };
        assert_eq!(events.iter().find(raw), None, "{name}: the text came again: {events:?}");
        Ok(())
    });
}

/// What was typed, and where, in the order it arrived.
fn typed(probe: &Probe) -> Vec<String> {
    probe.events().into_iter().filter(|event| event.starts_with("typed:")).collect()
}

fn updated(text: &str) -> Composition {
    Composition::Updated { text: text.to_owned(), cursor: text.chars().count() }
}

fn committed(text: &str) -> Composition {
    Composition::Committed { text: text.to_owned() }
}

/// Text an input method commits to a node that takes text itself arrives
/// once, also when the input method goes on with the next syllable without
/// saying it started (Hangul), and when it commits with no composition.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot drive
/// an input method there and the gap is not declared.
pub fn composed_text_arrives_once(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "composed_text_arrives_once", Scene::Editors, |driver, probe| {
        driver.press(KeyCode::Tab, KeyModifiers::default())?;
        driver.input_method("first", Composition::Started)?;
        for step in [updated("ㅎ"), updated("한"), committed("한"), updated("글"), committed("글")]
        {
            driver.input_method("first", step)?;
        }
        driver.input_method("first", committed("!"))?;
        assert_eq!(
            typed(probe),
            ["typed:first:한", "typed:first:글", "typed:first:!"],
            "{name}: each committed text once: {:?}",
            probe.events()
        );
        Ok(())
    });
}

/// Moving focus while composing commits what was composed to the node it
/// was composed in, and what the input method says after that goes nowhere: a
/// node without the focus cannot be composed in.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot drive
/// an input method there and the gap is not declared.
pub fn a_focus_move_commits_what_was_composed(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "a_focus_move_commits_what_was_composed", Scene::Editors, |driver, probe| {
        driver.press(KeyCode::Tab, KeyModifiers::default())?;
        driver.input_method("first", Composition::Started)?;
        driver.input_method("first", updated("ni"))?;
        driver.press(KeyCode::Tab, KeyModifiers::default())?;
        assert_eq!(driver.focused()?.as_deref(), Some("second"), "{name}: Tab moved focus");
        // The rest of what was composed, and a composition begun by keys
        // that waited behind the Tab.
        for step in [committed("日"), Composition::Started, updated("hon"), committed("本")] {
            driver.input_method("first", step)?;
        }
        let events = probe.events();
        assert_eq!(
            typed(probe),
            ["typed:first:ni"],
            "{name}: the composed text stays where it was composed: {events:?}"
        );
        let started = events.iter().filter(|event| event.starts_with("started:")).count();
        assert_eq!(started, 1, "{name}: nothing began in a node without the focus: {events:?}");
        Ok(())
    });
}

/// Pasting inserts the clipboard's text after what the field holds.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot paste
/// there and the gap is not declared.
pub fn a_paste_inserts_into_the_field(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "a_paste_inserts_into_the_field", Scene::Field, |driver, probe| {
        driver.paste("field", "cd")?;
        assert_eq!(
            texts(probe).last().map(String::as_str),
            Some("text:abcd"),
            "{name}: the paste was inserted, not substituted: {:?}",
            probe.events()
        );
        Ok(())
    });
}

/// Assistive technology's Invoke reaches the button it was performed on
/// (as the action itself, or as the click the host turns it into).
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot
/// perform accessibility actions there and the gap is not declared.
pub fn an_accessibility_invoke_reaches_the_node(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "an_accessibility_invoke_reaches_the_node", Scene::Action, |driver, probe| {
        driver.accessibility_action("go", AccessibleAction::Invoke)?;
        let events = probe.events();
        let reached =
            events.iter().filter(|e| *e == "action:go:Invoke" || *e == "click:go").count();
        assert_eq!(reached, 1, "{name}: Invoke reached `go` once: {events:?}");
        Ok(())
    });
}

/// Offers `input` to `key`, and returns what that let the component hear.
fn offered(
    driver: &mut dyn Driver,
    probe: &Probe,
    key: &str,
    input: Offer,
) -> Result<Vec<String>, Unsupported> {
    let before = probe.events().len();
    driver.offer(key, input)?;
    Ok(probe.events().split_off(before))
}

/// Offers `input` to `key`, which takes none, and fails if anybody hears of
/// it. A key press at another node, or at none, and the character it types
/// there, are no fault: that is where the host says the keyboard is.
fn nobody_hears(
    name: &str,
    driver: &mut dyn Driver,
    probe: &Probe,
    key: &str,
    input: Offer,
) -> Result<(), Unsupported> {
    let mut heard = offered(driver, probe, key, input)?;
    heard.retain(|event| {
        let mut words = event.split(':');
        let pressed = matches!(words.next(), Some("key" | "typed"));
        let at = words.next().unwrap_or_default();
        !pressed || INERT.iter().any(|(button, field)| [button, field].contains(&&at))
    });
    assert!(heard.is_empty(), "{name}: {input:?} at `{key}` reached nobody: {heard:?}");
    Ok(())
}

/// Whether `events` holds `expected` once.
fn once(events: &[String], expected: &str) -> bool {
    events.iter().filter(|event| event.as_str() == expected).count() == 1
}

/// A click, a key and typed text at a node that is disabled or hidden,
/// itself or through a container, reach nobody, however far the host lets
/// them in; the same input at their enabled twins is heard, before and after.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot offer
/// such input there and the gap is not declared.
pub fn a_disabled_or_hidden_node_takes_no_input(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(host, "a_disabled_or_hidden_node_takes_no_input", Scene::Inert, |driver, probe| {
        let typed = offered(driver, probe, "field", Offer::Text('x'))?;
        assert!(once(&typed, "text:field:x"), "{name}: the field takes text: {typed:?}");
        let pressed = offered(driver, probe, "field", Offer::Key('k'))?;
        assert!(once(&pressed, "key:field:k"), "{name}: the field takes a key: {pressed:?}");
        // The click takes the keyboard out of the field on a host where
        // what a disabled one is refused would be typed there instead.
        let clicked = offered(driver, probe, "go", Offer::Click)?;
        assert!(once(&clicked, "click:go"), "{name}: the button takes a click: {clicked:?}");
        for (button, field) in INERT {
            nobody_hears(name, driver, probe, button, Offer::Click)?;
            nobody_hears(name, driver, probe, button, Offer::Key('k'))?;
            nobody_hears(name, driver, probe, field, Offer::Text('x'))?;
            nobody_hears(name, driver, probe, field, Offer::Key('k'))?;
        }
        let clicked = offered(driver, probe, "go", Offer::Click)?;
        assert!(once(&clicked, "click:go"), "{name}: the button still does: {clicked:?}");
        Ok(())
    });
}

/// Assistive technology's Invoke at a button that is disabled or hidden,
/// itself or through a container, reaches nobody, as an action or as a click;
/// at the enabled one it does, before and after.
///
/// # Panics
///
/// When the guarantee does not hold on the host, or the driver cannot
/// perform accessibility actions there and the gap is not declared.
pub fn a_disabled_or_hidden_node_takes_no_accessibility_action(host: &mut impl ConformanceHost) {
    let name = host.name();
    run_scene(
        host,
        "a_disabled_or_hidden_node_takes_no_accessibility_action",
        Scene::Inert,
        |driver, probe| {
            let takes = |driver: &mut dyn Driver| {
                let heard = offered(driver, probe, "go", Offer::Invoke)?;
                let reached = once(&heard, "action:go") != once(&heard, "click:go");
                assert!(reached, "{name}: the button takes an Invoke: {heard:?}");
                Ok(())
            };
            takes(driver)?;
            for (button, _) in INERT {
                nobody_hears(name, driver, probe, button, Offer::Invoke)?;
            }
            takes(driver)
        },
    );
}
