//! The runtime's incremental walks against a full recomputation (L3-F30):
//! after every render, the owners, visibility, placements, and inertness
//! a tree brought up to date for what rendered must equal what a fresh
//! tree, rendering the same model whole, computes. So they must after a
//! render that no boundary contained the panic of, once the tree has
//! rendered again (L3-F2).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use proptest::prelude::*;

use super::*;
use crate::command::{Command, CommandId};
use crate::component::ComponentContext;
use crate::event::Event;
use crate::node::Node;
use crate::semantics::{AccessibilityInfo, AccessibilityRole};

const COMMANDS: [CommandId; 3] =
    [CommandId::new("oracle.a"), CommandId::new("oracle.b"), CommandId::new("oracle.c")];

/// Where a child sits in its parent's output: wrapped in a column that can
/// hide it, disable it, or bind it to a command.
#[derive(Clone, Debug, Default)]
struct Slot {
    key: String,
    hidden: bool,
    disabled: bool,
    command: Option<usize>,
    /// What the parent sets on the child's own output, with no column round
    /// it: [`ITSELF`] the slot's three, [`FADED`] an opacity, [`CLASSED`] a
    /// class. None of them: the slot's three are the column's.
    sets: u8,
}

const ITSELF: u8 = 1;
const FADED: u8 = 2;
const CLASSED: u8 = 4;

impl Slot {
    /// `child` with what this slot sets on it itself.
    fn on(&self, mut child: Node) -> Node {
        if self.sets & ITSELF != 0 {
            child = child.hidden(self.hidden).disabled(self.disabled);
            if let Some(command) = self.command {
                child = child.with_command(COMMANDS[command]);
            }
        }
        if self.sets & FADED != 0 {
            child = child.with_opacity(0.25);
        }
        if self.sets & CLASSED != 0 {
            child = child.with_class(rustnative_style::DeclarationSet::from_static(&CLASS));
        }
        child
    }
}

/// What one component renders.
#[derive(Clone, Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is one independent thing a generated component may do"
)]
struct Spec {
    hidden: bool,
    disabled: bool,
    command: Option<usize>,
    /// A command this component declares, and whether it is enabled.
    declares: Option<(usize, bool)>,
    buttons: usize,
    children: Vec<Slot>,
    /// Whether its root declares a style, and is a dialog.
    styled: bool,
    /// Whether it authors no node of its own: it renders its first child
    /// component's output as its own.
    bare: bool,
    /// Whether it hands its first child component's output to its second
    /// child, which shows it inside its own (content given to a container).
    hands: bool,
    /// Whether what it hands on stands in a column of its own making.
    wraps: bool,
    /// How many children more hand on what they are, with what they were
    /// given in it: the second to the third, and so on.
    further: usize,
    /// Whether it leaves out what it is handed.
    leaves_out: bool,
    /// Whether it hands what it is handed on to its first child.
    forwards: bool,
    /// Whether it gives what it is handed as its own output, with its three
    /// set on that if it has any.
    passes: bool,
}

/// A style its root declares when `styled`.
static STYLE: [rustnative_style::ConditionalDeclaration; 1] =
    [rustnative_style::ConditionalDeclaration {
        condition: rustnative_style::Condition::ALWAYS,
        declaration: rustnative_style::Declaration {
            property: rustnative_style::StyleProperty::Opacity,
            value: rustnative_style::StyleValue::Number(rustnative_style::Fixed::from_milli(500)),
        },
    }];

/// A style a parent declares on a child's output, by [`CLASSED`].
static CLASS: [rustnative_style::ConditionalDeclaration; 1] =
    [rustnative_style::ConditionalDeclaration {
        condition: rustnative_style::Condition::ALWAYS,
        declaration: rustnative_style::Declaration {
            property: rustnative_style::StyleProperty::Opacity,
            value: rustnative_style::StyleValue::Number(rustnative_style::Fixed::from_milli(750)),
        },
    }];

