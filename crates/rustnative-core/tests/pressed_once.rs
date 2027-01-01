//! A button that its component disables once it was pressed is pressed once,
//! whatever way it went to where it is shown, and however old it is there
//! (`docs/invalidation.md`, "A press is asked of who made the button, too"). A
//! press is refused where the component that made the button made it disabled or
//! hidden when it last rendered. That holds over generated pages by a law of its
//! own.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::cell::Cell;

use rustnative_core::{
    Command, CommandId, Component, ComponentContext, ComponentTree, EnvKey, Event, Node, NodeId,
    Preference, PreferenceKey, Store,
};

/// What the page renders for, and nothing else.
const TURN: EnvKey<u32> = EnvKey::new("test.turn", || 0);
const OFF: EnvKey<bool> = EnvKey::new("test.off", || false);
const SLOT: EnvKey<Vec<Node>> = EnvKey::new("test.slot", Vec::new);
/// Whether who shows a button allows what its maker may not.
const ALLOWS: EnvKey<bool> = EnvKey::new("test.allows", || false);

/// What is given up to the page.
#[derive(Debug, Clone, PartialEq)]
struct Bar(Vec<Node>);

impl Preference for Bar {
    fn reduce(mut self, next: Self) -> Self {
        self.0.extend(next.0);
        self
    }
}

const BAR: PreferenceKey<Bar> = PreferenceKey::new("test.bar");

thread_local! {
    /// What the form gives, where it goes to its card through a store.
    static FORMS: Store<Vec<Node>> = Store::new("test.forms", Vec::new());
    /// What was taken out of the card.
    static TAKEN: Store<Vec<Node>> = Store::new("test.taken", Vec::new());
}

type Render = fn(&Part, &mut ComponentContext<'_, ()>) -> Node;

/// A component that renders as it is told, and counts what reaches it.
struct Part {
    props: (Render, Vec<Node>),
    heard: u32,
}

impl Component for Part {
    type Props = (Render, Vec<Node>);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self { props, heard: 0 }
    }
    fn props(&self) -> &Self::Props {
        &self.props
    }
    fn set_props(&mut self, props: Self::Props) {
        self.props = props;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn inspect(&self) -> Option<serde_json::Value> {
        Some(self.heard.into())
    }
    fn update(&mut self, event: Event) {
        self.heard += u32::from(event.target().is_some());
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        (self.props.0)(self, context)
    }
}

fn part(
    context: &mut ComponentContext<'_, ()>,
    name: &str,
    render: Render,
    given: Vec<Node>,
) -> Node {
    context.child_with_props(name, (render, given), Part::new)
}

fn page(render: Render) -> ComponentTree {
    for store in [FORMS.with(Clone::clone), TAKEN.with(Clone::clone)] {
        store.set(Vec::new());
    }
    let tree = ComponentTree::new(Part::new((render, Vec::new())));
    assert!(tree.unsettled().is_none(), "{:?}", tree.unsettled());
    tree
}

/// How much has reached the component whose path ends so.
fn heard(tree: &ComponentTree, name: &str) -> u64 {
    let all = tree.inspected_states();
    all.iter().find(|(path, _)| path.ends_with(name)).unwrap().1.as_u64().unwrap()
}

/// The node with this key in the window, whoever made it.
fn shown(tree: &ComponentTree, path: &str, key: &str) -> Option<NodeId> {
    let node = tree.find_node(Some(path), key)?;
    tree.view().contains_id(node).then_some(node)
}

/// The first node in each of `outputs` that is not of who made that one.
fn taken_out_of(outputs: &[Node]) -> Vec<Node> {
    let content = |node: &Node| {
        let Node::Column(column) = node else { return None };
        column.children().iter().find(|one| one.id().owner() != node.id().owner()).cloned()
    };
    outputs.iter().filter_map(content).collect()
}

/// How a form sees to it that it hears of one thing only.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Once {
    Disabled,
    Hidden,
    /// The row that the button is in is disabled.
    InARow,
    /// The button is there no more.
    Gone,
    /// It is a field, and that is disabled.
    Field,
    ReadOnly,
    /// It is bound to a command that is off.
    Command,
}

const OVER: CommandId = CommandId::new("over");

thread_local! {
    static ONCE: Cell<Once> = const { Cell::new(Once::Disabled) };
}

