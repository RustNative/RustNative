//! Content that gets to where it is shown by another way than props
//! (`docs/invalidation.md`, "Content that gets there by another way than
//! props"): in a preference, or in a store that an effect sets. Who gave it
//! renders when it has changed, and then who shows it. That the whole page is
//! right is a law of its own, over generated pages.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::cell::Cell;

use rustnative_core::{
    ColorScheme, Component, ComponentContext, ComponentTree, EnvKey, Event, Node, Preference,
    PreferenceKey, Store, keys,
};

/// What of a page is as it was, or not: each page says what it means to it.
const TURN: EnvKey<u32> = EnvKey::new("test.turn", || 0);
/// Nobody reads it: a pass with it renders what is left from the one before.
const NOBODY: EnvKey<u32> = EnvKey::new("test.nobody", || 0);

/// What a window puts in a card below it.
const SLOT: EnvKey<Vec<Node>> = EnvKey::new("test.slot", Vec::new);

/// What a screen provides, and two of its children say.
const CHOSEN: EnvKey<u32> = EnvKey::new("test.chosen", || 0);
const OTHER: EnvKey<u32> = EnvKey::new("test.other", || 0);
/// A number that is not even equal to itself.
const NEVER: EnvKey<f32> = EnvKey::new("test.never", || f32::NAN);

/// What the screens want in the bar.
#[derive(Debug, Clone, PartialEq)]
struct Bar(Vec<Node>);

impl Preference for Bar {
    fn reduce(mut self, next: Self) -> Self {
        self.0.extend(next.0);
        self
    }
}

const BAR: PreferenceKey<Bar> = PreferenceKey::new("test.bar");
/// How many forms there are.
#[derive(Debug, Clone, PartialEq)]
struct Count(u32);

impl Preference for Count {
    fn reduce(self, next: Self) -> Self {
        Self(self.0 + next.0)
    }
}

const COUNT: PreferenceKey<Count> = PreferenceKey::new("test.count");

thread_local! {
    /// The part whose next render panics.
    static PANICS: Cell<Option<&'static str>> = const { Cell::new(None) };
}

type Render = fn(&Part, &mut ComponentContext<'_, ()>) -> Node;

#[derive(Clone)]
struct Props {
    name: &'static str,
    render: Render,
    content: Vec<Node>,
    store: Option<Store<Vec<Node>>>,
}

impl PartialEq for Props {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.content == other.content
    }
}

/// A component that renders as its props say.
struct Part {
    props: Props,
    /// How often it was pressed.
    pressed: u32,
    /// The most that it has read of something.
    most: Cell<u32>,
}

