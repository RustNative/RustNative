//! Content that one component is handed by another, in its props, is shown as it
//! is now (`docs/invalidation.md`, "Content").
//!
//! A page is a small tree of components. Each may hand what its children give to
//! the next of them, and does with what it is handed itself what its look says:
//! leave it out, frame it, give it as its own output, set something on it, hand
//! it on. A component has several looks, and a step gives one or two of them
//! another in one pass. After each step the tree must be as one that has rendered
//! whole each time.
//!
//! A step after which one output would stand in two places is not taken: no host
//! shows such a view ([`crate::TreeSnapshot::from_node`] refuses it, as every key
//! is there once), so nothing is promised of it.

use std::cell::Cell;
use std::sync::Arc;

use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;

use super::*;
use crate::accessibility::AccessibilityTree;
use crate::scheduler::SupervisionPolicy;
use crate::{ColorScheme, EnvKey, keys};

mod carried_up;

/// The look of each component, by its key's number.
const LOOKS: [EnvKey<usize>; 9] = [
    EnvKey::new("handed.0", || 0),
    EnvKey::new("handed.1", || 0),
    EnvKey::new("handed.2", || 0),
    EnvKey::new("handed.3", || 0),
    EnvKey::new("handed.4", || 0),
    EnvKey::new("handed.5", || 0),
    EnvKey::new("handed.6", || 0),
    EnvKey::new("handed.7", || 0),
    EnvKey::new("handed.8", || 0),
];
/// What a component between the hands provides, and each says.
const SAID: EnvKey<usize> = EnvKey::new("handed.said", || 0);

/// What a component is handed, by its number, where that is provided and not in
/// its props.
const SLOTS: [EnvKey<Vec<Node>>; 9] = [
    EnvKey::new("slot.0", Vec::new),
    EnvKey::new("slot.1", Vec::new),
    EnvKey::new("slot.2", Vec::new),
    EnvKey::new("slot.3", Vec::new),
    EnvKey::new("slot.4", Vec::new),
    EnvKey::new("slot.5", Vec::new),
    EnvKey::new("slot.6", Vec::new),
    EnvKey::new("slot.7", Vec::new),
    EnvKey::new("slot.8", Vec::new),
];

/// A style that holds in the dark.
static DARK: [rustnative_style::ConditionalDeclaration; 1] =
    [rustnative_style::ConditionalDeclaration {
        condition: rustnative_style::Condition {
            scheme: Some(rustnative_style::Scheme::Dark),
            ..rustnative_style::Condition::ALWAYS
        },
        declaration: rustnative_style::Declaration {
            property: rustnative_style::StyleProperty::Opacity,
            value: rustnative_style::StyleValue::Number(rustnative_style::Fixed::from_milli(250)),
        },
    }];

/// What is set on a node, one bit each.
const DISABLED: u16 = 1;
const HIDDEN: u16 = 1 << 1;
const ENABLED: u16 = 1 << 2;
const VISIBLE: u16 = 1 << 3;
const FADED: u16 = 1 << 4;
const CLASSED: u16 = 1 << 5;
const PLACED: u16 = 1 << 6;
const BOUND: u16 = 1 << 7;
const DIALOG: u16 = 1 << 8;

fn with(mut node: Node, sets: u16) -> Node {
    if sets & (DISABLED | ENABLED) != 0 {
        node = node.disabled(sets & DISABLED != 0);
    }
    if sets & (HIDDEN | VISIBLE) != 0 {
        node = node.hidden(sets & HIDDEN != 0);
    }
    if sets & FADED != 0 {
        node = node.with_opacity(0.25);
    }
    if sets & CLASSED != 0 {
        node = node.with_class(rustnative_style::DeclarationSet::from_static(&CLASS));
    }
    if sets & PLACED != 0 {
        node = node.with_item_index(7);
    }
    if sets & BOUND != 0 {
        node = node.with_command(COMMANDS[0]);
    }
    if sets & DIALOG != 0 {
        node = node.with_accessibility(AccessibilityInfo::new(AccessibilityRole::Dialog));
    }
    node
}

/// Where content is from: what the component was handed, or what a child gives,
/// each by its place; or all that is in a preference, by the key's number.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Source {
    Handed(usize),
    Child(usize),
    Read(usize),
}
use Source::{Child, Handed, Read};

/// Content, with what is set on it, in a column of its own or not.
#[derive(Clone, Copy, Debug)]
struct Shown {
    from: Source,
    sets: u16,
    framed: bool,
    part: Part,
}

/// How much of what is given is shown or handed on.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Part {
    #[default]
    Whole,
    /// Only what is first in it.
    First,
    /// Only the first in it that is of somebody else, as a button that a card was
    /// handed.
    Content,
}

/// The first node in `node`, at any depth, that is not of the one who made `node`.
fn content_in(node: &Node) -> Option<Node> {
    fn first(node: &Node, maker: Option<ComponentId>) -> Option<Node> {
        let mut inside = node.child_nodes().iter();
        inside.find_map(|one| {
            if one.id().owner() == maker { first(one, maker) } else { Some(one.clone()) }
        })
    }
    first(node, node.id().owner())
}

const fn plain(from: Source) -> Shown {
    Shown { from, sets: 0, framed: false, part: Part::Whole }
}

#[derive(Clone, Debug, Default)]
#[allow(clippy::struct_excessive_bools, reason = "each is drawn by itself")]
struct Look {
    /// The children it asks for, in this order.
    asks: Vec<usize>,
    /// What it gives as its own output; else a column of its own.
    bare: Option<Shown>,
    shows: Vec<Shown>,
    /// What it gives away in its preference.
    gives: Vec<Shown>,
    /// What is set on its column, and that one's key.
    sets: u16,
    root: bool,
    /// What it provides to those below it; an odd one makes them dark, too.
    provides: Option<usize>,
    /// Whether it provides that only once it has asked for its children, and as
    /// another value each time it was pressed.
    late: bool,
    /// Whether its button has a style for the dark.
    dark: bool,
    /// Whether a label is before its button.
    label: bool,
}

/// How something is given away.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    /// In a preference, and whether that is equal where it is the same list.
    Preference { shared: bool },
    /// In a store that an effect sets.
    Store,
}

/// How a component has what it is handed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Comes {
    #[default]
    Props,
    /// As a provided value, and whether only once all were asked for.
    Provided { late: bool },
    /// In a store that an effect of its parent sets.
    Stored,
}

#[derive(Clone, Debug, Default)]
#[allow(clippy::struct_excessive_bools, reason = "each is drawn by itself")]
struct Role {
    /// Which of [`LOOKS`] it reads.
    key: usize,
    looks: Vec<Look>,
    /// Its children, by number, and what each is handed.
    children: Vec<(usize, Vec<Shown>)>,
    /// Whether it is handed a list that is equal where it is the same one.
    shared: bool,
    comes: Comes,
    /// Whether an error boundary is round it.
    bounded: bool,
    /// The number of what it gives away, and how.
    up: Option<(usize, Way)>,
    /// Whether its button can be pressed once only.
    once: bool,
    /// Whether it has a field, too, and keeps what is typed there.
    types: bool,
}

thread_local! {
    /// The components of the page, by number. The first is the page itself.
    static PAGE: RefCell<Rc<Vec<Role>>> = RefCell::default();
    /// The component whose next render panics.
    static PANICS: Cell<Option<usize>> = const { Cell::new(None) };
}

#[derive(Clone, Debug, PartialEq)]
enum Content {
    Own(Vec<Node>),
    Shared(Arc<Vec<Node>>),
}

impl Content {
    fn new(shared: bool, all: Vec<Node>) -> Self {
        if shared { Self::Shared(Arc::new(all)) } else { Self::Own(all) }
    }

