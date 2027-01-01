//! Input-method composition through every way an event reaches a tree
//! (Task 3.7, L3.6): whatever order a host's composition and focus messages
//! come in, a component's text is what was composed and typed in its nodes,
//! once, and every session it hears start ends once.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use proptest::prelude::*;
use rustnative_core::accessibility::{AccessibilityInfo, AccessibilityRole};
use rustnative_core::inspect::{Recording, RecordingPolicy};
use rustnative_core::{
    Application, CalendarDate, Command, CommandId, Component, ComponentContext, ComponentTree,
    Composition, Control, Event, InputRequest, KeyCode, KeyModifiers, MenuBar, MenuItem, Node,
    NodeId, Size, TreeSnapshot, Window, WindowId,
};

const EDITORS: [&str; 3] = ["first", "second", "third"];

/// How an editor is rendered.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Shown {
    #[default]
    Open,
    ReadOnly,
    Disabled,
    Hidden,
    /// Not rendered.
    Gone,
}

/// What a component that follows the documented contract holds: text from
/// `TextInput`, and the in-progress text of the session it is in.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Editor {
    text: String,
    preedit: Option<String>,
    faults: Vec<String>,
    shown: Shown,
    /// Whether it stops taking text as soon as it is composed in.
    shy: bool,
}

type Editors = Rc<RefCell<BTreeMap<String, Editor>>>;

struct Page {
    editors: Editors,
}

impl Component for Page {
    type Props = Editors;
    type Message = ();
    fn new(editors: Editors) -> Self {
        Self { editors }
    }
    fn props(&self) -> &Editors {
        &self.editors
    }
    fn set_props(&mut self, editors: Editors) {
        self.editors = editors;
    }
    fn view(&self) -> Node {
        let editors = self.editors.borrow();
        let shown = |key: &str| editors.get(key).map_or(Shown::Open, |editor| editor.shown);
        let nodes = EDITORS.into_iter().filter(|key| shown(key) != Shown::Gone).map(|key| {
            Node::column(key, [])
                .disabled(shown(key) == Shown::Disabled)
                .hidden(shown(key) == Shown::Hidden)
                .with_accessibility(
                    AccessibilityInfo::new(AccessibilityRole::TextInput)
                        .read_only(shown(key) == Shown::ReadOnly),
                )
        });
        Node::column("root", std::iter::once(Node::button("again", "Again")).chain(nodes))
    }
    fn update(&mut self, event: Event) {
        let Some(key) = event.target().and_then(NodeId::local_key) else { return };
        if key == "again" {
            return;
        }
        let mut editors = self.editors.borrow_mut();
        let editor = editors.entry(key).or_default();
        match event {
            Event::TextInput { text, .. } => editor.text.push_str(&text),
            Event::Composition { composition, .. } => {
                let composing = editor.preedit.is_some();
                match composition {
                    Composition::Started if composing => {
                        editor.faults.push("started twice".to_owned());
                    }
                    Composition::Started => {
                        editor.preedit = Some(String::new());
                        if editor.shy {
                            editor.shown = Shown::ReadOnly;
                        }
                    }
                    step if !composing => editor.faults.push(format!("{step:?} in no session")),
                    Composition::Updated { text, .. } => editor.preedit = Some(text),
                    Composition::Committed { .. } | Composition::Cancelled => {
                        editor.preedit = None;
                    }
                }
            }
            Event::FocusLost { .. } if editor.preedit.is_some() => {
                editor.faults.push("lost focus while composing".to_owned());
            }
            _ => {}
        }
    }
}

/// The two ways a host hands a tree its events: a backend through an
/// `Application`, and a Live session or a WebAssembly island directly.
enum Host {
    Application(Box<Application>),
    Tree(Box<ComponentTree>),
}

impl Host {
    fn both(editors: impl Fn() -> Editors) -> [(Self, Editors); 2] {
        let (one, two) = (editors(), editors());
        let window = Window::new("ime", Size::new(200, 200));
        [
            (
                Self::Application(Box::new(Application::new(Page::new(Rc::clone(&one)), window))),
                one,
            ),
            (Self::Tree(Box::new(ComponentTree::new(Page::new(Rc::clone(&two))))), two),
        ]
    }

    fn dispatch(&mut self, event: Event) {
        match self {
            Self::Application(application) => application.dispatch(event),
            Self::Tree(tree) => tree.dispatch(event),
        };
    }

    /// The nodes whose input method the host was asked to reset.
    fn resets(&mut self) -> Vec<Option<NodeId>> {
        let requests = match self {
            Self::Application(application) => application.take_input_requests(WindowId::PRIMARY),
            Self::Tree(tree) => tree.take_input_requests(),
        };
        requests
            .into_iter()
            .map(|request| match request {
                InputRequest::EndComposition { node } => node,
                other => panic!("no one asked for {other:?}"),
            })
            .collect()
    }
}

