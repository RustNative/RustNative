//! What a component sets on the output of a child it composes
//! (`context.child::<PayForm>("pay").disabled(self.sending)`) lasts: until
//! it renders again and sets something else, however often the child renders
//! alone in between, and whatever the child's own render sets.

#![cfg(feature = "markup")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use rustnative_core::{
    ColorScheme, Command, CommandId, Component, ComponentContext, ComponentTree, EnvKey, Event,
    ItemExtent, Node, NodeId, VirtualListStyle, classes, keys,
};

/// What a [`Form`] reads: a change of it renders the forms, and no one else.
const TICK: EnvKey<u32> = EnvKey::new("test.tick", || 0);

/// What of a form a tick changes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Changes {
    /// What is in its root.
    Below,
    /// Its root: a button's text.
    Root,
    /// Whether the button in its root is disabled.
    Button,
    /// Whether its root is disabled.
    Disabled,
    /// Whether its root is hidden.
    Hidden,
    /// The kind of its root, and its key.
    Kind,
    /// What is in its root, which has a style for the dark.
    Styled,
}

struct Form(Changes);

impl Component for Form {
    type Props = Changes;
    type Message = ();
    fn new(changes: Changes) -> Self {
        Self(changes)
    }
    fn props(&self) -> &Changes {
        &self.0
    }
    fn set_props(&mut self, changes: Changes) {
        self.0 = changes;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let tick = context.env(&TICK);
        let form = |text: String| Node::column("form", [Node::button("pay", text)]);
        match self.0 {
            Changes::Below => form(format!("Pay {tick}")),
            Changes::Styled => form(format!("Pay {tick}")).with_class(classes!("dark:opacity-50")),
            Changes::Root => Node::button("pay", format!("Pay {tick}")),
            Changes::Button => {
                Node::column("form", [Node::button("pay", "Pay").disabled(tick % 2 == 1)])
            }
            Changes::Disabled => form("Pay".to_owned()).disabled(tick % 2 == 1),
            Changes::Hidden => form("Pay".to_owned()).hidden(tick.is_multiple_of(2)),
            Changes::Kind if tick.is_multiple_of(2) => form("Pay".to_owned()),
            Changes::Kind => Node::button("pay", "Pay"),
        }
    }
}

/// What the screen sets on its form.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Sets {
    Nothing,
    Disabled,
    Opacity,
    Class,
    Shown,
    Hidden,
    Enabled,
    HiddenAndDisabled,
    /// A name from a node of the screen's own.
    Labelled,
    ReadOnly,
}

impl Sets {
    fn on(self, node: Node) -> Node {
        match self {
            Self::Nothing => node,
            Self::Disabled => node.disabled(true),
            Self::Opacity => node.with_opacity(0.5),
            Self::Class => node.with_class(classes!("bg-black md:opacity-50")),
            Self::Shown => node.hidden(false),
            Self::Hidden => node.hidden(true),
            Self::Enabled => node.disabled(false),
            Self::HiddenAndDisabled => node.hidden(true).disabled(true),
            Self::Labelled => {
                let info = node.accessibility().clone().labelled_by("title");
                node.with_accessibility(info)
            }
            Self::ReadOnly => {
                let info = node.accessibility().clone().read_only(true);
                node.with_accessibility(info)
            }
        }
    }
}

/// How the form comes into the screen's output.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    /// In a column.
    Column,
    /// As the screen's own output, and that as its parent's.
    Own,
    /// In a list, as its third row.
    List,
    /// Given to a card, which shows it inside its own.
    Card,
    /// Given to a card, and it is the card that sets it.
    InCard,
    /// Given to a card that shows it as its own output.
    Passed,
    /// The same until the card renders alone, which then has it in its own.
    PassedAtFirst,
    /// Within a frame, which gives it as its own output.
    Framed,
}

#[derive(Clone, PartialEq)]
struct Setup {
    changes: Changes,
    sets: Sets,
    place: Place,
    /// Whether another component of the window declares a style.
    styled: bool,
}

struct Screen(Setup);

impl Component for Screen {
    type Props = Setup;
    type Message = ();
    fn new(setup: Setup) -> Self {
        Self(setup)
    }
    fn props(&self) -> &Setup {
        &self.0
    }
    fn set_props(&mut self, setup: Setup) {
        self.0 = setup;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let Setup { changes, sets, place, .. } = self.0;
        let form = match place {
            Place::Framed => Node::label("none", ""),
            _ => context.child_with_props::<Form, _>("form", changes, Form::new),
        };
        match place {
            Place::Column => Node::column("screen", [Node::label("title", "Pay"), sets.on(form)]),
            Place::Own => sets.on(form),
            Place::List => Node::virtual_list(
                "rows",
                VirtualListStyle::new(10, ItemExtent::Fixed(20)),
                [sets.on(form).with_item_index(3)],
            ),
            Place::Card => {
                let given = Content(vec![sets.on(form)], Sets::Nothing, 0);
                context.child_with_props::<Card, _>("card", given, Card::new)
            }
            Place::InCard => {
                let given = Content(vec![form], sets, 0);
                context.child_with_props::<Card, _>("card", given, Card::new)
            }
            Place::Passed | Place::PassedAtFirst => {
                let until = if place == Place::Passed { u32::MAX } else { 1 };
                let given = Content(vec![sets.on(form)], Sets::Nothing, until);
                context.child_with_props::<Card, _>("card", given, Card::new)
            }
            Place::Framed => Node::column(
                "screen",
                [sets.on(context.child_with_props::<Frame, _>("frame", changes, Frame::new))],
            ),
        }
    }
}

/// Gives a form's output as its own.
struct Frame(Changes);

impl Component for Frame {
    type Props = Changes;
    type Message = ();
    fn new(changes: Changes) -> Self {
        Self(changes)
    }
    fn props(&self) -> &Changes {
        &self.0
    }
    fn set_props(&mut self, changes: Changes) {
        self.0 = changes;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.child_with_props::<Form, _>("form", self.0, Form::new)
    }
}

/// What a card is given, what it sets on it, and the tick of [`CARDS`] until
/// which it shows it with nothing of its own.
#[derive(Clone, PartialEq)]
struct Content(Vec<Node>, Sets, u32);