    fn all(&self) -> &[Node] {
        match self {
            Self::Own(all) => all,
            Self::Shared(all) => all,
        }
    }
}

struct Hand {
    props: (usize, Content),
    /// How often its button was pressed.
    pressed: usize,
    /// What its field was told last.
    typed: String,
}

impl Component for Hand {
    type Props = (usize, Content);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self { props, pressed: 0, typed: String::new() }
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
        Some(serde_json::json!([self.pressed, self.typed]))
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Click { .. } => self.pressed += 1,
            Event::TextChanged { value, .. } => self.typed = value,
            _ => {}
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (me, handed) = &self.props;
        let page = PAGE.with_borrow(Rc::clone);
        let role = &page[*me];
        let number = context.env(&LOOKS[role.key]) % role.looks.len();
        let look = &role.looks[number];
        let says = format!("{number} {} {}", self.pressed, context.env(&SAID));
        let provide = |context: &mut ComponentContext<'_, ()>| {
            if let Some(said) = look.provides {
                let said = said + if look.late { self.pressed } else { 0 };
                context.provide_env(&SAID, said);
                let scheme = [ColorScheme::Light, ColorScheme::Dark][said % 2];
                context.provide_env(&keys::COLOR_SCHEME, scheme);
            }
        };
        if !look.late {
            provide(context);
        }
        if *me == 0 {
            context.command(Command::new(COMMANDS[0], "command").enabled(number == 0));
        }
        let mut given = HashMap::new();
        let store = carried_up::store(*me, context);
        let handed = match role.comes {
            Comes::Props => handed.all().to_vec(),
            Comes::Provided { .. } => context.env(&SLOTS[*me]),
            Comes::Stored => carried_up::handed(*me, &store, context),
        };
        let reads = carried_up::read(role, &store, context);
        let placed = |given: &HashMap<usize, Node>, shown: &Shown, name: String| {
            let nodes = match shown.from {
                Handed(at) => handed.get(at).cloned().into_iter().collect(),
                Child(at) => given.get(&at).cloned().into_iter().collect(),
                Read(key) => reads.get(&key).cloned().unwrap_or_default(),
            };
            let nodes: Vec<Node> = match shown.part {
                Part::Whole => nodes,
                Part::First => {
                    nodes.iter().filter_map(|node| node.child_nodes().get(0).cloned()).collect()
                }
                Part::Content => nodes.iter().filter_map(content_in).collect(),
            };
            let nodes = if shown.framed && !nodes.is_empty() {
                vec![Node::column(name, nodes)]
            } else {
                nodes
            };
            nodes.into_iter().map(|node| with(node, shown.sets)).collect::<Vec<_>>()
        };
        let all = |given: &HashMap<usize, Node>, all: &[Shown], name: String| {
            let all = all.iter().enumerate();
            all.flat_map(|(at, shown)| placed(given, shown, format!("{name}-{at}"))).collect()
        };
        let mut later = Vec::new();
        for at in &look.asks {
            let (child, hands) = &role.children[*at];
            let of = &page[*child];
            let mut hands = all(&given, hands, format!("{me}-{at}"));
            match of.comes {
                Comes::Props => {}
                Comes::Provided { late: true } => later.push((*child, std::mem::take(&mut hands))),
                Comes::Provided { late: false } => {
                    context.provide_env(&SLOTS[*child], std::mem::take(&mut hands));
                }
                Comes::Stored => {
                    carried_up::hand(*child, std::mem::take(&mut hands), &store, context);
                }
            }
            let hands = Content::new(of.shared, hands);
            let (key, props) = (format!("k{child}"), (*child, hands));
            let node = if of.bounded {
                let failed = |_: &_| Node::button("retry", "retry");
                context.boundary::<Self>(key, props, SupervisionPolicy::Isolate, failed)
            } else {
                context.child_with_props(key, props, Self::new)
            };
            given.insert(*at, node);
        }
        for (child, hands) in later {
            context.provide_env(&SLOTS[child], hands);
        }
        if look.late {
            provide(context);
        }
        if let Some(up) = role.up {
            let goes_up = all(&given, &look.gives, format!("{me}-up"));
            carried_up::give(*me, up, goes_up, &store, context);
        }
        if PANICS.get() == Some(*me) {
            PANICS.set(None);
            // Without the hook, which would print it.
            std::panic::resume_unwind(Box::new("a render failed on purpose"));
        }
        let bare =
            look.bare.iter().flat_map(|shown| placed(&given, shown, format!("{me}-b"))).next();
        if let Some(node) = bare {
            return node;
        }
        let shows: Vec<Node> = all(&given, &look.shows, me.to_string());
        let mut button = Node::button(format!("press-{me}"), says);
        if look.dark {
            button = button.with_class(rustnative_style::DeclarationSet::from_static(&DARK));
        }
        if role.once && self.pressed > 0 {
            button = button.disabled(true);
        }
        let root = format!("{me}-root-{}", look.root);
        let label = look.label.then(|| Node::label(format!("label-{me}"), number.to_string()));
        let field = role.types.then(|| Node::text_input(format!("field-{me}"), &*self.typed));
        let own = label.into_iter().chain([button]).chain(field);
        with(Node::column(root, own.chain(shows)), look.sets)
    }
}

/// Gives the keys their looks, without a render.
fn set(tree: &mut ComponentTree, looks: &[(usize, usize)]) {
    for (key, look) in looks {
        tree.env_version += 1;
        tree.environment.set(&LOOKS[*key], *look, tree.env_version);
    }
}

/// What one step does.
#[derive(Clone, Debug, Default)]
struct Step {
    /// The keys that are given another look, all in one pass.
    looks: Vec<(usize, usize)>,
    /// The component whose render panics in that pass.
    panics: Option<usize>,
    /// The component whose button is pressed after it.
    presses: Option<usize>,
}

/// One page three times over, and what came of the steps.
#[allow(clippy::struct_excessive_bools, reason = "each is asked by itself")]
struct Trees {
    /// Renders what the steps ask for.
    live: ComponentTree,
    /// Has rendered whole after each step.
    whole: ComponentTree,
    /// Takes the looks first, to see whether something would stand twice.
    ahead: ComponentTree,
    taken: usize,
    /// Whether a render has panicked, of which the one ahead does not know.
    has_panicked: bool,
    /// Whether something has stood twice after that: nothing more is taken.
    is_over: bool,
    /// The looks before the step, by key.
    before: HashMap<usize, usize>,
    /// Whose button, which can be pressed once only, was pressed.
    spent: Vec<usize>,
    /// Whether nothing counts but what a person does, however the page looks.
    only_presses: bool,
    /// Whether a field may have lost what was typed.
    loses_text: bool,
    /// Who was without content when its parent wanted to take that out of its
    /// output.
    empty: HashSet<(usize, usize)>,
    /// What the whole of each one's output was, and whether it was in the window.
    gave: HashMap<usize, (NodeId, bool)>,
    /// Content that was the whole of somebody's output until a step before which it
    /// was not in the window, and who that was.
    left: HashSet<(ComponentId, NodeId)>,
    /// What was in a card, by who takes it out of it: whether it was in the window,
    /// and whether the card was.
    had: HashMap<(usize, usize), (NodeId, bool, bool)>,
    /// Content that a card let go while nobody saw it, or was shown itself, and the
    /// card.
    let_go: HashSet<(ComponentId, NodeId)>,
}

impl Trees {
    fn new(page: Vec<Role>) -> Self {
        PAGE.set(Rc::new(page));
        let [live, whole, ahead] =
            [(); 3].map(|()| ComponentTree::new(Hand::new((0, Content::Own(Vec::new())))));
        assert_eq!(live.unsettled(), None, "the first render comes to rest");
        let mut trees = Self {
            live,
            whole,
            ahead,
            taken: 0,
            has_panicked: false,
            is_over: false,
            before: HashMap::new(),
            spent: Vec::new(),
            only_presses: false,
            loses_text: false,
            empty: HashSet::new(),
            gave: HashMap::new(),
            left: HashSet::new(),
            had: HashMap::new(),
            let_go: HashSet::new(),
        };
        trees.note_what_is_not_followed();
        trees
    }