/// One host message. A composition step names the editor it was meant for,
/// which is not always the focused one: hosts deliver late.
#[derive(Debug, Clone)]
enum Step {
    Focus(Option<usize>),
    Start(usize),
    Update(usize, String),
    Commit(usize, String),
    Cancel(usize),
    Type(String),
    /// The application renders an editor another way.
    Show(usize, Shown),
}

fn step() -> impl Strategy<Value = Step> {
    // Mostly one editor, so that most steps are for the focused one.
    let editor = prop_oneof![3 => Just(0), 1 => 1..EDITORS.len()].boxed();
    let text = "[a-cé日😀]{0,3}";
    let shown = prop_oneof![
        3 => Just(Shown::Open),
        1 => Just(Shown::ReadOnly),
        1 => Just(Shown::Disabled),
        1 => Just(Shown::Hidden),
        1 => Just(Shown::Gone),
    ];
    prop_oneof![
        3 => proptest::option::weighted(0.8, editor.clone()).prop_map(Step::Focus),
        3 => editor.clone().prop_map(Step::Start),
        4 => (editor.clone(), text).prop_map(|(at, text)| Step::Update(at, text)),
        3 => (editor.clone(), text).prop_map(|(at, text)| Step::Commit(at, text)),
        1 => editor.clone().prop_map(Step::Cancel),
        1 => text.prop_map(Step::Type),
        1 => (editor, shown).prop_map(|(at, shown)| Step::Show(at, shown)),
    ]
}

fn node(editor: usize) -> NodeId {
    NodeId::from_key(EDITORS[editor])
}

/// The rule, written a second time: what each editor holds.
#[derive(Default)]
struct Model {
    text: [String; 3],
    shown: [Shown; 3],
    focused: Option<usize>,
    /// Whether the focused editor is not there: a render took it away.
    lost: bool,
    session: Option<(usize, String)>,
    /// The editors whose input method the host is asked to reset.
    resets: Vec<usize>,
}

impl Model {
    fn open(&mut self, editor: usize, text: &str) {
        self.finish();
        if self.shown[editor] == Shown::Open {
            self.session = Some((editor, text.to_owned()));
        } else {
            self.resets.push(editor);
        }
    }

    /// What was being composed is committed where it was composed.
    fn finish(&mut self) -> Option<usize> {
        let (editor, text) = self.session.take()?;
        self.text[editor].push_str(&text);
        Some(editor)
    }

    fn typed(&mut self, editor: usize, text: &str) {
        if matches!(self.shown[editor], Shown::Open | Shown::ReadOnly) {
            self.text[editor].push_str(text);
        }
    }

    fn step(&mut self, step: &Step) {
        let session = self.session.as_ref().map(|(editor, _)| *editor);
        match step {
            Step::Focus(next) => {
                if *next != self.focused {
                    let left = self.finish();
                    self.resets.extend(left);
                }
                if *next != self.focused {
                    self.lost = next.is_some_and(|editor| self.shown[editor] == Shown::Gone);
                }
                self.focused = *next;
            }
            // Late: only the focused node can have a session.
            Step::Start(editor) | Step::Update(editor, _) | Step::Commit(editor, _)
                if self.lost || self.focused != Some(*editor) =>
            {
                self.resets.push(*editor);
            }
            Step::Start(editor) => self.open(*editor, ""),
            Step::Update(editor, text) if session == Some(*editor) => {
                self.session = Some((*editor, text.clone()));
            }
            Step::Update(editor, text) => {
                if !text.is_empty() {
                    self.open(*editor, text);
                }
            }
            Step::Commit(editor, text) if session == Some(*editor) => {
                self.session = Some((*editor, text.clone()));
                self.finish();
            }
            Step::Commit(editor, text) => {
                if self.shown[*editor] == Shown::Open {
                    self.typed(*editor, text);
                }
            }
            Step::Cancel(editor) => {
                if session == Some(*editor) {
                    self.session = None;
                }
            }
            Step::Type(text) => {
                if let Some(editor) = self.focused {
                    self.typed(editor, text);
                }
            }
            Step::Show(editor, shown) => {
                let before = std::mem::replace(&mut self.shown[*editor], *shown);
                if self.focused == Some(*editor) && before != *shown {
                    self.lost = *shown == Shown::Gone;
                }
                if session == Some(*editor) && *shown != Shown::Open {
                    self.session = None;
                    self.resets.push(*editor);
                }
            }
        }
    }
}