thread_local! {
    /// Every component's spec, by its path (`r`, `r/k1`, …).
    static SPECS: RefCell<HashMap<String, Spec>> = RefCell::new(HashMap::new());
    /// The component whose next render panics, by its path.
    static FAILS: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// A component of the generated tree: its path, and the content its
/// parent handed it.
struct Part {
    props: (String, Vec<Node>),
}

impl Component for Part {
    type Props = (String, Vec<Node>);
    type Message = ();
    fn new(props: (String, Vec<Node>)) -> Self {
        Self { props }
    }
    fn props(&self) -> &(String, Vec<Node>) {
        &self.props
    }
    fn set_props(&mut self, props: (String, Vec<Node>)) {
        self.props = props;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (own_path, handed_in) = &self.props;
        let spec = SPECS.with(|specs| specs.borrow().get(own_path).cloned()).unwrap_or_default();
        if let Some((command, enabled)) = spec.declares {
            context.command(Command::new(COMMANDS[command], "command").enabled(enabled));
        }
        let mut bare = None;
        let mut children = (0..spec.buttons)
            .map(|index| Node::button(format!("b{index}"), "button"))
            .collect::<Vec<_>>();
        let forwards = spec.forwards && !spec.children.is_empty();
        if !spec.leaves_out && !forwards {
            children.extend(handed_in.iter().cloned());
        }
        let hands = spec.hands && !spec.bare && spec.children.len() > 1;
        // The child that shows what those before it hand on.
        let shows = if hands { (1 + spec.further).min(spec.children.len() - 1) } else { 0 };
        let mut handed = Vec::new();
        for (index, slot) in spec.children.iter().enumerate() {
            let path = format!("{own_path}/{}", slot.key);
            let mut given = if index <= shows { std::mem::take(&mut handed) } else { Vec::new() };
            if index == 0 && forwards {
                given.clone_from(handed_in);
            }
            let child = context.child_with_props(slot.key.clone(), (path, given), Part::new);
            let child = slot.on(child);
            if spec.bare && bare.is_none() {
                bare = Some(child);
                continue;
            }
            if index < shows && !spec.wraps {
                handed.push(child);
                continue;
            }
            if index >= shows && slot.sets != 0 {
                children.push(child);
                continue;
            }
            // One that is handed on has a name that its receiver has none of.
            let of = if index < shows { own_path.as_str() } else { "" };
            let mut wrap = Node::column(format!("{of}w{}", slot.key), [child])
                .hidden(slot.hidden)
                .disabled(slot.disabled);
            if let Some(command) = slot.command {
                wrap = wrap.with_command(COMMANDS[command]);
            }
            if index < shows { &mut handed } else { &mut children }.push(wrap);
        }
        let fails = FAILS.with(|fails| fails.borrow_mut().take_if(|path| path == own_path));
        if fails.is_some() {
            // Without the hook, which would print it.
            std::panic::resume_unwind(Box::new("a render failed on purpose"));
        }
        if let Some(child) = bare {
            return child;
        }
        if let Some(given) = handed_in.first().filter(|_| spec.passes) {
            let Spec { hidden, disabled, command, .. } = spec;
            if !hidden && !disabled && command.is_none() {
                return given.clone();
            }
            let sets = Slot { hidden, disabled, command, sets: ITSELF, ..Slot::default() };
            return sets.on(given.clone());
        }
        let mut root = Node::column("c", children).hidden(spec.hidden).disabled(spec.disabled);
        if let Some(command) = spec.command {
            root = root.with_command(COMMANDS[command]);
        }
        if spec.styled {
            root = root
                .with_class(rustnative_style::DeclarationSet::from_static(&STYLE))
                .with_accessibility(AccessibilityInfo::new(AccessibilityRole::Dialog));
        }
        root
    }
}

fn component_of(tree: &ComponentTree, path: &str) -> Option<ComponentId> {
    let root = tree.paths.get(&ComponentId::ROOT)?;
    let wanted = format!("{root}{}", path.get(1..).unwrap_or_default());
    tree.paths.iter().find(|(_, found)| **found == wanted).map(|(id, _)| *id)
}

/// The inertness `edffc62^` decided: from the root of the assembled view,
/// where command states are folded in.
fn inert_from_the_root(tree: &ComponentTree, target: NodeId) -> bool {
    fn inert(
        node: &Node,
        target: NodeId,
        above: bool,
        disabled: &dyn Fn(&Node) -> bool,
    ) -> Option<bool> {
        let here = above || node.is_disabled() || node.is_hidden() || disabled(node);
        if node.id() == target {
            return Some(here);
        }
        node.child_nodes().iter().find_map(|child| inert(child, target, here, disabled))
    }
    // By the declaration that a click there would invoke.
    let disabled = |node: &Node| {
        let chain = tree.focus_chain(Some(node.id()));
        node.command().is_some_and(|id| {
            tree.commands.state(id, &chain).is_some_and(|command| !command.is_enabled())
        })
    };
    tree.root_view.as_ref().and_then(|root| inert(root, target, false, &disabled)).unwrap_or(true)
}

/// Everything the incremental walks keep, keyed by component path so two
/// trees can be compared: a node's global id embeds its owner's
/// `ComponentId`, which two trees allocate differently, so every node id
/// is written as its owner's path and its local key.
#[derive(Debug, PartialEq)]
struct Kept {
    view: Option<String>,
    owners: BTreeMap<String, NodeId>,
    hidden: BTreeSet<String>,
    suspended: BTreeSet<String>,
    inert: BTreeMap<String, bool>,
    /// Who declares each command, in tree order.
    declared: BTreeMap<&'static str, Vec<String>>,
}

/// `part` of `tree` as text, each global id in it as its owner's path and its
/// local key, so that it can be compared with another tree's.
fn named(tree: &ComponentTree, part: &impl std::fmt::Debug) -> String {
    let path = |id: &ComponentId| tree.paths.get(id).cloned().unwrap_or_default();
    // Each id in the text, in one pass, so a name never matches.
    let by_text: HashMap<String, String> = tree
        .node_owners
        .iter()
        .map(|(global, (owner, local))| {
            (format!("{global:?}"), format!("{}:{local:?}", path(owner)))
        })
        .collect();
    let text = format!("{part:?}");
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some((before, after)) = rest.split_once("NodeId(") {
        out.push_str(before);
        let (inside, tail) = after.split_once(')').unwrap_or((after, ""));
        let id = format!("NodeId({inside})");
        out.push_str(by_text.get(&id).map_or(&id, |name| name));
        rest = tail;
    }
    out.push_str(rest);
    out
}

fn kept(tree: &ComponentTree) -> Kept {
    let path = |id: &ComponentId| tree.paths.get(id).cloned().unwrap_or_default();
    let mut ids = Vec::new();
    if let Some(root) = &tree.root_view {
        root.visit(&mut |node, _, _| ids.push(node.id()));
    }
    let name = |id: NodeId| {
        tree.node_owners.get(&id).map_or_else(
            || format!("{id:?}"),
            |(owner, local)| format!("{}:{local:?}", path(owner)),
        )
    };
    let view = tree.root_view.as_ref().map(|root| named(tree, root));
    let mut declared: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for (owner, command) in tree.commands.declarations() {
        declared.entry(command.id().name()).or_default().push(path(&owner));
    }
    Kept {
        view,
        declared,
        owners: tree
            .node_owners
            .iter()
            .map(|(global, (_, local))| (name(*global), *local))
            .collect(),
        hidden: tree.hidden.iter().map(path).collect(),
        suspended: tree
            .components
            .iter()
            .filter(|(_, entry)| entry.task_scope.is_suspended())
            .map(|(id, _)| path(id))
            .collect(),
        inert: ids.into_iter().map(|id| (name(id), tree.is_inert(id))).collect(),
    }
}

fn install(specs: HashMap<String, Spec>) {
    SPECS.with(|cell| *cell.borrow_mut() = specs);
}

/// Checks `tree` against a fresh tree of the same model, and its
/// inertness against the root-view walk.
fn check(tree: &ComponentTree, backgrounded: bool) -> Result<(), TestCaseError> {
    let incremental = kept(tree);
    let mut fresh = ComponentTree::new(Part::new(("r".to_owned(), Vec::new())));
    fresh.set_backgrounded(backgrounded);
    prop_assert!(fresh.last_render_error().is_none());
    let full = kept(&fresh);
    if let Some(root) = &tree.root_view {
        let mut ids = Vec::new();
        root.visit(&mut |node, _, _| ids.push(node.id()));
        for id in ids {
            prop_assert_eq!(
                tree.is_inert(id),
                inert_from_the_root(tree, id),
                "inertness of {:?}",
                id
            );
        }
    }
    // L9-F3: what a shortcut asks of a control is what a click there would be
    // told, at the place the visibility walk recorded.
    for (command, path) in tree.binders.values().flatten() {
        let mut at = tree.root_view.as_ref();
        for index in path {
            at = at.and_then(|node| node.child_nodes().get(*index));
        }
        prop_assert!(at.is_some(), "nothing at {:?}", path);
        if let Some(node) = at {
            prop_assert_eq!(node.command(), Some(*command));
            prop_assert_eq!(tree.is_usable(path), !tree.is_inert(node.id()), "at {:?}", path);
        }
    }
    // The dialogs, and which of them is on top, are those of the whole view.
    let mut dialogs = Vec::new();
    let mut pending =
        tree.root_view.iter().map(|root| (root, Vec::new(), true)).collect::<Vec<_>>();
    while let Some((node, path, above)) = pending.pop() {
        let shown = above && !node.is_hidden();
        if node.accessibility().role() == AccessibilityRole::Dialog {
            dialogs.push((path.clone(), shown));
        }
        for (index, child) in node.child_nodes().iter().enumerate().rev() {
            pending.push((child, [path.as_slice(), &[index]].concat(), shown));
        }
    }
    let mut recorded = tree.dialogs.values().flatten().cloned().collect::<Vec<_>>();
    recorded.sort();
    prop_assert_eq!(&recorded, &dialogs.iter().map(|(path, _)| path.clone()).collect::<Vec<_>>());
    let on_top = dialogs.iter().rev().find(|(_, shown)| *shown).map(|(path, _)| path.as_slice());
    prop_assert_eq!(tree.dialog_on_top(), on_top);
    prop_assert_eq!(incremental, full);
    Ok(())
}

/// A component tree of at most `depth` levels, each component with fewer than
/// `most` children, with paths from `path`.
fn specs(path: String, depth: u32, most: usize) -> BoxedStrategy<Vec<(String, Spec)>> {
    let leaf = (any::<bool>(), any::<bool>(), proptest::option::of(0..3usize), 0..3usize);
    let children = if depth == 0 { 0..1usize } else { 0..most };
    (
        leaf,
        proptest::collection::vec(
            (any::<bool>(), any::<bool>(), proptest::option::of(0..3usize)),
            children,
        ),
    )
        .prop_flat_map(move |((hidden, disabled, command, buttons), slots)| {
            let path = path.clone();
            let below = slots
                .iter()
                .enumerate()
                .map(|(index, _)| specs(format!("{path}/k{index}"), depth.saturating_sub(1), most))
                .collect::<Vec<_>>();
            let spec = Spec {
                hidden,
                disabled,
                command,
                declares: None,
                styled: hidden && buttons == 0,
                bare: disabled && buttons == 2,
                hands: !disabled && buttons == 1,
                wraps: false,
                further: 0,
                leaves_out: false,
                forwards: false,
                passes: false,
                buttons,
                children: slots
                    .iter()
                    .enumerate()
                    .map(|(index, (hidden, disabled, command))| Slot {
                        key: format!("k{index}"),
                        hidden: *hidden,
                        disabled: *disabled,
                        command: *command,
                        sets: 0,
                    })
                    .collect(),
            };
            (Just((path, spec)), below).prop_map(|(own, below)| {
                let mut all = vec![own];
                all.extend(below.into_iter().flatten());
                all
            })
        })
        .boxed()
}

/// One edit: which kind, which component, and a value.
type Edit = (u8, usize, usize, bool);

/// Applies `edit` to `specs` and returns the paths of the components it
/// makes render (the one whose spec changed).
fn apply(
    specs: &mut HashMap<String, Spec>,
    paths: &[String],
    edit: Edit,
    next: &mut usize,
) -> Vec<String> {
    let (kind, at, value, flag) = edit;
    let path = paths[at % paths.len()].clone();
    // A command's enabled state, toggled by the component declaring it
    // (or declared here, when nothing declares it yet).
    if kind % 13 == 3 {
        let command = value % 3;
        let mut declarers = specs
            .iter()
            .filter(|(_, spec)| spec.declares.is_some_and(|(id, _)| id == command))
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        declarers.sort();
        // Sometimes a second component declares the same command.
        let second = flag && !declarers.contains(&path);
        if let Some(declarer) = declarers.get(at % declarers.len().max(1)).filter(|_| !second) {
            let declarer = declarer.clone();
            if let Some(spec) = specs.get_mut(&declarer) {
                spec.declares = spec.declares.map(|(id, enabled)| (id, !enabled));
            }
            return vec![declarer];
        }
        if let Some(spec) = specs.get_mut(&path)
            && spec.declares.is_none()
        {
            spec.declares = Some((command, value % 2 == 0));
        }
        return vec![path];
    }
    let Some(spec) = specs.get_mut(&path) else { return Vec::new() };
    match kind % 13 {
        0 => spec.hidden = !spec.hidden,
        1 => spec.disabled = !spec.disabled,
        2 => spec.command = if flag { Some(value % 3) } else { None },
        4 => {
            if let Some(slot) = {
                let count = spec.children.len().max(1);
                spec.children.get_mut(value % count)
            } {
                slot.hidden = !slot.hidden;
            }
        }
        5 => {
            if let Some(slot) = {
                let count = spec.children.len().max(1);
                spec.children.get_mut(value % count)
            } {
                slot.command = if flag { Some(value % 3) } else { None };
            }
        }
        6 => {
            *next += 1;
            spec.children.push(Slot { key: format!("n{next}"), ..Slot::default() });
        }
        7 => {
            if !spec.children.is_empty() {
                let index = value % spec.children.len();
                spec.children.remove(index);
            }
        }
        8 => {
            // Two slots trade places, keys and all.
            let count = spec.children.len();
            if count > 1 {
                spec.children.swap(value % count, (value / count + 1) % count);
            }
        }
        9 => spec.styled = !spec.styled,
        10 | 11 => spec.hands = !spec.hands,
        _ => spec.bare = !spec.bare,
    }
    vec![path]
}

/// What a parent sets on its children's own outputs, or how it hands them on:
/// from the start, or with the edit of that index; which component, and the bits
/// ([`set_on_children`], [`hand_on`]).
type Sets = (Option<usize>, usize, usize);

/// Gives the component at `at` what it sets on its children, each three bits
/// further on in `sets`, and returns its path.
fn set_on_children(
    specs: &mut HashMap<String, Spec>,
    paths: &[String],
    at: usize,
    sets: usize,
) -> Option<String> {
    let path = &paths[at % paths.len()];
    let spec = specs.get_mut(path)?;
    for (index, slot) in spec.children.iter_mut().enumerate() {
        slot.sets = u8::try_from((sets >> (index % 8 * 3)) & 7).unwrap_or_default();
    }
    Some(path.clone())
}

/// Gives the component at `at` how it hands on and shows what it is handed,
/// from the bits of `hands`, and returns its path.
fn hand_on(
    specs: &mut HashMap<String, Spec>,
    paths: &[String],
    at: usize,
    hands: usize,
) -> Option<String> {
    let path = &paths[at % paths.len()];
    let spec = specs.get_mut(path)?;
    spec.hands = hands & 1 == 0;
    spec.bare &= !spec.hands;
    spec.leaves_out = hands & 6 == 6;
    spec.further = hands >> 3 & 3;
    // Which moves what comes after them.
    spec.buttons = hands >> 5 & 3;
    spec.passes = hands >> 7 & 3 == 3;
    spec.forwards = hands >> 9 & 3 == 3;
    spec.wraps = hands >> 11 & 3 == 3;
    Some(path.clone())
}

/// Under Miri, which takes seconds for a tree, without the kept seeds: they
/// are there for what comes out, and every other run has them.
fn config() -> ProptestConfig {
    let mut config = ProptestConfig::default();
    if cfg!(miri) {
        config.failure_persistence = None;
    }
    config
}

/// How many trees are asked where what came first was chance.
const TREES: usize = if cfg!(miri) { 1 } else { 32 };

/// How many levels a drawn tree has, and one more than the most edits of it.
const DRAWN: (u32, usize) = if cfg!(miri) { (1, 4) } else { (3, 12) };

/// Makes the tree, then each edit, and checks the live tree after each.
fn walks_equal_a_full_render(
    tree: Vec<(String, Spec)>,
    declarers: Vec<(usize, bool)>,
    edits: Vec<Edit>,
    fails: Vec<Option<usize>>,
    (sets, hands): (&[Sets], &[Sets]),
) -> Result<(), TestCaseError> {
    let mut specs: HashMap<String, Spec> = tree.into_iter().collect();
    let mut paths = specs.keys().cloned().collect::<Vec<_>>();
    paths.sort();
    for (command, (at, enabled)) in declarers.into_iter().enumerate() {
        let path = &paths[at % paths.len()];
        if let Some(spec) = specs.get_mut(path)
            && spec.declares.is_none()
        {
            spec.declares = Some((command, enabled));
        }
    }
    for &(_, at, sets) in sets.iter().filter(|(edit, ..)| edit.is_none()) {
        set_on_children(&mut specs, &paths, at, sets);
    }
    for &(_, at, hands) in hands.iter().filter(|(edit, ..)| edit.is_none()) {
        hand_on(&mut specs, &paths, at, hands);
    }
    install(specs.clone());
    let mut live = ComponentTree::new(Part::new(("r".to_owned(), Vec::new())));
    prop_assert!(live.last_render_error().is_none());
    check(&live, false)?;
    let mut next = 0;
    let mut backgrounded = false;
    for (index, (edit, fails)) in edits.into_iter().zip(fails).enumerate() {
        // The window goes to the background or comes back.
        if edit.0 % 12 == 11 {
            backgrounded = edit.3;
            live.set_backgrounded(backgrounded);
            check(&live, backgrounded)?;
            continue;
        }
        let mut paths = specs.keys().cloned().collect::<Vec<_>>();
        paths.sort();
        let mut changed = apply(&mut specs, &paths, edit, &mut next);
        if let Some(&(_, at, sets)) = sets.iter().find(|(edit, ..)| *edit == Some(index)) {
            changed.extend(set_on_children(&mut specs, &paths, at, sets));
        }
        for &(_, at, hands) in hands.iter().filter(|(edit, ..)| *edit == Some(index)) {
            changed.extend(hand_on(&mut specs, &paths, at, hands));
        }
        // A removed child's spec stays, harmlessly: nothing renders it.
        install(specs.clone());
        for path in changed {
            if let Some(id) = component_of(&live, &path) {
                live.mark_dirty(id, RenderCause::Event);
            }
        }
        if let Some(fails) = fails {
            let path = &paths[fails % paths.len()];
            if let Some(id) = component_of(&live, path) {
                live.mark_dirty(id, RenderCause::Event);
                FAILS.with(|cell| *cell.borrow_mut() = Some(path.clone()));
                let rendered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    live.render_pass(false)
                }));
                // It may have gone with this very edit, unrendered.
                let unused = FAILS.with(|cell| cell.borrow_mut().take());
                prop_assert_eq!(rendered.is_err(), unused.is_none());
            }
        }
        prop_assert!(live.render_pass(false).is_ok());
        check(&live, backgrounded)?;
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, ..config() })]

    #[test]
    fn incremental_runtime_walks_equal_a_full_render(
        tree in specs("r".to_owned(), DRAWN.0, 3),
        declarers in proptest::collection::vec((any::<usize>(), any::<bool>()), 3),
        edits in proptest::collection::vec((any::<u8>(), any::<usize>(), any::<usize>(), any::<bool>()), 1..DRAWN.1),
        // Of each edit: the component that panics in the render after it.
        fails in proptest::collection::vec(proptest::option::of(any::<usize>()), 12),
    ) {
        walks_equal_a_full_render(tree, declarers, edits, fails, (&[], &[]))?;
    }

    /// The same where parents set things on their children's own outputs. A
    /// test of its own, so the seeds of the first still make the trees they
    /// were kept for.
    #[test]
    fn what_parents_set_on_their_children_equals_a_full_render(
        tree in specs("r".to_owned(), DRAWN.0, 3),
        declarers in proptest::collection::vec((any::<usize>(), any::<bool>()), 3),
        edits in proptest::collection::vec((any::<u8>(), any::<usize>(), any::<usize>(), any::<bool>()), 1..DRAWN.1),
        // Of each edit: the component that panics in the render after it.
        fails in proptest::collection::vec(proptest::option::of(any::<usize>()), 12),
        sets in proptest::collection::vec(
            (proptest::option::of(0..12usize), any::<usize>(), any::<usize>()),
            1..6,
        ),
    ) {
        walks_equal_a_full_render(tree, declarers, edits, fails, (&sets, &[]))?;
    }

    /// The same where content goes through several hands, and one that is
    /// given it leaves it out for a while or shows it in another place.
    #[test]
    fn what_goes_through_several_hands_equals_a_full_render(
        tree in specs("r".to_owned(), DRAWN.0.min(2), 5),
        declarers in proptest::collection::vec((any::<usize>(), any::<bool>()), 3),
        edits in proptest::collection::vec((any::<u8>(), any::<usize>(), any::<usize>(), any::<bool>()), 1..if cfg!(miri) { 3 } else { 12 }),
        fails in proptest::collection::vec(proptest::option::of(any::<usize>()), 12),
        sets in proptest::collection::vec(
            (proptest::option::of(0..12usize), any::<usize>(), any::<usize>()),
            0..3,
        ),
        hands in proptest::collection::vec(
            (proptest::option::of(0..12usize), any::<usize>(), any::<usize>()),
            4..if cfg!(miri) { 8 } else { 16 },
        ),
    ) {
        walks_equal_a_full_render(tree, declarers, edits, fails, (&sets, &hands))?;
    }
}

