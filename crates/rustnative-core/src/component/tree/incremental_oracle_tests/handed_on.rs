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

use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;

use super::*;
use crate::accessibility::AccessibilityTree;
use crate::scheduler::SupervisionPolicy;
use crate::{ColorScheme, EnvKey, keys};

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
/// each by its place.
#[derive(Clone, Copy, Debug)]
enum Source {
    Handed(usize),
    Child(usize),
}
use Source::{Child, Handed};

/// Content, with what is set on it, in a column of its own or not.
#[derive(Clone, Copy, Debug)]
struct Shown {
    from: Source,
    sets: u16,
    framed: bool,
}

const fn plain(from: Source) -> Shown {
    Shown { from, sets: 0, framed: false }
}

#[derive(Clone, Debug, Default)]
struct Look {
    /// The children it asks for, in this order.
    asks: Vec<usize>,
    /// What it gives as its own output; else a column of its own.
    bare: Option<Shown>,
    shows: Vec<Shown>,
    /// What is set on its column, and that one's key.
    sets: u16,
    root: bool,
    /// What it provides to those below it; an odd one makes them dark, too.
    provides: Option<usize>,
    /// Whether its button has a style for the dark.
    dark: bool,
}

#[derive(Clone, Debug, Default)]
struct Role {
    /// Which of [`LOOKS`] it reads.
    key: usize,
    looks: Vec<Look>,
    /// Its children, by number, and what each is handed.
    children: Vec<(usize, Vec<Shown>)>,
    /// Whether it is handed a list that is equal where it is the same one.
    shared: bool,
    /// Whether an error boundary is round it.
    bounded: bool,
}

thread_local! {
    /// The components of the page, by number. The first is the page itself.
    static PAGE: RefCell<Rc<Vec<Role>>> = RefCell::default();
    /// The component whose next render panics.
    static PANICS: Cell<Option<usize>> = const { Cell::new(None) };
}

#[derive(Clone, PartialEq)]
enum Content {
    Own(Vec<Node>),
    Shared(Rc<Vec<Node>>),
}

struct Hand {
    props: (usize, Content),
    /// How often its button was pressed.
    pressed: usize,
}