/// A button, or a field, that hears of one press, or one change, and is the whole of
/// its form.
fn alone(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let (once, is_over) = (ONCE.get(), own.heard > 0);
    if once == Once::Command {
        context.command(Command::new(OVER, "Over").enabled(false));
    }
    let button = Node::button("go", format!("form {}", own.heard));
    let field = Node::text_input("go", "");
    match once {
        Once::Disabled => button.disabled(is_over),
        Once::Hidden => button.hidden(is_over),
        Once::InARow => Node::row("row", [button]).disabled(is_over),
        Once::Gone if is_over => Node::label("over", "over"),
        Once::Field => field.disabled(is_over),
        Once::ReadOnly => {
            // It is made so, and the form itself allows it at first.
            let set = |field: Node, is_read_only| {
                let info = field.accessibility().clone().read_only(is_read_only);
                field.with_accessibility(info)
            };
            let field = set(field, true);
            if is_over { field } else { set(field, false) }
        }
        Once::Command if is_over => button.with_command(OVER),
        Once::Gone | Once::Command => button,
    }
}

/// The same in a column of the form's own.
fn form(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    Node::column("form", [alone(own, context)])
}

/// Who has something and does not show it.
fn closed(_: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
    Node::column("panel", [])
}

/// A card that has its content from above, or from the store.
fn card_below(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    Node::column("card", context.env(&SLOT))
}

fn card_with_a_store(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    Node::column("card", context.select(&FORMS.with(Clone::clone), Clone::clone))
}

fn set(context: &mut ComponentContext<'_, ()>, store: Store<Vec<Node>>, all: Vec<Node>) {
    context.effect("gives", all.clone(), move |_| {
        store.set(all);
        Box::new(|| {})
    });
}

/// The form, and a card that has it by a provided value or by a store.
fn card_of<const STORE: bool>(context: &mut ComponentContext<'_, ()>) -> Node {
    let form = part(context, "form", form, Vec::new());
    if STORE {
        set(context, FORMS.with(Clone::clone), vec![form]);
        part(context, "card", card_with_a_store, Vec::new())
    } else {
        context.provide_env(&SLOT, vec![form]);
        part(context, "card", card_below, Vec::new())
    }
}

/// The card is also in a closed panel, and the page shows what is in the card.
fn taken_by_the_page<const STORE: bool>(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let _ = context.env(&TURN);
    let card = card_of::<STORE>(context);
    let panel = part(context, "panel", closed, vec![card.clone()]);
    Node::column("page", taken_out_of(&[card]).into_iter().chain([panel]))
}

/// The same a level deeper: the card that the page takes apart shows another one.
fn taken_by_the_page_from_deeper<const STORE: bool>(
    _: &Part,
    context: &mut ComponentContext<'_, ()>,
) -> Node {
    fn outer(own: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("outer", own.props.1.clone())
    }
    let _ = context.env(&TURN);
    let card = card_of::<STORE>(context);
    let outer = part(context, "outer", outer, vec![card]);
    let panel = part(context, "panel", closed, vec![outer.clone()]);
    let inside = taken_out_of(&taken_out_of(&[outer]));
    Node::column("page", inside.into_iter().chain([panel]))
}

/// The card is also handed to the form, which does not show it. The card is asked
/// for first, so it has the form from a store.
fn handed_to_its_giver(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    let _ = context.env(&TURN);
    let card = part(context, "card", card_with_a_store, Vec::new());
    let form = part(context, "form", form, vec![card.clone()]);
    set(context, FORMS.with(Clone::clone), vec![form]);
    Node::column("page", taken_out_of(&[card]))
}

/// Nothing is closed, and the page takes nothing apart: it hands the card to
/// another one, which shows what is in it.
fn taken_by_another_card<const STORE: bool>(
    _: &Part,
    context: &mut ComponentContext<'_, ()>,
) -> Node {
    fn other(own: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("other", taken_out_of(&own.props.1))
    }
    let _ = context.env(&TURN);
    let card = card_of::<STORE>(context);
    Node::column("page", [part(context, "other", other, vec![card])])
}