/// Gives `host` the messages `step` stands for, with `focused` focused.
fn send(host: &mut Host, editors: &Editors, focused: Option<usize>, step: &Step) {
    let compose =
        |editor: usize, composition| Event::Composition { target: Some(node(editor)), composition };
    match step.clone() {
        Step::Focus(next) if next == focused => {}
        Step::Focus(next) => {
            if let Some(previous) = focused {
                host.dispatch(Event::FocusLost { target: node(previous) });
            }
            if let Some(next) = next {
                host.dispatch(Event::FocusGained { target: node(next) });
            }
        }
        Step::Start(editor) => host.dispatch(compose(editor, Composition::Started)),
        Step::Update(editor, text) => {
            let cursor = text.chars().count();
            host.dispatch(compose(editor, Composition::Updated { text, cursor }));
        }
        Step::Commit(editor, text) => {
            host.dispatch(compose(editor, Composition::Committed { text }));
        }
        Step::Cancel(editor) => host.dispatch(compose(editor, Composition::Cancelled)),
        Step::Type(text) => {
            if let Some(editor) = focused {
                host.dispatch(Event::TextInput { target: Some(node(editor)), text });
            }
        }
        Step::Show(editor, shown) => {
            editors.borrow_mut().entry(EDITORS[editor].to_owned()).or_default().shown = shown;
            host.dispatch(Event::Click { target: NodeId::from_key("again") });
        }
    }
}

/// Plays `steps` on both hosts against the model.
fn check(steps: &[Step]) -> Result<(), TestCaseError> {
    for (mut host, editors) in Host::both(Editors::default) {
        let mut model = Model::default();
        for step in steps {
            send(&mut host, &editors, model.focused, step);
            model.step(step);
            let asked = model.resets.drain(..).map(|editor| Some(node(editor)));
            prop_assert_eq!(host.resets(), asked.collect::<Vec<_>>(), "after {:?}", step);
        }
        for (key, text) in EDITORS.into_iter().zip(&model.text) {
            let editor = editors.borrow().get(key).cloned().unwrap_or_default();
            prop_assert_eq!(&editor.faults, &Vec::<String>::new(), "{}", key);
            prop_assert_eq!(&editor.text, text, "{}", key);
        }
        let composing = model.session.map(|(editor, _)| EDITORS[editor]);
        for (key, editor) in &*editors.borrow() {
            prop_assert_eq!(editor.preedit.is_some(), composing == Some(key.as_str()), "{}", key);
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2_000, ..ProptestConfig::default() })]

    #[test]
    fn text_is_what_was_composed_and_typed_whatever_focus_does(
        steps in proptest::collection::vec(step(), 0..40),
    ) {
        check(&steps)?;
    }
}

/// Plays `steps` on both hosts, which must leave the same editors.
fn play(steps: &[Step]) -> BTreeMap<String, Editor> {
    let [one, two] = Host::both(Editors::default).map(|(mut host, editors)| {
        let mut focused = None;
        for step in steps {
            send(&mut host, &editors, focused, step);
            if let Step::Focus(next) = step {
                focused = *next;
            }
        }
        editors.take()
    });
    assert_eq!(one, two, "a tree by itself does as an application's");
    one
}

// H4: the text was dropped, and before that went to the node focus moved to.
#[test]
fn text_being_composed_goes_to_the_node_that_loses_focus() {
    let editors = play(&[
        Step::Focus(Some(0)),
        Step::Start(0),
        Step::Update(0, "ni".to_owned()),
        Step::Focus(Some(1)),
        // The input method answers late, for the node it was composing in.
        Step::Commit(0, "你".to_owned()),
    ]);
    assert_eq!(editors["first"], Editor { text: "ni".to_owned(), ..Editor::default() });
    assert_eq!(editors["second"], Editor::default());
}

#[test]
fn committed_text_arrives_as_text_input_once() {
    let editors = play(&[
        Step::Focus(Some(0)),
        Step::Start(0),
        Step::Commit(0, "日本".to_owned()),
        Step::Type("!".to_owned()),
    ]);
    assert_eq!(editors["first"].text, "日本!");
}

// H3: what an input method goes on composing after it commits a syllable
// was dropped where the host did not start a session for it itself.
#[test]
fn composing_goes_on_after_a_part_was_committed() {
    let editors = play(&[
        Step::Focus(Some(0)),
        Step::Start(0),
        Step::Update(0, "한".to_owned()),
        Step::Commit(0, "한".to_owned()),
        Step::Update(0, "ㄱ".to_owned()),
    ]);
    let expected =
        Editor { text: "한".to_owned(), preedit: Some("ㄱ".to_owned()), ..Editor::default() };
    assert_eq!(editors["first"], expected);
}

// An input method that commits without composing (a dead key, an emoji
// panel) types.
#[test]
fn text_committed_with_no_session_is_typed_in_the_focused_node_alone() {
    let editors = play(&[
        Step::Focus(Some(0)),
        Step::Commit(0, "é".to_owned()),
        Step::Commit(1, "è".to_owned()),
    ]);
    assert_eq!(editors["first"], Editor { text: "é".to_owned(), ..Editor::default() });
    assert_eq!(editors.get("second"), None);
}

#[test]
fn a_node_that_stops_taking_text_stops_composing() {
    for shown in [Shown::ReadOnly, Shown::Disabled, Shown::Hidden, Shown::Gone] {
        let editors = play(&[
            Step::Focus(Some(0)),
            Step::Start(0),
            Step::Update(0, "ni".to_owned()),
            Step::Show(0, shown),
        ]);
        assert_eq!(editors["first"], Editor { shown, ..Editor::default() }, "{shown:?}");
    }
}