/// What one that is handed something may do with it, for
/// [`what_is_left_out_and_shown_later_equals_a_full_render`].
fn takes(way: u8, children: Vec<Slot>) -> Spec {
    let spec = Spec { buttons: usize::from(way % 2), children, ..Spec::default() };
    match way % 8 {
        0 | 1 => Spec { leaves_out: true, ..spec },
        2 | 3 => Spec { passes: true, ..spec },
        4 => Spec { passes: true, disabled: true, ..spec },
        5 => Spec { disabled: true, ..spec },
        6 => Spec { hidden: true, styled: true, ..spec },
        _ => spec,
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, ..config() })]

    /// The same for one shape: a page that hands its first child's output from
    /// one to the next, each of which leaves it out, passes it on as its own
    /// output or shows it in its own, one change at a time. The law above took
    /// 27,688 inputs to come by such a run.
    #[test]
    fn what_is_left_out_and_shown_later_equals_a_full_render(
        further in 0..3usize,
        ways in proptest::collection::vec(any::<u8>(), 3),
        below in proptest::collection::vec(any::<bool>(), 3),
        steps in proptest::collection::vec((0..4usize, any::<u8>(), proptest::option::weighted(0.1, 0..4usize)), if cfg!(miri) { 1..3 } else { 3..10 }),
    ) {
        let slots = |count: usize| {
            (0..count).map(|at| Slot { key: format!("k{at}"), ..Slot::default() }).collect::<Vec<_>>()
        };
        let paths = ["r/k0", "r/k1", "r/k2", "r/k3"];
        // Some have a child of their own, which hands nothing on.
        let has = |at: usize| slots(usize::from(at > 0 && below[at - 1]));
        let mut specs = HashMap::from([
            ("r".to_owned(), Spec { hands: true, further, children: slots(4), ..Spec::default() }),
            ("r/k0".to_owned(), Spec { buttons: 1, ..Spec::default() }),
        ]);
        for (at, way) in (1..).zip(ways) {
            specs.insert(paths[at].to_owned(), takes(way, has(at)));
        }
        install(specs.clone());
        let mut live = ComponentTree::new(Part::new(("r".to_owned(), Vec::new())));
        check(&live, false)?;
        for (at, way, fails) in steps {
            // The first is handed nothing: it is given another look.
            let spec = if at == 0 { Spec { passes: false, leaves_out: false, ..takes(way, Vec::new()) } } else { takes(way, has(at)) };
            specs.insert(paths[at].to_owned(), spec);
            install(specs.clone());
            let Some(id) = component_of(&live, paths[at]) else {
                return Err(TestCaseError::fail("it is mounted"));
            };
            live.mark_dirty(id, RenderCause::Event);
            if let Some(id) = fails.and_then(|at| component_of(&live, paths[at])) {
                live.mark_dirty(id, RenderCause::Event);
                FAILS.with(|cell| *cell.borrow_mut() = fails.map(|at| paths[at].to_owned()));
                let rendered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    live.render_pass(false)
                }));
                prop_assert!(rendered.is_err());
            }
            prop_assert!(live.render_pass(false).is_ok());
            check(&live, false)?;
        }
    }
}