/// One that is not shown takes it out, and puts it in a store. The screen that it
/// is in is asked for before the form, or after it.
fn taken_unseen<const FIRST: bool>(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
    fn taker(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        set(context, TAKEN.with(Clone::clone), taken_out_of(&own.props.1));
        Node::column("taker", [])
    }
    fn screen(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let card = part(context, "card", card_with_a_store, Vec::new());
        Node::column("screen", [part(context, "taker", taker, vec![card])])
    }
    let _ = context.env(&TURN);
    if FIRST {
        part(context, "screen", screen, Vec::new());
    }
    let form = part(context, "form", form, Vec::new());
    set(context, FORMS.with(Clone::clone), vec![form]);
    if !FIRST {
        part(context, "screen", screen, Vec::new());
    }
    Node::column("page", context.select(&TAKEN.with(Clone::clone), Clone::clone))
}

const PAGES: [(&str, Render); 9] = [
    ("the page, provided", taken_by_the_page::<false>),
    ("the page, store", taken_by_the_page::<true>),
    ("the page, deeper, provided", taken_by_the_page_from_deeper::<false>),
    ("the page, deeper, store", taken_by_the_page_from_deeper::<true>),
    ("also handed to its giver", handed_to_its_giver),
    ("another card, provided", taken_by_another_card::<false>),
    ("another card, store", taken_by_another_card::<true>),
    ("unseen, after the form", taken_unseen::<false>),
    ("unseen, before the form", taken_unseen::<true>),
];

/// Presses the button, wherever it is in the window; `None` if it is not there.
fn press(tree: &mut ComponentTree) -> Option<bool> {
    let path = tree.inspected_states().into_keys().find(|path| path.ends_with("/form")).unwrap();
    let target = shown(tree, &path, "go")?;
    let event = match ONCE.get() {
        Once::Field | Once::ReadOnly => Event::TextChanged { target, value: "typed".to_owned() },
        _ => Event::Click { target },
    };
    // A Live session asks this before it takes an event of its client.
    let could = tree.could_send(&event);
    let is_taken = tree.dispatch(event);
    assert_eq!(could, is_taken, "what a client could send is what is taken");
    Some(is_taken)
}

/// The pages where the first press is not taken, or another one is.
fn wrong_after(turns: impl Fn(&mut ComponentTree)) -> Vec<String> {
    let mut wrong = Vec::new();
    for (name, render) in PAGES {
        let mut tree = page(render);
        let mut taken = vec![press(&mut tree)];
        for _ in 0..3 {
            turns(&mut tree);
            taken.push(press(&mut tree));
        }
        if taken[0] != Some(true) || heard(&tree, "/form") != 1 {
            wrong.push(format!("{name}: {taken:?}, counted {}", heard(&tree, "/form")));
        }
    }
    wrong
}

#[test]
fn a_button_is_pressed_once_when_it_is_pressed_again_at_once() {
    assert_eq!(wrong_after(|_| {}), [""; 0], "taken, and counted");
}

/// The page renders for something else between the two, which may bring back an
/// older button.
#[test]
fn a_button_is_pressed_once_when_the_page_has_rendered_since() {
    let turns = |tree: &mut ComponentTree| {
        tree.set_environment(&TURN, tree.environment(&TURN) + 1);
    };
    assert_eq!(wrong_after(turns), [""; 0], "taken, and counted");
}

/// The same of a button that is hidden, that is in a row which is disabled, that is
/// there no more, and that has a command which is off; and of a field that is
/// disabled, or read only.
#[test]
fn whatever_stops_a_form_from_hearing_more_stops_it_wherever_it_is_shown() {
    let all = [Once::Hidden, Once::InARow, Once::Gone, Once::Field, Once::ReadOnly, Once::Command];
    for once in all {
        ONCE.set(once);
        let turns = |tree: &mut ComponentTree| {
            tree.set_environment(&TURN, tree.environment(&TURN) + 1);
        };
        assert_eq!(wrong_after(|_| {}), [""; 0], "{once:?}: taken, and counted");
        assert_eq!(wrong_after(turns), [""; 0], "{once:?}, and the page renders");
    }
}

/// Who shows a button that is the whole of a form may enable it, and what it says
/// last holds.
#[test]
fn a_button_that_the_page_enables_is_pressed() {
    fn bare(own: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
        Node::button("go", format!("form {}", own.heard)).disabled(true)
    }
    fn main(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("page", [part(context, "form", bare, Vec::new()).disabled(false)])
    }
    let mut tree = page(main);
    for pressed in 1..4 {
        assert_eq!(press(&mut tree), Some(true));
        assert_eq!(heard(&tree, "/form"), pressed);
    }
}