    /// Takes `step` if nothing stands in two places then, and compares.
    fn step(&mut self, step: &Step) -> Result<(), TestCaseError> {
        let before = step.looks.iter().map(|(key, _)| (*key, self.ahead.environment(&LOOKS[*key])));
        let before = before.collect::<Vec<_>>();
        self.before = before.iter().copied().collect();
        if self.is_over {
            return Ok(());
        }
        if !self.look_ahead(&step.looks) {
            self.look_ahead(&before);
            return Ok(());
        }
        self.taken += 1;
        for tree in [&mut self.live, &mut self.whole] {
            set(tree, &step.looks);
            if let Some(id) = step.panics.and_then(|panics| hand(tree, panics)) {
                tree.mark_dirty(id, RenderCause::Event);
            }
        }
        for (tree, whole) in [(&mut self.live, false), (&mut self.whole, true)] {
            PANICS.set(step.panics);
            let rendered =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tree.render_pass(whole)));
            PANICS.set(None);
            // No boundary was above it: the next pass renders what is left.
            let rendered = rendered.unwrap_or_else(|_| tree.render_pass(whole));
            // Before who reads something has the new one, one of its rounds may
            // show the old one beside it.
            let is_twice = matches!(rendered, Err(crate::RenderError::DuplicateNodeKey { .. }));
            let is_late = |role: &Role| role.up.is_some() || role.comes != Comes::Props;
            let gives = PAGE.with_borrow(|page| page.iter().any(is_late));
            prop_assert!(rendered.is_ok() || (gives && is_twice), "{:?}", rendered);
        }
        self.has_panicked |= step.panics.is_some();
        if !carried_up::render_whole(&mut self.whole) || !stands_once(&self.whole) {
            prop_assert!(self.has_panicked, "something stands twice, and did not ahead");
            self.is_over = true;
            return Ok(());
        }
        self.note_what_is_not_followed();
        self.compare()?;
        if step.panics.is_none() && !self.only_presses {
            self.counts()?;
            if let Some(one) = self.renders_alone(&step.looks).filter(|_| !self.has_panicked) {
                let log = &self.live.render_log;
                prop_assert!(log.len() <= 1, "only {} has changed: {:#?}", one, log);
            }
        }
        if let Some(number) = step.presses {
            self.press(number)?;
            self.compare()?;
            self.spent.extend(Some(number).filter(|one| is_once(*one)));
        }
        // None of them takes another one, now or after any later step.
        for number in std::mem::take(&mut self.spent) {
            self.press(number)?;
            self.spent.push(number);
        }
        if self.only_presses && self.spent.is_empty() {
            self.presses_count()?;
        }
        self.keeps_what_is_typed()?;
        self.counts_once()
    }

    /// Notes whether somebody does now what the runtime does not follow
    /// (docs/invalidation.md, "Ways that are not followed"). What is shown may be
    /// old from there on, and nothing but what a person does is judged. Each is known
    /// by what makes it, in the tree that renders whole:
    ///
    /// - a card opens unseen: its parent wanted to take content out of it when it had
    ///   none, and it has some now;
    /// - a card stands in the window, and its parent takes content out of it, too;
    /// - a card lets go what its parent takes out of it, while nobody sees that and
    ///   somebody was handed the card whole, or while the card itself is shown. Who was
    ///   handed the content and opens later has it as it was, and a field in it loses
    ///   what is typed;
    /// - one gives content as its own output, and hands it on in another way than by
    ///   props. Who shows it from there shows it as it was then, and a field in it
    ///   loses what is typed;
    /// - one that stands nowhere gave content as the whole of its output, and gives
    ///   something else now. Who opens it later from where it was given away finds
    ///   the content, which is not that one's any more, as it was. A field in it loses
    ///   what is typed.
    fn note_what_is_not_followed(&mut self) {
        let page = PAGE.with_borrow(Rc::clone);
        let seen = self.live.view();
        for number in 0..page.len() {
            let Some(id) = hand(&self.live, number) else { continue };
            let Some(root) = self.live.root_of(id) else { continue };
            let now = (root, seen.contains_id(root));
            let Some((root, was_seen)) = self.gave.insert(number, now) else { continue };
            if root.owner() != Some(id) && self.live.root_of(id) != Some(root) && !was_seen {
                self.left.insert((id, root));
            }
        }
        // Nobody has it from there by props alone, and not while that one has it again.
        let goes_on = page.iter().any(|role| role.up.is_some() || role.comes != Comes::Props);
        let is_old = |(id, root): &(ComponentId, NodeId)| {
            seen.contains_id(*root) && !self.live.shows(*id, *root)
        };
        let is_left = goes_on && self.left.iter().any(is_old);
        self.only_presses |= is_left;
        self.loses_text |= is_left;
        let view = self.whole.view();
        for (number, role) in page.iter().enumerate() {
            let look = &role.looks[self.whole.environment(&LOOKS[role.key]) % role.looks.len()];
            let goes_on = |at: &usize| {
                let (child, hands) = &role.children[*at];
                hands.iter().filter(|_| page[*child].comes != Comes::Props)
            };
            let goes_on = look.asks.iter().flat_map(goes_on).chain(&look.gives);
            let is_both = look.bare.is_some_and(|bare| {
                goes_on.clone().any(|one| one.from == bare.from && bare.part == one.part)
            });
            self.only_presses |= is_both;
            self.loses_text |= is_both;
            let looks = role
                .looks
                .iter()
                .flat_map(|look| look.bare.iter().chain(&look.shows).chain(&look.gives));
            let hands = role.children.iter().flat_map(|(_, hands)| hands);
            for shown in looks.chain(hands).filter(|shown| shown.part == Part::Content) {
                let Child(at) = shown.from else { continue };
                let id = at_path(&self.whole, &format!("/k{}", role.children[at].0));
                let card = id.and_then(|id| self.whole.components.get(&id)?.view.as_deref());
                let Some(card) = card else { continue };
                // What was in it in one of the rounds may have gone since.
                let stands = look.asks.contains(&at) && view.contains_id(card.id());
                let content = content_in(card).map(|content| content.id());
                let now = content.map(|content| (content, seen.contains_id(content), stands));
                let had = match now {
                    Some(now) => self.had.insert((number, at), now),
                    None => self.had.remove(&(number, at)),
                };
                let is_whole = |one: &Shown| one.from == Child(at) && one.part == Part::Whole;
                let handed = role.children.iter().flat_map(|(_, hands)| hands);
                let mut handed = handed.chain(role.looks.iter().flat_map(|look| &look.gives));
                let is_handed = handed.any(is_whole);
                if let Some((before, was_seen, stood)) = had
                    && Some(before) != content
                    && (stood || (!was_seen && is_handed))
                {
                    self.let_go.extend(id.map(|id| (id, before)));
                }
                let is_empty = content.is_none();
                let was_empty = self.empty.remove(&(number, at));
                self.only_presses |= stands || (was_empty && !is_empty);
                if is_empty {
                    self.empty.insert((number, at));
                }
            }
        }
        let is_let_go = self.let_go.iter().any(|(card, content)| {
            seen.contains_id(*content) && !self.whole.shows(*card, *content)
        });
        self.only_presses |= is_let_go;
        self.loses_text |= is_let_go;
    }

    /// Each button that a person sees enabled, in a tree that renders whole too, is
    /// pressed when it is pressed.
    fn presses_count(&mut self) -> Result<(), TestCaseError> {
        for number in PAGE.with_borrow(|page| (0..page.len()).collect::<Vec<_>>()) {
            let button = |tree: &ComponentTree| {
                let id = hand(tree, number)?;
                Some((id, NodeId::from_key(&format!("press-{number}")).below(id)))
            };
            let trees = [&self.live, &self.whole];
            let seen = trees.map(|tree| {
                button(tree).is_some_and(|(_, button)| is_enabled(&tree.view(), button))
            });
            // One that is taken alone out of what its maker gives is stopped by what
            // it lay in there, and that is not seen.
            if seen != [true; 2] || is_taken_alone(number) {
                continue;
            }
            // One that is given twice is shown as somebody else had it, off, and looks
            // as if it was on once anybody has a style. By name:
            // `known_limit_a_form_that_is_given_twice_looks_enabled_and_is_not`.
            let is_off = trees.map(|tree| {
                let button = button(tree).map(|(_, button)| button);
                button.is_some_and(|button| !is_enabled(&tree.unresolved_view(), button))
            });
            if is_off != [false; 2] && self.is_given_twice(number) {
                continue;
            }
            for (tree, name) in [(&mut self.live, "live"), (&mut self.whole, "whole")] {
                let Some((_, button)) = button(tree) else { continue };
                let is_taken = tree.dispatch(Event::Click { target: button });
                prop_assert!(is_taken, "{}: a press on {} is refused", name, number);
            }
            prop_assert!(carried_up::render_whole(&mut self.whole));
        }
        Ok(())
    }

    /// Whether one gives the output of component `number` as the whole of its own, and
    /// it goes by another way than props, too.
    fn is_given_twice(&self, number: usize) -> bool {
        PAGE.with_borrow(|page| {
            let look = |role: &Role| self.whole.environment(&LOOKS[role.key]) % role.looks.len();
            let looks = page.iter().map(|role| &role.looks[look(role)]).collect::<Vec<_>>();
            let is_it = |one: usize, shown: &Shown| {
                maker_of(page, &looks, (one, shown), page.len() * 2) == Some(number)
            };
            let is_output = |one: usize| {
                let bare = looks[one].bare.filter(|bare| !bare.framed);
                one != number && bare.is_some_and(|bare| is_it(one, &bare))
            };
            let goes_on = |one: usize| {
                let handed = looks[one].asks.iter().map(|at| &page[one].children[*at]);
                let handed = handed.filter(|(child, _)| page[*child].comes != Comes::Props);
                let mut all = handed.flat_map(|(_, hands)| hands).chain(&looks[one].gives);
                all.any(|shown| is_it(one, shown))
            };
            (0..page.len()).any(is_output) && (0..page.len()).any(goes_on)
        })
    }

    /// A button that can be pressed once only has been, wherever it stands, and
    /// however a tree that renders whole may have it.
    fn counts_once(&self) -> Result<(), TestCaseError> {
        for tree in [&self.live, &self.whole] {
            for number in PAGE.with_borrow(|page| (0..page.len()).collect::<Vec<_>>()) {
                let entry = hand(tree, number).and_then(|id| tree.components.get(&id));
                let pressed = entry.and_then(|entry| entry.component.inspect());
                let pressed = pressed.and_then(|state| state[0].as_u64()).unwrap_or(0);
                prop_assert!(pressed < 2 || !is_once(number), "{} pressed {}", number, pressed);
            }
        }
        Ok(())
    }

    /// Types a letter into each field that the window shows, as a host does, which
    /// sends the whole text that the field has then: what was typed last stands in
    /// the field, and its component has it. So it is before, too.
    ///
    /// Four ways in which a field loses what is typed are left out, each by name.
    /// Nobody on these pages keeps an output and shows that later, out of its state
    /// or out of a store that a click puts it in
    /// (`known_limit_a_field_that_is_shown_from_a_copy_loses_what_is_typed`). And a
    /// page is judged no more once one gives the field as its own output and hands it
    /// on by a provided value, in a store or in a preference, too
    /// (`known_limit_a_field_that_is_given_twice_loses_what_is_typed`), or once it is shown
    /// though who gave it gives something else now
    /// (`known_limit_a_field_of_one_that_gives_something_else_loses_what_is_typed`), or
    /// though the card that it was taken out of let it go
    /// (`known_limit_a_field_that_a_card_let_go_unseen_loses_what_is_typed`).
    fn keeps_what_is_typed(&mut self) -> Result<(), TestCaseError> {
        let fields = PAGE.with_borrow(|page| {
            (0..page.len()).filter(|number| page[*number].types).collect::<Vec<_>>()
        });
        if self.loses_text {
            return Ok(());
        }
        for number in fields {
            // Nothing at first; then a letter of which nobody else hears, one that
            // the page hears of, and one of which all do who are above the field.
            for letter in ["", "x", "y", "z"] {
                let Some(id) = hand(&self.live, number) else { continue };
                let field = NodeId::from_key(&format!("field-{number}")).below(id);
                let shown = |tree: &ComponentTree| {
                    let view = tree.view();
                    let path = path_to(&view, field)?;
                    match node_at(&view, &path)? {
                        Node::TextInput(input) => Some(input.value().to_owned()),
                        _ => None,
                    }
                };
                let Some(text) = shown(&self.live) else { continue };
                if !letter.is_empty() {
                    let all =
                        std::iter::successors(Some(id), |id| self.live.parents.get(id).copied());
                    let hears = |one: &ComponentId| match letter {
                        "x" => false,
                        "y" => *one == ComponentId::ROOT,
                        _ => true,
                    };
                    for one in all.skip(1).filter(hears).collect::<Vec<_>>() {
                        self.live.mark_dirty(one, RenderCause::Event);
                    }
                    let value = text.clone() + letter;
                    self.live.dispatch(Event::TextChanged { target: field, value });
                }
                let Some(text) = shown(&self.live) else { continue };
                let state = self.live.components.get(&id).and_then(|one| one.component.inspect());
                let typed = state.as_ref().and_then(|state| state[1].as_str());
                prop_assert_eq!(Some(&*text), typed, "the field of {}, and its component", number);
            }
        }
        Ok(())
    }

    /// Takes the steps in one tree, and compares it once with one that has rendered
    /// whole for where they end.
    fn judge_last(&mut self, steps: &[(usize, usize)]) -> Result<(), TestCaseError> {
        for look in steps {
            set(&mut self.live, &[*look]);
            prop_assert!(self.live.render_pass(false).is_ok(), "it comes to rest");
            self.counts()?;
        }
        set(&mut self.whole, steps);
        prop_assert!(carried_up::render_whole(&mut self.whole));
        self.compare()
    }

    /// Gives the keys these looks in a tree that renders whole for them, as only
    /// that one is right for sure; whether each output stands in one place.
    fn look_ahead(&mut self, looks: &[(usize, usize)]) -> bool {
        set(&mut self.ahead, looks);
        carried_up::render_whole(&mut self.ahead) && stands_once(&self.ahead)
    }

    /// Presses the button of component `number`: both take it or refuse it.
    fn press(&mut self, number: usize) -> Result<(), TestCaseError> {
        let [live, whole] = [&mut self.live, &mut self.whole].map(|tree| {
            let (id, key) = match hand(tree, number) {
                Some(id) => (id, format!("press-{number}")),
                None => (at_path(tree, &format!("/k{number}"))?, "retry".to_owned()),
            };
            let button = NodeId::from_key(&key).below(id);
            tree.components
                .get(&id)?
                .node_ids
                .contains_key(&button)
                .then(|| tree.dispatch(Event::Click { target: button }))
        });
        if !self.only_presses {
            prop_assert_eq!(live, whole, "a press on the button of {}", number);
        }
        prop_assert!(carried_up::render_whole(&mut self.whole));
        Ok(())
    }

    /// Each has rendered once in the last pass, and once more at most for each of
    /// those above it that rendered. Where a component provides something, or
    /// gives it up, its readers render in a round of their own, and each has that
    /// again. Of a part of an output nobody knows who has it, and one may render
    /// that need not.
    fn counts(&self) -> Result<(), TestCaseError> {
        let log = &self.live.render_log;
        let provides = |role: &Role| {
            let looks = role.looks.iter();
            let shown = looks.clone().flat_map(|look| look.bare.iter().chain(&look.shows));
            let mut shown = shown.chain(role.children.iter().flat_map(|(_, hands)| hands));
            role.up.is_some()
                || role.comes != Comes::Props
                || looks.clone().any(|look| look.provides.is_some())
                || shown.any(|shown| shown.part != Part::Whole)
        };
        if PAGE.with_borrow(|page| page.iter().any(provides)) {
            return self.counts_rounds();
        }
        for (at, record) in log.iter().enumerate() {
            let before = log[..at].iter().filter(|one| one.component == record.component);
            let above = |one: &&RenderRecord| {
                record.path.strip_prefix(&one.path).is_some_and(|rest| rest.starts_with('/'))
            };
            let since = log[..at].iter().filter(above).map(|one| one.component);
            let most = since.collect::<HashSet<_>>().len();
            prop_assert!(before.count() <= most, "{} too often: {:#?}", record.path, log);
        }
        Ok(())
    }

    /// The same where there are more rounds: one for each that gives something up
    /// and for each that provides, and one for who has that from an effect or had
    /// read it before.
    fn counts_rounds(&self) -> Result<(), TestCaseError> {
        let log = &self.live.render_log;
        let rounds = PAGE.with_borrow(|page| {
            let provides = |role: &&Role| role.looks.iter().any(|look| look.provides.is_some());
            let up = page.iter().filter(|role| role.up.is_some()).count();
            let comes = page.iter().map(|role| match role.comes {
                Comes::Props => 0,
                Comes::Provided { .. } => 1,
                Comes::Stored => 2,
            });
            2 + 2 * up + page.iter().filter(provides).count() + comes.sum::<usize>()
        });
        let mut times = HashMap::new();
        for record in log {
            *times.entry(&record.path).or_insert(0) += 1;
        }
        for (path, times) in times {
            let above = path.matches('/').count();
            prop_assert!(times <= rounds * (1 + above), "{} {} times: {:#?}", path, times, log);
        }
        Ok(())
    }

    /// The component that alone is to render for `looks`, if there is one: it has
    /// another text and nothing else, it is shown, and nobody on the page does what
    /// the runtime cannot follow (docs/invalidation.md).
    fn renders_alone(&self, looks: &[(usize, usize)]) -> Option<usize> {
        let [(key, look)] = looks else { return None };
        let page = PAGE.with_borrow(Rc::clone);
        let number = |role: &Role| self.live.environment(&LOOKS[role.key]) % role.looks.len();
        let mut all = page.iter().enumerate().filter(|(_, role)| role.key == *key);
        let (one, role) = all.next().filter(|_| all.next().is_none())?;
        let before = &role.looks[self.before.get(key)? % role.looks.len()];
        let now = &role.looks[look % role.looks.len()];
        let is_plain = |look: &Look| look.bare.is_none() && look.shows.is_empty();
        let is_same = before.sets == now.sets && before.root == now.root;
        // As in `counts`.
        let gives_up = page.iter().any(|role| {
            let looks = role.looks.iter().flat_map(|look| look.bare.iter().chain(&look.shows));
            let hands = role.children.iter().flat_map(|(_, hands)| hands);
            role.up.is_some()
                || role.comes != Comes::Props
                || looks.chain(hands).any(|shown| shown.part != Part::Whole)
        });
        if gives_up || !role.children.is_empty() || !is_same || !is_plain(before) || !is_plain(now)
        {
            return None;
        }
        let root = self.live.root_of(hand(&self.live, one)?)?;
        if !self.live.view().contains_id(root) {
            return None;
        }
        // Nobody shows one that it hands on, too, of which it may have either.
        let is_told = |role: &Role| {
            let look = &role.looks[number(role)];
            (0..role.children.len()).all(|place| {
                let is_it = |shown: &Shown| matches!(shown.from, Child(one) if one == place);
                let mut handed = look.asks.iter().flat_map(|at| &role.children[*at].1);
                !look.bare.iter().chain(&look.shows).any(is_it) || !handed.any(is_it)
            })
        };
        // Nor was one of those above it handed what it may have as it was.
        let was_handed_nothing = |at: usize| {
            let children = page.iter().flat_map(|role| &role.children);
            children.filter(|(child, _)| *child == at).all(|(_, hands)| hands.is_empty())
        };
        let parent = |at: &usize| {
            page.iter().position(|role| role.children.iter().any(|(child, _)| child == at))
        };
        let mut above = std::iter::successors(Some(one), parent);
        (page.iter().all(is_told) && above.all(was_handed_nothing)).then_some(one)
    }

    fn compare(&self) -> Result<(), TestCaseError> {
        if self.only_presses {
            return Ok(());
        }
        let [live, whole] = [&self.live, &self.whole].map(|tree| {
            let plain = tree.unresolved_view();
            (named(tree, &plain), told(tree), kept(tree))
        });
        // The plain view first, which says most.
        prop_assert_eq!(live.0, whole.0, "the view before its styles are resolved");
        prop_assert_eq!(live.1, whole.1, "what a screen reader is told");
        prop_assert_eq!(live.2, whole.2);
        Ok(())
    }
}