impl Component for Hand {
    type Props = (usize, Content);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self { props, pressed: 0 }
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
    fn update(&mut self, event: Event) {
        self.pressed += usize::from(matches!(event, Event::Click { .. }));
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (me, handed) = &self.props;
        let handed = match handed {
            Content::Own(all) => all,
            Content::Shared(all) => &**all,
        };
        let page = PAGE.with_borrow(Rc::clone);
        let role = &page[*me];
        let number = context.env(&LOOKS[role.key]) % role.looks.len();
        let look = &role.looks[number];
        let says = format!("{number} {} {}", self.pressed, context.env(&SAID));
        if let Some(said) = look.provides {
            context.provide_env(&SAID, said);
            let scheme = [ColorScheme::Light, ColorScheme::Dark][said % 2];
            context.provide_env(&keys::COLOR_SCHEME, scheme);
        }
        if *me == 0 {
            context.command(Command::new(COMMANDS[0], "command").enabled(number == 0));
        }
        let mut given = HashMap::new();
        let placed = |given: &HashMap<usize, Node>, shown: &Shown, name: String| {
            let node = match shown.from {
                Handed(at) => handed.get(at)?,
                Child(at) => given.get(&at)?,
            };
            Some(if shown.framed {
                with(Node::column(name, [node.clone()]), shown.sets)
            } else {
                with(node.clone(), shown.sets)
            })
        };
        for at in &look.asks {
            let (child, hands) = &role.children[*at];
            let hands = hands.iter().enumerate();
            let hands = hands
                .filter_map(|(place, shown)| placed(&given, shown, format!("{me}-{at}-{place}")))
                .collect();
            let of = &page[*child];
            let hands =
                if of.shared { Content::Shared(Rc::new(hands)) } else { Content::Own(hands) };
            let (key, props) = (format!("k{child}"), (*child, hands));
            let node = if of.bounded {
                let failed = |_: &_| Node::button("retry", "retry");
                context.boundary::<Self>(key, props, SupervisionPolicy::Isolate, failed)
            } else {
                context.child_with_props(key, props, Self::new)
            };
            given.insert(*at, node);
        }
        if PANICS.get() == Some(*me) {
            PANICS.set(None);
            // Without the hook, which would print it.
            std::panic::resume_unwind(Box::new("a render failed on purpose"));
        }
        if let Some(node) = look.bare.and_then(|shown| placed(&given, &shown, format!("{me}-b"))) {
            return node;
        }
        let shows = look.shows.iter().enumerate();
        let shows =
            shows.filter_map(|(place, shown)| placed(&given, shown, format!("{me}-{place}")));
        let mut button = Node::button(format!("press-{me}"), says);
        if look.dark {
            button = button.with_class(rustnative_style::DeclarationSet::from_static(&DARK));
        }
        let root = format!("{me}-root-{}", look.root);
        with(Node::column(root, std::iter::once(button).chain(shows)), look.sets)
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
struct Trees {
    /// Renders what the steps ask for.
    live: ComponentTree,
    /// Has rendered whole after each step.
    whole: ComponentTree,
    /// Takes the looks first, to see whether something would stand twice.
    ahead: ComponentTree,
    taken: usize,
}

impl Trees {
    fn new(page: Vec<Role>) -> Self {
        PAGE.set(Rc::new(page));
        let [live, whole, ahead] =
            [(); 3].map(|()| ComponentTree::new(Hand::new((0, Content::Own(Vec::new())))));
        Self { live, whole, ahead, taken: 0 }
    }

    /// Takes `step` if nothing stands in two places then, and compares.
    fn step(&mut self, step: &Step) -> Result<(), TestCaseError> {
        let before = step.looks.iter().map(|(key, _)| (*key, self.ahead.environment(&LOOKS[*key])));
        let before = before.collect::<Vec<_>>();
        if !self.look_ahead(&step.looks)? {
            self.look_ahead(&before)?;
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
            prop_assert!(rendered.is_ok(), "{:?}", rendered);
        }
        self.compare()?;
        if step.panics.is_none() {
            self.counts()?;
        }
        if let Some(number) = step.presses {
            self.press(number)?;
            self.compare()?;
        }
        Ok(())
    }

    /// Gives the keys these looks in a tree that renders whole for them, as only
    /// that one is right for sure; whether each output stands in one place.
    fn look_ahead(&mut self, looks: &[(usize, usize)]) -> Result<bool, TestCaseError> {
        set(&mut self.ahead, looks);
        prop_assert!(self.ahead.render().is_ok());
        let mut seen = HashSet::new();
        let mut once = true;
        self.ahead.view().visit(&mut |node, _, _| once &= seen.insert(node.id()));
        Ok(once)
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
        prop_assert_eq!(live, whole, "a press on the button of {}", number);
        prop_assert!(self.whole.render().is_ok());
        Ok(())
    }

    /// Each has rendered once in the last pass, and once more at most for each of
    /// those above it that rendered. Where a component provides something, its
    /// readers render in a round of their own, and each has that again.
    fn counts(&self) -> Result<(), TestCaseError> {
        let log = &self.live.render_log;
        let provides = |role: &Role| role.looks.iter().any(|look| look.provides.is_some());
        if PAGE.with_borrow(|page| page.iter().any(provides)) {
            return Ok(());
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

    fn compare(&self) -> Result<(), TestCaseError> {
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
                shows.push(Shown { from, sets: self.sets(may), framed: self.one_in(3) });
            }
        }
        let bare = (!shows.is_empty() && self.one_in(if role.key == 0 { 8 } else { 3 }))
            .then(|| shows[self.below(shows.len())]);
        Look {
            asks,
            bare: bare.map(|shown| Shown { framed: false, ..shown }),
            shows,
            sets: self.sets(may),
            root: self.one_in(6),
            provides: (may & PROVIDES != 0 && self.one_in(2)).then(|| self.below(3)),
            dark: may & PROVIDES != 0 && self.one_in(2),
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
                        hands.push(Shown { from, sets, framed: self.one_in(8) });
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
    let page = Choices(choices.into_iter()).page(may);
    let keys = page.iter().map(|role| role.key).collect::<Vec<_>>();
    let mut trees = Trees::new(page.clone());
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

/// Takes the steps, each a key and its look, on many trees: what is walked first
/// is another component in each.
fn holds(page: &[Role], steps: &[(usize, usize)]) {
    for _ in 0..if cfg!(miri) { 1 } else { 20 } {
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
    let one = cfg!(miri);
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
    if cfg!(miri) {
        return; // Another such page is a minute more.
    }
    holds(&page, &[(2, 1), (3, 1), (1, 1)]);
    // From the start, with a box that is handed something itself.
    let page = [
        role(0, &[(4, &[]), (1, &[Child(0)]), (2, &[Child(1)])], &[classed(shows(&[Child(1)]))]),
        boxed,
        role(3, &[], &[gives(Handed(0))]),
        text(),
        role(4, &[], &[shows(&[])]),
    ];
    holds(&page, &[(2, 1), (1, 1)]);
}

/// Two panels are handed one text, either of them in a shared list, which is
/// equal where it is the same one, so that nobody sees what is in it.
#[test]
fn a_text_that_is_handed_on_in_a_shared_list_is_shown_as_it_is() {
    // Under Miri one page, and the shorter way.
    let pages = [(2, 3, 3), (3, 3, 3), (2, 2, 3)];
    for (shared, first, second) in pages.into_iter().take(if cfg!(miri) { 1 } else { 3 }) {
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
        if !cfg!(miri) {
            holds(&page, &[(first, 1), (1, 1), (first, 0)]);
        }
    }
}