/// The container a [`Stage`]'s node is in.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Place {
    #[default]
    Left,
    Right,
    Nowhere,
}

/// What a [`Stage`]'s node is.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// One that draws its own text.
    #[default]
    Editor,
    Field,
    Button,
}

const KEPT: CommandId = CommandId::new("test.kept");

/// A component with one node, and a command, that shows it as `Stage` says.
#[derive(Default, PartialEq, Eq)]
struct Stage {
    place: Place,
    kind: Kind,
    /// Shows it again as soon as it hears that it lost the focus.
    keeps: bool,
    /// Removes it as soon as it hears that its word is over.
    closes: bool,
    heard: Vec<String>,
}

struct Keeper(Rc<RefCell<Stage>>);

impl Component for Keeper {
    type Props = Rc<RefCell<Stage>>;
    type Message = ();
    fn new(stage: Self::Props) -> Self {
        Self(stage)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, stage: Self::Props) {
        self.0 = stage;
    }
    fn view(&self) -> Node {
        let stage = self.0.borrow();
        let info = AccessibilityInfo::new(AccessibilityRole::TextInput);
        let made = || match stage.kind {
            Kind::Editor => Node::column("it", []).with_accessibility(info.clone()),
            Kind::Field => Node::text_input("it", ""),
            Kind::Button => Node::button("it", "It"),
        };
        let held = |place: Place| (stage.place == place).then(made);
        Node::column(
            "root",
            [
                Node::button("again", "Again"),
                Node::column("left", held(Place::Left)),
                Node::column("right", held(Place::Right)),
            ],
        )
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.command(Command::new(KEPT, "Kept"));
        self.view()
    }
    fn update(&mut self, event: Event) {
        let mut stage = self.0.borrow_mut();
        let over = Composition::Cancelled;
        if stage.closes
            && (matches!(&event, Event::TextInput { .. })
                || matches!(&event, Event::Composition { composition, .. } if *composition == over))
        {
            stage.place = Place::Nowhere;
        }
        let said = match event {
            Event::Composition { composition, .. } => match composition {
                Composition::Updated { text, .. } => text,
                step => format!("{step:?}"),
            },
            Event::FocusGained { .. } => "in".to_owned(),
            Event::FocusLost { .. } => {
                if stage.keeps {
                    stage.place = Place::Left;
                }
                "out".to_owned()
            }
            Event::TextInput { text, .. } => format!("typed {text}"),
            Event::KeyDown { .. } => "key".to_owned(),
            Event::Command { .. } => "command".to_owned(),
            _ => return,
        };
        stage.heard.push(said);
    }
}

/// Shows a [`Keeper`], unless it is told not to, and has the same command.
struct Around(Rc<RefCell<Stage>>, Rc<RefCell<bool>>);

impl Component for Around {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        unreachable!("made with its stage")
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("around", [])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.command(Command::new(KEPT, "Kept"));
        let child = (*self.1.borrow()).then(|| {
            context.child_with_props::<Keeper, _>("keeper", Rc::clone(&self.0), Keeper::new)
        });
        Node::column("around", std::iter::once(Node::button("whole", "Whole")).chain(child))
    }
    fn update(&mut self, event: Event) {
        let childs = matches!(event, Event::Composition { target: Some(_), .. });
        assert!(!childs && !matches!(event, Event::FocusLost { .. }), "{event:?}");
        let said = match event {
            Event::Command { .. } => "parent's".to_owned(),
            Event::Composition { composition, .. } => format!("root {composition:?}"),
            Event::TextInput { text, .. } => format!("root typed {text}"),
            _ => return,
        };
        self.0.borrow_mut().heard.push(said);
    }
}

/// A tree with a word open in the focused node of a child component, what the
/// child does, whether it is there, and the node.
struct Open {
    tree: ComponentTree,
    stage: Rc<RefCell<Stage>>,
    there: Rc<RefCell<bool>>,
    it: NodeId,
}

impl Open {
    fn new(kind: Kind) -> Self {
        let stage = Rc::new(RefCell::new(Stage { kind, ..Stage::default() }));
        let there = Rc::new(RefCell::new(true));
        let tree = ComponentTree::new(Around(Rc::clone(&stage), Rc::clone(&there)));
        let mut open = Self { tree, stage, there, it: node(0) };
        open.it = open.find();
        open.tree.dispatch(Event::FocusGained { target: open.it });
        if kind == Kind::Editor {
            open.update("に");
        }
        open
    }

    /// The node, by the id a host knows it by.
    fn find(&self) -> NodeId {
        let shown = TreeSnapshot::from_node(&self.tree.view()).unwrap();
        let it = |id: &NodeId| id.local_key().as_deref() == Some("it");
        shown.nodes().map(|node| node.id).find(it).unwrap()
    }

    fn step(&mut self, composition: Composition) {
        self.tree.dispatch(Event::Composition { target: Some(self.it), composition });
    }

