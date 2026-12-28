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
        children.extend(handed_in.iter().cloned());
        let hands = spec.hands && !spec.bare && spec.children.len() > 1;
        let mut handed = Vec::new();
        for (index, slot) in spec.children.iter().enumerate() {
            let path = format!("{own_path}/{}", slot.key);
            let given = if hands && index == 1 { std::mem::take(&mut handed) } else { Vec::new() };
            let child = context.child_with_props(slot.key.clone(), (path, given), Part::new);
            if spec.bare && bare.is_none() {
                bare = Some(child);
                continue;
            }
            if hands && index == 0 {
                handed.push(child);
                continue;
            }
            let mut wrap = Node::column(format!("w{}", slot.key), [child])
                .hidden(slot.hidden)
                .disabled(slot.disabled);
            if let Some(command) = slot.command {
                wrap = wrap.with_command(COMMANDS[command]);
            }
            children.push(wrap);
        }
        let fails = FAILS.with(|fails| fails.borrow_mut().take_if(|path| path == own_path));
        if fails.is_some() {
            // Without the hook, which would print it.
            std::panic::resume_unwind(Box::new("a render failed on purpose"));
        }
        if let Some(child) = bare {
            return child;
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
    // Each id in the printed view, in one pass, so a name never matches.
    let by_text: HashMap<String, String> =
        tree.node_owners.keys().map(|global| (format!("{global:?}"), name(*global))).collect();
    let view = tree.root_view.as_ref().map(|root| {
        let text = format!("{root:?}");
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
    });
    Kept {
        view,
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

/// A component tree of at most `depth` levels, with paths from `path`.
fn specs(path: String, depth: u32) -> BoxedStrategy<Vec<(String, Spec)>> {
    let leaf = (any::<bool>(), any::<bool>(), proptest::option::of(0..3usize), 0..3usize);
    let children = if depth == 0 { 0..1usize } else { 0..3usize };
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
                .map(|(index, _)| specs(format!("{path}/k{index}"), depth.saturating_sub(1)))
                .collect::<Vec<_>>();
            let spec = Spec {
                hidden,
                disabled,
                command,
                declares: None,
                styled: hidden && buttons == 0,
                bare: disabled && buttons == 2,
                hands: !disabled && buttons == 1,
                buttons,
                children: slots
                    .iter()
                    .enumerate()
                    .map(|(index, (hidden, disabled, command))| Slot {
                        key: format!("k{index}"),
                        hidden: *hidden,
                        disabled: *disabled,
                        command: *command,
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
        if let Some(spec) = specs.get_mut(&path) {
            if spec.declares.is_none() {
                spec.declares = Some((command, value % 2 == 0));
            }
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

proptest! {
    #![proptest_config(ProptestConfig { cases: 128, ..ProptestConfig::default() })]

    #[test]
    fn incremental_runtime_walks_equal_a_full_render(
        tree in specs("r".to_owned(), 3),
        declarers in proptest::collection::vec((any::<usize>(), any::<bool>()), 3),
        edits in proptest::collection::vec((any::<u8>(), any::<usize>(), any::<usize>(), any::<bool>()), 1..12),
        // Of each edit: the component that panics in the render after it.
        fails in proptest::collection::vec(proptest::option::of(any::<usize>()), 12),
    ) {
        let mut specs: HashMap<String, Spec> = tree.into_iter().collect();
        let mut paths = specs.keys().cloned().collect::<Vec<_>>();
        paths.sort();
        for (command, (at, enabled)) in declarers.into_iter().enumerate() {
            let path = &paths[at % paths.len()];
            if let Some(spec) = specs.get_mut(path) {
                if spec.declares.is_none() {
                    spec.declares = Some((command, enabled));
                }
            }
        }
        install(specs.clone());
        let mut live = ComponentTree::new(Part::new(("r".to_owned(), Vec::new())));
        prop_assert!(live.last_render_error().is_none());
        check(&live, false)?;
        let mut next = 0;
        let mut backgrounded = false;
        for (edit, fails) in edits.into_iter().zip(fails) {
            // The window goes to the background or comes back.
            if edit.0 % 12 == 11 {
                backgrounded = edit.3;
                live.set_backgrounded(backgrounded);
                check(&live, backgrounded)?;
                continue;
            }
            let mut paths = specs.keys().cloned().collect::<Vec<_>>();
            paths.sort();
            let changed = apply(&mut specs, &paths, edit, &mut next);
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