/// How often the cards alone render.
const CARDS: EnvKey<u32> = EnvKey::new("test.cards", || 0);

/// Shows what it is given.
struct Card(Content);

impl Component for Card {
    type Props = Content;
    type Message = ();
    fn new(content: Content) -> Self {
        Self(content)
    }
    fn props(&self) -> &Content {
        &self.0
    }
    fn set_props(&mut self, content: Content) {
        self.0 = content;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let tick = context.env(&CARDS);
        let Content(nodes, sets, passes_until) = &self.0;
        if tick < *passes_until {
            return sets.on(nodes[0].clone());
        }
        Node::column(
            "card",
            std::iter::once(Node::label("tick", tick.to_string()))
                .chain(nodes.iter().map(|node| sets.on(node.clone()))),
        )
    }
}

struct Window(Setup);

impl Component for Window {
    type Props = Setup;
    type Message = ();
    fn new(setup: Setup) -> Self {
        Self(setup)
    }
    fn props(&self) -> &Setup {
        &self.0
    }
    fn set_props(&mut self, setup: Setup) {
        self.0 = setup;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let screen = context.child_with_props::<Screen, _>("screen", self.0.clone(), Screen::new);
        let title = Node::label("title", "Shop");
        let title = if self.0.styled { title.with_class(classes!("opacity-75")) } else { title };
        Node::column("window", [title, screen])
    }
}

fn window(changes: Changes, sets: Sets, place: Place, styled: bool) -> ComponentTree {
    ComponentTree::new(Window::new(Setup { changes, sets, place, styled }))
}

/// `view` as text, with keys for identities, which two windows count apart.
fn shape(view: &Node) -> String {
    let text = format!("{view:?}");
    let mut names = Vec::new();
    view.visit(&mut |node, _, _| {
        names.push((format!("{:?}", node.id()), node.id().local_key().unwrap_or_default()));
    });
    names.iter().fold(text, |text, (id, key)| text.replace(id, key))
}

/// The form's root in the window's view.
fn form(tree: &ComponentTree) -> Node {
    let mut found = None;
    tree.view().visit(&mut |node, _, _| {
        let key = node.id().local_key();
        if found.is_none() && matches!(key.as_deref(), Some("form" | "pay")) {
            found = Some(node.clone());
        }
    });
    found.expect("the form is in the window")
}

fn pay(tree: &ComponentTree) -> NodeId {
    let mut found = None;
    tree.view().visit(&mut |node, _, _| {
        if node.id().local_key().as_deref() == Some("pay") {
            found = Some(node.id());
        }
    });
    found.expect("the button is in the window")
}

/// Who rendered last, and why.
fn rendered(tree: &ComponentTree) -> Vec<(String, String)> {
    tree.last_render_log()
        .iter()
        .map(|record| {
            let name = record.path.rsplit('/').next().unwrap_or("").to_owned();
            (name, record.cause.to_string())
        })
        .collect()
}

/// A person who has pressed Pay cannot press it again while the screen is
/// sending, whatever renders in the form meanwhile.
#[test]
fn a_form_its_screen_disabled_takes_no_press_after_it_rendered_alone() {
    for changes in [Changes::Below, Changes::Root] {
        let mut tree = window(changes, Sets::Disabled, Place::Column, false);
        assert!(!tree.dispatch(Event::Click { target: pay(&tree) }), "{changes:?}, at first");
        for tick in 1..4 {
            tree.set_environment(&TICK, tick);
            assert!(form(&tree).is_disabled(), "{changes:?}, tick {tick}");
            assert!(!tree.dispatch(Event::Click { target: pay(&tree) }), "{changes:?}, {tick}");
        }
    }
}

/// Nor can a person change what the screen made read only.
#[test]
fn a_form_its_screen_made_read_only_hears_of_no_change_after_it_rendered_alone() {
    for (sets, heard) in [(Sets::ReadOnly, false), (Sets::Nothing, true)] {
        let mut tree = window(Changes::Root, sets, Place::Column, false);
        for tick in 0..4 {
            tree.set_environment(&TICK, tick);
            let event = Event::TextChanged { target: pay(&tree), value: "2".to_owned() };
            assert_eq!(tree.dispatch(event), heard, "{sets:?}, tick {tick}");
        }
    }
}

/// The same for how it looks.
#[test]
fn a_form_its_screen_faded_stays_faded_after_it_rendered_alone() {
    for changes in [Changes::Below, Changes::Root] {
        let mut tree = window(changes, Sets::Opacity, Place::Column, false);
        for tick in 0..4 {
            tree.set_environment(&TICK, tick);
            let opacity = form(&tree).opacity();
            assert!((opacity - 0.5).abs() < 0.001, "{changes:?}, tick {tick}: {opacity}");
        }
    }
}

/// A style anywhere in the window lets nothing go of what a parent set.
#[test]
fn what_a_screen_set_on_its_form_is_there_in_a_window_with_a_style() {
    let mut tree = window(Changes::Below, Sets::Disabled, Place::Column, true);
    for tick in 0..3 {
        tree.set_environment(&TICK, tick);
        assert!(form(&tree).is_disabled(), "tick {tick}");
    }
    // And its own class, the only one of the window, is resolved.
    let mut tree = window(Changes::Below, Sets::Class, Place::Column, false);
    let black = form(&tree).visual_style().clone();
    assert_ne!(
        black,
        form(&window(Changes::Below, Sets::Nothing, Place::Column, false)).visual_style().clone()
    );
    tree.set_environment(&TICK, 1);
    assert_eq!(*form(&tree).visual_style(), black);
}