impl Component for Part {
    type Props = Props;
    type Message = ();
    fn new(props: Props) -> Self {
        Self { props, pressed: 0, most: Cell::new(0) }
    }
    fn props(&self) -> &Props {
        &self.props
    }
    fn set_props(&mut self, props: Props) {
        self.props = props;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, event: Event) {
        if matches!(event, Event::Click { .. }) {
            self.pressed += 1;
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let node = (self.props.render)(self, context);
        if PANICS.get() == Some(self.props.name) {
            PANICS.set(None);
            // Without the hook, which would print it.
            std::panic::resume_unwind(Box::new("a render failed on purpose"));
        }
        node
    }
}

fn part(
    context: &mut ComponentContext<'_, ()>,
    name: &'static str,
    render: Render,
    given: Vec<Node>,
) -> Node {
    let props = Props { name, render, content: given, store: None };
    context.child_with_props(name, props, Part::new)
}

fn page(render: Render) -> ComponentTree {
    let store = Some(Store::new("content", Vec::new()));
    ComponentTree::new(Part::new(Props { name: "main", render, content: Vec::new(), store }))
}

/// A button that can be pressed once, and says how often it was.
fn pay(own: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
    let button = Node::button("pay", format!("{} {}", own.props.name, own.pressed));
    button.disabled(own.pressed > 0)
}

/// The names of those that rendered in the last pass, in order.
fn rendered(tree: &ComponentTree) -> Vec<&str> {
    let log = tree.last_render_log().iter();
    log.map(|record| record.path.rsplit('/').next().unwrap_or_default()).collect()
}

/// What the buttons and labels of the window say, in order, and which are
/// disabled.
fn says(tree: &ComponentTree) -> Vec<String> {
    let mut all = Vec::new();
    tree.view().visit(&mut |node, _, _| {
        let off = if node.is_disabled() { " off" } else { "" };
        match node {
            Node::Label(label) => all.push(format!("{}{off}", label.text())),
            Node::Button(button) => all.push(format!("{}{off}", button.text())),
            _ => {}
        }
    });
    all
}

/// Presses the button whose text begins with `name`; whether it was taken.
fn press(tree: &mut ComponentTree, name: &str) -> bool {
    let mut target = None;
    tree.view().visit(&mut |node, _, _| {
        if matches!(node, Node::Button(button) if button.text().starts_with(name)) {
            target = Some(node.id());
        }
    });
    tree.dispatch(Event::Click { target: target.expect("the button") })
}

thread_local! {
    /// A second store, beside the one in the props.
    static FORMS: Store<Vec<Node>> = Store::new("test.forms", Vec::new());
}

/// A card that shows what it is handed.
fn card(own: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
    Node::column("card", own.props.content.clone())
}

/// A card that gives what it is handed to the bar, and does not show it.
fn hides(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    context.prefer(&BAR, Bar(own.props.content.clone()));
    Node::column("card", [])
}

/// Hands what it is handed to one that gives it away.
fn hands(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    Node::column("hands", [part(context, "hides", hides, own.props.content.clone())])
}

fn bar(context: &mut ComponentContext<'_, ()>) -> Vec<Node> {
    context.preference(&BAR).map(|bar| bar.0).unwrap_or_default()
}

/// Gives its form to the bar.
fn gives(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let form = part(context, "form", pay, Vec::new());
    context.prefer(&BAR, Bar(vec![form]));
    Node::column("screen", [])
}

/// Its form in a frame, of which it gives away what is in it.
fn gives_a_part(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    fn framed(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("frame", [pay(own, context)])
    }
    let form = part(context, "form", framed, Vec::new());
    let Node::Column(frame) = &form else { return form };
    context.prefer(&BAR, Bar(frame.children().to_vec()));
    Node::column("screen", [])
}

/// Hands its form to a card that hides it and gives it to the bar.
fn gives_by_a_card(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let form = part(context, "form", pay, Vec::new());
    Node::column("screen", [part(context, "hides", hides, vec![form])])
}

fn gives_by_two(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let form = part(context, "form", pay, Vec::new());
    Node::column("screen", [part(context, "hands", hands, vec![form])])
}

fn sets_a_store(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let form = part(context, "form", pay, Vec::new());
    let store = own.props.store.clone().expect("a store");
    context.effect("gives", form.clone(), move |_| {
        store.set(vec![form]);
        Box::new(|| {})
    });
    Node::column("screen", [])
}

/// A window with one screen, and what that gave in its bar.
fn window<const SCREEN: usize>(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let render = [gives, gives_a_part, gives_by_a_card, gives_by_two][SCREEN];
    let shown = bar(context);
    let screen = part(context, "screen", render, own.props.content.clone());
    Node::column("window", [Node::row("bar", shown), screen])
}

/// The same with the bar in a card.
fn window_with_a_card(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let shown = bar(context);
    let screen = part(context, "screen", gives, Vec::new());
    Node::column("window", [part(context, "card", card, shown), screen])
}

fn window_with_a_store(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let store = own.props.store.clone().expect("a store");
    let shown = context.select(&store, Clone::clone);
    let props =
        Props { name: "screen", render: sets_a_store, content: Vec::new(), store: Some(store) };
    let screen = context.child_with_props("screen", props, Part::new);
    Node::column("window", [Node::row("bar", shown), screen])
}

/// The form is in the environment, and a card below shows it.
fn window_with_a_slot(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    fn slot(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("slot", context.env(&SLOT))
    }
    let form = part(context, "form", pay, Vec::new());
    context.provide_env(&SLOT, vec![form]);
    Node::column("window", [part(context, "card", slot, Vec::new())])
}

/// A button is shown as pressed, and refuses the second press, wherever the
/// screen that asked for it has it shown.
#[test]
fn a_button_to_press_once_is_pressed_once_wherever_it_went() {
    let pages: [(&str, Render); 7] = [
        ("preference", window::<0>),
        ("a part of it", window::<1>),
        ("by a card", window::<2>),
        ("by one that has it from a card", window::<3>),
        ("preference to a card", window_with_a_card),
        ("store", window_with_a_store),
        ("environment", window_with_a_slot),
    ];
    for (name, render) in pages {
        let mut tree = page(render);
        assert_eq!(says(&tree), ["form 0"], "{name}");
        assert!(press(&mut tree, "form"), "{name}");
        assert_eq!(says(&tree), ["form 1 off"], "{name}");
        assert!(!press(&mut tree, "form"), "{name}");
        assert_eq!(says(&tree), ["form 1 off"], "{name}");
    }
}

/// Two screens, each of which gives its form.
fn two_screens(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    fn named(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let name = if own.props.name == "left" { "pay left" } else { "pay right" };
        let form = part(context, name, pay, Vec::new());
        context.prefer(&BAR, Bar(vec![form]));
        Node::column("screen", [])
    }
    let shown = bar(context);
    let screens = ["left", "right"].map(|name| part(context, name, named, Vec::new()));
    Node::column("window", [Node::row("bar", shown), Node::row("screens", screens)])
}

/// The form renders, then who gave it, and then who reads the preference, each
/// once; nobody whose output goes on as it was.
#[test]
fn who_gave_it_renders_once_and_who_reads_it_once() {
    let mut tree = page(window_with_a_card);
    press(&mut tree, "form");
    assert_eq!(rendered(&tree), ["form", "screen", "main", "card"]);
    // By a card, which the form goes through in the same round.
    let mut tree = page(window::<2>);
    press(&mut tree, "form");
    assert_eq!(rendered(&tree), ["form", "screen", "hides", "main"]);
    let mut tree = page(two_screens);
    assert_eq!(says(&tree), ["pay left 0", "pay right 0"]);
    press(&mut tree, "pay right");
    assert_eq!(rendered(&tree), ["pay right", "right", "main"]);
    assert_eq!(says(&tree), ["pay left 0", "pay right 1 off"]);
    press(&mut tree, "pay left");
    assert_eq!(rendered(&tree), ["pay left", "left", "main"]);
    assert_eq!(says(&tree), ["pay left 1 off", "pay right 1 off"]);
}

/// A screen gives its form to the bar, shows it itself, and gives it again, and
/// each time the form is as it is.
#[test]
fn a_screen_that_stops_giving_and_begins_again() {
    fn by_turns(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        fn counts(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
            Node::label("text", format!("text {}", context.env(&NOBODY)))
        }
        let form = part(context, "form", counts, Vec::new());
        if context.env(&TURN).is_multiple_of(2) {
            context.prefer(&BAR, Bar(vec![form]));
            return Node::column("screen", []);
        }
        Node::column("screen", [form])
    }
    fn main(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let shown = bar(context);
        Node::column("window", [Node::row("bar", shown), part(context, "screen", by_turns, vec![])])
    }
    let mut tree = page(main);
    for turn in 0..4 {
        tree.set_environment(&TURN, turn);
        assert_eq!(says(&tree), [format!("text {turn}")]);
        tree.set_environment(&NOBODY, turn + 1);
        assert_eq!(says(&tree), [format!("text {}", turn + 1)]);
        // Shown by itself, it is put where it was.
        let all = if turn % 2 == 0 { vec!["form", "screen", "main"] } else { vec!["form"] };
        assert_eq!(rendered(&tree), all);
    }
}

/// The root of what went up gets another key: it is a new node in the bar.
#[test]
fn a_root_of_another_key_is_shown_in_the_place_of_the_one_before() {
    fn renamed(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        fn form(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
            let turn = context.env(&TURN);
            Node::label(["one", "other"][turn as usize % 2], format!("text {turn}"))
        }
        let form = part(context, "form", form, Vec::new());
        context.prefer(&BAR, Bar(vec![form]));
        Node::column("screen", [])
    }
    fn main(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let shown = bar(context);
        let shown = part(context, "card", card, shown);
        Node::column("window", [shown, part(context, "screen", renamed, Vec::new())])
    }
    let mut tree = page(main);
    for turn in 1..4 {
        tree.set_environment(&TURN, turn);
        assert_eq!(says(&tree), [format!("text {turn}")]);
        let key = ["one", "other"][turn as usize % 2];
        assert!(tree.find_node(None, key).is_some_and(|node| tree.view().contains_id(node)));
    }
}

/// Any of them panics in the pass that is to show what went up as it is now: the
/// next pass does.
#[test]
fn a_panic_on_the_way_up_is_made_up_for_in_the_next_pass() {
    for panics in ["form", "screen", "main", "card"] {
        let mut tree = page(window_with_a_card);
        PANICS.set(Some(panics));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            press(&mut tree, "form");
        }));
        assert!(result.is_err(), "{panics} panicked");
        for turn in 1..3 {
            tree.set_environment(&NOBODY, turn);
            assert_eq!(says(&tree), ["form 1 off"], "after {panics} panicked");
        }
        assert!(rendered(&tree).is_empty(), "after {panics} panicked");
    }
}

/// How deep the levels of [`level`] go.
const LEVELS: [&str; 7] = ["l0", "l1", "l2", "l3", "l4", "l5", "l6"];

/// Each asks for the next, and the last one gives its form away.
fn level(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let at = LEVELS.iter().position(|name| *name == own.props.name).unwrap_or_default();
    if let Some(next) = LEVELS.get(at + 1) {
        let next = part(context, next, level, Vec::new());
        return Node::column("level", [next]);
    }
    gives(own, context)
}

/// What goes up through many is one more round, and not one for each.
#[test]
fn many_between_cost_no_rounds() {
    fn main(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let shown = bar(context);
        Node::column("window", [Node::row("bar", shown), part(context, "l0", level, Vec::new())])
    }
    let mut tree = page(main);
    press(&mut tree, "form");
    assert_eq!(says(&tree), ["form 1 off"]);
    assert_eq!(rendered(&tree), ["form", "l6", "main"]);
}

/// A form in a card that shows nothing of it.
fn closed_card(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    fn shut(_: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("card", [])
    }
    fn form(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        Node::label("text", context.env(&TURN).to_string())
    }
    let form = part(context, "form", form, Vec::new());
    Node::column("window", [part(context, "card", shut, vec![form])])
}

/// Who gives something away that is no content, who shows the form itself, and
/// whose card is closed, renders for none of its changes.
#[test]
fn who_gives_no_content_away_renders_for_none() {
    fn screen(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let forms = ["one", "two"].map(|name| part(context, name, pay, Vec::new()));
        context.prefer(&COUNT, Count(2));
        context.effect("count", 2, |_| Box::new(|| {}));
        Node::column("screen", forms)
    }
    fn main(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let count = context.preference(&COUNT).map_or(0, |count| count.0);
        let screen = part(context, "screen", screen, Vec::new());
        Node::column("window", [Node::label("count", count.to_string()), screen])
    }
    let mut tree = page(main);
    press(&mut tree, "one");
    assert_eq!(rendered(&tree), ["one"]);
    press(&mut tree, "two");
    assert_eq!(rendered(&tree), ["two"]);
    assert_eq!(says(&tree), ["2", "one 1 off", "two 1 off"]);
    let mut tree = page(closed_card);
    for turn in 1..4 {
        tree.set_environment(&TURN, turn);
        assert_eq!(rendered(&tree), ["form"]);
    }
}