/// A button that a form puts in a store, and not in its own output, is of who
/// shows it: that one hears the press, and it is as it is there.
#[test]
fn a_button_that_its_maker_does_not_show_is_of_who_shows_it() {
    fn gives(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let button = Node::button("go", "go").disabled(own.heard > 0);
        set(context, FORMS.with(Clone::clone), vec![button]);
        Node::column("form", [])
    }
    fn main(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        part(context, "form", gives, Vec::new());
        let all = context.select(&FORMS.with(Clone::clone), Clone::clone);
        let own = Node::label("heard", own.heard.to_string());
        Node::column("page", all.into_iter().chain([own]))
    }
    let mut tree = page(main);
    for pressed in 1..4 {
        let target = shown(&tree, "main", "go").unwrap();
        assert!(tree.dispatch(Event::Click { target }));
        assert_eq!((heard(&tree, "main"), heard(&tree, "/form")), (pressed, 0));
    }
}

/// A button made while an event was handled is as it was made, once it is shown.
#[test]
fn a_button_that_was_made_in_a_handler_is_pressed_as_it_was_made() {
    /// Whether its button takes another press, which is made when it is pressed.
    struct Keeps(Node, u32);
    impl Component for Keeps {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self(Node::button("go", "0"), 0)
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::column("keeps", [self.0.clone()])
        }
        fn update(&mut self, _: Event) {
            self.1 += 1;
            self.0 = Node::button("go", self.1.to_string()).disabled(self.1 > 1);
        }
    }
    let mut tree = ComponentTree::new(Keeps::new(()));
    let target = tree.find_node(None, "go").unwrap();
    let taken = [(); 4].map(|()| tree.dispatch(Event::Click { target }));
    assert_eq!(taken, [true, true, false, false]);
}

/// A form that is a button and nothing else, and gives it disabled once it was
/// pressed.
fn bare(own: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
    Node::button("go", format!("form {}", own.heard)).disabled(own.heard > 0)
}

/// Who shows an old one says something else of it: that it has a class, or that
/// it is not hidden.
#[test]
fn a_button_with_something_else_set_on_it_is_pressed_once() {
    type Sets = fn(Node) -> Node;
    thread_local! {
        static SETS: Cell<Sets> = const { Cell::new(|node| node) };
    }
    fn other(own: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("other", taken_out_of(&own.props.1).into_iter().map(SETS.get()))
    }
    fn main(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let _ = context.env(&TURN);
        let form = part(context, "form", bare, Vec::new());
        context.provide_env(&SLOT, vec![form]);
        let card = part(context, "card", card_below, Vec::new());
        Node::column("page", [part(context, "other", other, vec![card])])
    }
    let all: [(&str, Sets); 3] = [
        ("opacity", |node| node.with_opacity(0.5)),
        ("not hidden", |node| node.hidden(false)),
        ("a name", |node| {
            let info = node.accessibility().clone();
            node.with_accessibility(info)
        }),
    ];
    for (name, sets) in all {
        SETS.set(sets);
        let mut tree = page(main);
        assert_eq!(press(&mut tree), Some(true), "{name}");
        for turn in 1..4 {
            tree.set_environment(&TURN, turn);
            press(&mut tree);
            assert_eq!(heard(&tree, "/form"), 1, "{name}");
        }
    }
}

/// A button has a command of its own that is off. Who shows it may bind it to one
/// that is on, and then only that one counts.
#[test]
fn a_button_that_the_page_binds_to_its_own_command_is_pressed() {
    const OWN: CommandId = CommandId::new("own");
    const PAGE: CommandId = CommandId::new("page");
    fn off(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        context.command(Command::new(OWN, "Own").enabled(false));
        Node::button("go", "form").with_command(OWN)
    }
    fn main<const BINDS: bool>(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        context.command(Command::new(PAGE, "Page"));
        let form = part(context, "form", off, Vec::new());
        Node::column("page", [if BINDS { form.with_command(PAGE) } else { form }])
    }
    assert_eq!(press(&mut page(main::<true>)), Some(true));
    assert_eq!(press(&mut page(main::<false>)), Some(false));
}

