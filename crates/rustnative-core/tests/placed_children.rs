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
    Component, ComponentContext, ComponentTree, EnvKey, Event, ItemExtent, Node, NodeId,
    VirtualListStyle, classes, keys,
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
    /// Whether its root is disabled.
    Disabled,
    /// Whether its root is hidden.
    Hidden,
    /// The kind of its root, and its key.
    Kind,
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
            Changes::Root => Node::button("pay", format!("Pay {tick}")),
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
    let mut wrong = Vec::new();
    for changes in all {
        for set in sets {
            for place in places {
                for styled in [false, true] {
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

/// Where a screen has set nothing it renders for a child all the same, once
/// content of its own is concerned and a root has another key: for a form it
/// handed to a card, which holds the old one, and for a card that gave the
/// form as its own output and gives a root of its own now.
#[test]
fn a_screen_renders_for_content_whose_root_has_another_key() {
    let log = |names: [(&str, &str); 2]| names.map(|(name, cause)| (name.into(), cause.into()));
    let form = ("form", "environment(test.tick)");
    let card = ("card", "environment(test.cards)");
    let screen = ("screen", "child");
    for (changes, place, key, first, too) in [
        (Changes::Kind, Place::Card, &TICK, form, true),
        (Changes::Below, Place::PassedAtFirst, &CARDS, card, true),
        // The same key, or no content.
        (Changes::Root, Place::Card, &TICK, form, false),
        (Changes::Kind, Place::Column, &TICK, form, false),
        (Changes::Below, Place::Passed, &CARDS, card, false),
        (Changes::Below, Place::Card, &CARDS, card, false),
    ] {
        let mut tree = window(changes, Sets::Nothing, place, false);
        tree.set_environment(key, 1);
        let mut renders = rendered(&tree);
        // The card is given the new form then.
        renders.truncate(2);
        let expected = log([first, screen]);
        let expected = if too { &expected[..] } else { &expected[..1] };
        assert_eq!(renders, expected, "{changes:?} {place:?}");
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