/// A button that is pressed as often as one likes.
fn free(own: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
    Node::button("pay", format!("form {}", own.pressed))
}

/// A card that shows what it is handed: as it is, disabled in the first turn,
/// and a text in its place in the second.
fn rules(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let all = own.props.content.iter().cloned();
    match context.env(&TURN) {
        0 => Node::column("card", all.collect::<Vec<_>>()),
        1 => Node::column("card", all.map(|one| one.disabled(true)).collect::<Vec<_>>()),
        _ => Node::column("card", [Node::label("closed", "closed")]),
    }
}

/// The same card, which gives that to the bar.
fn rules_the_bar(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    if let Node::Column(all) = rules(own, context) {
        context.prefer(&BAR, Bar(all.children().to_vec()));
    }
    Node::column("card", [])
}

/// A card that shows a form of its own.
fn asks(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    Node::column("card", [part(context, "form", pay, Vec::new())])
}

/// Shows nothing of what it is handed.
fn closed(_: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
    Node::column("closed", [])
}

/// What is in a card's column.
fn taken_out_of(card: &Node) -> Vec<Node> {
    let Node::Column(card) = card else { return Vec::new() };
    card.children().to_vec()
}

/// A page with what is in its card in the card's place. A closed panel has the
/// card, too.
fn opened(
    context: &mut ComponentContext<'_, ()>,
    form: Option<Render>,
    card: Render,
) -> (Vec<Node>, Node) {
    let form = form.map(|form| part(context, "form", form, Vec::new()));
    let card = part(context, "card", card, form.into_iter().collect());
    let panel = part(context, "panel", closed, vec![card.clone()]);
    (taken_out_of(&card), panel)
}

/// A button that disables itself refuses the second press where it was taken out
/// of a card's output, in the page and in the window's bar, whether the card was
/// handed it or asked for it.
#[test]
fn a_button_out_of_a_card_is_pressed_once() {
    fn handed(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let (mut all, panel) = opened(context, Some(pay), rules);
        all.push(panel);
        Node::column("page", all)
    }
    fn asked_for(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let (mut all, panel) = opened(context, None, asks);
        all.push(panel);
        Node::column("page", all)
    }
    fn gives_handed(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let (all, panel) = opened(context, Some(pay), rules);
        context.prefer(&BAR, Bar(all));
        Node::column("screen", [panel])
    }
    fn gives_asked_for(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let (all, panel) = opened(context, None, asks);
        context.prefer(&BAR, Bar(all));
        Node::column("screen", [panel])
    }
    fn bar_of<const SCREEN: usize>(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let shown = bar(context);
        let screen = [gives_handed, gives_asked_for][SCREEN];
        Node::column("window", [Node::row("bar", shown), part(context, "screen", screen, vec![])])
    }
    let pages: [(&str, Render); 4] = [
        ("handed, in the page", handed),
        ("asked for, in the page", asked_for),
        ("handed, in the bar", bar_of::<0>),
        ("asked for, in the bar", bar_of::<1>),
    ];
    for (name, render) in pages {
        let mut tree = page(render);
        assert!(press(&mut tree, "form"), "{name}");
        assert_eq!(says(&tree), ["form 1 off"], "{name}");
        assert!(!press(&mut tree, "form"), "{name}");
        assert_eq!(says(&tree), ["form 1 off"], "{name}");
    }
}

/// A page that shows the button out of its card, and not the card.
fn page_without_its_card(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let (mut all, panel) = opened(context, Some(free), rules);
    all.push(panel);
    Node::column("page", all)
}

/// A page that shows what a store has. A screen that it does not show takes the
/// button out of its card, and another of its children puts that in the store.
fn page_with_a_store(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    fn puts(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let (store, all) = (own.props.store.clone().expect("a store"), own.props.content.clone());
        context.effect("puts", all.clone(), move |_| {
            store.set(all);
            Box::new(|| {})
        });
        Node::column("puts", [])
    }
    fn screen(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let card = part(context, "card", rules, own.props.content.clone());
        let store = own.props.store.clone();
        let puts = Props { name: "puts", render: puts, content: taken_out_of(&card), store };
        Node::column("screen", [card, context.child_with_props("puts", puts, Part::new)])
    }
    let store = own.props.store.clone().expect("a store");
    let form = vec![part(context, "form", free, Vec::new())];
    let props = Props { name: "screen", render: screen, content: form, store: Some(store.clone()) };
    context.child_with_props("screen", props, Part::new);
    Node::column("page", context.select(&store, Clone::clone))
}

/// A page that provides the button to its card, whose output is in a store. Who
/// shows what is there was asked for before the card, and the page takes the card
/// out of that one's output, or the `BUTTON` in it. There is no closed panel.
fn page_that_takes_it_from_a_reader<const BUTTON: bool>(
    own: &Part,
    context: &mut ComponentContext<'_, ()>,
) -> Node {
    fn stored(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let store = own.props.store.clone().expect("a store");
        Node::column("stored", context.select(&store, Clone::clone))
    }
    fn rules_below(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let props = Props { content: context.env(&SLOT), ..own.props.clone() };
        rules(&Part { props, pressed: 0, most: Cell::new(0) }, context)
    }
    let form = part(context, "form", free, Vec::new());
    context.provide_env(&SLOT, vec![form]);
    let store = own.props.store.clone().expect("a store");
    let to = store.clone();
    let props = Props { name: "stored", render: stored, content: Vec::new(), store: Some(store) };
    let stored = context.child_with_props("stored", props, Part::new);
    let card = part(context, "card", rules_below, Vec::new());
    context.effect("gives", card.clone(), move |_| {
        to.set(vec![card]);
        Box::new(|| {})
    });
    let card = taken_out_of(&stored);
    Node::column("page", if BUTTON { card.iter().flat_map(taken_out_of).collect() } else { card })
}

/// A page that hands the button out of its card on to another card.
fn page_with_another_card(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    fn shows(own: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("other", own.props.content.clone())
    }
    let (all, panel) = opened(context, Some(free), rules);
    Node::column("page", [part(context, "other", shows, all), panel])
}

/// A page that gives the button out of its card to the window's bar.
fn page_with_a_bar(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    fn screen(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let (all, panel) = opened(context, Some(free), rules);
        context.prefer(&BAR, Bar(all));
        Node::column("screen", [panel])
    }
    let shown = bar(context);
    Node::column("window", [Node::row("bar", shown), part(context, "screen", screen, vec![])])
}

/// A form whose output is in a store, and that gives what its own child shows to
/// the page. The child shows the form's button, out of that output.
#[test]
fn a_button_that_the_forms_own_child_shows_is_as_it_is() {
    fn inner(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let store = own.props.store.clone().expect("a store");
        let form = context.select(&store, Clone::clone);
        let button = form.iter().flat_map(taken_out_of).take(1);
        Node::column("inner", button.collect::<Vec<_>>())
    }
    fn form(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let store = own.props.store.clone();
        let props = Props { name: "inner", render: inner, content: Vec::new(), store };
        let inner = context.child_with_props("inner", props, Part::new);
        context.prefer(&BAR, Bar(vec![inner]));
        Node::column("form", [Node::button("go", format!("form {}", own.pressed))])
    }
    fn main(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let shown = bar(context);
        let store = own.props.store.clone().expect("a store");
        let props =
            Props { name: "form", render: form, content: Vec::new(), store: Some(store.clone()) };
        let form = context.child_with_props("form", props, Part::new);
        // Without this one the page would render for a form that is nowhere.
        let panel = part(context, "panel", closed, vec![form.clone()]);
        context.effect("gives", form.clone(), move |_| {
            store.set(vec![form]);
            Box::new(|| {})
        });
        Node::column("window", shown.into_iter().chain([panel]))
    }
    let mut tree = page(main);
    assert_eq!(says(&tree), ["form 0"]);
    for pressed in 1..4 {
        assert!(press(&mut tree, "form"));
        assert_eq!(says(&tree), [format!("form {pressed}")]);
    }
}