/// The re-review's case: a sibling disables the command a parent's column
/// is bound to, and only the sibling renders.
#[test]
fn a_click_under_a_container_whose_command_a_sibling_disabled_is_refused() {
    let mut specs = HashMap::new();
    specs.insert(
        "r".to_owned(),
        Spec {
            children: vec![
                Slot { key: "a".to_owned(), ..Slot::default() },
                Slot { key: "b".to_owned(), command: Some(0), ..Slot::default() },
            ],
            ..Spec::default()
        },
    );
    specs.insert("r/a".to_owned(), Spec { declares: Some((0, true)), ..Spec::default() });
    specs.insert("r/b".to_owned(), Spec { buttons: 1, ..Spec::default() });
    install(specs.clone());
    let mut tree = ComponentTree::new(Part::new(("r".to_owned(), Vec::new())));
    let b = component_of(&tree, "r/b").expect("b is mounted");
    let button = tree
        .node_owners
        .iter()
        .find(|(_, (owner, local))| *owner == b && *local == NodeId::from_key("b0"))
        .map(|(global, _)| *global)
        .expect("b's button is owned by b");
    let a = component_of(&tree, "r/a").expect("a is mounted");
    assert!(!tree.is_inert(button), "enabled: the button takes clicks");

    for enabled in [false, true, false] {
        specs.insert("r/a".to_owned(), Spec { declares: Some((0, enabled)), ..Spec::default() });
        install(specs.clone());
        tree.mark_dirty(a, RenderCause::Event);
        tree.render_pass(false).expect("renders");
        assert_eq!(
            tree.render_log.iter().map(|record| record.component).collect::<Vec<_>>(),
            vec![a],
            "only the sibling renders"
        );
        assert_eq!(tree.is_inert(button), !enabled, "command enabled: {enabled}");
        assert_eq!(tree.dispatch(Event::Click { target: button }), enabled);
    }
}