    fn update(&mut self, text: &str) {
        self.step(Composition::Updated { text: text.to_owned(), cursor: 1 });
    }

    /// Renders what `change` makes of the component.
    fn change(&mut self, change: impl FnOnce(&mut Stage)) {
        change(&mut self.stage.borrow_mut());
        self.tree.dispatch(Event::Click { target: NodeId::from_key("again") });
    }

    fn heard(&self) -> Vec<String> {
        std::mem::take(&mut self.stage.borrow_mut().heard)
    }
}

// A removed editor's component went on believing that a word was open in it,
// and that it had the focus: on every host but a browser's client modules.
#[test]
fn a_component_hears_what_its_removed_node_lost_and_hears_it_once() {
    type Say = fn(&mut Open, NodeId);
    let again = NodeId::from_key("again");
    // However the host says where the focus went, as it hears of the removal.
    let says: [(&str, Say); 3] = [
        ("lost", |open, _| _ = open.tree.dispatch(Event::FocusLost { target: open.it })),
        ("adopted", |open, _| open.tree.adopt_focus(None)),
        ("gained", |open, again| _ = open.tree.dispatch(Event::FocusGained { target: again })),
    ];
    for (how, say) in says {
        let mut open = Open::new(Kind::Editor);
        assert_eq!(open.heard(), ["in", "Started", "に"]);
        open.change(|stage| stage.place = Place::Nowhere);
        assert_eq!(open.heard(), ["Cancelled", "out"]);
        open.step(Composition::Cancelled);
        say(&mut open, again);
        open.change(|_| {});
        let told = if how == "gained" { vec!["in"] } else { vec![] };
        assert_eq!(open.heard(), told, "{how}: told again");
        // Shown again, it is a node without the focus.
        open.change(|stage| stage.place = Place::Left);
        assert_eq!(open.find(), open.it, "the same node to a host");
        open.update("late");
        assert!(open.heard().is_empty(), "{how}: nothing is composed without the focus");
        open.tree.dispatch(Event::FocusGained { target: open.it });
        open.tree.dispatch(Event::FocusLost { target: open.it });
        assert_eq!(open.heard(), ["in", "out"], "{how}");
    }

    // A button: the focus alone.
    let mut open = Open::new(Kind::Button);
    open.change(|stage| stage.place = Place::Nowhere);
    assert_eq!(open.heard(), ["in", "out"]);
}

// The read of the mend above: the host takes the focus from an editor with a
// word in it, and the component closes the editor as it hears that word. The
// focus went after that, from a node that was gone, and it heard nothing of it.
#[test]
fn a_component_that_removes_its_editor_at_the_words_end_hears_that_the_focus_went() {
    type Say = fn(&mut Open);
    let says: [(&str, Say); 2] = [
        ("lost", |open| _ = open.tree.dispatch(Event::FocusLost { target: open.it })),
        ("adopted", |open| open.tree.adopt_focus(None)),
    ];
    for (how, say) in says {
        for (word, end) in [
            ("に", &["Committed { text: \"に\" }", "typed に", "out"][..]),
            ("", &["Cancelled", "out"]),
        ] {
            let mut open = Open::new(Kind::Editor);
            open.update(word);
            open.stage.borrow_mut().closes = true;
            open.heard();
            say(&mut open);
            assert_eq!(open.heard(), end, "{how}, with {word:?}");
            // Once, and it is a node without the focus when it is shown again.
            say(&mut open);
            open.change(|stage| (stage.closes, stage.place) = (false, Place::Left));
            open.update("late");
            assert!(open.heard().is_empty(), "{how}, with {word:?}: told again");
        }
    }
    // One that is removed later had been told, and a host may say it twice.
    let mut open = Open::new(Kind::Button);
    open.tree.dispatch(Event::FocusLost { target: open.it });
    open.change(|stage| stage.place = Place::Nowhere);
    open.tree.dispatch(Event::FocusLost { target: open.it });
    assert_eq!(open.heard(), ["in", "out"]);
}

#[test]
fn a_node_that_moved_keeps_its_word_and_the_focus() {
    let mut open = Open::new(Kind::Editor);
    open.heard();
    open.change(|stage| stage.place = Place::Right);
    assert_eq!(open.find(), open.it);
    open.update("にほ");
    assert_eq!(open.heard(), ["にほ"]);
}

#[test]
fn nobody_hears_of_a_node_that_went_with_its_component() {
    let mut open = Open::new(Kind::Editor);
    open.heard();
    *open.there.borrow_mut() = false;
    open.tree.dispatch(Event::Click { target: NodeId::from_key("whole") });
    open.step(Composition::Cancelled);
    open.tree.dispatch(Event::FocusLost { target: open.it });
    assert!(open.heard().is_empty(), "its component is gone");
}

