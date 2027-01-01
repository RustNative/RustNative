//! What a person types into a field stays there, and its component has it, also
//! where the field is shown by somebody else (`docs/invalidation.md`, "Content
//! that gets there by another way than props").

#![allow(clippy::unwrap_used, reason = "a failed expectation in a test is the test failing")]

use rustnative_core::{
    Component, ComponentContext, ComponentTree, EnvKey, Event, Node, Preference, PreferenceKey,
    Store,
};

const SLOT: EnvKey<Vec<Node>> = EnvKey::new("test.slot", Vec::new);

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
    let paths = ["main/field", "main/gives/field"];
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