/// Whatever is set, wherever the form is, and whatever of it changes: the
/// window looks after a render of the form alone as it does when everything
/// renders.
#[test]
fn a_form_rendered_alone_leaves_the_window_as_a_full_render_does() {
    let all = [Changes::Below, Changes::Root, Changes::Disabled, Changes::Hidden, Changes::Kind];
    let sets = [
        Sets::Nothing,
        Sets::Disabled,
        Sets::Opacity,
        Sets::Class,
        Sets::Shown,
        Sets::Hidden,
        Sets::Enabled,
        Sets::HiddenAndDisabled,
        Sets::Labelled,
        Sets::ReadOnly,
    ];
    let places = [
        Place::Column,
        Place::Own,
        Place::List,
        Place::Card,
        Place::InCard,
        Place::Passed,
        Place::PassedAtFirst,
        Place::Framed,
    ];
    // Under Miri two of them, which have nothing in common: each takes a minute.
    let (mut at, every) = (0, if cfg!(miri) { 267 } else { 1 });
    let mut wrong = Vec::new();
    for changes in all {
        for set in sets {
            for place in places {
                for styled in [false, true] {
                    at += 1;
                    if at % every != 0 {
                        continue;
                    }
                    let mut tree = window(changes, set, place, styled);
                    // The form twice, a card alone, both in one: each step
                    // after a full render and after one of the form.
                    for step in 1..8 {
                        if step != 3 {
                            tree.set_environment(&TICK, step);
                        }
                        if step == 3 || step > 5 {
                            tree.set_environment(&CARDS, step);
                        }
                        let alone = tree.view();
                        if step % 2 == 1 {
                            tree.render().expect("renders");
                        }
                        let mut full = window(changes, set, place, styled);
                        full.set_environment(&TICK, if step == 3 { 2 } else { step });
                        full.set_environment(
                            &CARDS,
                            match step {
                                1 | 2 => 0,
                                3..=5 => 3,
                                _ => step,
                            },
                        );
                        full.render().expect("renders");
                        if shape(&alone) != shape(&full.view()) || alone != tree.view() {
                            wrong.push(format!("{changes:?} {set:?} {place:?} {styled} {step}"));
                        }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} differ:\n{}", wrong.len(), wrong.join("\n"));
}

/// A screen renders again only for a form whose root it set something on
/// and whose own root has changed.
#[test]
fn a_screen_renders_for_its_form_only_where_it_has_to_set_it_again() {
    let form_only = [("form".to_owned(), "environment(test.tick)".to_owned())];
    for (changes, sets) in [
        (Changes::Below, Sets::Nothing),
        (Changes::Root, Sets::Nothing),
        (Changes::Below, Sets::Disabled),
        (Changes::Below, Sets::Opacity),
    ] {
        let mut tree = window(changes, sets, Place::Column, false);
        tree.set_environment(&TICK, 1);
        assert_eq!(rendered(&tree), form_only, "{changes:?} {sets:?}");
    }
    let mut tree = window(Changes::Root, Sets::Disabled, Place::Column, false);
    tree.set_environment(&TICK, 1);
    let and_screen = [form_only[0].clone(), ("screen".to_owned(), "child".to_owned())];
    assert_eq!(rendered(&tree), and_screen);
}

/// Where a screen has set nothing it renders after a child all the same, where
/// that gave the form it was handed as its own output and now gives something
/// else: the form may stand there for its own sake, too. So it does for a form
/// that it handed to a card, but only where the form has a root of another key:
/// the card may have given the old one as its own.
#[test]
fn a_screen_renders_for_a_card_that_gives_its_content_as_its_own() {
    let form = ("form", "environment(test.tick)");
    let card = ("card", "environment(test.cards)");
    let (screen, handed) = (("screen", "child"), ("card", "props"));
    let after: &[_] = &[card, screen];
    for (changes, place, key, log) in [
        (Changes::Below, Place::PassedAtFirst, &CARDS, after),
        // It gives the form as before.
        (Changes::Below, Place::Passed, &CARDS, &[card]),
        (Changes::Kind, Place::Card, &TICK, &[form, screen, handed]),
        // Put where the old one stood.
        (Changes::Root, Place::Card, &TICK, &[form]),
        (Changes::Kind, Place::Column, &TICK, &[form]),
        (Changes::Below, Place::Card, &CARDS, &[card]),
    ] {
        let mut tree = window(changes, Sets::Nothing, place, false);
        tree.set_environment(key, 1);
        let renders = rendered(&tree);
        let renders = renders.iter().map(|(name, cause)| (&**name, &**cause)).collect::<Vec<_>>();
        assert_eq!(renders, log, "{changes:?} {place:?}");
        let alone = tree.view();
        tree.render().expect("renders");
        assert_eq!(alone, tree.view(), "{changes:?} {place:?}");
    }
}

/// What the screen says counts though the form says the same at that time,
/// and says something else later.
#[test]
fn what_a_screen_set_counts_where_the_form_had_it_itself() {
    for place in [Place::Column, Place::Own, Place::Card, Place::Framed] {
        // Disabled by itself, too, at odd ticks.
        let mut tree = window(Changes::Disabled, Sets::Disabled, place, false);
        for tick in [1, 2, 3, 4] {
            tree.set_environment(&TICK, tick);
            assert!(form(&tree).is_disabled(), "{place:?}, tick {tick}");
        }
        let mut tree = window(Changes::Disabled, Sets::Enabled, place, false);
        for tick in [2, 3] {
            tree.set_environment(&TICK, tick);
            assert!(!form(&tree).is_disabled(), "{place:?}, tick {tick}");
        }
        // Hidden by itself, too, at even ticks.
        let mut tree = window(Changes::Hidden, Sets::Hidden, place, false);
        for tick in [2, 3, 4] {
            tree.set_environment(&TICK, tick);
            assert!(form(&tree).is_hidden(), "{place:?}, tick {tick}");
        }
    }
}

/// The name a screen gives its form is that of its own title, and not of the
/// window's, which has the same key.
#[test]
fn a_name_a_screen_gives_its_form_is_its_own_title() {
    for styled in [false, true] {
        let mut tree = window(Changes::Below, Sets::Labelled, Place::Column, styled);
        for tick in 0..3 {
            tree.set_environment(&TICK, tick);
            let mut title = None;
            tree.view().visit(&mut |node, _, _| {
                if let Node::Column(column) = node
                    && node.id().local_key().as_deref() == Some("screen")
                {
                    title = column.children().first().map(Node::id);
                }
            });
            assert!(title.is_some(), "the screen has a title");
            let named = form(&tree).accessibility().labelled_by_node();
            assert_eq!(named, title, "styled: {styled}, tick {tick}");
        }
    }
}

/// Lets a child go whose end panics, once it has its new output.
struct Leaving(());

impl Component for Leaving {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(())
    }
    fn props(&self) -> &() {
        &self.0
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let tick = context.env(&TICK);
        if tick == 0 {
            context.child_with_props::<Ending, _>("ending", (), Ending::new);
        }
        Node::button("pay", format!("Pay {tick}"))
    }
}

struct Ending(());

impl Component for Ending {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(())
    }
    fn props(&self) -> &() {
        &self.0
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("ending", "")
    }
    fn update(&mut self, _: Event) {}
    fn unmounted(&mut self) {
        // Without the hook, which would print it.
        std::panic::resume_unwind(Box::new("it ended badly, on purpose"));
    }
}

/// Sets something on a [`Leaving`].
struct Sending(());

impl Component for Sending {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self(())
    }
    fn props(&self) -> &() {
        &self.0
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = context.child_with_props::<Leaving, _>("form", (), Leaving::new);
        Node::column("sending", [form.disabled(true)])
    }
}

/// The form has its new output when the panic comes, and nobody took it: the
/// next render shows it, with what the screen sets on it.
#[test]
fn a_form_that_panicked_after_its_render_is_shown_by_the_next_one() {
    let mut tree = ComponentTree::new(Sending::new(()));
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tree.set_environment(&TICK, 1);
    }));
    assert!(panicked.is_err(), "the end of the child panics");
    // A change nobody reads: what is still owed renders, and nothing else.
    tree.set_environment(&CARDS, 1);
    let form = form(&tree);
    assert!(matches!(&form, Node::Button(button) if button.text() == "Pay 1"), "{form:?}");
    assert!(form.is_disabled());
}

