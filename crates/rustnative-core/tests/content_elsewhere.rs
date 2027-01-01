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
    Component, ComponentContext, ComponentTree, EnvKey, Event, Node, Preference, PreferenceKey,
    Store,
};

/// What of a page is as it was, or not: each page says what it means to it.
const TURN: EnvKey<u32> = EnvKey::new("test.turn", || 0);
/// Nobody reads it: a pass with it renders what is left from the one before.
const NOBODY: EnvKey<u32> = EnvKey::new("test.nobody", || 0);

/// What a window puts in a card below it.
const SLOT: EnvKey<Vec<Node>> = EnvKey::new("test.slot", Vec::new);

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
}

impl Component for Part {
    type Props = Props;
    type Message = ();
    fn new(props: Props) -> Self {
        Self { props, pressed: 0 }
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

/// Who gave the form renders, and who reads the preference, each once; nobody
/// whose output goes on as it was.
#[test]
fn who_gave_it_renders_once_and_who_reads_it_once() {
    let mut tree = page(window_with_a_card);
    press(&mut tree, "form");
    assert_eq!(rendered(&tree), ["screen", "form", "main", "card"]);
    // By a card, which the form goes through in the same round.
    let mut tree = page(window::<2>);
    press(&mut tree, "form");
    assert_eq!(rendered(&tree), ["screen", "form", "hides", "main"]);
    let mut tree = page(two_screens);
    assert_eq!(says(&tree), ["pay left 0", "pay right 0"]);
    press(&mut tree, "pay right");
    assert_eq!(rendered(&tree), ["right", "pay right", "main"]);
    assert_eq!(says(&tree), ["pay left 0", "pay right 1 off"]);
    press(&mut tree, "pay left");
    assert_eq!(rendered(&tree), ["left", "pay left", "main"]);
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
        let all = if turn % 2 == 0 { vec!["screen", "form", "main"] } else { vec!["form"] };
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
    assert_eq!(rendered(&tree), ["l6", "form", "main"]);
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

/// THE KNOWN LIMIT, and no wish: OWED.md, "A button that is taken out of a card".
/// The card disables the button, or shows something else in its place. Who has
/// taken the button out of the card's output goes on showing it enabled, and a
/// press goes through. Whoever mends that finds this test red: what is right is
/// what [`a_card_has_the_last_word_where_it_is_shown_or_gives_it_up`] says.
#[test]
fn known_limit_a_button_out_of_its_card_is_pressed_though_the_card_disabled_it() {
    for render in [page_without_its_card as Render, page_with_a_store] {
        for (turn, after) in [(1, "form 1 off"), (2, "closed")] {
            let mut tree = page(render);
            tree.set_environment(&TURN, turn);
            assert_eq!(says(&tree), ["form 0"], "as it was, turn {turn}");
            assert!(press(&mut tree, "form"), "a press goes through, turn {turn}");
            assert_eq!(says(&tree), [after], "the page has rendered for the press");
        }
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