/// A card has the last word of the button that somebody has taken out of its
/// output: it disables it, shows something else in its place, and has it again.
/// The form says of itself that it is enabled all the time, so it is who shows the
/// button that has to have it anew.
#[test]
fn a_button_out_of_its_card_is_as_the_card_has_it() {
    let pages: [(&str, Render); 4] = [
        ("in the page", page_without_its_card),
        ("in a store", page_with_a_store),
        ("in the bar", page_with_a_bar),
        ("in another card", page_with_another_card),
    ];
    for (name, render) in pages {
        let mut tree = page(render);
        for pressed in 0..3 {
            tree.set_environment(&TURN, 1);
            assert_eq!(says(&tree), [format!("form {pressed} off")], "{name}");
            assert!(!press(&mut tree, "form"), "{name}: the card disabled it");
            tree.set_environment(&TURN, 2);
            assert_eq!(says(&tree), ["closed"], "{name}");
            tree.set_environment(&TURN, 0);
            assert_eq!(says(&tree), [format!("form {pressed}")], "{name}");
            assert!(press(&mut tree, "form"), "{name}: it is enabled");
        }
    }
}

/// The same where only a part of what the card was handed is shown: the button out
/// of the form's frame. The form stands nowhere itself then, and the page has to let
/// the button go once the card shows something else.
#[test]
fn a_button_out_of_the_form_in_a_card_goes_with_the_form() {
    fn framed(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("frame", [free(own, context)])
    }
    fn main(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let (form, panel) = opened(context, Some(framed), rules);
        Node::column("page", form.iter().flat_map(taken_out_of).chain([panel]))
    }
    let mut tree = page(main);
    assert!(press(&mut tree, "form"));
    assert_eq!(says(&tree), ["form 1"]);
    tree.set_environment(&TURN, 2);
    assert_eq!(says(&tree), [""; 0], "the card shows the form no more");
}

/// What that costs: who asked for the card renders once more for each change of
/// what the card gives, and then who is handed the card. A press in the form costs
/// as much there as it did. Where the card stands in its place, nobody but who has
/// changed renders.
#[test]
fn a_page_renders_once_more_for_each_change_of_a_card_that_it_took_apart() {
    fn in_its_place(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = part(context, "form", free, Vec::new());
        Node::column("page", [part(context, "card", rules, vec![form])])
    }
    // Who renders for the card, and for the form.
    let pages: [(Render, &[&str], &[&str]); 2] = [
        (in_its_place, &["card"], &["form"]),
        (page_without_its_card, &["card", "main", "panel"], &["form", "main", "card", "panel"]),
    ];
    for (render, for_the_card, for_the_form) in pages {
        let mut tree = page(render);
        for turn in [1, 2, 0] {
            tree.set_environment(&TURN, turn);
            assert_eq!(rendered(&tree), for_the_card, "turn {turn}");
            tree.set_environment(&NOBODY, turn);
            assert_eq!(rendered(&tree), [""; 0], "nothing is left to render");
        }
        assert!(press(&mut tree, "form"));
        assert_eq!(rendered(&tree), for_the_form, "a press in the form");
    }
}

/// THE KNOWN LIMIT, and no wish: OWED.md, "What is taken out of a card". A card
/// that shows nothing gets something to show, while it stands nowhere itself. Who
/// found nothing in its output is not told, and shows it once it renders for
/// something else. Whoever mends that finds this test red.
#[test]
fn known_limit_a_button_of_a_card_that_opens_unseen_is_missing() {
    fn opens(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let is_open = context.env(&TURN) > 0;
        Node::column("card", own.props.content.iter().filter(|_| is_open).cloned())
    }
    fn main(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let (all, panel) = opened(context, Some(free), opens);
        let own = Node::button("again", format!("page {}", own.pressed));
        Node::column("page", [own].into_iter().chain(all).chain([panel]))
    }
    let mut tree = page(main);
    assert_eq!(says(&tree), ["page 0"]);
    tree.set_environment(&TURN, 1);
    assert_eq!(says(&tree), ["page 0"], "the button is missing");
    press(&mut tree, "page");
    assert_eq!(says(&tree), ["page 1", "form 0"]);
    tree.set_environment(&TURN, 0);
    assert_eq!(says(&tree), ["page 1"], "it goes at once");
}

/// THE KNOWN LIMIT, where the card is shown and nobody else was handed it: the
/// button is there a second time, beside it. A press on one that the card shows
/// disabled is refused; one that the card does not show any more takes it.
#[test]
fn known_limit_a_button_beside_its_card_is_pressed_though_the_card_shows_it_no_more() {
    fn twice(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = part(context, "form", free, Vec::new());
        let card = part(context, "card", rules, vec![form]);
        let beside = Node::column("beside", taken_out_of(&card));
        Node::column("page", [card, beside])
    }
    let mut tree = page(twice);
    tree.set_environment(&TURN, 1);
    assert_eq!(says(&tree), ["form 0 off", "form 0"]);
    assert!(!press(&mut tree, "form"));
    tree.set_environment(&TURN, 2);
    assert_eq!(says(&tree), ["closed", "form 0"]);
    assert!(press(&mut tree, "form"), "a press goes through");
    assert_eq!(says(&tree), ["closed", "closed"]);
}

/// THE KNOWN LIMIT, and no wish: OWED.md, "What is taken out of a card". A page takes
/// a form out of a card and hands it to a panel. The card lets the form go while the
/// panel is closed. The panel opens, and shows the form that is gone: its button looks
/// enabled, and no press is taken. So it is where the whole card was handed to a closed
/// dialog, too, or where the card is shown. It is right without either of them, and
/// where the panel is handed the card and takes the form out itself. Whoever mends that
/// finds this test red.
#[test]
fn known_limit_a_form_that_its_card_let_go_unseen_is_shown_and_takes_no_press() {
    const DIALOG: usize = 1;
    const SHOWN: usize = 2;
    /// The panel is handed the card, and that is shown or in the dialog.
    const WHOLE: usize = 4;
    fn lets_go(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let has_form = context.env(&TURN) == 0;
        let form = has_form.then(|| part(context, "form", pay, Vec::new()));
        Node::column("card", form)
    }
    fn panel(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let is_open = context.env(&CHOSEN) > 0;
        Node::column("panel", own.props.content.iter().filter(|_| is_open).cloned())
    }
    fn takes_it_out(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let is_open = context.env(&CHOSEN) > 0;
        let all = own.props.content.iter().filter(|_| is_open).flat_map(taken_out_of);
        Node::column("panel", all)
    }
    fn main<const WAY: usize>(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let card = part(context, "card", lets_go, Vec::new());
        let panel = if WAY < WHOLE {
            part(context, "panel", panel, taken_out_of(&card))
        } else {
            part(context, "panel", takes_it_out, vec![card.clone()])
        };
        let beside = match WAY % WHOLE {
            DIALOG => Some(part(context, "dialog", closed, vec![card])),
            SHOWN => Some(card),
            _ => None,
        };
        Node::column("page", [panel].into_iter().chain(beside))
    }
    let lets_go_first = |render: Render| {
        let mut tree = page(render);
        tree.set_environment(&TURN, 1);
        tree.set_environment(&CHOSEN, 1);
        tree
    };
    for render in [main::<DIALOG> as Render, main::<SHOWN>] {
        let mut tree = lets_go_first(render);
        assert!(says(&tree).contains(&"form 0".to_owned()), "it looks enabled");
        assert!(!press(&mut tree, "form"), "and nobody is there to hear it");
    }
    for render in [main::<0> as Render, main::<5>, main::<6>] {
        assert!(!says(&lets_go_first(render)).contains(&"form 0".to_owned()));
    }
    // The panel was open when the card let it go.
    for render in [main::<DIALOG> as Render, main::<SHOWN>] {
        let mut tree = page(render);
        tree.set_environment(&CHOSEN, 1);
        tree.set_environment(&TURN, 1);
        assert!(!says(&tree).contains(&"form 0".to_owned()));
    }
}