/// A class the screen set follows the window's width by itself.
#[test]
fn a_width_that_a_class_on_a_form_names_is_seen() {
    let mut tree = window(Changes::Below, Sets::Class, Place::Column, false);
    let opacity = |tree: &ComponentTree| form(tree).opacity();
    tree.set_environment(&keys::WINDOW_WIDTH, 300);
    assert!(opacity(&tree) > 0.9, "narrow: {}", opacity(&tree));
    for tick in 1..3 {
        tree.set_environment(&keys::WINDOW_WIDTH, 1000);
        assert!(opacity(&tree) < 0.6, "wide, {tick}: {}", opacity(&tree));
        tree.set_environment(&TICK, tick);
        assert!(opacity(&tree) < 0.6, "wide, rendered alone, {tick}: {}", opacity(&tree));
        tree.set_environment(&keys::WINDOW_WIDTH, 300);
        assert!(opacity(&tree) > 0.9, "narrow again, {tick}: {}", opacity(&tree));
    }
}

/// Every method that sets something on a node notes that it did: a new one
/// that did not would be lost on a child's output.
#[test]
fn every_setter_of_a_node_is_noted() {
    let source = include_str!("../src/node.rs");
    let mut setters = 0;
    for method in source.split("\n    pub fn ").skip(1) {
        let Some((head, body)) = method.split_once(" {\n") else { continue };
        if !head.ends_with("-> Self") || !head.contains("self,") {
            continue;
        }
        let body = body.split("\n    }\n").next().unwrap_or_default();
        let name = head.split('(').next().unwrap_or_default();
        // One that only calls another is noted there.
        let calls = body.trim_start().starts_with("self.with_");
        assert!(calls || body.contains("self.since_given_mut()."), "`{name}` is not noted");
        setters += 1;
    }
    assert!(setters >= 15, "only {setters} found: has the file another form now?");
}

/// How often the shelves alone render.
const SHELVES: EnvKey<u32> = EnvKey::new("test.shelves", || 0);

/// Shows what it is given, as a [`Card`] does, but renders at other times.
struct Shelf(Vec<Node>);

impl Component for Shelf {
    type Props = Vec<Node>;
    type Message = ();
    fn new(content: Vec<Node>) -> Self {
        Self(content)
    }
    fn props(&self) -> &Vec<Node> {
        &self.0
    }
    fn set_props(&mut self, content: Vec<Node>) {
        self.0 = content;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let tick = Node::label("shelf-tick", context.env(&SHELVES).to_string());
        Node::column("shelf", std::iter::once(tick).chain(self.0.clone()))
    }
}

/// Gives a card its form, and that to a shelf, and asks for the form again.
struct AsksTwice;

impl Component for AsksTwice {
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
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = context.child_with_props::<Form, _>("form", Changes::Below, Form::new);
        let given = Content(vec![form], Sets::Nothing, 0);
        let card = context.child_with_props::<Card, _>("card", given, Card::new);
        let _again = context.child_with_props::<Form, _>("form", Changes::Below, Form::new);
        context.child_with_props::<Shelf, _>("shelf", vec![card], Shelf::new)
    }
}

/// A key used twice is an error that is told, and what was handed on is up to
/// date all the same.
#[test]
fn a_form_asked_for_twice_is_as_new_as_it_is_in_a_card_on_a_shelf() {
    let mut tree = ComponentTree::new(AsksTwice);
    assert!(tree.last_render_error().is_some(), "the key is used twice");
    tree.set_environment(&TICK, 1);
    tree.set_environment(&SHELVES, 1);
    let shown = format!("{:?}", form(&tree));
    assert!(shown.contains("Pay 1"), "{shown}");
}

/// Gives what it is handed as its own output, disabled where the tick is odd
/// or it always is.
struct Busy((Box<Node>, bool));

impl Component for Busy {
    type Props = (Box<Node>, bool);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self(props)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, props: Self::Props) {
        self.0 = props;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let busy = context.env(&TICK) % 2 == 1 || self.0.1;
        let form = Node::clone(&self.0.0);
        if busy { form.disabled(true) } else { form }
    }
}

/// Who shows the form in place of the [`Busy`] that has it as well.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shower {
    /// The component whose child both are.
    Page,
    /// One that was handed the form, and whose child the other is.
    Panel,
    /// A panel beside the other, which renders at each tick.
    Beside,
}