/// A component that gives a form as its own output enables it, or shows it, and is
/// not the one that the page asked for.
#[test]
fn a_button_that_one_between_enables_is_pressed() {
    fn off(own: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
        Node::button("go", format!("form {}", own.heard)).disabled(true).hidden(true)
    }
    fn between(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        part(context, "form", off, Vec::new()).disabled(false).hidden(false)
    }
    fn outer(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        part(context, "between", between, Vec::new())
    }
    fn main(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("page", [part(context, "outer", outer, Vec::new())])
    }
    let mut tree = page(main);
    for pressed in 1..4 {
        assert_eq!(press(&mut tree), Some(true));
        assert_eq!(heard(&tree, "/form"), pressed);
    }
}

/// A button that a component makes, and has not in its own output, is of who shows
/// it, whatever way it got there. It is pressed as that one has it: each press is
/// that one's while it is enabled, and none once its maker gives it disabled.
#[test]
fn a_button_that_is_nowhere_in_its_makers_output_is_pressed_where_it_is() {
    fn made(context: &mut ComponentContext<'_, ()>) -> Node {
        Node::button("go", "go").disabled(context.env(&TURN) > 0)
    }
    fn shows(own: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("shows", own.props.1.clone())
    }
    fn shows_slot(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("shows", context.env(&SLOT))
    }
    fn stores(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let button = made(context);
        set(context, FORMS.with(Clone::clone), vec![button]);
        Node::column("maker", [])
    }
    fn prefers(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let button = made(context);
        context.prefer(&BAR, Bar(vec![button]));
        Node::column("maker", [])
    }
    fn provided(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let button = made(context);
        context.provide_env(&SLOT, vec![button]);
        Node::column("page", [part(context, "shows", shows_slot, Vec::new())])
    }
    fn in_props(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let button = made(context);
        Node::column("page", [part(context, "shows", shows, vec![button])])
    }
    fn in_a_store(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        part(context, "maker", stores, Vec::new());
        Node::column("page", context.select(&FORMS.with(Clone::clone), Clone::clone))
    }
    fn preferred(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        part(context, "maker", prefers, Vec::new());
        Node::column("page", context.preference(&BAR).map_or_else(Vec::new, |bar| bar.0))
    }
    let pages: [(&str, Render, &str); 4] = [
        ("provided", provided, "main/shows"),
        ("in props", in_props, "main/shows"),
        ("in a store", in_a_store, "main"),
        ("preferred", preferred, "main"),
    ];
    for (name, render, shows) in pages {
        let mut tree = page(render);
        for pressed in 1..3 {
            let target = shown(&tree, shows, "go").unwrap();
            assert!(tree.dispatch(Event::Click { target }), "{name}: it is enabled");
            assert_eq!(heard(&tree, shows), pressed, "{name}");
        }
        tree.set_environment(&TURN, 1);
        let target = shown(&tree, shows, "go").unwrap();
        assert!(!tree.dispatch(Event::Click { target }), "{name}: it is disabled");
        assert_eq!(heard(&tree, shows), 2, "{name}");
    }
}

/// Two buttons of one key, of which a form shows one and gives the other away: the
/// one that it does not show is of who shows it, so each is asked for by itself.
#[test]
fn of_two_buttons_with_one_key_the_one_that_is_pressed_is_asked() {
    fn both<const SHOWN_IS_OFF: bool>(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let button = |is_off| Node::button("go", "go").disabled(is_off);
        set(context, FORMS.with(Clone::clone), vec![button(!SHOWN_IS_OFF)]);
        Node::column("form", [button(SHOWN_IS_OFF)])
    }
    fn main<const SHOWN_IS_OFF: bool>(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = part(context, "form", both::<SHOWN_IS_OFF>, Vec::new());
        let given = context.select(&FORMS.with(Clone::clone), Clone::clone);
        Node::column("page", std::iter::once(form).chain(given))
    }
    for (render, shown_is_off) in [(main::<false> as Render, false), (main::<true>, true)] {
        let mut tree = page(render);
        let [own, given] = ["main/form", "main"].map(|path| shown(&tree, path, "go").unwrap());
        assert_eq!(tree.dispatch(Event::Click { target: own }), !shown_is_off);
        assert_eq!(tree.dispatch(Event::Click { target: given }), shown_is_off);
    }
}