// The host sees one change, or none: what had the focus has it still.
#[test]
fn a_node_shown_again_at_once_is_composed_in_where_the_host_left_the_focus() {
    let mut open = Open::new(Kind::Editor);
    open.stage.borrow_mut().keeps = true;
    open.heard();
    open.change(|stage| stage.place = Place::Nowhere);
    assert_eq!(open.heard(), ["Cancelled", "out"]);
    assert_eq!(open.find(), open.it);
    open.step(Composition::Cancelled);
    assert!(open.heard().is_empty(), "the old word's end is none of a new one");
    open.update("ほ");
    open.step(Composition::Committed { text: "本".to_owned() });
    assert_eq!(open.heard(), ["in", "Started", "ほ", "Committed { text: \"本\" }", "typed 本"]);
    // Each time it is removed, and no more often.
    open.change(|stage| stage.place = Place::Nowhere);
    assert_eq!(open.heard(), ["out"]);
}

// So it is of what a person types without composing it, and of a key.
#[test]
fn a_node_shown_again_at_once_hears_that_it_has_the_focus_before_a_key_or_text() {
    let text = |target| Event::TextInput { target, text: "a".to_owned() };
    let key = |target| Event::key_down(target, KeyCode::Character('a'), KeyModifiers::default());
    for (kind, event, heard) in [
        (Kind::Editor, text as fn(_) -> _, &["in", "typed a"][..]),
        (Kind::Editor, key, &["in", "key"]),
        (Kind::Button, key, &["in", "key"]),
        // Its text is its own, and comes as a change.
        (Kind::Field, text, &["in"]),
        (Kind::Field, key, &["in", "key"]),
    ] {
        let mut open = Open::new(kind);
        open.stage.borrow_mut().keeps = true;
        open.change(|stage| stage.place = Place::Nowhere);
        open.heard();
        open.tree.dispatch(event(Some(open.it)));
        assert_eq!(open.heard(), heard);
    }
}

// While the node was gone a word was begun in no node: it stayed open beside
// the node's own, or ended only once the node had heard of the focus.
#[test]
fn a_word_at_the_windows_root_ends_before_a_node_shown_again_has_the_focus() {
    type Say = Box<dyn FnOnce(Option<NodeId>) -> Event>;
    let step = |composition| move |target| Event::Composition { target, composition };
    let updated = |text: &str| Composition::Updated { text: text.to_owned(), cursor: 1 };
    let key = |target| Event::key_down(target, KeyCode::Character('a'), KeyModifiers::default());
    for (word, end) in [
        ("か", &["root Committed { text: \"か\" }", "root typed か"][..]),
        ("", &["root Cancelled"]),
    ] {
        // The input method is in the node by now, or it is still at the root.
        let says: [(Kind, Say, &[&str], bool); 6] = [
            (Kind::Editor, Box::new(step(updated("ほ"))), &["in", "Started", "ほ"], false),
            (Kind::Editor, Box::new(step(Composition::Started)), &["in", "Started"], false),
            (
                Kind::Editor,
                Box::new(step(Composition::Committed { text: "本".to_owned() })),
                &["in", "typed 本"],
                false,
            ),
            (
                Kind::Editor,
                Box::new(|target| Event::TextInput { target, text: "a".to_owned() }),
                &["in", "typed a"],
                true,
            ),
            (Kind::Editor, Box::new(key), &["in", "key"], true),
            (Kind::Button, Box::new(key), &["in", "key"], true),
        ];
        // Under Miri the last two for the second word.
        let from = if cfg!(miri) && word.is_empty() { 4 } else { 0 };
        for (kind, say, then, reset) in says.into_iter().skip(from) {
            let mut open = Open::new(kind);
            open.stage.borrow_mut().keeps = true;
            open.change(|stage| stage.place = Place::Nowhere);
            open.tree.dispatch(step(Composition::Started)(None));
            open.tree.dispatch(step(updated(word))(None));
            open.heard();
            open.tree.take_input_requests();
            open.tree.dispatch(say(Some(open.it)));
            assert_eq!(open.heard(), [end, then].concat(), "{word:?}");
            let resets = open.tree.take_input_requests();
            let asked = [InputRequest::EndComposition { node: None }];
            assert_eq!(resets, asked[..usize::from(reset)], "{word:?}, {then:?}");
        }
    }
}

// The host's word that the node has the focus comes when a render has taken
// the node away, which the host has not seen.
#[test]
fn a_node_that_was_gone_as_it_got_the_focus_hears_of_it_once_it_is_shown() {
    let mut open = Open::new(Kind::Button);
    open.stage.borrow_mut().kind = Kind::Editor;
    open.tree.dispatch(Event::FocusLost { target: open.it });
    open.change(|stage| stage.place = Place::Nowhere);
    open.heard();
    open.tree.dispatch(Event::FocusGained { target: open.it });
    open.change(|stage| stage.place = Place::Left);
    assert!(open.heard().is_empty(), "nothing says yet that the host has it there");
    open.update("に");
    assert_eq!(open.heard(), ["in", "Started", "に"]);
    open.change(|stage| stage.place = Place::Nowhere);
    assert_eq!(open.heard(), ["Cancelled", "out"]);
    // Or the host says it itself, as one that reports where the focus is.
    open.tree.dispatch(Event::FocusGained { target: open.it });
    open.change(|stage| stage.place = Place::Left);
    open.tree.adopt_focus(Some(open.it));
    assert_eq!(open.heard(), ["in"]);
}