/// THE KNOWN LIMIT, and no wish: OWED.md, "A form that was the whole of". One gave a
/// form as the whole of its output, and that is in a store. It gives something else
/// while nothing of it is in the window. Who shows then what is in the store shows
/// the form, and as it was, until the one that put it there renders again. It is
/// pressed once all the same. Whoever mends that finds this test red.
#[test]
fn known_limit_a_form_is_shown_though_who_gave_it_gives_something_else() {
    /// The way out is a column of its own round the form.
    fn wraps<const FRAMES: bool>(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = part(context, "form", pay, Vec::new());
        let now = if context.env(&TURN) < 2 { form } else { Node::label("paid", "paid") };
        if FRAMES { Node::column("wraps", [now]) } else { now }
    }
    fn screen<const FRAMES: bool>(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let all = vec![part(context, "wraps", wraps::<FRAMES>, Vec::new())];
        let (store, given) = (own.props.store.clone().expect("a store"), all.clone());
        context.effect("gives", given.clone(), move |_| {
            store.set(given);
            Box::new(|| {})
        });
        Node::column("screen", all)
    }
    fn main<const FRAMES: bool>(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let store = own.props.store.clone().expect("a store");
        let shown = context.select(&store, Clone::clone);
        let props = Props {
            name: "screen",
            render: screen::<FRAMES>,
            content: Vec::new(),
            store: Some(store),
        };
        context.child_with_props("screen", props, Part::new);
        let is_open = context.env(&CHOSEN) > 0;
        Node::column("page", shown.into_iter().filter(|_| is_open))
    }
    let mut tree = page(main::<false>);
    tree.set_environment(&TURN, 2);
    assert_eq!(says(&tree), [""; 0], "closed");
    tree.set_environment(&CHOSEN, 1);
    assert_eq!(says(&tree), ["form 0"], "and not `paid`");
    assert!(press(&mut tree, "form"), "the form is asked");
    assert_eq!(says(&tree), ["form 0"]);
    assert!(!press(&mut tree, "form"), "and is over");

    // The page was open when that one changed.
    let mut tree = page(main::<false>);
    tree.set_environment(&CHOSEN, 1);
    tree.set_environment(&TURN, 2);
    assert_eq!(says(&tree), ["paid"]);

    let mut tree = page(main::<true>);
    tree.set_environment(&TURN, 2);
    tree.set_environment(&CHOSEN, 1);
    assert_eq!(says(&tree), ["paid"]);
}

/// THE KNOWN LIMIT, and no wish: OWED.md, "A field that is given twice". One puts a
/// form in a store, and gives it enabled as the whole of its output. The page shows
/// the one in the store, which the form has disabled. As soon as anybody has a style
/// class, the window looks as if that one was enabled. A press is refused all the
/// same. Whoever mends that finds this test red.
#[test]
fn known_limit_a_form_that_is_given_twice_looks_enabled_and_is_not() {
    fn off(_: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
        Node::button("pay", "form").disabled(true)
    }
    fn gives(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = part(context, "form", off, Vec::new());
        let (store, given) = (FORMS.with(Clone::clone), vec![form.clone()]);
        context.effect("gives", given.clone(), move |_| {
            store.set(given);
            Box::new(|| {})
        });
        form.disabled(false)
    }
    fn main<const STYLED: bool>(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        part(context, "gives", gives, Vec::new());
        let title = Node::column("title", []);
        let class = rustnative_core::classes!("opacity-50");
        let title = if STYLED { title.with_class(class) } else { title };
        let all = context.select(&FORMS.with(Clone::clone), Clone::clone);
        Node::column("page", [title].into_iter().chain(all))
    }
    for (render, looks) in [(main::<false> as Render, "form off"), (main::<true>, "form")] {
        FORMS.with(|store| store.set(Vec::new()));
        let mut tree = page(render);
        assert_eq!(says(&tree), [looks]);
        assert!(!press(&mut tree, "form"), "it is the one that is off");
    }
}

/// A card that came by way of a store, out of the output of who shows it from
/// there, is as it is, and so is the button out of it: that output changes with
/// the card.
#[test]
fn a_button_out_of_who_shows_its_card_is_as_the_card_has_it() {
    let pages = [
        page_that_takes_it_from_a_reader::<true> as Render,
        page_that_takes_it_from_a_reader::<false>,
    ];
    for render in pages {
        let mut tree = page(render);
        tree.set_environment(&TURN, 1);
        assert_eq!(says(&tree), ["form 0 off"]);
        assert!(!press(&mut tree, "form"));
        tree.set_environment(&TURN, 2);
        assert_eq!(says(&tree), ["closed"]);
    }
}

/// A form stands in a hidden bar, which reads it from a store, and sleeps there.
/// The bar goes, and the form is as awake as who asked for it.
#[test]
fn a_form_wakes_once_who_hid_it_is_gone() {
    fn reads(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let store = own.props.store.clone().expect("a store");
        Node::column("bar", context.select(&store, Clone::clone)).hidden(true)
    }
    fn top(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let is_open = context.env(&TURN).is_multiple_of(2);
        let props = Props { name: "bar", render: reads, ..own.props.clone() };
        let bar = is_open.then(|| context.child_with_props("bar", props, Part::new));
        Node::column("top", bar)
    }
    fn screen(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let store = own.props.store.clone().expect("a store");
        let form = part(context, "form", pay, Vec::new());
        context.effect("gives", form.clone(), move |_| {
            store.set(vec![form]);
            Box::new(|| {})
        });
        Node::column("screen", [])
    }
    fn main(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let both = [("top", top as Render), ("screen", screen)].map(|(name, render)| {
            let props = Props { name, render, ..own.props.clone() };
            context.child_with_props(name, props, Part::new)
        });
        Node::column("window", both)
    }
    let mut tree = page(main);
    for turn in 1..5 {
        tree.set_environment(&TURN, turn);
        assert_eq!(rendered(&tree)[0], "top");
        let asleep = tree.suspended_components();
        let is_asleep = asleep.iter().any(|path| path.ends_with("/form"));
        assert_eq!(is_asleep, turn % 2 == 0, "turn {turn}: {asleep:?}");
    }
}

/// A screen that is shown, and that a closed panel was handed too, makes what is
/// below it dark. Its own output is the same then, and its label is drawn for the
/// dark.
#[test]
fn what_only_looks_different_is_drawn_anew() {
    fn says(_: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
        Node::label("text", "text").with_class(rustnative_core::classes!("dark:opacity-50"))
    }
    fn screen(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let is_dark = context.env(&TURN) % 2 == 1;
        let scheme = if is_dark { ColorScheme::Dark } else { ColorScheme::Light };
        context.provide_env(&keys::COLOR_SCHEME, scheme);
        Node::column("screen", [part(context, "says", says, Vec::new())])
    }
    fn main(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let screen = part(context, "screen", screen, Vec::new());
        let panel = part(context, "panel", closed, vec![screen.clone()]);
        Node::column("window", [screen, panel])
    }
    let mut tree = page(main);
    for turn in 1..4 {
        tree.set_environment(&TURN, turn);
        assert_eq!(rendered(&tree), ["screen"]);
        let mut opacity = 0.0;
        tree.view().visit(&mut |node, _, _| {
            if matches!(node, Node::Label(_)) {
                opacity = node.opacity();
            }
        });
        let expected = if turn % 2 == 1 { 0.5 } else { 1.0 };
        assert!((opacity - expected).abs() < 0.001, "turn {turn}: {opacity}");
    }
}