/// A form uses the button's key for something else once it was pressed. What is
/// asked is what the form has under that key now: a disabled button refuses, an
/// enabled one is pressed, as it would be in a window that is as old.
#[test]
fn a_key_that_is_something_else_now_is_asked_as_it_is_now() {
    fn other(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let is_off = context.env(&OFF);
        let next = Node::button("go", "another").disabled(is_off);
        Node::column("form", [if own.heard == 0 { Node::button("go", "go") } else { next }])
    }
    fn main(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = part(context, "form", other, Vec::new());
        context.provide_env(&SLOT, vec![form]);
        let card = part(context, "card", card_below, Vec::new());
        let panel = part(context, "panel", closed, vec![card.clone()]);
        Node::column("page", taken_out_of(&[card]).into_iter().chain([panel]))
    }
    for (is_off, counted) in [(true, 1), (false, 2)] {
        let mut tree = page(main);
        tree.set_environment(&OFF, is_off);
        assert_eq!(press(&mut tree), Some(true));
        assert_eq!(press(&mut tree), Some(!is_off));
        assert_eq!(heard(&tree, "/form"), counted);
    }
}

/// A button that was disabled is pressed again once it is enabled, by who made it
/// or by the card that shows it, wherever it stands.
#[test]
fn a_button_that_is_enabled_again_is_pressed_again() {
    fn form(own: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let button = Node::button("go", format!("form {}", own.heard));
        Node::column("form", [button.disabled(context.env(&OFF))])
    }
    fn main<const STORE: bool>(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = part(context, "form", form, Vec::new());
        let card = if STORE {
            set(context, FORMS.with(Clone::clone), vec![form]);
            part(context, "card", card_with_a_store, Vec::new())
        } else {
            context.provide_env(&SLOT, vec![form]);
            part(context, "card", card_below, Vec::new())
        };
        let panel = part(context, "panel", closed, vec![card.clone()]);
        Node::column("page", taken_out_of(&[card]).into_iter().chain([panel]))
    }
    for render in [main::<false> as Render, main::<true>] {
        let mut tree = page(render);
        for pressed in 1..4 {
            assert_eq!(press(&mut tree), Some(true));
            tree.set_environment(&OFF, true);
            assert_eq!(press(&mut tree), Some(false));
            tree.set_environment(&OFF, false);
            assert_eq!(heard(&tree, "/form"), pressed);
        }
    }
}

/// Two cards have a button of one key each. What one of them did with its own says
/// nothing of the other's.
#[test]
fn two_cards_with_one_key_are_asked_each_by_itself() {
    fn main(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let all = ["one", "other"].map(|name| part(context, name, bare, Vec::new()));
        Node::column("page", all)
    }
    let mut tree = page(main);
    let [one, other] = ["main/one", "main/other"].map(|path| shown(&tree, path, "go").unwrap());
    let mut click = |target| tree.dispatch(Event::Click { target });
    assert_eq!([click(one), click(one), click(other), click(other)], [true, false, true, false]);
}