// A menu goes by where the person was working, and no event says where: its
// command is the nearest component's that has it.
#[test]
fn a_menu_finds_the_command_of_a_node_shown_again_at_once() {
    let stage = Rc::new(RefCell::new(Stage { keeps: true, ..Stage::default() }));
    let menu = MenuBar::new([MenuItem::submenu(
        "edit",
        "Edit",
        [MenuItem::command("edit-kept", "Kept", KEPT)],
    )]);
    let mut application = Application::new(
        Around(Rc::clone(&stage), Rc::new(RefCell::new(true))),
        Window::new("Kept", Size::new(300, 200)).with_menu(menu),
    );
    let shown = TreeSnapshot::from_node(&application.view()).unwrap();
    let it = |id: &NodeId| id.local_key().as_deref() == Some("it");
    let target = shown.nodes().map(|node| node.id).find(it).unwrap();
    let item = NodeId::from_key("edit-kept");
    let choose = Event::MenuAction { window: WindowId::PRIMARY, item };
    application.dispatch(Event::FocusGained { target });
    application.dispatch(choose.clone());
    stage.borrow_mut().place = Place::Nowhere;
    application.dispatch(Event::Click { target: NodeId::from_key("again") });
    application.dispatch(choose);
    assert_eq!(stage.borrow().heard, ["in", "command", "out", "command"]);
}

// One step can be several events, and a component that hears the first may
// render a tree the next no longer holds in.
#[test]
fn a_node_that_refuses_text_once_composed_in_hears_no_more_of_it() {
    let shy = || Editor { shy: true, ..Editor::default() };
    let editors = || Rc::new(RefCell::new(BTreeMap::from([("first".to_owned(), shy())])));
    for (mut host, editors) in Host::both(editors) {
        send(&mut host, &editors, None, &Step::Focus(Some(0)));
        send(&mut host, &editors, Some(0), &Step::Update(0, "ni".to_owned()));
        let expected = Editor { shown: Shown::ReadOnly, ..shy() };
        assert_eq!(editors.borrow()["first"], expected);
        assert_eq!(host.resets(), [Some(node(0))]);
    }
}

// U36 R1: what an input method said before it heard of the focus move opened
// a session in the node focus had left, which nothing ended.
#[test]
fn a_node_without_the_focus_cannot_be_composed_in() {
    for (mut host, editors) in Host::both(Editors::default) {
        send(&mut host, &editors, None, &Step::Focus(Some(0)));
        send(&mut host, &editors, Some(0), &Step::Focus(Some(1)));
        let late = [
            Step::Start(0),
            Step::Update(0, "ni".to_owned()),
            Step::Commit(0, "日".to_owned()),
            Step::Cancel(0),
        ];
        for step in &late {
            send(&mut host, &editors, Some(1), step);
        }
        assert!(editors.borrow().values().all(|editor| *editor == Editor::default()));
        assert_eq!(host.resets(), [Some(node(0)); 3], "the host is told to let go of it");
    }
}

/// Keeps what it hears of the one node it shows.
struct Field(Node, Rc<RefCell<Vec<Event>>>);

impl Component for Field {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        unreachable!("made with its node")
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("root", [self.0.clone()])
    }
    fn update(&mut self, event: Event) {
        self.1.borrow_mut().push(event);
    }
}

// U36 R2: a browser's composition events, and the characters Windows posts
// to a text box of several lines, gave the same text a second time.
#[test]
fn a_native_text_control_reports_its_text_as_a_change_alone() {
    let date = CalendarDate::new(2026, 12, 24).unwrap();
    for field in [
        Node::text_input("first", ""),
        Node::control("first", Control::MultilineText { value: String::new() }),
        Node::control("first", Control::Spinner { value: 1, min: 0, max: 9 }),
        Node::control("first", Control::DatePicker { date }),
    ] {
        let heard = Rc::<RefCell<Vec<Event>>>::default();
        let mut tree = ComponentTree::new(Field(field.clone(), Rc::clone(&heard)));
        let target = node(0);
        tree.dispatch(Event::FocusGained { target });
        for event in composed() {
            tree.dispatch(event);
        }
        tree.dispatch(Event::TextInput { target: Some(target), text: "日本".to_owned() });
        let changed = Event::TextChanged { target, value: "日本".to_owned() };
        tree.dispatch(changed.clone());
        assert_eq!(*heard.borrow(), [Event::FocusGained { target }, changed], "{field:?}");
        assert_eq!(tree.take_input_requests(), [], "its input method is its own");
    }
}