/// A page takes a card out of the output of who reads it from a store, and the
/// card reads its form from another. Both are filled in one round: what the page
/// has of the first is empty until it renders once more.
#[test]
fn a_card_and_its_form_come_out_of_two_stores_at_once() {
    fn reads(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let store = own.props.store.clone().expect("a store");
        Node::column("reads", context.select(&store, Clone::clone))
    }
    fn main(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let cards = own.props.store.clone().expect("a store");
        let forms = FORMS.with(Clone::clone);
        let mut reader = |name, store: &Store<Vec<Node>>| {
            let props =
                Props { name, render: reads, content: Vec::new(), store: Some(store.clone()) };
            context.child_with_props(name, props, Part::new)
        };
        let stored = reader("stored", &cards);
        let card = reader("card", &forms);
        let form = part(context, "form", pay, Vec::new());
        for (name, store, node) in [("card", cards, card), ("form", forms, form)] {
            context.effect(name, node.clone(), move |_| {
                store.set(vec![node]);
                Box::new(|| {})
            });
        }
        Node::column("window", taken_out_of(&stored))
    }
    let mut tree = page(main);
    assert_eq!(says(&tree), ["form 0"]);
    assert!(press(&mut tree, "form"));
    assert_eq!(says(&tree), ["form 1 off"]);
    assert!(!press(&mut tree, "form"));
}

/// A form and the card that was handed it change in one pass: the form renders
/// first, and each of the three once.
#[test]
fn what_is_handed_on_renders_before_who_was_handed_it() {
    fn form(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        Node::label("form", format!("form {}", context.env(&TURN)))
    }
    fn card(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let turn = Node::label("turn", format!("card {}", context.env(&TURN)));
        let handed = own.props.content.iter().cloned();
        Node::column("card", [turn].into_iter().chain(handed).collect::<Vec<_>>())
    }
    // The card is there before the form, and is asked for after it from then on.
    fn main(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = (context.env(&OTHER) > 0).then(|| part(context, "form", form, Vec::new()));
        part(context, "card", card, form.into_iter().collect())
    }
    let mut tree = page(main);
    tree.set_environment(&OTHER, 1);
    for turn in 1..4 {
        tree.set_environment(&TURN, turn);
        assert_eq!(says(&tree), [format!("card {turn}"), format!("form {turn}")]);
        assert_eq!(rendered(&tree), ["form", "main", "card"]);
    }
}

/// What to do instead: the page shows the card, or the card itself gives up what
/// is in it.
#[test]
fn a_card_has_the_last_word_where_it_is_shown_or_gives_it_up() {
    fn shows_the_card(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = part(context, "form", free, Vec::new());
        let card = part(context, "card", rules, vec![form]);
        let panel = part(context, "panel", closed, vec![card.clone()]);
        Node::column("page", [card, panel])
    }
    fn screen(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = part(context, "form", free, Vec::new());
        let card = part(context, "card", rules_the_bar, vec![form]);
        Node::column("screen", [part(context, "panel", closed, vec![card])])
    }
    fn lets_the_card_give(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let shown = bar(context);
        Node::column("window", [Node::row("bar", shown), part(context, "screen", screen, vec![])])
    }
    for render in [shows_the_card as Render, lets_the_card_give] {
        let mut tree = page(render);
        tree.set_environment(&TURN, 1);
        assert_eq!(says(&tree), ["form 0 off"]);
        assert!(!press(&mut tree, "form"));
        tree.set_environment(&TURN, 2);
        assert_eq!(says(&tree), ["closed"]);
    }
}

fn says_chosen(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    Node::label("chosen", format!("chosen {}", context.env(&CHOSEN)))
}

fn says_other(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    Node::label("other", format!("other {}", context.env(&OTHER)))
}

/// Says the same itself, and shows nothing of what it is handed.
fn closed_and_says(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    Node::column("closed", [says_chosen(own, context)])
}

/// The same, open.
fn open_and_says(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let own_text = says_chosen(own, context);
    let handed = own.props.content.iter().cloned();
    Node::column("open", [own_text].into_iter().chain(handed).collect::<Vec<_>>())
}

/// Where a screen has the child that says the value.
#[derive(Clone, Copy, Debug, PartialEq)]
enum To {
    Preference,
    /// Two children, and a value for each.
    PreferenceOfTwo,
    Store,
    Nobody,
    ClosedPanel,
    ClosedPanelThatSays,
    OpenPanelThatSays,
}

const WAYS: [To; 7] = [
    To::Preference,
    To::PreferenceOfTwo,
    To::Store,
    To::Nobody,
    To::ClosedPanel,
    To::ClosedPanelThatSays,
    To::OpenPanelThatSays,
];

/// A screen that provides how often it was pressed, and one more: after it has
/// asked for who says so, or before.
fn provides<const WAY: usize, const AFTER: bool>(
    own: &Part,
    context: &mut ComponentContext<'_, ()>,
) -> Node {
    let provide = |context: &mut ComponentContext<'_, ()>| {
        context.provide_env(&CHOSEN, own.pressed + 1);
        context.provide_env(&OTHER, own.pressed + 11);
    };
    if !AFTER {
        provide(context);
    }
    let child = part(context, "says", says_chosen, Vec::new());
    let mut all = vec![Node::button("go", "go")];
    match WAYS[WAY] {
        To::Preference => context.prefer(&BAR, Bar(vec![child])),
        To::PreferenceOfTwo => {
            let other = part(context, "other", says_other, Vec::new());
            context.prefer(&BAR, Bar(vec![child, other]));
        }
        To::Store => {
            let store = own.props.store.clone().expect("a store");
            context.effect("gives", child.clone(), move |_| {
                store.set(vec![child]);
                Box::new(|| {})
            });
        }
        To::Nobody => {}
        To::ClosedPanel => all.push(part(context, "panel", closed, vec![child])),
        To::ClosedPanelThatSays => {
            all.push(part(context, "panel", closed_and_says, vec![child]));
        }
        To::OpenPanelThatSays => all.push(part(context, "panel", open_and_says, vec![child])),
    }
    if AFTER {
        provide(context);
    }
    Node::column("screen", all)
}

/// Shows what went up, in either way, and the screen.
fn window_of<const WAY: usize, const AFTER: bool>(
    own: &Part,
    context: &mut ComponentContext<'_, ()>,
) -> Node {
    let store = own.props.store.clone().expect("a store");
    let mut shown = bar(context);
    shown.extend(context.select(&store, Clone::clone));
    let render = provides::<WAY, AFTER>;
    let props = Props { name: "screen", render, content: Vec::new(), store: Some(store) };
    let screen = context.child_with_props("screen", props, Part::new);
    Node::column("window", [Node::row("bar", shown), screen])
}

/// A screen asks for a child that says a value, and provides the value only after
/// that. What the child says is right wherever the screen has it, at first and
/// each time the value is another, and the window comes to rest.
#[test]
fn a_value_that_is_provided_after_its_reader_was_asked_for() {
    fn pages<const WAY: usize>() -> [(To, Render); 2] {
        [(WAYS[WAY], window_of::<WAY, true>), (WAYS[WAY], window_of::<WAY, false>)]
    }
    let pages = [
        pages::<0>(),
        pages::<1>(),
        pages::<2>(),
        pages::<3>(),
        pages::<4>(),
        pages::<5>(),
        pages::<6>(),
    ];
    // Under Miri one that went up, provided after the asking.
    let all = pages.into_iter().flatten().enumerate();
    for (at, (way, render)) in all.take(if cfg!(miri) { 1 } else { 14 }) {
        let name = format!("{way:?}, provided {}", ["after", "before"][at % 2]);
        let mut tree = page(render);
        for pressed in 0..if cfg!(miri) { 2 } else { 4 } {
            assert_eq!(tree.last_render_error(), None, "{name}, pressed {pressed}");
            let chosen = format!("chosen {}", pressed + 1);
            let other = format!("other {}", pressed + 11);
            let all: &[&str] = match way {
                To::Preference | To::Store => &[&chosen, "go"],
                To::PreferenceOfTwo => &[&chosen, &other, "go"],
                To::Nobody | To::ClosedPanel => &["go"],
                To::ClosedPanelThatSays => &["go", &chosen],
                To::OpenPanelThatSays => &["go", &chosen, &chosen],
            };
            assert_eq!(says(&tree), all, "{name}, pressed {pressed}");
            if pressed > 0 {
                // The screen for the press, who says it, the screen, which gives
                // that anew, and who shows it.
                let renders = tree.last_render_log().len();
                assert!(renders <= 5, "{name}, pressed {pressed}: {renders} renders");
            }
            press(&mut tree, "go");
        }
    }
}