/// The smallest case of seed `e7c1221a`: a component shows its first child's
/// output as its own, and its second child panics in the render that shows
/// the first, which is styled. The next render left it hidden on the screen.
#[test]
fn what_a_panicking_render_showed_is_seen_after_the_next_one() {
    let child = |key: &str| Slot { key: key.to_owned(), ..Slot::default() };
    let mut specs = HashMap::new();
    specs.insert("r".to_owned(), Spec { children: vec![child("p")], ..Spec::default() });
    specs.insert(
        "r/p".to_owned(),
        Spec { bare: true, children: vec![child("a"), child("b")], ..Spec::default() },
    );
    let shown = Spec { styled: true, buttons: 1, ..Spec::default() };
    specs.insert("r/p/a".to_owned(), Spec { hidden: true, ..shown.clone() });
    install(specs.clone());
    let mut tree = ComponentTree::new(Part::new(("r".to_owned(), Vec::new())));
    let [a, b] = ["r/p/a", "r/p/b"].map(|path| component_of(&tree, path).expect("it is mounted"));

    specs.insert("r/p/a".to_owned(), shown);
    install(specs);
    tree.mark_dirty(a, RenderCause::Event);
    tree.mark_dirty(b, RenderCause::Event);
    FAILS.with(|cell| *cell.borrow_mut() = Some("r/p/b".to_owned()));
    let rendered =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tree.render_pass(false)));
    assert!(rendered.is_err(), "b panics, after a has rendered");
    tree.render_pass(false).expect("renders");

    let mut hidden = Vec::new();
    tree.view().visit(&mut |node, _, _| hidden.push(node.is_hidden()));
    assert_eq!(hidden, [false; 4], "the root, a's place, a's column and its button");
    check(&tree, false).expect("as a fresh tree has it");
}

/// The smallest case of seed `b537bb22`: a component renders for itself,
/// lets a child go that was to render too, and gives another root, so its
/// parent has to render after it and comes to it a second time in the pass.
/// It was taken for the way to the child that had gone.
#[test]
fn a_component_asked_twice_in_a_pass_does_not_look_for_a_child_it_let_go() {
    let child = |key: &str| Slot { key: key.to_owned(), ..Slot::default() };
    let mut specs = HashMap::new();
    let set = Slot { disabled: true, sets: ITSELF, ..child("a") };
    specs.insert("r".to_owned(), Spec { children: vec![set], ..Spec::default() });
    specs.insert("r/a".to_owned(), Spec { children: vec![child("c")], ..Spec::default() });
    install(specs.clone());
    let mut tree = ComponentTree::new(Part::new(("r".to_owned(), Vec::new())));
    let [a, c] = ["r/a", "r/a/c"].map(|path| component_of(&tree, path).expect("it is mounted"));

    specs.insert("r/a".to_owned(), Spec { styled: true, ..Spec::default() });
    install(specs);
    tree.mark_dirty(a, RenderCause::Event);
    tree.mark_dirty(c, RenderCause::Event);
    tree.render_pass(false).expect("renders");
    check(&tree, false).expect("as a fresh tree has it");
}