/// Who shows a button sets something on it each time, and allows it only now and
/// then: that it is enabled, shown, or written in. That holds whatever way the button
/// goes from there, and whoever speaks first.
#[test]
fn what_is_allowed_beside_something_else_holds() {
    fn maker(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let is_off = context.env(&OFF);
        let button = Node::button("go", "go");
        match ONCE.get() {
            Once::Hidden => button.hidden(is_off),
            Once::ReadOnly => read_only(Node::text_input("go", ""), is_off),
            _ => button.disabled(is_off),
        }
    }
    fn read_only(field: Node, is_off: bool) -> Node {
        let info = field.accessibility().clone().read_only(is_off);
        field.with_accessibility(info)
    }
    fn allowed(context: &mut ComponentContext<'_, ()>) -> Node {
        let node = part(context, "form", maker, Vec::new());
        match ONCE.get() {
            _ if !context.env(&ALLOWS) => node,
            Once::Hidden => node.hidden(false),
            Once::ReadOnly => read_only(node, false),
            _ => node.disabled(false),
        }
    }
    fn faded(context: &mut ComponentContext<'_, ()>) -> Vec<Node> {
        let _ = context.env(&TURN);
        vec![allowed(context).with_opacity(0.5)]
    }
    fn shows(own: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("shows", own.props.1.clone())
    }
    fn itself(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("page", faded(context))
    }
    fn in_props(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let all = faded(context);
        Node::column("page", [part(context, "shows", shows, all)])
    }
    fn provided(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let all = faded(context);
        context.provide_env(&SLOT, all);
        Node::column("page", [part(context, "card", card_below, Vec::new())])
    }
    fn in_a_store(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let all = faded(context);
        set(context, FORMS.with(Clone::clone), all);
        Node::column("page", [part(context, "card", card_with_a_store, Vec::new())])
    }
    fn preferred(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        fn prefers(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
            let all = faded(context);
            context.prefer(&BAR, Bar(all));
            Node::column("prefers", [])
        }
        part(context, "prefers", prefers, Vec::new());
        Node::column("page", context.preference(&BAR).map_or_else(Vec::new, |bar| bar.0))
    }
    /// Nothing else is set, and who allows it gives it as its own output.
    fn between(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        fn allows(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
            allowed(context)
        }
        let all = vec![part(context, "between", allows, Vec::new())];
        set(context, FORMS.with(Clone::clone), all);
        let _ = context.env(&TURN);
        Node::column("page", context.select(&FORMS.with(Clone::clone), Clone::clone))
    }
    let pages: [(&str, Render); 6] = [
        ("itself", itself),
        ("in props", in_props),
        ("provided", provided),
        ("in a store", in_a_store),
        ("preferred", preferred),
        ("between", between),
    ];
    // Four steps, each of which who shows it allows it or no more, its maker stops it
    // or no more, or the page renders for something else: every order of them.
    let every = (0..81).step_by(if cfg!(miri) { 27 } else { 1 });
    let mut wrong = Vec::new();
    for once in [Once::Disabled, Once::Hidden, Once::ReadOnly] {
        ONCE.set(once);
        for ((name, render), steps) in
            pages.iter().flat_map(|page| every.clone().map(move |all| (page, all)))
        {
            let mut tree = page(*render);
            let mut said = String::new();
            for at in 0..4 {
                match steps / 3_u32.pow(at) % 3 {
                    0 => {
                        tree.set_environment(&ALLOWS, !tree.environment(&ALLOWS));
                        said += " allows";
                    }
                    1 => {
                        tree.set_environment(&OFF, !tree.environment(&OFF));
                        said += " off";
                    }
                    _ => {
                        tree.set_environment(&TURN, tree.environment(&TURN) + 1);
                        said += " renders";
                    }
                }
            }
            // Pressed once in each page, as a press has the form render, and all that
            // is old is given anew.
            let must = tree.environment(&ALLOWS) || !tree.environment(&OFF);
            if press(&mut tree) != Some(must) {
                wrong.push(format!("{once:?}, {name},{said}: must be {must}"));
            }
        }
    }
    assert_eq!(wrong, [""; 0]);
}

/// Puts what it is handed in the store when it is clicked.
struct Keeps(Vec<Node>);
impl Component for Keeps {
    type Props = Vec<Node>;
    type Message = ();
    fn new(all: Vec<Node>) -> Self {
        Self(all)
    }
    fn props(&self) -> &Vec<Node> {
        &self.0
    }
    fn set_props(&mut self, all: Vec<Node>) {
        self.0 = all;
    }
    fn view(&self) -> Node {
        Node::button("keep", "Keep")
    }
    fn update(&mut self, _: Event) {
        FORMS.with(|store| store.set(self.0.clone()));
    }
}