/// Whether `target` is in `view`, and neither it nor what it lies in is disabled or
/// hidden, nor bound to a command, which a press would invoke.
fn is_enabled(view: &Node, target: NodeId) -> bool {
    let is_off = view.is_disabled() || view.is_hidden() || view.command().is_some();
    let mut below = view.child_nodes().iter();
    !is_off && (view.id() == target || below.any(|one| is_enabled(one, target)))
}

/// The component that made what `shown` is, whole, for the component with the number
/// beside it, as they all look now. It is followed from one to the next `left` times.
fn maker_of(
    page: &[Role],
    looks: &[&Look],
    (one, shown): (usize, &Shown),
    left: usize,
) -> Option<usize> {
    let left = left.checked_sub(1)?;
    match shown.from {
        _ if shown.part != Part::Whole => None,
        Child(at) => {
            let child = page[one].children[at].0;
            match &looks[child].bare {
                Some(bare) if !bare.framed => maker_of(page, looks, (child, bare), left),
                _ => Some(child),
            }
        }
        Handed(at) => page.iter().enumerate().find_map(|(parent, role)| {
            let (_, hands) = role.children.iter().find(|(child, _)| *child == one)?;
            let shown = hands.get(at)?;
            if shown.framed { Some(parent) } else { maker_of(page, looks, (parent, shown), left) }
        }),
        Read(_) => None,
    }
}