/// The smallest case of seed `8ffa6593`: a component shows
/// a child's output as its own and hid it there, and then does not hide it.
/// It was counted as hidden by its own parent, and stayed so.
#[test]
fn a_component_that_hid_what_it_shows_is_seen_when_it_hides_it_no_longer() {
    let slot = |hidden| Slot { key: "a".to_owned(), hidden, sets: ITSELF, ..Slot::default() };
    let shows = |hidden| Spec { bare: true, children: vec![slot(hidden)], ..Spec::default() };
    let mut specs = HashMap::new();
    let place = Slot { key: "p".to_owned(), ..Slot::default() };
    specs.insert("r".to_owned(), Spec { children: vec![place], ..Spec::default() });
    specs.insert("r/p".to_owned(), shows(true));
    install(specs.clone());
    let mut tree = ComponentTree::new(Part::new(("r".to_owned(), Vec::new())));
    let p = component_of(&tree, "r/p").expect("p is mounted");
    check(&tree, false).expect("hidden, as a fresh tree has it");

    specs.insert("r/p".to_owned(), shows(false));
    install(specs);
    tree.mark_dirty(p, RenderCause::Event);
    tree.render_pass(false).expect("renders");
    check(&tree, false).expect("seen, as a fresh tree has it");
}

/// The second child is handed to the third with the first in it. The first
/// renders alone, and then the third: what it holds of the second is from
/// before that, and so was what the second holds of the first. Which of them
/// was put back first was chance, so several trees are asked.
#[test]
fn what_went_through_two_hands_is_as_new_as_it_is_when_the_outer_renders() {
    let child = |key: &str| Slot { key: key.to_owned(), ..Slot::default() };
    for _ in 0..TREES {
        let mut specs = HashMap::new();
        let children = vec![child("leaf"), child("inner"), child("outer")];
        let root = Spec { hands: true, further: 1, children, ..Spec::default() };
        specs.insert("r".to_owned(), root);
        install(specs.clone());
        let mut tree = ComponentTree::new(Part::new(("r".to_owned(), Vec::new())));
        for (path, buttons) in [("r/leaf", 1), ("r/outer", 1), ("r/leaf", 2), ("r/outer", 2)] {
            specs.insert(path.to_owned(), Spec { buttons, ..Spec::default() });
            install(specs.clone());
            let id = component_of(&tree, path).expect("it is mounted");
            tree.mark_dirty(id, RenderCause::Event);
            tree.render_pass(false).expect("renders");
            check(&tree, false).expect("as a fresh tree has it");
        }
    }
}

/// What it is handed is left out by the outer one, or by the inner, while the
/// leaf renders, and comes back in another place than it was at.
#[test]
fn what_was_left_out_for_a_while_is_as_new_as_it_is_when_it_is_shown_again() {
    let child = |key: &str| Slot { key: key.to_owned(), ..Slot::default() };
    let leaves = |leaves_out| Spec { leaves_out, ..Spec::default() };
    let buttons = |buttons| Spec { buttons, ..Spec::default() };
    let root = |buttons| {
        let children = vec![child("leaf"), child("inner"), child("outer")];
        Spec { hands: true, further: 1, buttons, children, ..Spec::default() }
    };
    for by in ["r/outer", "r/inner"] {
        for _ in 0..TREES {
            let mut specs = HashMap::new();
            specs.insert("r".to_owned(), root(0));
            install(specs.clone());
            let mut tree = ComponentTree::new(Part::new(("r".to_owned(), Vec::new())));
            for (path, spec) in [
                ("r/leaf", buttons(1)),
                // Everything has another place now.
                ("r", root(2)),
                (by, leaves(true)),
                ("r/leaf", buttons(2)),
                (by, leaves(false)),
            ] {
                specs.insert(path.to_owned(), spec);
                install(specs.clone());
                let id = component_of(&tree, path).expect("it is mounted");
                tree.mark_dirty(id, RenderCause::Event);
                tree.render_pass(false).expect("renders");
                check(&tree, false).expect("as a fresh tree has it");
            }
        }
    }
}

/// The leaf goes through two that give it as their own output and set
/// something on it each. The inner one sets something else, and then the outer
/// one renders, whose output is from before that.
#[test]
fn what_two_pass_on_has_what_each_set_when_the_outer_renders() {
    let child = |key: &str| Slot { key: key.to_owned(), ..Slot::default() };
    let passes = |disabled| Spec { passes: true, disabled, ..Spec::default() };
    let mut specs = HashMap::new();
    let children = vec![child("leaf"), child("inner"), child("outer")];
    specs.insert("r".to_owned(), Spec { hands: true, further: 1, children, ..Spec::default() });
    specs.insert("r/inner".to_owned(), passes(true));
    specs.insert("r/outer".to_owned(), passes(false));
    install(specs.clone());
    let mut tree = ComponentTree::new(Part::new(("r".to_owned(), Vec::new())));
    let command = Some(0);
    for (path, spec) in [
        ("r/inner", Spec { command, ..passes(false) }),
        ("r/outer", Spec { buttons: 1, ..passes(false) }),
        ("r/leaf", Spec { buttons: 1, ..Spec::default() }),
        ("r/outer", Spec { hidden: true, ..passes(false) }),
    ] {
        specs.insert(path.to_owned(), spec);
        install(specs.clone());
        let id = component_of(&tree, path).expect("it is mounted");
        tree.mark_dirty(id, RenderCause::Event);
        tree.render_pass(false).expect("renders");
        check(&tree, false).expect("as a fresh tree has it");
    }
}

/// While the middle one leaves out what it is handed, the inner one gives the
/// leaf as its own output, or something of its own again: it has another root
/// then than the middle one was handed. The styled copy of it is as new, too.
#[test]
fn what_got_another_root_while_it_was_left_out_is_as_new_when_it_is_shown() {
    let child = |key: &str| Slot { key: key.to_owned(), ..Slot::default() };
    let leaves = |leaves_out| Spec { leaves_out, ..Spec::default() };
    let passes = |passes| Spec { passes, disabled: passes, styled: true, ..Spec::default() };
    let buttons = |buttons| Spec { buttons, ..Spec::default() };
    for first in [false, true] {
        for _ in 0..TREES {
            let children = vec![child("leaf"), child("inner"), child("middle"), child("outer")];
            let root = Spec { hands: true, further: 2, children, ..Spec::default() };
            let mut specs = HashMap::new();
            specs.insert("r".to_owned(), root);
            specs.insert("r/inner".to_owned(), passes(first));
            specs.insert("r/middle".to_owned(), leaves(true));
            install(specs.clone());
            let mut tree = ComponentTree::new(Part::new(("r".to_owned(), Vec::new())));
            for step in [
                vec![("r/inner", passes(!first))],
                vec![("r/leaf", buttons(1)), ("r/middle", leaves(false))],
                vec![("r/leaf", buttons(2))],
                vec![("r/inner", passes(first))],
            ] {
                specs.extend(step.iter().map(|(path, spec)| ((*path).to_owned(), spec.clone())));
                install(specs.clone());
                for (path, _) in step {
                    let id = component_of(&tree, path).expect("it is mounted");
                    tree.mark_dirty(id, RenderCause::Event);
                }
                tree.render_pass(false).expect("renders");
                check(&tree, false).expect("as a fresh tree has it");
            }
        }
    }
}