/// A value that is another each time it is provided, as it equals nothing. Who
/// says it gives the same after all, so the screen has nothing to give anew.
#[test]
fn a_value_that_equals_nothing_lets_the_window_rest() {
    fn says_never(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        Node::label("never", format!("never {}", context.env(&NEVER)))
    }
    fn screen(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let child = part(context, "says", says_never, Vec::new());
        context.prefer(&BAR, Bar(vec![child]));
        context.provide_env(&NEVER, f32::NAN);
        Node::column("screen", [Node::button("go", format!("go {}", own.pressed))])
    }
    fn main(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let shown = bar(context);
        Node::column("window", [Node::row("bar", shown), part(context, "screen", screen, vec![])])
    }
    let mut tree = page(main);
    for pressed in 0..3 {
        assert_eq!(tree.last_render_error(), None, "pressed {pressed}");
        assert_eq!(says(&tree), ["never NaN", &format!("go {pressed}")]);
        press(&mut tree, "go");
    }
    assert_eq!(rendered(&tree), ["screen", "says"]);
}

/// A window whose bar shows what its screen gave, and the screen.
fn with_a_bar(context: &mut ComponentContext<'_, ()>, screen: Render) -> Node {
    let shown = bar(context);
    Node::column("window", [Node::row("bar", shown), part(context, "screen", screen, Vec::new())])
}

/// A child for each turn: each is new, and reads while the screen renders.
const EACH: [&str; 7] = ["t0", "t1", "t2", "t3", "t4", "t5", "t6"];

/// A screen provides its value after the asking, before it, and not at all, in
/// turn. Who was there says the right one, and so does who is asked for just then:
/// that one reads what the screen provided the last time, where it has not
/// provided yet, and is told.
#[test]
fn a_value_is_provided_after_before_and_not_at_all() {
    fn screen(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let turn = context.env(&TURN);
        if turn % 3 == 1 {
            context.provide_env(&CHOSEN, turn + 50);
        }
        let old = part(context, "says", says_chosen, Vec::new());
        let new = part(context, EACH[turn as usize], says_chosen, Vec::new());
        context.prefer(&BAR, Bar(vec![old, new]));
        if turn.is_multiple_of(3) {
            context.provide_env(&CHOSEN, turn + 50);
        }
        Node::column("screen", [])
    }
    let mut tree = page(|_, context| with_a_bar(context, screen));
    tree.set_environment(&CHOSEN, 1);
    for turn in [0, 1, 2, 3, 5, 4, 6, 2, 0] {
        tree.set_environment(&TURN, turn);
        assert_eq!(tree.last_render_error(), None, "turn {turn}");
        let says_it = format!("chosen {}", if turn % 3 == 2 { 1 } else { turn + 50 });
        assert_eq!(says(&tree), [says_it.clone(), says_it], "turn {turn}");
    }
}

/// A screen provides its value twice in each render, and asks between the two. The
/// last one holds.
#[test]
fn a_value_that_is_provided_twice_is_the_last_one() {
    fn screen<const PANEL: bool>(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        context.provide_env(&CHOSEN, 10 * own.pressed);
        let child = part(context, "says", says_chosen, Vec::new());
        let mut all = vec![Node::button("go", "go")];
        if PANEL {
            all.push(part(context, "panel", open_and_says, vec![child]));
        } else {
            context.prefer(&BAR, Bar(vec![child]));
        }
        context.provide_env(&CHOSEN, 10 * own.pressed + 1);
        Node::column("screen", all)
    }
    let pages: [(Render, &[usize]); 2] = [
        (|_, context| with_a_bar(context, screen::<false>), &[0]),
        (|_, context| with_a_bar(context, screen::<true>), &[1, 2]),
    ];
    for (render, places) in pages {
        let mut tree = page(render);
        for pressed in 0..4 {
            assert_eq!(tree.last_render_error(), None, "pressed {pressed}");
            let all = says(&tree);
            for place in places {
                assert_eq!(all[*place], format!("chosen {}", 10 * pressed + 1), "{places:?}");
            }
            press(&mut tree, "go");
        }
    }
}

/// The value from further up changes in the same round as the screen's own, which
/// the screen provides only in every other turn.
#[test]
fn a_value_and_the_one_above_it_change_in_one_round() {
    fn screen(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let turn = context.env(&TURN);
        let old = part(context, "says", says_chosen, Vec::new());
        let new = part(context, EACH[turn as usize], says_chosen, Vec::new());
        context.prefer(&BAR, Bar(vec![old, new]));
        if turn.is_multiple_of(2) {
            context.provide_env(&CHOSEN, turn);
        }
        Node::column("screen", [])
    }
    for after in [true, false] {
        let mut tree = if after {
            page(|_, context| {
                let all = with_a_bar(context, screen);
                let turn = context.env(&TURN);
                context.provide_env(&CHOSEN, 100 + turn);
                all
            })
        } else {
            page(|_, context| {
                let turn = context.env(&TURN);
                context.provide_env(&CHOSEN, 100 + turn);
                with_a_bar(context, screen)
            })
        };
        for turn in [1, 2, 3, 5, 4, 6, 0, 3] {
            tree.set_environment(&TURN, turn);
            assert_eq!(tree.last_render_error(), None, "turn {turn}");
            let chosen = if turn % 2 == 0 { turn } else { 100 + turn };
            let says_it = format!("chosen {chosen}");
            assert_eq!(says(&tree), [says_it.clone(), says_it], "turn {turn}");
        }
    }
}