/// Whether somebody takes the button of component `number` out of what that gives.
fn is_taken_alone(number: usize) -> bool {
    PAGE.with_borrow(|page| {
        page.iter().any(|role| {
            let looks = role.looks.iter();
            let shown =
                looks.flat_map(|look| look.bare.iter().chain(&look.shows).chain(&look.gives));
            let hands = role.children.iter().flat_map(|(_, hands)| hands);
            shown
                .chain(hands)
                .filter(|shown| shown.part == Part::First)
                .any(|shown| matches!(shown.from, Child(at) if role.children[at].0 == number))
        })
    })
}

/// Whether the button of component `number` can be pressed once only: nobody takes
/// it alone and enables it.
fn is_once(number: usize) -> bool {
    PAGE.with_borrow(|page| {
        let enables = |shown: &Shown| shown.part == Part::First && shown.sets & ENABLED != 0;
        let looks = page.iter().flat_map(|role| &role.looks);
        let mut shown =
            looks.flat_map(|look| look.bare.iter().chain(&look.shows).chain(&look.gives));
        let mut hands = page.iter().flat_map(|role| &role.children).flat_map(|(_, hands)| hands);
        page[number].once && !shown.any(enables) && !hands.any(enables)
    })
}

/// Whether each output stands in one place.
fn stands_once(tree: &ComponentTree) -> bool {
    let mut seen = HashSet::new();
    let mut once = true;
    tree.view().visit(&mut |node, _, _| once &= seen.insert(node.id()));
    once
}