/// The outer one passes on what the inner one passed on, and sets nothing on
/// it, so the inner one's new setting is put there without the outer one. That
/// renders then, from what it was given before.
#[test]
fn what_the_inner_of_two_set_lasts_when_the_outer_renders_alone() {
    let child = |key: &str| Slot { key: key.to_owned(), ..Slot::default() };
    let passes = |disabled| Spec { passes: true, disabled, ..Spec::default() };
    for outer in [passes(false), Spec { hidden: true, ..passes(false) }] {
        let mut specs = HashMap::new();
        let children = vec![child("leaf"), child("inner"), child("outer")];
        specs.insert("r".to_owned(), Spec { hands: true, further: 1, children, ..Spec::default() });
        specs.insert("r/inner".to_owned(), passes(false));
        specs.insert("r/outer".to_owned(), passes(false));
        install(specs.clone());
        let mut tree = ComponentTree::new(Part::new(("r".to_owned(), Vec::new())));
        for (path, spec) in [("r/inner", passes(true)), ("r/outer", outer)] {
            specs.insert(path.to_owned(), spec);
            install(specs.clone());
            let id = component_of(&tree, path).expect("it is mounted");
            tree.mark_dirty(id, RenderCause::Event);
            tree.render_pass(false).expect("renders");
            check(&tree, false).expect("as a fresh tree has it");
        }
    }
}