/// Shows what it is handed; `true` where it asks for a [`Busy`] with it.
struct Panel((Box<Node>, bool, bool));

impl Component for Panel {
    type Props = (Box<Node>, bool, bool);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self(props)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, props: Self::Props) {
        self.0 = props;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (form, asks, always) = &self.0;
        if *asks {
            let _ = context.child_with_props("busy", (form.clone(), *always), Busy::new);
            return Node::clone(form);
        }
        let _ = context.env(&TICK);
        Node::column("panel", [Node::clone(form)])
    }
}

struct LeavesOut {
    shower: Shower,
    always: bool,
    styled: bool,
}

impl Component for LeavesOut {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { shower: Shower::Page, always: false, styled: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = Box::new(context.child_with_props("form", Changes::Below, Form::new));
        let shown = match self.shower {
            Shower::Panel => {
                context.child_with_props("panel", (form, true, self.always), Panel::new)
            }
            shower => {
                let _ = context.child_with_props("busy", (form.clone(), self.always), Busy::new);
                if shower == Shower::Page {
                    *form
                } else {
                    context.child_with_props("panel", (form, false, false), Panel::new)
                }
            }
        };
        let title = Node::label("title", "Pay");
        let title = if self.styled { title.with_class(classes!("opacity-50")) } else { title };
        Node::column("page", [title, shown])
    }
}