/// The component of the page with this number; not the boundary round it.
fn hand(tree: &ComponentTree, number: usize) -> Option<ComponentId> {
    if number == 0 {
        return Some(ComponentId::ROOT);
    }
    let key = format!("/k{number}");
    let inside = format!("{key}/content");
    let bounded = PAGE.with_borrow(|page| page[number].bounded);
    let ends = if bounded { inside } else { key };
    at_path(tree, &ends)
}

fn at_path(tree: &ComponentTree, ends: &str) -> Option<ComponentId> {
    tree.paths.iter().find(|(_, path)| path.ends_with(ends)).map(|(id, _)| *id)
}

/// The accessibility tree of the window, in the order of the view.
fn told(tree: &ComponentTree) -> Option<String> {
    let snapshot = crate::TreeSnapshot::from_node(&tree.view()).ok()?;
    let all = AccessibilityTree::from_snapshot(&snapshot);
    let nodes = snapshot.ordered_nodes();
    let told = nodes.iter().map(|node| (all.node(node.id), all.name_of(node.id)));
    Some(named(tree, &told.collect::<Vec<_>>()))
}

/// What the components of a page may do beside handing on, one bit each.
const PROVIDES: u8 = 1;
/// Children are asked for in another order, come and go.
const LISTS: u8 = 1 << 1;
const SETS: u8 = 1 << 2;
const SHARES: u8 = 1 << 3;
const BOUNDS: u8 = 1 << 4;
/// Several read one key, as tabs do.
const TURNS: u8 = 1 << 5;

/// Numbers that choose a page, one after another; none left is always the
/// first choice, which is the simplest. So fewer and lower ones make a smaller
/// page, and what fails is made small by itself.
struct Choices(std::vec::IntoIter<u8>);

impl Choices {
    fn below(&mut self, count: usize) -> usize {
        usize::from(self.0.next().unwrap_or(0)) % count.max(1)
    }

    fn one_in(&mut self, count: usize) -> bool {
        self.below(count) == count - 1
    }

    fn sets(&mut self, may: u8) -> u16 {
        const ALL: [u16; 10] = [
            DISABLED,
            HIDDEN,
            DISABLED | HIDDEN,
            ENABLED,
            VISIBLE,
            FADED,
            CLASSED,
            PLACED,
            BOUND,
            DIALOG,
        ];
        let (often, of) = if may & SETS == 0 { (6, 2) } else { (2, ALL.len()) };
        if self.one_in(often) { ALL[self.below(of)] } else { 0 }
    }

    fn look(&mut self, number: usize, role: &Role, handed: usize, may: u8) -> Look {
        let children = 0..role.children.len();
        let mut asks = children.clone().collect::<Vec<_>>();
        if may & LISTS != 0 {
            asks.retain(|_| !self.one_in(4));
            for one in (1..asks.len()).rev() {
                asks.swap(one, one - self.below(one + 1));
            }
        }
        // Closed at first, so that nothing stands twice from the start.
        let handed = if number == 0 { 0 } else { handed };
        let all = children.map(Child).chain((0..handed).map(Handed));
        let mut shows = Vec::new();
        for from in all {
            // What it hands on it rarely shows itself.
            let hands = |shown: &Shown| matches!((shown.from, from), (Child(one), Child(other)) if one == other);
            let is_handed = role.children.iter().any(|(_, all)| all.iter().any(hands));
            if self.below(4) >= if is_handed { 3 } else { 1 } {
                shows.push(Shown { sets: self.sets(may), framed: self.one_in(3), ..plain(from) });
            }
        }
        let bare = (!shows.is_empty() && self.one_in(if role.key == 0 { 8 } else { 3 }))
            .then(|| shows[self.below(shows.len())]);
        Look {
            asks,
            bare: bare.map(|shown| Shown { framed: false, ..shown }),
            shows,
            gives: Vec::new(),
            sets: self.sets(may),
            root: self.one_in(6),
            provides: (may & PROVIDES != 0 && self.one_in(2)).then(|| self.below(3)),
            late: false,
            dark: may & PROVIDES != 0 && self.one_in(2),
            label: false,
        }
    }

    /// A page of four to eight components, at most four deep.
    fn page(&mut self, may: u8) -> Vec<Role> {
        let most = 4 + self.below(6);
        let mut page = vec![Role::default()];
        // How deep each is, and how much it is handed.
        let mut places = vec![(0, 0)];
        let mut at = 0;
        while at < page.len() {
            let (depth, handed) = places[at];
            let wanted = if at == 0 { 3 + self.below(2) } else { self.below(3) };
            let wanted = if depth < 3 { wanted.min(most.saturating_sub(page.len())) } else { 0 };
            let mut role = Role {
                key: if at == 0 || may & TURNS == 0 { at } else { 1 + self.below(3) },
                shared: may & SHARES != 0 && self.one_in(2),
                bounded: at != 0 && may & BOUNDS != 0 && self.one_in(3),
                ..Role::default()
            };
            for child in 0..wanted {
                let mut hands = Vec::new();
                for from in (0..child).map(Child).chain((0..handed).map(Handed)) {
                    if !self.one_in(3) {
                        let sets = if self.one_in(6) { self.sets(may) } else { 0 };
                        hands.push(Shown { sets, framed: self.one_in(8), ..plain(from) });
                    }
                }
                places.push((depth + 1, hands.len()));
                role.children.push((page.len(), hands));
                page.push(Role::default());
            }
            for number in 0..2 + self.below(3) {
                let look = self.look(number, &role, handed, may);
                role.looks.push(look);
            }
            page[at] = role;
            at += 1;
        }
        page
    }
}

type Drawn = (usize, usize, Option<(usize, usize)>, Option<usize>, Option<usize>);

/// A step: one component's key and look, sometimes another one's in the same
/// pass, the component that panics, and the one that is pressed.
fn steps() -> impl Strategy<Value = Vec<Drawn>> {
    // The page itself seldom: its render puts all right.
    let one = || (prop_oneof![9 => 1..9usize, 1 => Just(0)], 1..4usize);
    let some = || proptest::option::weighted(0.1, 0..9usize);
    let step = (one(), proptest::option::weighted(0.5, one()), some(), some())
        .prop_map(|((at, look), other, panics, presses)| (at, look, other, panics, presses));
    // Each compares three trees as text, which takes Miri many seconds.
    proptest::collection::vec(step, if cfg!(miri) { 1..2 } else { 4..24 })
}

/// Takes the steps on a page, and says how many were taken of how many.
fn run(may: u8, choices: Vec<u8>, steps: &[Drawn]) -> Result<(usize, usize), TestCaseError> {
    take(&Choices(choices.into_iter()).page(may), steps)
}

fn take(page: &[Role], steps: &[Drawn]) -> Result<(usize, usize), TestCaseError> {
    take_in(Trees::new(page.to_vec()), page, steps)
}