/// Renders `specs`, then each of `steps`: the components named, with what they
/// are now, and nobody else unless the tree says so. Checks it each time.
fn each_step_is_as_a_fresh_tree_has_it(
    specs: &[(&str, Spec)],
    steps: impl IntoIterator<Item = (&'static str, Spec)>,
) {
    let mut specs: HashMap<String, Spec> =
        specs.iter().map(|(path, spec)| ((*path).to_owned(), spec.clone())).collect();
    install(specs.clone());
    let mut tree = ComponentTree::new(Part::new(("r".to_owned(), Vec::new())));
    for (path, spec) in steps {
        specs.insert(path.to_owned(), spec);
        install(specs.clone());
        let id = component_of(&tree, path).expect("it is mounted");
        tree.mark_dirty(id, RenderCause::Event);
        tree.render_pass(false).expect("renders");
        check(&tree, false).expect("as a fresh tree has it");
    }
}

/// The smallest case of seed `a1d4b437`: a parent hides a hidden child that it
/// hands to another one, which has the same to show as before. The child says
/// later that it is not hidden, and the parent's word counts.
#[test]
fn what_a_parent_sets_on_content_that_says_it_already_is_told_to_who_has_it() {
    let child = |key: &str, sets| Slot { key: key.to_owned(), sets, ..Slot::default() };
    let hands = |hidden, sets| {
        let children = vec![Slot { hidden, ..child("leaf", sets) }, child("card", 0)];
        Spec { hands: true, children, ..Spec::default() }
    };
    let hidden = |hidden| Spec { hidden, ..Spec::default() };
    each_step_is_as_a_fresh_tree_has_it(
        &[("r", hands(true, 0)), ("r/leaf", hidden(true))],
        [("r", hands(true, ITSELF)), ("r/leaf", hidden(false))],
    );
}

/// The smallest case of seed `6fe16e27`: a card gives a hidden child of its
/// parent as its own output, and shows it then.
#[test]
fn what_a_card_gives_as_its_own_is_seen_when_the_card_shows_it() {
    let child = |key: &str| Slot { key: key.to_owned(), ..Slot::default() };
    let passes = |hidden, disabled| Spec { passes: true, hidden, disabled, ..Spec::default() };
    let children = vec![child("leaf"), child("card")];
    each_step_is_as_a_fresh_tree_has_it(
        &[
            ("r", Spec { hands: true, children, ..Spec::default() }),
            ("r/leaf", Spec { hidden: true, ..Spec::default() }),
            ("r/card", passes(false, false)),
        ],
        [("r/card", passes(false, true)), ("r/card", passes(true, false))],
    );
}

/// A card in a hidden column gives the leaf as its own output, and then
/// something of its own: what it shows is hidden where it stands.
#[test]
fn what_a_card_shows_in_place_of_what_it_gave_as_its_own_is_seen_where_it_stands() {
    let child = |key: &str, hidden| Slot { key: key.to_owned(), hidden, ..Slot::default() };
    let children = vec![child("leaf", false), child("card", true)];
    let passes = Spec { passes: true, ..Spec::default() };
    let own = Spec { buttons: 1, ..Spec::default() };
    // Also where it began to give the leaf in a render of its own.
    for [first, then] in [[&passes, &own], [&own, &passes]] {
        each_step_is_as_a_fresh_tree_has_it(
            &[
                ("r", Spec { hands: true, children: children.clone(), ..Spec::default() }),
                ("r/card", first.clone()),
            ],
            [("r/card", then.clone()), ("r/card", first.clone()), ("r/card", then.clone())],
        );
    }
}

/// The card is all that its parent shows, or its parent's parent: none of them
/// has a place of its own noted while the card gives the leaf.
#[test]
fn what_a_card_shows_is_as_dead_as_what_its_parent_stands_in_that_shows_nothing_else() {
    let child = |key: &str| Slot { key: key.to_owned(), ..Slot::default() };
    let shows = |key: &str| Spec {
        bare: true,
        forwards: true,
        children: vec![child(key)],
        ..Spec::default()
    };
    let passes = Spec { passes: true, ..Spec::default() };
    let own = Spec { buttons: 1, ..Spec::default() };
    // Under Miri one change in each that it may stand in.
    let all = !cfg!(miri);
    for (hidden, disabled) in [(false, false), (false, true), (true, false)] {
        for [first, then] in [[&passes, &own], [&own, &passes]] {
            let children = vec![child("leaf"), Slot { hidden, disabled, ..child("p") }];
            let screen = Spec { hands: true, children, ..Spec::default() };
            if all || (first.passes && hidden) {
                each_step_is_as_a_fresh_tree_has_it(
                    &[("r", screen.clone()), ("r/p", shows("c")), ("r/p/c", first.clone())],
                    [("r/p/c", then.clone()), ("r/p/c", first.clone()), ("r/p/c", then.clone())],
                );
            }
            if all || (!first.passes && !hidden) {
                each_step_is_as_a_fresh_tree_has_it(
                    &[
                        ("r", screen),
                        ("r/p", shows("q")),
                        ("r/p/q", shows("c")),
                        ("r/p/q/c", first.clone()),
                    ],
                    [
                        ("r/p/q/c", then.clone()),
                        ("r/p/q/c", first.clone()),
                        ("r/p/q/c", then.clone()),
                    ],
                );
            }
        }
    }
}

/// The parent puts the leaf into a column and hands that to a card, which gives
/// it as its own output: the column is the card's then. It stands in a disabled
/// container, and the card renders alone, hides it, and shows it.
#[test]
fn a_column_that_a_card_gives_as_its_own_is_as_dead_as_what_it_stands_in() {
    let child = |key: &str| Slot { key: key.to_owned(), ..Slot::default() };
    let children = vec![child("leaf"), Slot { disabled: true, ..child("card") }];
    let root = Spec { hands: true, wraps: true, children, ..Spec::default() };
    let passes = |hidden, buttons| Spec { passes: true, hidden, buttons, ..Spec::default() };
    each_step_is_as_a_fresh_tree_has_it(
        &[
            ("r", root),
            ("r/leaf", Spec { buttons: 1, ..Spec::default() }),
            ("r/card", passes(false, 0)),
        ],
        [("r/card", passes(false, 1)), ("r/card", passes(true, 0)), ("r/card", passes(false, 0))],
    );
}

/// A card hands its content on to a child of its own, which leaves it out,
/// hides it and shows it. The leaf renders meanwhile.
#[test]
fn what_a_card_hands_to_its_own_child_is_as_new_as_a_fresh_tree_has_it() {
    let child = |key: &str| Slot { key: key.to_owned(), ..Slot::default() };
    let buttons = |buttons| Spec { buttons, ..Spec::default() };
    let children = vec![child("leaf"), child("card")];
    each_step_is_as_a_fresh_tree_has_it(
        &[
            ("r", Spec { hands: true, children, ..Spec::default() }),
            ("r/card", Spec { forwards: true, children: vec![child("shelf")], ..buttons(1) }),
        ],
        [
            ("r/leaf", buttons(1)),
            ("r/card/shelf", Spec { hidden: true, ..buttons(1) }),
            ("r/card/shelf", Spec { leaves_out: true, ..Spec::default() }),
            ("r/leaf", buttons(2)),
            ("r/card/shelf", buttons(2)),
            ("r/leaf", buttons(1)),
            ("r/card/shelf", Spec { passes: true, disabled: true, ..Spec::default() }),
            ("r/leaf", buttons(2)),
        ],
    );
}

/// The smallest case of seed `d418d0d2`: a column is bound to a command that
/// a sibling disables, the window goes to the background or comes back from
/// there, and then only the sibling renders, to enable the command again.
#[test]
fn a_window_minimized_while_a_command_is_off_hears_its_controls_when_it_is_on() {
    let child = |key: &str| Slot { key: key.to_owned(), ..Slot::default() };
    let declares = |enabled| Spec { declares: Some((0, enabled)), ..Spec::default() };
    let mut specs = HashMap::new();
    let children = vec![child("a"), Slot { command: Some(0), ..child("b") }];
    specs.insert("r".to_owned(), Spec { children, ..Spec::default() });
    specs.insert("r/a".to_owned(), declares(false));
    specs.insert("r/b".to_owned(), Spec { buttons: 1, ..Spec::default() });
    install(specs.clone());
    let mut tree = ComponentTree::new(Part::new(("r".to_owned(), Vec::new())));
    let b = component_of(&tree, "r/b").expect("b is mounted");
    let button = tree
        .node_owners
        .iter()
        .find(|(_, (owner, local))| *owner == b && *local == NodeId::from_key("b0"))
        .map(|(global, _)| *global)
        .expect("b's button is owned by b");
    tree.set_backgrounded(true);
    tree.set_backgrounded(false);
    assert!(!tree.dispatch(Event::Click { target: button }), "the command is off");

    specs.insert("r/a".to_owned(), declares(true));
    install(specs);
    tree.mark_dirty(component_of(&tree, "r/a").expect("a is mounted"), RenderCause::Event);
    tree.render_pass(false).expect("renders");
    assert!(tree.dispatch(Event::Click { target: button }), "the command is on again");
}

/// A card gives the leaf as its own output, a root of its own, or leaves the
/// leaf out, and is all that its parent shows, or its parent's parent; all of
/// them declare one command. Found by the author of `core-parent-set`: a parent
/// kept the place it had noted while the card had a root, and came after it.
#[test]
fn those_at_one_place_are_in_the_order_of_a_fresh_tree() {
    let child = |key: &str| Slot { key: key.to_owned(), ..Slot::default() };
    let says = |spec| Spec { declares: Some((0, true)), ..spec };
    let shows = |key: &str| {
        let children = vec![child(key)];
        says(Spec { bare: true, forwards: true, children, ..Spec::default() })
    };
    let own = says(Spec { buttons: 1, ..Spec::default() });
    let kinds = [
        says(Spec { passes: true, ..Spec::default() }),
        own.clone(),
        says(Spec { leaves_out: true, ..Spec::default() }),
    ];
    let around = [("r/p", shows("q")), ("r/p/q", shows("c"))];
    // Under Miri one change at each place, each time another.
    let pairs = |outer, first, then| !cfg!(miri) || (first == outer && then == (first + 1) % 3);
    for (outer, card) in ["r/p", "r/p/q", "r/p/q/c"].into_iter().enumerate() {
        for (at, first) in kinds.iter().enumerate() {
            for (_, then) in kinds.iter().enumerate().filter(|(then, _)| pairs(outer, at, *then)) {
                let children = ["leaf", "p", "x"].map(child).to_vec();
                let screen = says(Spec { hands: true, children, ..Spec::default() });
                let mut specs = vec![("r", screen), ("r/leaf", own.clone()), ("r/x", own.clone())];
                specs.extend_from_slice(&around[..outer]);
                specs.push((card, first.clone()));
                let leaf = Spec { buttons: 2, ..own.clone() };
                let steps = [
                    (card, then.clone()),
                    (card, first.clone()),
                    ("r/leaf", leaf),
                    (card, then.clone()),
                ];
                each_step_is_as_a_fresh_tree_has_it(&specs, steps);
            }
        }
    }
}

/// The places are those of before, so nothing is put in order again: a list of
/// ten thousand rows with a command paid for that at each render of its parent.
#[test]
fn a_parent_that_renders_with_nothing_new_leaves_the_declarations_as_they_are() {
    let children = ["a", "b"].map(|key| Slot { key: key.to_owned(), ..Slot::default() }).to_vec();
    let says = Spec { declares: Some((0, true)), ..Spec::default() };
    let parent = Spec { children, ..Spec::default() };
    let specs = [("r", parent), ("r/a", says.clone()), ("r/b", says)];
    install(specs.map(|(path, spec)| (path.to_owned(), spec)).into_iter().collect());
    let mut tree = ComponentTree::new(Part::new(("r".to_owned(), Vec::new())));
    let before = tree.commands.clone();
    assert_eq!(before.declarations().count(), 2);
    tree.mark_dirty(ComponentId::ROOT, RenderCause::Event);
    tree.render_pass(false).expect("renders");
    assert_eq!(tree.commands, before);
}

mod handed_on;