thread_local! {
    /// What effects did, in order.
    static DID: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn did() -> Vec<String> {
    DID.with_borrow_mut(std::mem::take)
}

/// Notes `what` when it begins and when it ends.
fn notes(context: &mut ComponentContext<'_, ()>, what: u32) {
    context.effect("notes", what, move |_| {
        DID.with_borrow_mut(|did| did.push(format!("+{what}")));
        Box::new(move || DID.with_borrow_mut(|did| did.push(format!("-{what}"))))
    });
}

/// An effect that goes by a value runs for what its component read in each round.
/// Who is asked for before the value is provided has read the one from further up
/// at first, and once the screen has rendered before, what it provided the last
/// time: where that is the same, the effect runs once.
#[test]
fn an_effect_runs_first_for_what_was_provided_the_last_time() {
    fn acts(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let chosen = context.env(&CHOSEN);
        notes(context, chosen);
        Node::label("acts", chosen.to_string())
    }
    fn screen(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let turn = context.env(&TURN);
        let child = part(context, EACH[turn as usize], acts, Vec::new());
        context.provide_env(&CHOSEN, 10 + turn / 2);
        child
    }
    let mut tree = page(screen);
    assert_eq!(did(), ["+0", "-0", "+10"], "nothing was provided before");
    tree.set_environment(&TURN, 1);
    assert_eq!(did(), ["-10", "+10"], "the same is provided");
    tree.set_environment(&TURN, 2);
    assert_eq!(did(), ["-10", "+10", "-10", "+11"], "another one is provided");
    assert_eq!(says(&tree), ["11"]);
}

/// Who is asked for, for the first time, in the same render as the value changes has
/// the old one in its first render, before the value is provided. What it says is
/// right in the next round; what it keeps from the first render stays as it was.
/// Provided before the asking, that is right, too.
#[test]
fn a_child_opened_as_the_value_changes_sees_the_old_one_first() {
    fn keeps(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let chosen = context.env(&CHOSEN);
        if own.most.get() == 0 {
            own.most.set(chosen);
        }
        Node::label("keeps", format!("{chosen}, at first {}", own.most.get()))
    }
    fn screen<const AFTER: bool>(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let turn = context.env(&TURN);
        if !AFTER {
            context.provide_env(&CHOSEN, 10 + turn);
        }
        let opened = (turn > 0).then(|| part(context, "opened", keeps, Vec::new()));
        if AFTER {
            context.provide_env(&CHOSEN, 10 + turn);
        }
        Node::column("screen", opened)
    }
    for (render, first) in [(screen::<true> as Render, 10), (screen::<false>, 11)] {
        let mut tree = page(render);
        tree.set_environment(&TURN, 1);
        assert_eq!(says(&tree), [format!("11, at first {first}")]);
    }
}

/// Who gave something away renders after it, and only if it is another.
#[test]
fn who_gave_it_renders_only_if_it_is_another() {
    fn screen(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        fn halves(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
            Node::label("text", format!("text {}", context.env(&TURN) / 2))
        }
        let form = part(context, "form", halves, Vec::new());
        context.prefer(&BAR, Bar(vec![form]));
        Node::column("screen", [])
    }
    let mut tree = page(|_, context| with_a_bar(context, screen));
    for turn in 1..5 {
        tree.set_environment(&TURN, turn);
        assert_eq!(says(&tree), [format!("text {}", turn / 2)]);
        let all: &[&str] = if turn % 2 == 0 { &["form", "screen", "main"] } else { &["form"] };
        assert_eq!(rendered(&tree), all);
    }
}

/// Once it is pressed, the form says so to the screen, which renders after it and
/// asks for it no more, or hands it something else. What the form did in its
/// render before that leaves nothing behind.
#[test]
fn a_form_that_rendered_before_its_screen_may_be_let_go_by_it() {
    fn form(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        context.prefer(&COUNT, Count(own.pressed));
        notes(context, own.pressed);
        let handed = own.props.content.len();
        Node::button("go", format!("form {} {handed}", own.pressed))
    }
    fn screen<const KEEPS: bool>(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        // The form's number goes with the form.
        let count = context.preference(&COUNT).map_or(0, |count| count.0).max(own.most.get());
        own.most.set(count);
        if count > 0 && !KEEPS {
            return Node::column("screen", []);
        }
        let more = (0..count).map(|_| Node::label("more", "more")).collect();
        let form = part(context, "form", form, more);
        context.prefer(&BAR, Bar(vec![form]));
        Node::column("screen", [])
    }
    let mut tree = page(|_, context| with_a_bar(context, screen::<true>));
    assert_eq!(did(), ["+0"]);
    press(&mut tree, "form");
    assert_eq!(says(&tree), ["form 1 1"]);
    assert_eq!(did(), ["-0", "+1"], "once for the press, and not for the new props");

    let mut tree = page(|_, context| with_a_bar(context, screen::<false>));
    let _first = did();
    press(&mut tree, "form");
    assert_eq!(says(&tree), [""; 0]);
    assert_eq!(did(), ["-0"], "it ended, and did not begin anew");
    tree.set_environment(&NOBODY, 1);
    assert_eq!((rendered(&tree), did()), (Vec::new(), Vec::new()));
}

/// A form in one that only provides something, and gives the form as the whole of
/// its own output, is in its place: a press costs its own render, and no more.
#[test]
fn a_form_in_a_provider_renders_alone() {
    fn provider(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        context.provide_env(&OTHER, 1);
        own.props.content[0].clone()
    }
    fn within<const MANY: usize>(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let mut inner = part(context, "form", free, Vec::new());
        for name in &EACH[..MANY] {
            inner = part(context, name, provider, vec![inner]);
        }
        inner
    }
    fn in_a_column(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("page", [within::<2>(own, context).hidden(false)])
    }
    fn in_a_card(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let inner = within::<1>(own, context);
        part(context, "card", card, vec![inner])
    }
    for render in [within::<1> as Render, within::<2>, in_a_column, in_a_card] {
        let mut tree = page(render);
        for pressed in 1..4 {
            press(&mut tree, "form");
            assert_eq!(says(&tree), [format!("form {pressed}")]);
            assert_eq!(rendered(&tree), ["form"]);
        }
    }
}

/// KNOWN, and the same as before: what a click puts in a store is kept in state
/// like any other, and looks as it did when the component last rendered
/// (`docs/invalidation.md`, "Kept in state"). It is pressed once all the same.
#[test]
fn known_limit_what_a_click_puts_in_a_store_looks_as_it_did() {
    struct Keeps {
        store: Shared,
        kept: std::cell::RefCell<Vec<Node>>,
    }
    #[derive(Clone)]
    struct Shared(Store<Vec<Node>>);
    impl PartialEq for Shared {
        fn eq(&self, _: &Self) -> bool {
            true
        }
    }
    impl Component for Keeps {
        type Props = Shared;
        type Message = ();
        fn new(store: Shared) -> Self {
            Self { store, kept: std::cell::RefCell::default() }
        }
        fn props(&self) -> &Shared {
            &self.store
        }
        fn set_props(&mut self, store: Shared) {
            self.store = store;
        }
        fn view(&self) -> Node {
            unreachable!("rendered through `render`")
        }
        fn update(&mut self, event: Event) {
            if matches!(event, Event::Click { .. }) {
                self.store.0.set(self.kept.borrow().clone());
            }
        }
        fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
            self.kept.replace(vec![part(context, "form", pay, Vec::new())]);
            Node::column("page", [Node::button("open", "open")])
        }
    }
    fn window(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let store = own.props.store.clone().expect("a store");
        let shown = Node::row("bar", context.select(&store, Clone::clone));
        let screen = context.child_with_props("screen", Shared(store), Keeps::new);
        Node::column("window", [shown, screen])
    }
    let mut tree = page(window);
    press(&mut tree, "open");
    assert!(press(&mut tree, "form"));
    assert_eq!(says(&tree)[0], "form 0", "it disabled itself, and is shown as it was");
    assert!(!press(&mut tree, "form"), "who made it is asked");
}

/// KNOWN, and the same as before: who says `disabled` of another component's
/// button each time it renders, says with `false` that it is enabled, also where
/// it has disabled itself. Who says it only where it is so lets the button be.
#[test]
fn known_limit_disabled_false_from_outside_switches_a_button_on() {
    fn says_it(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let busy = context.env(&TURN) > 0;
        let all = own.props.content.iter().cloned().map(|one| one.disabled(busy));
        Node::column("card", all.collect::<Vec<_>>())
    }
    fn says_it_if_so(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let busy = context.env(&TURN) > 0;
        let all = own.props.content.iter().cloned();
        let all = all.map(|one| if busy { one.disabled(true) } else { one });
        Node::column("card", all.collect::<Vec<_>>())
    }
    fn page_of<const SAFE: bool>(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = part(context, "form", pay, Vec::new());
        part(context, "card", if SAFE { says_it_if_so } else { says_it }, vec![form])
    }
    for (render, is_safe) in [(page_of::<false> as Render, false), (page_of::<true>, true)] {
        let mut tree = page(render);
        tree.set_environment(&TURN, 1);
        assert!(!press(&mut tree, "form"), "the card is busy");
        tree.set_environment(&TURN, 0);
        assert!(press(&mut tree, "form"));
        assert_eq!(press(&mut tree, "form"), !is_safe);
    }
}