fn take_in(
    mut trees: Trees,
    page: &[Role],
    steps: &[Drawn],
) -> Result<(usize, usize), TestCaseError> {
    let keys = page.iter().map(|role| role.key).collect::<Vec<_>>();
    trees.compare()?;
    let mut taken = Vec::new();
    for (at, look, other, panics, presses) in steps {
        let step = Step {
            looks: std::iter::once((*at, *look))
                .chain(*other)
                .map(|(at, by)| (keys[at % keys.len()], by))
                .map(|(key, by)| (key, trees.ahead.environment(&LOOKS[key]) + by))
                .collect(),
            panics: panics.map(|at| at % keys.len()),
            presses: presses.map(|at| at % keys.len()),
        };
        let wrong = trees.step(&step);
        taken.push(step);
        wrong.map_err(|wrong| TestCaseError::fail(format!("{page:?}\n{taken:?}\n{wrong}")))?;
    }
    Ok((trees.taken, steps.len()))
}

/// What its components may do, the numbers that choose a page, and its steps.
fn pages() -> impl Strategy<Value = (u8, Vec<u8>, Vec<Drawn>)> {
    (any::<u8>(), proptest::collection::vec(any::<u8>(), 600), steps())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..super::config() })]

    #[test]
    fn content_that_is_handed_on_is_shown_as_a_full_render_shows_it(
        (may, choices, steps) in pages(),
    ) {
        run(may, choices, &steps)?;
    }
}

/// A step that is not taken is not judged: most are.
#[test]
#[cfg_attr(miri, ignore = "what is drawn is the same there, and the test above takes such steps")]
fn most_steps_on_the_generated_pages_are_taken() {
    let mut runner = TestRunner::deterministic();
    let (mut taken, mut all) = (0, 0);
    for _ in 0..64 {
        let (may, choices, steps) = pages().new_tree(&mut runner).expect("a page").current();
        let (here, of) = run(may, choices, &steps).expect("as a full render shows it");
        (taken, all) = (taken + here, all + of);
    }
    assert!(taken * 10 > all * 8, "only {taken} of {all} steps were taken");
}

/// Each run of `long` numbers below `of`, all in one list that is as short as
/// it can be: after the numbers before it, the highest that makes a new run.
fn every_run(of: usize, long: usize) -> Vec<usize> {
    let mut list = vec![0; long - 1];
    let mut seen = HashSet::new();
    while let Some(next) = (0..of).rev().find(|next| {
        let mut run = list[list.len() + 1 - long..].to_vec();
        run.push(*next);
        seen.insert(run)
    }) {
        list.push(next);
    }
    list
}

/// Every page of three components, each handed any of those before it, of which
/// the page shows any.
fn small_pages() -> Vec<Vec<Role>> {
    let mut pages = Vec::new();
    let all = (0..8usize).flat_map(|hands| (1..8usize).map(move |shown| (hands, shown)));
    for ((hands, shown), shared) in all.flat_map(|one| [(one, false), (one, true)]) {
        if shared && hands == 0 {
            continue;
        }
        // Two bits for what the third is handed, one for the second.
        let handed = [0, hands & 1, hands >> 1].map(|bits| {
            let those = (0..2).filter(|at| bits >> at & 1 == 1);
            those.map(|at| plain(Child(at))).collect::<Vec<_>>()
        });
        let on = (0..3).filter(|at| shown >> at & 1 == 1);
        let open = Look {
            asks: vec![0, 1, 2],
            shows: on.map(|at| plain(Child(at))).collect(),
            ..Look::default()
        };
        let mut page = vec![Role { looks: vec![open.clone(), open], ..Role::default() }];
        for (at, hands) in handed.iter().enumerate() {
            let closed = Look::default();
            let disabled = Look { sets: DISABLED, ..Look::default() };
            let all = (0..hands.len()).map(Handed).map(plain).collect::<Vec<_>>();
            let looks = if all.is_empty() {
                vec![closed, disabled, Look { root: true, ..Look::default() }]
            } else {
                let sets = all.iter().map(|shown| Shown { sets: DISABLED, ..*shown }).collect();
                vec![
                    closed,
                    Look { bare: Some(all[0]), ..Look::default() },
                    Look { shows: sets, ..Look::default() },
                    Look { shows: all, ..Look::default() },
                ]
            };
            page.push(Role { key: at + 1, looks, shared, ..Role::default() });
        }
        page[0].children = (1..).zip(handed).collect();
        pages.push(page);
    }
    pages
}

/// Takes every run of `long` steps on a small page, each giving one component
/// any other look, or two at once where `two`; how many were taken of how many.
fn every_step(page: &[Role], long: usize, two: bool) -> (usize, usize) {
    let ones = page.iter().enumerate();
    let ones = ones.flat_map(|(at, role)| (1..role.looks.len()).map(move |by| (at, by)));
    let ones = ones.collect::<Vec<_>>();
    let mut all = ones.iter().map(|one| vec![*one]).collect::<Vec<_>>();
    if two {
        let pairs = ones.iter().flat_map(|one| ones.iter().map(move |other| [*one, *other]));
        all.extend(pairs.filter(|[one, other]| one.0 < other.0).map(Vec::from));
    }
    let steps = every_run(all.len(), long);
    let mut trees = Trees::new(page.to_vec());
    for next in &steps {
        let looks = all[*next].iter().map(|(at, by)| {
            (*at, (trees.ahead.environment(&LOOKS[*at]) + by) % page[*at].looks.len())
        });
        let step = Step { looks: looks.collect(), ..Step::default() };
        if let Err(wrong) = trees.step(&step) {
            panic!("{page:#?}\nafter {} steps, at {step:?}: {wrong}", trees.taken);
        }
    }
    (trees.taken, steps.len())
}

#[test]
#[cfg_attr(miri, ignore = "one of its hundred pages takes minutes there")]
fn every_step_on_a_small_page_shows_what_a_full_render_shows() {
    let (mut taken, mut all) = (0, 0);
    for page in small_pages() {
        for (long, two) in [(2, false), (1, true)] {
            let (here, of) = every_step(&page, long, two);
            (taken, all) = (taken + here, all + of);
        }
    }
    assert!(taken * 4 > all * 3, "only {taken} of {all} steps were taken");
}

/// What component `key`, which reads that look, gives in each of its looks, and
/// what it hands to which children.
fn role(key: usize, children: &[(usize, &[Source])], looks: &[Look]) -> Role {
    let asks = (0..children.len()).collect::<Vec<_>>();
    let children = children.iter();
    Role {
        key,
        looks: looks.iter().map(|look| Look { asks: asks.clone(), ..look.clone() }).collect(),
        children: children
            .map(|(child, hands)| (*child, hands.iter().copied().map(plain).collect()))
            .collect(),
        ..Role::default()
    }
}

fn shows(all: &[Source]) -> Look {
    Look { shows: all.iter().copied().map(plain).collect(), ..Look::default() }
}

fn gives(one: Source) -> Look {
    Look { bare: Some(plain(one)), ..Look::default() }
}

/// A text, enabled and then disabled.
fn text() -> Role {
    role(1, &[], &[shows(&[]), Look { sets: DISABLED, ..Look::default() }])
}

/// Whether a page made by hand is judged in the small: under Miri, where a text
/// of a whole tree takes many seconds.
const SMALL: bool = cfg!(miri);

/// Takes the steps, each a key and its look, on many trees: what is walked first
/// is another component in each. In the small, on one, which is compared after
/// the last step alone: most lists of steps end where what was wrong is seen, and
/// each of them runs the same code there as in full.
fn holds(page: &[Role], steps: &[(usize, usize)]) {
    if SMALL {
        let mut trees = Trees::new(page.to_vec());
        let judged = trees.judge_last(steps);
        assert!(judged.is_ok(), "{steps:?}: {judged:?}");
        return;
    }
    for _ in 0..20 {
        let mut trees = Trees::new(page.to_vec());
        for look in steps {
            let step = Step { looks: vec![*look], ..Step::default() };
            if let Err(wrong) = trees.step(&step) {
                panic!("{steps:?}, at {look:?}: {wrong}");
            }
        }
        assert_eq!(trees.taken, steps.len(), "nothing stands twice");
    }
}

