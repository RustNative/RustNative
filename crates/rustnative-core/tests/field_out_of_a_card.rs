//! What a person types into a field stays there, and its component has it, also
//! where the field is shown by somebody else (`docs/invalidation.md`, "Content
//! that gets there by another way than props").

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]

use rustnative_core::{
    Component, ComponentContext, ComponentTree, EnvKey, Event, Node, Preference, PreferenceKey,
    Store,
};

const SLOT: EnvKey<Vec<Node>> = EnvKey::new("test.slot", Vec::new);
/// Whether the page shows what it was given, and whether who gave it gives that no
/// more.
const IS_OPEN: EnvKey<bool> = EnvKey::new("test.open", || false);
const IS_OVER: EnvKey<bool> = EnvKey::new("test.over", || false);

/// What goes up.
#[derive(Debug, Clone, PartialEq)]
struct Bar(Vec<Node>);

impl Preference for Bar {
    fn reduce(mut self, next: Self) -> Self {
        self.0.extend(next.0);
        self
    }
}

const BAR: PreferenceKey<Bar> = PreferenceKey::new("test.bar");

type Render = fn(&mut Part, &mut ComponentContext<'_, ()>) -> Node;

#[derive(Clone)]
struct Props {
    render: Render,
    store: Store<Vec<Node>>,
    content: Vec<Node>,
}

impl PartialEq for Props {
    fn eq(&self, other: &Self) -> bool {
        self.content == other.content
    }
}

/// A component that renders as its props say.
struct Part {
    props: Props,
    /// What was typed.
    text: String,
    /// How often it was pressed.
    pressed: u32,
    /// Content that it keeps.
    kept: Vec<Node>,
}

impl Component for Part {
    type Props = Props;
    type Message = ();
    fn new(props: Props) -> Self {
        let kept = props.content.clone();
        Self { props, text: String::new(), pressed: 0, kept }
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
        match event {
            Event::TextChanged { value, .. } => self.text = value,
            Event::Click { .. } => {
                self.pressed += 1;
                // The one that gives its field away here, and not in an effect.
                if !self.kept.is_empty() {
                    self.props.store.set(self.kept.clone());
                }
            }
            _ => {}
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        (self.props.render)(self, context)
    }
    fn inspect(&self) -> Option<serde_json::Value> {
        Some(self.text.clone().into())
    }
}

fn part(
    own: &Part,
    context: &mut ComponentContext<'_, ()>,
    (key, render): (&str, Render),
    handed: Vec<Node>,
) -> Node {
    let props = Props { render, store: own.props.store.clone(), content: handed };
    context.child_with_props(key, props, Part::new)
}

/// A field with what was typed.
fn field(own: &mut Part, _: &mut ComponentContext<'_, ()>) -> Node {
    Node::column("field", [Node::text_input("name", own.text.clone())])
}

/// Shows what is in the store.
fn card(own: &mut Part, context: &mut ComponentContext<'_, ()>) -> Node {
    Node::column("card", context.select(&own.props.store, Clone::clone))
}

/// Is handed something, and shows nothing of it.
fn closed(_: &mut Part, _: &mut ComponentContext<'_, ()>) -> Node {
    Node::label("closed", "")
}

/// Something else in the window, that changes now and then.
fn count(own: &Part) -> Node {
    Node::button("count", own.pressed.to_string())
}

/// Types `a`, `b` and `c` into the field as a host does, which sends the whole
/// text that its field shows by then, and has `between` pressed after each: what
/// the field shows at last, and what its component has.
fn typed(render: Render, between: Option<&str>) -> (String, String) {
    typed_after(render, |_| {}, between)
}

/// The same once `first` has been done to the window.
fn typed_after(
    render: Render,
    first: fn(&mut ComponentTree),
    between: Option<&str>,
) -> (String, String) {
    fn shown(tree: &ComponentTree) -> String {
        let mut text = None;
        tree.view().visit(&mut |node, _, _| {
            if let Node::TextInput(input) = node {
                text = Some(input.value().to_owned());
            }
        });
        text.unwrap()
    }
    let store = Store::new("given", Vec::new());
    let mut tree = ComponentTree::new(Part::new(Props { render, store, content: Vec::new() }));
    if let Some(open) = tree.find_node(Some("main/gives"), "open") {
        assert!(tree.dispatch(Event::Click { target: open }));
    }
    first(&mut tree);
    let paths = ["main/field", "main/gives/field", "main/gives/wraps/field", "main/card/field"];
    let field = paths.iter().find_map(|path| tree.find_node(Some(path), "name")).unwrap();
    for letter in ["a", "b", "c"] {
        let value = shown(&tree) + letter;
        assert!(tree.dispatch(Event::TextChanged { target: field, value }));
        if let Some(path) = between {
            let count = tree.find_node(Some(path), "count").unwrap();
            assert!(tree.dispatch(Event::Click { target: count }));
        }
    }
    let states = tree.inspected_states();
    let has = states.values().filter_map(|state| state.as_str()).collect::<String>();
    (shown(&tree), has)
}

#[test]
fn a_field_out_of_a_card_keeps_what_is_typed() {
    /// Puts the field in the store, takes it out of the card, and shows it.
    fn page(own: &mut Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let card = part(own, context, ("card", card), Vec::new());
        let field = vec![part(own, context, ("field", field), Vec::new())];
        let closed = part(own, context, ("closed", closed), vec![card.clone()]);
        let store = own.props.store.clone();
        context.effect("give", field.clone(), move |_| {
            store.set(field);
            Box::new(|| {})
        });
        let Node::Column(column) = &card else { unreachable!("a card is a column") };
        let taken = column.children().to_vec();
        Node::column("page", [count(own), closed].into_iter().chain(taken))
    }
    assert_eq!(typed(page, Some("main")), ("abc".to_owned(), "abc".to_owned()));
}

/// THE KNOWN LIMIT, and no wish: OWED.md, "A field that is shown from a copy".
/// Who kept the field's output shows that, as it was then: every letter wipes out
/// the one before. Whoever mends that finds this test red.
#[test]
fn known_limit_a_field_that_is_shown_from_a_copy_loses_what_is_typed() {
    /// Puts its field in the store once it is pressed, and not again.
    fn gives(own: &mut Part, context: &mut ComponentContext<'_, ()>) -> Node {
        own.kept = vec![part(own, context, ("field", field), Vec::new())];
        Node::button("open", "open")
    }
    fn from_a_store(own: &mut Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let gives = part(own, context, ("gives", gives), Vec::new());
        let card = part(own, context, ("card", card), Vec::new());
        Node::column("page", [count(own), gives, card])
    }
    /// Shows what it was handed first, for good.
    fn keeps(own: &mut Part, _: &mut ComponentContext<'_, ()>) -> Node {
        Node::column("keeps", [count(own)].into_iter().chain(own.kept.clone()))
    }
    fn from_props(own: &mut Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let field = vec![part(own, context, ("field", field), Vec::new())];
        Node::column("page", [part(own, context, ("keeps", keeps), field)])
    }
    assert_eq!(typed(from_a_store, None), (String::new(), "c".to_owned()));
    // As long as only the field renders, it is right.
    assert_eq!(typed(from_props, None), ("abc".to_owned(), "abc".to_owned()));
    assert_eq!(typed(from_props, Some("main/keeps")), (String::new(), "c".to_owned()));
}

/// THE KNOWN LIMIT, and no wish: OWED.md, "A field that is given twice". One gives
/// the field as its own output, which the page does not show, and hands it on by a
/// provided value, too. Once the page renders it shows the field from there as it
/// was. Given in that way alone, it keeps what is typed. Whoever mends that finds
/// this test red.
#[test]
fn known_limit_a_field_that_is_given_twice_loses_what_is_typed() {
    fn up(_: &mut Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let all = context.env(&SLOT);
        context.prefer(&BAR, Bar(all));
        Node::label("up", "")
    }
    fn gives<const TWICE: bool>(own: &mut Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let field = part(own, context, ("field", field), Vec::new());
        context.provide_env(&SLOT, vec![field.clone()]);
        let up = part(own, context, ("up", up), Vec::new());
        if TWICE { field } else { up }
    }
    fn page<const TWICE: bool>(own: &mut Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let _ = part(own, context, ("gives", gives::<TWICE>), Vec::new());
        let all = context.preference(&BAR).map(|bar| bar.0.clone()).unwrap_or_default();
        Node::column("page", [count(own)].into_iter().chain(all))
    }
    assert_eq!(typed(page::<true>, None), ("abc".to_owned(), "abc".to_owned()));
    assert_eq!(typed(page::<true>, Some("main")), (String::new(), "c".to_owned()));
    assert_eq!(typed(page::<false>, Some("main")), ("abc".to_owned(), "abc".to_owned()));
}

/// THE KNOWN LIMIT, and no wish: OWED.md, "A form that was the whole of". One gave
/// the field as the whole of its output, and that is in a store. It gives something
/// else before anything of it is in the window. Who shows then what is in the store
/// has the field as it was, whatever is typed. Where that one still gives the field,
/// it keeps what is typed. Whoever mends that finds this test red.
#[test]
fn known_limit_a_field_of_one_that_gives_something_else_loses_what_is_typed() {
    fn wraps(own: &mut Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let field = part(own, context, ("field", field), Vec::new());
        if context.env(&IS_OVER) { Node::label("over", "over") } else { field }
    }
    fn gives(own: &mut Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let all = vec![part(own, context, ("wraps", wraps), Vec::new())];
        let (store, given) = (own.props.store.clone(), all.clone());
        context.effect("give", given.clone(), move |_| {
            store.set(given);
            Box::new(|| {})
        });
        Node::column("gives", all)
    }
    fn page(own: &mut Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let _ = part(own, context, ("gives", gives), Vec::new());
        let all = context.select(&own.props.store, Clone::clone);
        let is_open = context.env(&IS_OPEN);
        Node::column("page", all.into_iter().filter(|_| is_open))
    }
    let opens = |tree: &mut ComponentTree| tree.set_environment(&IS_OPEN, true);
    let is_over_first = |tree: &mut ComponentTree| {
        tree.set_environment(&IS_OVER, true);
        tree.set_environment(&IS_OPEN, true);
    };
    assert_eq!(typed_after(page, opens, None), ("abc".to_owned(), "abc".to_owned()));
    assert_eq!(typed_after(page, is_over_first, None), (String::new(), "c".to_owned()));
}

/// THE KNOWN LIMIT, and no wish: OWED.md, "A field that is given twice". One puts its
/// field in a store itself, and gives it as the whole of its output, too. An open
/// card shows it from the store. What is typed is lost as soon as the page renders
/// (not where anybody has a style class), and with each letter once that one gives
/// the field under a title. Where its output
/// is something else from the start, or has the field in a column, all is right.
/// Whoever mends that finds this test red.
#[test]
fn known_limit_a_field_that_its_own_form_puts_in_a_store_loses_what_is_typed() {
    /// Its output at first: the field, a label, or the field in a column.
    fn gives<const FIRST: u8>(own: &mut Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let field = part(own, context, ("field", field), Vec::new());
        let (store, given) = (own.props.store.clone(), vec![field.clone()]);
        context.effect("give", given.clone(), move |_| {
            store.set(given);
            Box::new(|| {})
        });
        match FIRST {
            _ if context.env(&IS_OVER) => Node::column("framed", [Node::label("title", ""), field]),
            0 => field,
            1 => Node::label("gives", ""),
            _ => Node::column("box", [field]),
        }
    }
    fn page<const FIRST: u8, const STYLED: bool>(
        own: &mut Part,
        context: &mut ComponentContext<'_, ()>,
    ) -> Node {
        let _ = part(own, context, ("gives", gives::<FIRST>), Vec::new());
        let card = part(own, context, ("card", card), Vec::new());
        let class = rustnative_core::classes!("opacity-50");
        let count = if STYLED { count(own).with_class(class) } else { count(own) };
        Node::column("page", [count, card])
    }
    let stays = |_: &mut ComponentTree| {};
    let goes_on = |tree: &mut ComponentTree| {
        tree.set_environment(&IS_OVER, true);
    };
    let typed = |page: Render| {
        [
            typed_after(page, stays, None),
            typed_after(page, stays, Some("main")),
            typed_after(page, goes_on, None),
            typed_after(page, goes_on, Some("main")),
        ]
    };
    let right = ("abc".to_owned(), "abc".to_owned());
    let lost = (String::new(), "c".to_owned());
    let all = [right.clone(), lost.clone(), lost.clone(), lost.clone()];
    assert_eq!(typed(page::<0, false>), all);
    // With a style class in the window it is drawn as that one gives it.
    assert_eq!(typed(page::<0, true>), [right.clone(), right.clone(), lost.clone(), lost]);
    for page in [page::<1, false> as Render, page::<2, false>, page::<1, true>, page::<2, true>] {
        assert_eq!(typed(page), [(); 4].map(|()| right.clone()));
    }
}

/// THE KNOWN LIMIT, and no wish: OWED.md, "What is taken out of a card". A page takes
/// a field out of a card and hands it to a panel that is closed. The card lets the
/// field go, and the panel opens then: it shows the field as it was, and what is typed
/// there is lost. So it is where the whole card is handed to a closed dialog, too, or
/// where the card is shown. Whoever mends that finds this test red.
#[test]
fn known_limit_a_field_that_a_card_let_go_unseen_loses_what_is_typed() {
    fn lets_go(own: &mut Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let field = part(own, context, ("field", field), Vec::new());
        Node::column("card", (!context.env(&IS_OVER)).then_some(field))
    }
    fn panel(own: &mut Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let is_open = context.env(&IS_OPEN);
        Node::column("panel", own.props.content.iter().filter(|_| is_open).cloned())
    }
    fn page<const IS_SHOWN: bool>(own: &mut Part, context: &mut ComponentContext<'_, ()>) -> Node {
        let card = part(own, context, ("card", lets_go), Vec::new());
        let Node::Column(column) = &card else { unreachable!("a card is a column") };
        let panel = part(own, context, ("panel", panel), column.children().to_vec());
        let beside =
            if IS_SHOWN { card } else { part(own, context, ("dialog", closed), vec![card]) };
        Node::column("page", [count(own), panel, beside])
    }
    let lets_go_first = |tree: &mut ComponentTree| {
        tree.set_environment(&IS_OVER, true);
        tree.set_environment(&IS_OPEN, true);
    };
    let lost = (String::new(), "c".to_owned());
    for page in [page::<false> as Render, page::<true>] {
        assert_eq!(typed_after(page, lets_go_first, None), lost);
    }
}