// U36 R3: a tree put behind a field that already had the focus did not know
// it, and dropped what was typed there.
#[test]
fn a_tree_that_takes_over_a_focused_node_goes_on_composing_in_it() {
    for (mut host, editors) in Host::both(Editors::default) {
        let adopt = |host: &mut Host, node| match host {
            Host::Application(application) => application.adopt_focus(WindowId::PRIMARY, node),
            Host::Tree(tree) => tree.adopt_focus(node),
        };
        adopt(&mut host, Some(node(0)));
        send(&mut host, &editors, Some(0), &Step::Update(0, "に".to_owned()));
        // Adopted again, as by a connection made anew: nothing changed.
        adopt(&mut host, Some(node(0)));
        assert_eq!(editors.borrow()["first"].preedit.as_deref(), Some("に"));
        send(&mut host, &editors, Some(0), &Step::Commit(0, "日".to_owned()));
        assert_eq!(editors.borrow()["first"].text, "日");
        send(&mut host, &editors, Some(0), &Step::Update(0, "本".to_owned()));
        // The focus had gone by the time it was adopted.
        adopt(&mut host, None);
        let expected = Editor { text: "日本".to_owned(), ..Editor::default() };
        assert_eq!(editors.borrow()["first"], expected);
        // A node the tree does not have is none of its own.
        adopt(&mut host, Some(NodeId::from_key("elsewhere")));
        assert_eq!(editors.borrow().len(), 1);
    }
}

// A host whose input method lost the text while the node kept the focus.
#[test]
fn a_composition_its_host_ends_is_committed_once_with_the_focus_where_it_was() {
    let (mut application, editors) = application();
    application.dispatch(Event::FocusGained { target: node(0) });
    let composing = |text: &str| Event::Composition {
        target: Some(node(0)),
        composition: Composition::Updated { text: text.to_owned(), cursor: 1 },
    };
    application.dispatch(composing("日"));
    assert!(application.end_composition(WindowId::PRIMARY));
    let expected = Editor { text: "日".to_owned(), ..Editor::default() };
    assert_eq!(editors.borrow()["first"], expected);
    assert!(!application.end_composition(WindowId::PRIMARY), "nothing is composed now");
    assert_eq!(editors.borrow()["first"], expected);
    // The focus stayed: it goes on composing there.
    application.dispatch(composing("本"));
    assert_eq!(editors.borrow()["first"].preedit.as_deref(), Some("本"));
}

fn application() -> (Application, Editors) {
    let editors = Editors::default();
    let page = Page::new(Rc::clone(&editors));
    (Application::new(page, Window::new("ime", Size::new(200, 200))), editors)
}

fn replayed(recording: &Recording) -> String {
    let (mut application, editors) = application();
    recording.replay(&mut application, WindowId::PRIMARY, |_, _| {}).unwrap();
    editors.take().remove("first").unwrap_or_default().text
}

/// Written by hand in the shape a Windows build before U36 recorded: that
/// backend sent the committed text as a `TextInput` of its own, and a
/// composition's steps are not replayed.
#[test]
fn a_recording_made_before_u36_delivers_committed_text_once() {
    let recording: Recording =
        serde_json::from_str(include_str!("fixtures/inspect/recording-v1-windows-ime.json"))
            .unwrap();
    assert_eq!(replayed(&recording), "日本");
}

/// Records `events` in the first editor, focused.
fn recorded(policy: RecordingPolicy, events: impl IntoIterator<Item = Event>) -> Recording {
    let (mut application, _) = application();
    application.dispatch(Event::FocusGained { target: node(0) });
    application.start_recording(policy);
    for event in events {
        application.dispatch(event);
    }
    application.stop_recording().unwrap()
}

fn composed() -> [Event; 3] {
    let target = Some(node(0));
    [
        Composition::Started,
        Composition::Updated { text: "ni".to_owned(), cursor: 2 },
        Composition::Committed { text: "日本".to_owned() },
    ]
    .map(|composition| Event::Composition { target, composition })
}

// H1: the text was in no input of the recording.
#[test]
fn a_recorded_composition_delivers_its_text_once_when_replayed() {
    let recording = recorded(RecordingPolicy::default().reveal("first"), composed());
    assert_eq!(replayed(&recording), "日本");
    // As does one that a focus move committed.
    let [started, updated, _] = composed();
    let left = Event::FocusLost { target: node(0) };
    let policy = RecordingPolicy::default().reveal("first");
    assert_eq!(replayed(&recorded(policy, [started, updated, left])), "ni");
}

#[test]
fn composed_text_is_withheld_from_a_recording_as_typed_text_is() {
    for policy in [
        RecordingPolicy::default(),
        RecordingPolicy::default().reveal("first"),
        RecordingPolicy::default().redact("first"),
    ] {
        let typed = Event::TextInput { target: Some(node(0)), text: "日本".to_owned() };
        let typed = recorded(policy.clone(), [typed]);
        let composed = recorded(policy, composed());
        assert_eq!(composed.inputs.last().unwrap().event, typed.inputs[0].event);
        let steps = serde_json::to_string(&composed.inputs[..composed.inputs.len() - 1]).unwrap();
        assert!(!steps.contains("ni") && !steps.contains("日本"), "{steps}");
    }
}