/// [`holds`], for more steps of a page that is judged by others: not in the small.
fn holds_too(page: &[Role], steps: &[(usize, usize)]) {
    if !SMALL {
        holds(page, steps);
    }
}

/// A page hands a text to a card and to a second panel, and the card to a first
/// panel, which is closed. The card begins to show the text unseen, the text
/// changes, and the turn goes from the second panel to the first.
#[test]
fn a_card_that_began_to_show_a_text_unseen_shows_it_as_it_is() {
    let page = [
        role(
            0,
            &[(1, &[]), (2, &[Child(0)]), (3, &[Child(1)]), (4, &[Child(0)])],
            &[shows(&[Child(2), Child(3)])],
        ),
        text(),
        role(2, &[], &[shows(&[]), shows(&[Handed(0)])]),
        role(3, &[], &[shows(&[]), shows(&[Handed(0)])]),
        role(3, &[], &[shows(&[Handed(0)]), shows(&[])]),
    ];
    holds(&page, &[(2, 1), (1, 1), (3, 1)]);
}

/// The same with the card and the first panel in a box that is handed the text.
#[test]
fn a_card_in_a_box_that_began_to_show_a_text_unseen_shows_it_as_it_is() {
    let page = [
        role(0, &[(1, &[]), (2, &[Child(0)]), (5, &[Child(0)])], &[shows(&[Child(1), Child(2)])]),
        text(),
        role(4, &[(3, &[Handed(0)]), (4, &[Child(0)])], &[shows(&[Child(1)])]),
        role(2, &[], &[shows(&[]), shows(&[Handed(0)])]),
        role(3, &[], &[shows(&[]), shows(&[Handed(0)])]),
        role(3, &[], &[shows(&[Handed(0)]), shows(&[])]),
    ];
    holds(&page, &[(2, 1), (1, 1), (3, 1)]);
}

/// Two tabs take turns with a text, and the one that closes hides itself or not:
/// what has moved is shown, and its tasks run.
#[test]
fn what_goes_from_one_tab_to_the_other_is_not_suspended() {
    // Under Miri one of the four.
    let one = SMALL;
    for sets in [0, HIDDEN].into_iter().skip(usize::from(one)) {
        for first in 0..if one { 1 } else { 2 } {
            let tab = |mine: usize| {
                let sets = if mine == first { sets } else { 0 };
                let looks = [0, 1].map(|open| {
                    let shown = if open == mine { shows(&[Handed(0)]) } else { shows(&[]) };
                    Look { sets, ..shown }
                });
                role(3, &[], &looks)
            };
            let children: [(usize, &[Source]); 3] = [(1, &[]), (2, &[Child(0)]), (3, &[Child(0)])];
            let open = shows(&[Child(1), Child(2)]);
            let page = [role(0, &children, &[open.clone(), open]), text(), tab(0), tab(1)];
            let steps: &[_] = if first == 0 { &[(3, 1)] } else { &[(3, 1), (0, 1), (3, 0)] };
            holds(&page, steps);
        }
    }
}

/// A page shows a box and leaves out a card that gives that box, as it was when
/// it gave its text bare. The text then is the box's, where its style is from.
#[test]
fn a_card_that_is_left_out_with_an_old_box_gives_nothing_of_it() {
    let boxed = role(2, &[(3, &[])], &[gives(Child(0)), shows(&[Child(0)])]);
    let classed = |shown: Look| Look { sets: CLASSED, ..shown };
    let page = [
        role(0, &[(1, &[]), (2, &[Child(0)])], &[classed(shows(&[Child(0)]))]),
        boxed.clone(),
        role(3, &[], &[shows(&[]), gives(Handed(0))]),
        text(),
    ];
    holds(&page, &[(2, 1), (1, 1), (3, 1)]);
    holds_too(&page, &[(2, 1), (3, 1), (1, 1)]);
    // From the start, with a box that is handed something itself.
    let page = [
        role(0, &[(4, &[]), (1, &[Child(0)]), (2, &[Child(1)])], &[classed(shows(&[Child(1)]))]),
        boxed,
        role(3, &[], &[gives(Handed(0))]),
        text(),
        role(4, &[], &[shows(&[])]),
    ];
    holds_too(&page, &[(2, 1), (1, 1)]);
}

/// A box gives what a card in it gives, which was handed another text and gives
/// its own. Nobody shows the box but a panel, which the page leaves out. That
/// other text costs the page one render, and the card none.
#[test]
fn a_text_that_goes_into_no_output_costs_its_page_one_render() {
    let page = [
        role(0, &[(1, &[]), (2, &[Child(0)])], &[shows(&[])]),
        role(2, &[(3, &[]), (4, &[Child(0)])], &[gives(Child(1))]),
        role(3, &[], &[shows(&[]), shows(&[Handed(0)])]),
        text(),
        role(4, &[(5, &[]), (6, &[Child(0)])], &[gives(Child(0))]),
        role(5, &[], &[shows(&[])]),
        role(6, &[], &[shows(&[])]),
    ];
    // Who rendered too often is red there.
    holds(&page, &[(3, 1), (1, 1)]);
}

/// A text is handed to a box and to a panel, which shows it. The box gives a
/// button of its own as its output, which another panel shows; a third one in the
/// box shows the text, unseen. The text renders and says the same, and it alone
/// renders: what the other panel has of the box is not made with it.
#[test]
#[cfg_attr(miri, ignore = "it counts renders, which are the same there")]
fn what_is_shown_beside_a_text_has_nothing_to_do_with_it() {
    let panel = |key| role(key, &[], &[shows(&[]), shows(&[Handed(0)])]);
    let page = [
        role(
            0,
            &[(1, &[]), (2, &[Child(0)]), (3, &[Child(1)]), (4, &[Child(0)])],
            &[shows(&[Child(3)])],
        ),
        role(1, &[], &[shows(&[])]),
        role(2, &[(5, &[]), (6, &[Handed(0)])], &[gives(Child(0))]),
        panel(3),
        panel(4),
        role(5, &[], &[shows(&[])]),
        Role { shared: true, ..panel(6) },
    ];
    // The two panels open in one turn.
    let mut trees = Trees::new(page.to_vec());
    for looks in [vec![(6, 1)], vec![(4, 1), (3, 1)], vec![(1, 1)]] {
        let step = Step { looks, ..Step::default() };
        trees.step(&step).expect("as a full render shows it, and by the text alone");
    }
    assert_eq!(trees.taken, 3, "nothing stands twice");
}

/// Two panels are handed one text, either of them in a shared list, which is
/// equal where it is the same one, so that nobody sees what is in it.
#[test]
fn a_text_that_is_handed_on_in_a_shared_list_is_shown_as_it_is() {
    // Under Miri one page, and the shorter way.
    let pages = [(2, 3, 3), (3, 3, 3), (2, 2, 3)];
    for (shared, first, second) in pages.into_iter().take(if SMALL { 1 } else { 3 }) {
        let turns = first == second;
        let (open, closed) = (shows(&[Handed(0)]), shows(&[]));
        let others =
            if turns { [open.clone(), closed.clone()] } else { [closed.clone(), open.clone()] };
        let mut page = [
            role(
                0,
                &[(1, &[]), (2, &[Child(0)]), (3, &[Child(0)])],
                &[shows(&[Child(1), Child(2)])],
            ),
            text(),
            role(first, &[], &[closed, open]),
            role(second, &[], &others),
        ];
        page[shared].shared = true;
        holds(&page, &[(1, 1), (first, 1)]);
        holds_too(&page, &[(first, 1), (1, 1), (first, 0)]);
    }
}