/// `let card = context.child_with_props(..form.clone()..);` and then
/// `if self.flat { form } else { card }`: what the card sets on the form is seen
/// where the card is shown, and not where the form is shown without it.
#[test]
fn what_a_card_that_is_left_out_sets_is_not_seen_on_what_it_was_given() {
    let mut wrong = Vec::new();
    for shower in [Shower::Page, Shower::Panel, Shower::Beside] {
        for (always, styled) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut tree = ComponentTree::new(LeavesOut { shower, always, styled });
            for tick in 0..4 {
                tree.set_environment(&TICK, tick);
                let mut disabled = 0;
                let mut said = String::new();
                tree.view().visit(&mut |node, _, _| {
                    disabled += usize::from(node.is_disabled());
                    if let Node::Button(button) = node {
                        said = button.text().to_owned();
                    }
                });
                if disabled > 0 || said != format!("Pay {tick}") {
                    wrong.push(format!(
                        "{shower:?}, always {always}, styled {styled}, tick {tick}: {disabled} \
                         disabled, {said}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// How each [`Hand`] shows what it is given: a [`Look`] by its number, and the
/// same again where [`LOOKS`] has been gone through.
const HANDS: [EnvKey<u32>; 3] = [
    EnvKey::new("test.hand.0", || Look::Framed as u32),
    EnvKey::new("test.hand.1", || Look::Framed as u32),
    EnvKey::new("test.hand.2", || Look::Closed as u32),
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Look {
    /// Not at all.
    Closed,
    /// As its own output.
    Bare,
    /// In a column of its own, under a button of its own.
    Framed,
    Disabled,
    Hidden,
    /// As its own output, disabled.
    Busy,
}

const LOOKS: [Look; 6] =
    [Look::Closed, Look::Bare, Look::Framed, Look::Disabled, Look::Hidden, Look::Busy];

/// Shows what it is given as its [`Look`] says, which it alone reads.
struct Hand((usize, Node));

impl Component for Hand {
    type Props = (usize, Node);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self(props)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, props: Self::Props) {
        self.0 = props;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (at, given) = &self.0;
        let framed = || {
            let close = Node::button(format!("close-{at}"), "Close");
            Node::column(format!("hand-{at}"), [close, given.clone()])
        };
        match LOOKS[context.env(&HANDS[*at]) as usize % LOOKS.len()] {
            Look::Closed => Node::column(format!("hand-{at}"), []),
            Look::Bare => given.clone(),
            Look::Busy => given.clone().disabled(true),
            Look::Framed => framed(),
            Look::Disabled => framed().disabled(true),
            Look::Hidden => framed().hidden(true),
        }
    }
}

/// Which of its [`Turn`]s shows what both are given.
const TURN: EnvKey<usize> = EnvKey::new("test.turn", || 0);

/// Shows what it is given while it is its turn, as a tab does.
struct Turn((usize, Node));

impl Component for Turn {
    type Props = (usize, Node);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self(props)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, props: Self::Props) {
        self.0 = props;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (at, given) = &self.0;
        let shown = (context.env(&TURN) == *at).then(|| given.clone());
        Node::column(format!("turn-{at}"), shown)
    }
}

/// What a [`Page`] does with its form.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Gives {
    /// Gives it to the first of these hands, that one to the next, and shows
    /// the last.
    On(&'static [usize]),
    /// Shows it, and gives it to a hand that it leaves out.
    LeftOut,
    /// Shows it, and gives it to a hand, and that to one that stays closed.
    ToAClosedOne,
    /// Gives it to two that show it in turn.
    InTurn,
}

struct Page((Gives, Changes));

impl Component for Page {
    type Props = (Gives, Changes);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self(props)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, props: Self::Props) {
        self.0 = props;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (gives, changes) = self.0;
        let form = context.child_with_props("form", changes, Form::new);
        let mut hand = |at: usize, given| {
            context.child_with_props(format!("hand-{at}"), (at, given), Hand::new)
        };
        let shown = match gives {
            Gives::On(hands) => vec![hands.iter().fold(form, |given, at| hand(*at, given))],
            Gives::LeftOut => {
                let _ = hand(0, form.clone());
                vec![form]
            }
            Gives::ToAClosedOne => {
                let card = hand(0, form.clone());
                vec![form, hand(2, card)]
            }
            Gives::InTurn => [0, 1]
                .map(|at| {
                    let props = (at, form.clone());
                    context.child_with_props(format!("turn-{at}"), props, Turn::new)
                })
                .into(),
        };
        Node::column("page", shown)
    }
}

/// A card, and a panel that it is given to: closed at first.
const CARD_IN_PANEL: Gives = Gives::On(&[0, 2]);
/// The same with a shelf between them.
const THREE_HANDS: Gives = Gives::On(&[0, 1, 2]);

/// One change, which one component alone reads.
#[derive(Clone, Copy, Debug)]
enum Step {
    Look(usize, Look),
    /// The hand renders again and looks the same.
    Again(usize),
    Form,
    Turn(usize),
}

impl Step {
    fn on(self, tree: &mut ComponentTree) {
        match self {
            Self::Look(at, look) => tree.set_environment(&HANDS[at], look as u32),
            Self::Again(at) => {
                let look = tree.environment(&HANDS[at]);
                let all = u32::try_from(LOOKS.len()).expect("a few");
                tree.set_environment(&HANDS[at], (look + all) % (2 * all));
            }
            Self::Form => tree.set_environment(&TICK, tree.environment(&TICK) + 1),
            Self::Turn(at) => tree.set_environment(&TURN, at),
        }
    }
}

/// A page after each of `steps` in turn, and one that has then rendered whole.
fn handed_on(gives: Gives, changes: Changes, steps: &[Step]) -> [ComponentTree; 2] {
    let mut trees = [(); 2].map(|()| ComponentTree::new(Page::new((gives, changes))));
    for tree in &mut trees {
        for step in steps {
            step.on(tree);
        }
    }
    trees[1].render().expect("renders");
    trees
}

/// Whether a press on the button `key` arrives; `None` where there is none.
fn press(tree: &mut ComponentTree, key: &str) -> Option<bool> {
    let mut target = None;
    tree.view().visit(&mut |node, _, _| {
        if node.id().local_key().as_deref() == Some(key) {
            target = Some(node.id());
        }
    });
    target.map(|target| tree.dispatch(Event::Click { target }))
}

/// Holds the page after `steps` to a full render, and a press on the form's
/// button and on the panel's to `pay` and `close`.
fn holds(gives: Gives, changes: Changes, steps: &[Step], pay: Option<bool>, close: Option<bool>) {
    for mut tree in handed_on(gives, changes, steps) {
        assert_eq!(press(&mut tree, "pay"), pay, "{steps:?}");
        assert_eq!(press(&mut tree, "close-2"), close, "{steps:?}");
    }
    let [live, whole] = handed_on(gives, changes, steps).map(|tree| shape(&tree.view()));
    assert_eq!(live, whole, "{steps:?}");
}

/// [`holds`], of a hand after each of `looks`.
fn looks(gives: Gives, looks: &[(usize, Look)], pay: Option<bool>, close: Option<bool>) {
    let steps = looks.iter().map(|(at, look)| Step::Look(*at, *look)).collect::<Vec<_>>();
    holds(gives, Changes::Below, &steps, pay, close);
}

/// The card loses its frame while the panel is closed, and the panel opens
/// with nothing of its own round it.
const OPENED: [(usize, Look); 2] = [(0, Look::Bare), (2, Look::Bare)];

#[test]
fn a_panel_that_disables_a_card_whose_root_changed_while_it_was_closed_lets_no_press_through() {
    looks(CARD_IN_PANEL, &[OPENED[0], OPENED[1], (2, Look::Disabled)], Some(false), Some(false));
}

#[test]
fn a_panel_that_hides_a_card_whose_root_changed_while_it_was_closed_shows_nothing() {
    looks(CARD_IN_PANEL, &[OPENED[0], OPENED[1], (2, Look::Hidden)], Some(false), Some(false));
}

#[test]
fn a_panel_closes_over_a_card_whose_root_changed_while_it_was_closed() {
    looks(CARD_IN_PANEL, &[OPENED[0], OPENED[1], (2, Look::Closed)], None, None);
}

#[test]
fn a_panel_has_its_bar_over_a_card_whose_root_changed_while_it_was_closed() {
    looks(CARD_IN_PANEL, &[OPENED[0], OPENED[1], (2, Look::Framed)], Some(true), Some(true));
}

#[test]
fn a_card_may_change_its_root_twice_while_its_panel_is_closed() {
    let after = [(0, Look::Bare), (0, Look::Framed), (2, Look::Bare), (2, Look::Disabled)];
    looks(CARD_IN_PANEL, &after, Some(false), Some(false));
    let opened = [(0, Look::Bare), (0, Look::Framed), (0, Look::Bare), (2, Look::Bare)];
    looks(CARD_IN_PANEL, &opened, Some(true), None);
    let after = [&opened[..], &[(2, Look::Disabled)]].concat();
    looks(CARD_IN_PANEL, &after, Some(false), Some(false));
}

#[test]
fn a_card_in_a_shelf_in_a_panel_may_change_its_root_while_the_panel_is_closed() {
    let after = [(0, Look::Bare), (1, Look::Bare), (2, Look::Bare), (2, Look::Disabled)];
    looks(THREE_HANDS, &after, Some(false), Some(false));
    let after = [(0, Look::Bare), (2, Look::Bare), (1, Look::Bare), (2, Look::Hidden)];
    looks(THREE_HANDS, &after, Some(false), Some(false));
}

/// A page that shows its form, and has left out a card with it: the card gives
/// the form as its own output, and renders once more.
#[test]
fn a_form_beside_a_card_that_is_left_out_is_not_as_that_card_was_given_it() {
    let steps = [Step::Form, Step::Look(0, Look::Bare), Step::Again(0)];
    for gives in [Gives::LeftOut, Gives::ToAClosedOne] {
        holds(gives, Changes::Button, &steps, Some(false), None);
        holds(gives, Changes::Below, &steps, Some(true), None);
    }
}

/// A form that two panels show in turn is as it is now in the first, too.
#[test]
fn a_form_that_goes_back_to_the_first_panel_is_not_as_that_one_was_given_it() {
    let steps = [Step::Turn(1), Step::Form, Step::Turn(0)];
    holds(Gives::InTurn, Changes::Button, &steps, Some(false), None);
    holds(Gives::InTurn, Changes::Disabled, &steps, Some(false), None);
    holds(Gives::InTurn, Changes::Below, &steps, Some(true), None);
}

/// What a card sets on its form counts, though the form said the same when the
/// card was given it, and says something else now.
#[test]
fn a_card_that_disables_a_form_which_was_disabled_before_lets_no_press_through() {
    let opened = [
        Step::Form,
        Step::Look(0, Look::Bare),
        // For a root of its own the page renders, and gives it the form again.
        Step::Look(0, Look::Framed),
        Step::Look(0, Look::Bare),
        Step::Form,
    ];
    let busy = [&opened[..], &[Step::Look(0, Look::Busy)]].concat();
    holds(Gives::On(&[0]), Changes::Disabled, &opened, Some(true), None);
    holds(Gives::On(&[0]), Changes::Disabled, &busy, Some(false), None);
}

/// The same where the panel round that card is closed meanwhile.
#[test]
fn a_card_in_a_closed_panel_that_disables_its_form_lets_no_press_through_later() {
    let steps = [
        Step::Form,
        Step::Look(0, Look::Bare),
        Step::Look(2, Look::Bare),
        Step::Look(2, Look::Closed),
        Step::Look(0, Look::Busy),
        Step::Form,
        Step::Look(2, Look::Bare),
    ];
    holds(CARD_IN_PANEL, Changes::Disabled, &steps, Some(false), None);
}

/// Every way of three changes to a page that hands its form on, in each way of
/// [`Gives`], or of four.
#[test]
#[cfg_attr(miri, ignore = "some ten thousand pages")]
fn a_form_that_is_handed_on_is_shown_as_a_full_render_shows_it() {
    let hands = |all: &[usize]| {
        // The many ways of three hands for the looks that tell them apart.
        let looks = if all.len() > 2 { &LOOKS[..3] } else { &LOOKS[..] };
        let steps =
            |at| looks.iter().map(move |look| Step::Look(at, *look)).chain([Step::Again(at)]);
        all.iter().copied().flat_map(steps).chain([Step::Form]).collect::<Vec<_>>()
    };
    let turns = vec![Step::Turn(0), Step::Turn(1), Step::Turn(2), Step::Form];
    let mut wrong = Vec::new();
    for (gives, steps, times) in [
        (THREE_HANDS, hands(&[0, 1, 2]), 3),
        (CARD_IN_PANEL, hands(&[0, 2]), 3),
        (Gives::LeftOut, hands(&[0]), 3),
        (Gives::ToAClosedOne, hands(&[0]), 3),
        (Gives::InTurn, turns, 4),
    ] {
        let mut ways = vec![Vec::new()];
        for _ in 0..times {
            ways = ways
                .iter()
                .flat_map(|way| steps.iter().map(move |step| [&way[..], &[*step]].concat()))
                .collect();
        }
        for changes in [Changes::Button, Changes::Kind] {
            for way in &ways {
                let mut tree = ComponentTree::new(Page::new((gives, changes)));
                for step in way {
                    step.on(&mut tree);
                }
                let live = tree.view();
                tree.render().expect("renders");
                if live != tree.view() {
                    wrong.push(format!("{gives:?}, {changes:?}: {way:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}

/// Asks for a form that it shows nobody.
struct ShowsNobody;

impl Component for ShowsNobody {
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
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let _ = context.child_with_props::<Form, _>("form", Changes::Kind, Form::new);
        Node::column("page", [])
    }
}

/// The page renders for a card that has changed once the closed panel that has
/// it changes, before that one, and then no more; and after each change of a form
/// that it neither shows nor hands to anybody, as it may have given it away.
#[test]
fn a_page_renders_for_a_card_that_changed_unseen_once_its_panel_changes() {
    let names =
        |tree: &ComponentTree| rendered(tree).into_iter().map(|(name, _)| name).collect::<Vec<_>>();
    let mut tree = ComponentTree::new(Page::new((CARD_IN_PANEL, Changes::Below)));
    for look in [Look::Framed, Look::Closed, Look::Framed] {
        tree.set_environment(&HANDS[0], look as u32);
        assert_eq!(names(&tree), ["hand-0"]);
    }
    tree.set_environment(&HANDS[2], Look::Framed as u32);
    assert_eq!(names(&tree), ["main", "hand-2"]);
    assert_eq!(rendered(&tree)[0].1, "child");
    for look in [Look::Closed, Look::Framed] {
        tree.set_environment(&HANDS[2], look as u32);
        assert_eq!(names(&tree), ["hand-2"]);
    }

    let mut tree = ComponentTree::new(ShowsNobody);
    for tick in 1..4 {
        tree.set_environment(&TICK, tick);
        assert_eq!(names(&tree), ["form", "main"]);
    }
}

/// The page renders once the turn goes from one panel to another and the form
/// that both were given has changed; not for the form, nor for the turn alone.
#[test]
fn a_page_renders_for_the_turns_of_two_panels_only_with_a_new_form() {
    let mut tree = ComponentTree::new(Page::new((Gives::InTurn, Changes::Below)));
    let page = |tree: &ComponentTree| rendered(tree).iter().any(|(_, cause)| cause == "child");
    for turn in [1, 0, 1, 2, 0] {
        tree.set_environment(&TICK, tree.environment(&TICK) + 1);
        assert!(!page(&tree), "the form, before the turn goes to {turn}");
        tree.set_environment(&TURN, turn);
        assert!(page(&tree), "the turn goes to {turn}");
        for again in [turn + 1, turn] {
            tree.set_environment(&TURN, again);
            assert!(!page(&tree), "the turn alone goes to {again}");
        }
    }
}

/// A form in props that tell that they have it, or not.
#[derive(Clone)]
enum Given {
    Named(Box<Node>),
    /// Compared by the pointer alone.
    Shared(std::rc::Rc<Node>),
    /// Beside what is never equal to itself.
    Unequal(f32, Box<Node>),
}

impl PartialEq for Given {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Named(one), Self::Named(other)) => one == other,
            (Self::Shared(one), Self::Shared(other)) => std::rc::Rc::ptr_eq(one, other),
            (Self::Unequal(one, form), Self::Unequal(other, its)) => one == other && form == its,
            _ => false,
        }
    }
}

/// Shows nothing, the form that it is given in hiding, or the form.
struct Blind(Given);

impl Component for Blind {
    type Props = Given;
    type Message = ();
    fn new(given: Given) -> Self {
        Self(given)
    }
    fn props(&self) -> &Given {
        &self.0
    }
    fn set_props(&mut self, given: Given) {
        self.0 = given;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = match &self.0 {
            Given::Named(form) | Given::Unequal(_, form) => &**form,
            Given::Shared(form) => form,
        };
        let look = context.env(&HANDS[0]) % 3;
        Node::column("blind", (look > 0).then(|| form.clone())).hidden(look == 1)
    }
}

/// What is in it is dark, but for the form, which is not its own.
struct Darkens(Given);

impl Component for Darkens {
    type Props = Given;
    type Message = ();
    fn new(given: Given) -> Self {
        Self(given)
    }
    fn props(&self) -> &Given {
        &self.0
    }
    fn set_props(&mut self, given: Given) {
        self.0 = given;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.provide_env(&keys::COLOR_SCHEME, ColorScheme::Dark);
        let blind = context.child_with_props("blind", self.0.clone(), Blind::new);
        Node::column("dark", [blind])
    }
}

/// The ways of a [`Gropes`] to give its form to a [`Blind`] in the dark.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Named,
    Shared,
    /// Beside a number that is none.
    Unequal,
}

struct Gropes(Way);

impl Component for Gropes {
    type Props = Way;
    type Message = ();
    fn new(way: Way) -> Self {
        Self(way)
    }
    fn props(&self) -> &Way {
        &self.0
    }
    fn set_props(&mut self, way: Way) {
        self.0 = way;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = context.child_with_props("form", Changes::Styled, Form::new);
        let given = match self.0 {
            Way::Named => Given::Named(form.into()),
            Way::Shared => Given::Shared(form.into()),
            Way::Unequal => Given::Unequal(f32::NAN, form.into()),
        };
        let dark = context.child_with_props("dark", given, Darkens::new);
        Node::column("page", [dark])
    }
}

/// Every way of four changes to a page whose panel has a form, which its props
/// name or not: the form is shown as it is now, in the page's style and not the
/// panel's, and its tasks wait while the panel hides it.
#[test]
#[cfg_attr(miri, ignore = "some eight hundred pages")]
fn a_form_in_a_dark_panel_is_shown_as_it_is_whatever_the_props_tell() {
    for given in [Way::Named, Way::Shared, Way::Unequal] {
        for way in 0..4_usize.pow(4) {
            let way = (0..4).map(|at| way / 4_usize.pow(at) % 4).collect::<Vec<_>>();
            let mut tree = ComponentTree::new(Gropes::new(given));
            for step in &way {
                match u32::try_from(*step).expect("a few") {
                    0 => Step::Form.on(&mut tree),
                    // The panel looks another way, or renders again as it is.
                    turns => tree.set_environment(&HANDS[0], tree.environment(&HANDS[0]) + turns),
                }
                let mut whole = ComponentTree::new(Gropes::new(given));
                whole.set_environment(&HANDS[0], tree.environment(&HANDS[0]));
                whole.set_environment(&TICK, tree.environment(&TICK));
                whole.render().expect("renders");
                assert_eq!(shape(&tree.view()), shape(&whole.view()), "{given:?}, {way:?}");
                let (waiting, its) = (tree.suspended_components(), whole.suspended_components());
                assert_eq!(waiting, its, "{given:?}, {way:?}");
            }
        }
    }
}

const COPY: CommandId = CommandId::new("placed.copy");

thread_local! {
    static COPIED: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Can copy, and gives what it is given as its own output; with the last set,
/// what a second one gives that it hands it to.
struct Copies((usize, Node, bool));

impl Component for Copies {
    type Props = (usize, Node, bool);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self(props)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, props: Self::Props) {
        self.0 = props;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {
        COPIED.set(Some(self.0.0));
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (at, given, hands_on) = self.0.clone();
        if hands_on {
            return context.child_with_props("inner", (at, given, false), Copies::new);
        }
        context.command(Command::new(COPY, "Copy"));
        given
    }
}

/// Shows two that can copy, the first round a form.
struct TwoCopy(bool);

impl Component for TwoCopy {
    type Props = bool;
    type Message = ();
    fn new(hands_on: bool) -> Self {
        Self(hands_on)
    }
    fn props(&self) -> &bool {
        &self.0
    }
    fn set_props(&mut self, hands_on: bool) {
        self.0 = hands_on;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = context.child_with_props("form", Changes::Kind, Form::new);
        let first = context.child_with_props("first", (1, form, self.0), Copies::new);
        let text = Node::label("text", "Read me");
        let second = context.child_with_props("second", (2, text, false), Copies::new);
        Node::column("page", [first, second])
    }
}

/// The first on the page that can copy does, with nothing focused, and stays the
/// first when the form that it gives as its own output has another root.
#[test]
fn a_card_stays_where_its_form_is_when_that_has_another_root() {
    for hands_on in [false, true] {
        let mut tree = ComponentTree::new(TwoCopy::new(hands_on));
        for tick in 1..4 {
            tree.set_environment(&TICK, tick);
            assert!(tree.invoke_command(COPY, None));
            assert_eq!(COPIED.take(), Some(1), "{tick}, handed on {hands_on}");
        }
    }
}

/// Gives a form to two hands that may both be open.
struct Both;

impl Component for Both {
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
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = context.child_with_props("form", Changes::Button, Form::new);
        let hands = [0, 2].map(|at| {
            context.child_with_props(format!("hand-{at}"), (at, form.clone()), Hand::new)
        });
        Node::column("page", hands)
    }
}

/// A form stands in two places for a while, which is a mistake, and changes
/// there: once it stands in one again, whichever, it is as it is now.
#[test]
fn a_form_that_stood_in_two_places_is_right_again_in_one() {
    for closes in [0, 2] {
        let mut tree = ComponentTree::new(Both);
        tree.set_environment(&HANDS[2], Look::Framed as u32);
        Step::Form.on(&mut tree);
        tree.set_environment(&HANDS[closes], Look::Closed as u32);
        let alone = tree.view();
        tree.render().expect("renders");
        assert_eq!(shape(&alone), shape(&tree.view()), "{closes} closes");
    }
}