/// A click puts the form in a store, so the page shows it as it was then, however
/// often it renders. What the form says now stops the second press all the same.
#[test]
fn a_form_that_is_shown_from_an_old_copy_hears_of_one_thing_only() {
    fn main<const ALONE: bool>(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let _ = context.env(&TURN);
        let form = part(context, "form", if ALONE { alone } else { form }, Vec::new());
        let keeps = context.child_with_props("keeps", vec![form], Keeps::new);
        let all = context.select(&FORMS.with(Clone::clone), Clone::clone);
        Node::column("page", std::iter::once(keeps).chain(all))
    }
    let all = [
        Once::Disabled,
        Once::Hidden,
        Once::InARow,
        Once::Gone,
        Once::Field,
        Once::ReadOnly,
        Once::Command,
    ];
    for once in all {
        ONCE.set(once);
        for (renders, render) in [
            (false, main::<false> as Render),
            (true, main::<false>),
            (false, main::<true>),
            (true, main::<true>),
        ] {
            let mut tree = page(render);
            let keep = shown(&tree, "main/keeps", "keep").unwrap();
            assert!(tree.dispatch(Event::Click { target: keep }));
            let target = shown(&tree, "main/form", "go").unwrap();
            assert_eq!(press(&mut tree), Some(true), "{once:?}");
            for turn in 1..4 {
                if renders {
                    tree.set_environment(&TURN, turn);
                }
                assert!(tree.view().contains_id(target), "{once:?}: it is there as it was");
                assert_ne!(press(&mut tree), Some(true), "{once:?}, renders {renders}");
                assert_eq!(heard(&tree, "/form"), 1, "{once:?}, renders {renders}");
            }
        }
    }
}

/// Who shows an old copy of a field gives it a name, and that says nothing of its
/// being read only, which it is by now.
#[test]
fn a_field_that_is_only_named_in_an_old_copy_is_written_in_once() {
    fn field(own: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
        let field = Node::text_input("go", "");
        let info = field.accessibility().clone().read_only(own.heard > 0);
        field.with_accessibility(info)
    }
    fn main(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = part(context, "form", field, Vec::new());
        let keeps = context.child_with_props("keeps", vec![form], Keeps::new);
        let all = context.select(&FORMS.with(Clone::clone), Clone::clone);
        let named = |node: Node| {
            let info = node.accessibility().clone().name("Your name");
            node.with_accessibility(info)
        };
        Node::column("page", std::iter::once(keeps).chain(all.into_iter().map(named)))
    }
    ONCE.set(Once::ReadOnly);
    let mut tree = page(main);
    let keep = shown(&tree, "main/keeps", "keep").unwrap();
    assert!(tree.dispatch(Event::Click { target: keep }));
    let taken = [(); 3].map(|()| press(&mut tree));
    assert_eq!((taken, heard(&tree, "/form")), ([Some(true), Some(false), Some(false)], 1));
}

/// THE KNOWN LIMIT, and no wish: OWED.md, "A button that is taken alone out of a
/// box". Whoever mends that finds this test red.
#[test]
fn known_limit_a_button_alone_out_of_a_box_that_is_off_takes_no_press() {
    fn off(_: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
        Node::row("row", [Node::button("go", "form")]).disabled(true)
    }
    /// The button is off itself, and the page enables the one that it took out.
    fn off_itself(_: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
        Node::row("row", [Node::button("go", "form").disabled(true)])
    }
    fn main<const ITSELF: bool>(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = part(context, "form", if ITSELF { off_itself } else { off }, Vec::new());
        let Node::Row(row) = &form else { unreachable!("a form is a row") };
        let all = row.children().iter().cloned();
        Node::column("page", all.map(|one| if ITSELF { one.disabled(false) } else { one }))
    }
    /// A field that is read only in there, and the page says that it is not.
    fn read_only(_: &Part, _: &mut ComponentContext<'_, ()>) -> Node {
        let field = Node::text_input("go", "");
        let info = field.accessibility().clone().read_only(true);
        Node::row("row", [field.with_accessibility(info)])
    }
    fn page_of_a_field(_: &Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let form = part(context, "form", read_only, Vec::new());
        let Node::Row(row) = &form else { unreachable!("a form is a row") };
        let written_in = |node: &Node| {
            let info = node.accessibility().clone().read_only(false);
            node.clone().with_accessibility(info)
        };
        Node::column("page", row.children().iter().map(written_in))
    }
    for render in [main::<false> as Render, main::<true>] {
        let mut tree = page(render);
        let button = shown(&tree, "main/form", "go").unwrap();
        let mut is_off = None;
        tree.view().visit(&mut |node, _, _| {
            if node.id() == button {
                is_off = Some(node.is_disabled());
            }
        });
        assert_eq!(is_off, Some(false), "it looks enabled");
        assert_eq!(press(&mut tree), Some(false));
    }
    ONCE.set(Once::ReadOnly);
    assert_eq!(press(&mut page(page_of_a_field)), Some(false));
}
