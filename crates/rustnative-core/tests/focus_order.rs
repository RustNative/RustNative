//! Keyboard traversal on the portable tree (L3-F30): stepping from the
//! focused node visits what the whole tree's order visits.

#![allow(
    clippy::unwrap_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use proptest::prelude::*;
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, Event, FocusPlace, ItemExtent, KeyCode, KeyModifiers,
    LayoutDirection, Node, NodeId, TreeNode, TreeSnapshot, VirtualListStyle, perf,
};

/// A tree's shape: `(hidden, disabled, children)`; no children is a button.
#[derive(Debug, Clone)]
struct Shape(bool, bool, Vec<Shape>);

fn shape() -> impl Strategy<Value = Shape> {
    let flags = || (prop::bool::weighted(0.2), prop::bool::weighted(0.2));
    let leaf = flags().prop_map(|(hidden, disabled)| Shape(hidden, disabled, Vec::new()));
    leaf.prop_recursive(4, 40, 5, move |inner| {
        (flags(), prop::collection::vec(inner, 0..5))
            .prop_map(|((hidden, disabled), children)| Shape(hidden, disabled, children))
    })
}

fn build(shape: &Shape, next: &mut u32) -> Node {
    let key = format!("n{next}");
    *next += 1;
    let node = if shape.2.is_empty() {
        Node::button(&key, "x")
    } else {
        Node::column(&key, shape.2.iter().map(|child| build(child, next)).collect::<Vec<_>>())
    };
    node.hidden(shape.0).disabled(shape.1)
}

/// Every stop in tree order, found the slow way.
fn order(snapshot: &TreeSnapshot) -> Vec<NodeId> {
    snapshot
        .ordered_nodes()
        .into_iter()
        .filter(|node| {
            node.accessibility.is_focusable()
                && !node.disabled
                && !snapshot.is_effectively_hidden(node.id)
        })
        .map(|node| node.id)
        .collect()
}

/// Where Tab goes in `after` when `from` had the focus in `before`.
fn step(
    before: &TreeSnapshot,
    after: &TreeSnapshot,
    from: Option<NodeId>,
    backwards: bool,
) -> Option<NodeId> {
    let mut place = FocusPlace::default();
    place.follow(before, from);
    place.follow(after, from.filter(|node| after.contains(*node)));
    after.next_focus(&place, backwards, |_| true, |_| true)
}

/// `shape` without the subtrees whose nodes are not in `kept`.
fn without(shape: &Shape, kept: &mut impl Iterator<Item = bool>, next: &mut u32) -> Option<Node> {
    let key = format!("n{next}");
    *next += 1;
    let keep = kept.next().unwrap_or(true) || key == "n0";
    let children: Vec<Node> =
        shape.2.iter().filter_map(|child| without(child, kept, next)).collect();
    let node =
        if shape.2.is_empty() { Node::button(&key, "x") } else { Node::column(&key, children) };
    keep.then(|| node.hidden(shape.0).disabled(shape.1))
}

proptest! {
    #[test]
    fn stepping_from_a_stop_reaches_the_next_one_in_tree_order(shape in shape()) {
        let snapshot = TreeSnapshot::from_node(&build(&shape, &mut 0)).unwrap();
        let order = order(&snapshot);
        let step = |from, backwards| step(&snapshot, &snapshot, from, backwards);
        prop_assert_eq!(step(None, false), order.first().copied());
        prop_assert_eq!(step(None, true), order.last().copied());
        for (at, stop) in order.iter().enumerate() {
            let count = order.len();
            prop_assert_eq!(step(Some(*stop), false), Some(order[(at + 1) % count]));
            prop_assert_eq!(step(Some(*stop), true), Some(order[(at + count - 1) % count]));
        }
    }

    // U36 M9: every host goes on from where the focused node stood. What
    // the old order says comes next, of what is left of it, is next.
    #[test]
    fn stepping_from_a_removed_stop_reaches_what_was_beside_it(
        shape in shape(),
        kept in prop::collection::vec(prop::bool::weighted(0.6), 0..40),
    ) {
        let before = TreeSnapshot::from_node(&build(&shape, &mut 0)).unwrap();
        let left = without(&shape, &mut kept.into_iter(), &mut 0).unwrap();
        let after = TreeSnapshot::from_node(&left).unwrap();
        // As a host has it: the same snapshot, updated by a render.
        let mut updated = before.clone();
        updated.update(&left, None).unwrap();
        let (old, left) = (order(&before), order(&after));
        for (at, stop) in old.iter().enumerate() {
            let left = |id: &&NodeId| left.contains(*id);
            let next = old[at + 1..].iter().chain(&old[..=at]).find(left).copied();
            let previous = old[..at].iter().rev().chain(old[at..].iter().rev()).find(left).copied();
            prop_assert_eq!(step(&before, &after, Some(*stop), false), next, "after {:?}", stop);
            prop_assert_eq!(step(&before, &after, Some(*stop), true), previous, "before {:?}", stop);
            prop_assert_eq!(step(&before, &updated, Some(*stop), false), next, "updated, after {:?}", stop);
            prop_assert_eq!(step(&before, &updated, Some(*stop), true), previous, "updated, before {:?}", stop);
        }
    }
}

#[test]
fn a_node_that_replaced_the_focused_one_is_the_next_stop() {
    let rows = |keys: [&str; 4]| {
        TreeSnapshot::from_node(&Node::column("rows", keys.map(|key| Node::button(key, "x"))))
            .unwrap()
    };
    let (before, after) = (rows(["a", "b", "c", "d"]), rows(["a", "b", "new", "d"]));
    let [c, new] = ["c", "new"].map(|key| Some(NodeId::from_key(key)));
    assert_eq!(step(&before, &after, c, false), new);
    assert_eq!(step(&before, &after, c, true), new);
}

// Windows gives a destroyed control's focus to the container it was in, and
// that is not a move: Tab started over from the container's first row.
#[test]
fn focus_that_fell_to_a_removed_nodes_container_stays_where_the_node_was() {
    let rows = |keys: &[&str]| {
        let rows = keys.iter().map(|key| Node::button(*key, "x"));
        TreeSnapshot::from_node(&Node::column("page", [Node::column("rows", rows)])).unwrap()
    };
    let id = |key: &str| Some(NodeId::from_key(key));
    let after = rows(&["a", "b", "d"]);
    for container in ["rows", "page"] {
        let mut place = FocusPlace::default();
        place.follow(&rows(&["a", "b", "c", "d"]), id("c"));
        // After the render, and again at the key press.
        place.follow(&after, id(container));
        place.follow(&after, id(container));
        assert_eq!(after.next_focus(&place, false, |_| true, |_| true), id("d"), "{container}");
        assert_eq!(after.next_focus(&place, true, |_| true, |_| true), id("b"), "{container}");
    }
}

// A person who clicked away from everything starts over.
#[test]
fn stepping_after_focus_was_given_up_starts_from_the_first_stop() {
    let rows = ["a", "b", "c"].map(|key| Node::button(key, "x"));
    let snapshot = TreeSnapshot::from_node(&Node::column("rows", rows)).unwrap();
    let mut place = FocusPlace::default();
    place.follow(&snapshot, Some(NodeId::from_key("b")));
    place.follow(&snapshot, None);
    assert_eq!(snapshot.next_focus(&place, false, |_| true, |_| true), Some(NodeId::from_key("a")));
}

// U36 L3: crossing a run of nodes that take no focus searched the whole run
// for its place in it at every step.
#[test]
fn crossing_ten_times_as_many_labels_visits_ten_times_as_many_nodes() {
    let cross = |labels: usize, backwards| {
        let run = (0..labels).map(|index| Node::label(format!("l{index}"), "x"));
        let ends = |key: &str| std::iter::once(Node::button(key, "x"));
        let rows = ends("first").chain(run).chain(ends("last"));
        let snapshot = TreeSnapshot::from_node(&Node::column("rows", rows)).unwrap();
        let [first, last] = ["first", "last"].map(NodeId::from_key);
        let (from, to) = if backwards { (last, first) } else { (first, last) };
        let mut place = FocusPlace::default();
        place.follow(&snapshot, Some(from));
        let _before_these = perf::take_visits();
        assert_eq!(snapshot.next_focus(&place, backwards, |_| true, |_| true), Some(to));
        perf::take_visits()
    };
    let count = if cfg!(miri) { 20 } else { 1_000 };
    for backwards in [false, true] {
        let (small, large) = (cross(count, backwards), cross(10 * count, backwards));
        println!("{small} visits across {count} labels, {large} across ten times as many");
        if cfg!(debug_assertions) {
            assert!(small >= count, "the crossing was counted");
            assert!(large <= 11 * small, "{small} visits, {large} across ten times as many");
        }
    }
}

// ---- Radio buttons ---------------------------------------------------------

/// `flags` for each radio button: hidden, disabled, chosen.
fn radios(name: &str, flags: &[(bool, bool, bool)]) -> Node {
    let radio = |(at, (hidden, disabled, chosen)): (usize, &(bool, bool, bool))| {
        Node::radio(format!("{name}{at}"), "x", *chosen).hidden(*hidden).disabled(*disabled)
    };
    Node::column(name, flags.iter().enumerate().map(radio).collect::<Vec<_>>())
}

fn tab(snapshot: &TreeSnapshot, from: &str, backwards: bool) -> Option<String> {
    let mut place = FocusPlace::default();
    place.follow(snapshot, Some(NodeId::from_key(from)));
    snapshot.next_focus(&place, backwards, |_| true, |_| true).and_then(NodeId::local_key)
}

/// The radio button that `key`, pressed on `from`, goes to, and chooses.
fn radio(
    snapshot: &TreeSnapshot,
    from: NodeId,
    key: KeyCode,
    modifiers: KeyModifiers,
    in_view: impl Fn(&TreeNode) -> bool,
) -> Option<NodeId> {
    let ltr = LayoutDirection::Ltr;
    let (to, chosen) = snapshot.next_in_group(from, key, modifiers, ltr, |_| true, in_view)?;
    assert_eq!(chosen, Some(Event::Toggled { target: to, on: true }));
    Some(to)
}

const PLAIN: (bool, bool, bool) = (false, false, false);
const CHOSEN: (bool, bool, bool) = (false, false, true);

// U51k fourth review 3.
#[test]
fn tab_stops_at_the_chosen_radio_button_of_a_container_or_at_its_first() {
    let hidden = (true, false, false);
    let disabled = (false, true, true);
    for (flags, stop) in [
        (&[PLAIN, CHOSEN, PLAIN][..], "r1"),
        (&[PLAIN, PLAIN, PLAIN], "r0"),
        // What takes no focus is no stop, also when it is the chosen one.
        (&[hidden, PLAIN, disabled, PLAIN], "r1"),
    ] {
        let tree = Node::column(
            "root",
            [
                Node::button("a", "A"),
                radios("r", flags),
                radios("s", &[CHOSEN]),
                Node::button("b", "B"),
            ],
        );
        let snapshot = TreeSnapshot::from_node(&tree).unwrap();
        let tab = |from: &str, backwards| tab(&snapshot, from, backwards).unwrap();
        assert_eq!([tab("a", false), tab("s0", true)], [stop, stop]);
        // From any of them, chosen or not, the group is left whole.
        for from in (0..flags.len()).filter(|at| !flags[*at].0) {
            let from = format!("r{from}");
            assert_eq!([tab(&from, false), tab(&from, true)], ["s0", "a"], "{from}");
        }
        let order: Vec<_> = snapshot
            .tab_order(|_| true, |_| true)
            .into_iter()
            .filter_map(NodeId::local_key)
            .collect();
        assert_eq!(order, ["a", stop, "s0", "b"]);
    }
}

#[test]
fn tab_stays_where_radio_buttons_are_all_there_is() {
    let snapshot = TreeSnapshot::from_node(&radios("r", &[PLAIN, CHOSEN])).unwrap();
    assert_eq!(tab(&snapshot, "r0", false).as_deref(), Some("r0"));
    let closed = [(false, true, true), PLAIN];
    let snapshot = TreeSnapshot::from_node(&radios("r", &closed)).unwrap();
    assert_eq!(tab(&snapshot, "r0", true).as_deref(), Some("r1"), "the disabled one gives it up");
}

proptest! {
    /// The arrow keys go round the radio buttons that can be focused, in
    /// order, and to nothing else.
    #[test]
    fn arrows_go_round_the_radio_buttons_of_one_container(
        flags in prop::collection::vec(
            (prop::bool::weighted(0.2), prop::bool::weighted(0.2), prop::bool::ANY), 1..8),
        from in any::<prop::sample::Index>(),
        backwards in prop::bool::ANY,
    ) {
        let tree = Node::column("root", [radios("q", &[PLAIN]), radios("r", &flags)]);
        let snapshot = TreeSnapshot::from_node(&tree).unwrap();
        let from = from.index(flags.len());
        // One that is disabled goes nowhere.
        let on = !flags[from].1;
        let open = |at: &usize| !flags[*at].0 && !flags[*at].1;
        let round: Vec<usize> =
            (from + 1..flags.len()).chain(0..from).filter(open).filter(|_| on).collect();
        let to = if backwards { round.last() } else { round.first() };
        let keys = if backwards {
            [KeyCode::ArrowUp, KeyCode::ArrowLeft]
        } else {
            [KeyCode::ArrowDown, KeyCode::ArrowRight]
        };
        let press = |key, modifiers| {
            radio(&snapshot, NodeId::from_key(&format!("r{from}")), key, modifiers, |_| true)
        };
        for key in keys {
            let expected = to.map(|at| NodeId::from_key(&format!("r{at}")));
            prop_assert_eq!(press(key, KeyModifiers::default()), expected);
            prop_assert_eq!(press(key, KeyModifiers { ctrl: true, ..KeyModifiers::default() }), None);
        }
        prop_assert_eq!(press(KeyCode::Tab, KeyModifiers::default()), None);
    }
}

/// `built` of `count` rows of a virtual list, each a radio button, the
/// `chosen` one chosen and the `disabled` ones disabled.
fn rows(
    count: usize,
    built: impl IntoIterator<Item = usize>,
    chosen: usize,
    disabled: &[usize],
) -> TreeSnapshot {
    let rows = built.into_iter().map(|index| {
        Node::radio(format!("r{index}"), "x", index == chosen)
            .disabled(disabled.contains(&index))
            .with_item_index(index)
    });
    let style = VirtualListStyle::new(count, ItemExtent::Fixed(20));
    let list = Node::virtual_list("list", style, rows);
    let tree = Node::column("root", [Node::button("a", "A"), list, Node::button("b", "B")]);
    TreeSnapshot::from_node(&tree).unwrap()
}

// U51k fifth review 2.
#[test]
fn arrows_choose_no_radio_button_of_a_virtual_list_out_of_view_or_past_the_built_ones() {
    use KeyCode::{ArrowDown, ArrowUp};
    let any = 0..usize::MAX;
    for (what, count, built, disabled, seen, from, key, to) in [
        ("the next", 100, vec![4, 5, 6, 7], &[][..], 5..7, 5, ArrowDown, Some(6)),
        ("built ahead", 100, vec![4, 5, 6, 7], &[], 5..7, 6, ArrowDown, None),
        ("built ahead, up", 100, vec![4, 5, 6, 7], &[], 5..7, 5, ArrowUp, None),
        ("the last built", 100, vec![4, 5, 6, 7], &[], any.clone(), 7, ArrowDown, None),
        ("the first built", 100, vec![4, 5, 6, 7], &[], any.clone(), 4, ArrowUp, None),
        ("past a disabled one", 100, vec![4, 5, 6, 7], &[5], any.clone(), 4, ArrowDown, Some(6)),
        ("a disabled one, then unseen", 100, vec![4, 5, 6], &[5], 4..6, 4, ArrowDown, None),
        ("kept, far from the rest", 100, vec![4, 50, 51], &[], 50..52, 4, ArrowDown, None),
        ("the end, and not the start", 100, vec![98, 99], &[], any.clone(), 99, ArrowDown, None),
        ("round a list built whole", 3, vec![0, 1, 2], &[], any.clone(), 2, ArrowDown, Some(0)),
        ("round it, up", 3, vec![0, 1, 2], &[], any.clone(), 0, ArrowUp, Some(2)),
        ("not round one half in view", 3, vec![0, 1, 2], &[], 1..3, 2, ArrowDown, None),
    ] {
        let snapshot = rows(count, built, from, disabled);
        let in_view = |node: &TreeNode| node.item_index.is_some_and(|index| seen.contains(&index));
        let id = |index| NodeId::from_key(&format!("r{index}"));
        let next = radio(&snapshot, id(from), key, KeyModifiers::default(), in_view);
        assert_eq!(next, to.map(id), "{what}");
    }
}

// U51k fifth review 2.
#[test]
fn tab_enters_a_virtual_list_of_radio_buttons_at_the_chosen_one_or_the_first_in_view() {
    for (chosen, seen, stop) in [
        (5, 6..8, "r5"),
        (50, 6..8, "r6"),
        // Nothing of it is in view: it is reached all the same.
        (50, 0..0, "r4"),
    ] {
        let snapshot = rows(100, 4..10, chosen, &[]);
        let in_view = |node: &TreeNode| node.item_index.is_some_and(|index| seen.contains(&index));
        for (from, backwards) in [("a", false), ("b", true)] {
            let mut place = FocusPlace::default();
            place.follow(&snapshot, Some(NodeId::from_key(from)));
            let to = snapshot.next_focus(&place, backwards, |_| true, in_view);
            assert_eq!(to.and_then(NodeId::local_key).as_deref(), Some(stop), "{chosen}");
        }
        let order = snapshot.tab_order(|_| true, in_view);
        let order: Vec<_> = order.into_iter().filter_map(NodeId::local_key).collect();
        assert_eq!(order, ["a", stop, "b"]);
    }
}

// ---- Tabs and tools --------------------------------------------------------

/// `count` buttons in a row or a column of `role`, the second one selected and
/// the third disabled.
fn bar(role: AccessibilityRole, row: bool) -> TreeSnapshot {
    let buttons = (0..4).map(|at| {
        let info = AccessibilityInfo::new(AccessibilityRole::Tab).selected(at == 1).focusable(true);
        let button = Node::button(format!("b{at}"), "x").disabled(at == 2);
        if role == AccessibilityRole::TabList { button.with_accessibility(info) } else { button }
    });
    let buttons = buttons.collect::<Vec<_>>();
    let bar = if row { Node::row("bar", buttons) } else { Node::column("bar", buttons) };
    let bar = bar.with_accessibility(AccessibilityInfo::new(role));
    let tree = Node::column("root", [Node::button("a", "A"), bar, Node::button("z", "Z")]);
    TreeSnapshot::from_node(&tree).unwrap()
}

// Review of the components, 10: each was a stop, and no arrow key went on.
#[test]
fn the_tabs_of_a_list_and_the_buttons_of_a_toolbar_are_one_stop() {
    for (role, stop) in [(AccessibilityRole::TabList, "b1"), (AccessibilityRole::Toolbar, "b0")] {
        let snapshot = bar(role, true);
        let order = snapshot.tab_order(|_| true, |_| true).into_iter();
        assert_eq!(order.filter_map(NodeId::local_key).collect::<Vec<_>>(), ["a", stop, "z"]);
        for from in ["b0", "b1", "b3"] {
            assert_eq!(tab(&snapshot, from, false).as_deref(), Some("z"), "{role:?} {from}");
            assert_eq!(tab(&snapshot, from, true).as_deref(), Some("a"), "{role:?} {from}");
        }
    }
    // Another container's buttons are a stop each.
    let snapshot = bar(AccessibilityRole::Group, true);
    assert_eq!(snapshot.tab_order(|_| true, |_| true).len(), 5);
}

#[test]
fn arrows_go_along_a_bar_and_choose_among_tabs() {
    use KeyCode::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp};
    use LayoutDirection::{Ltr, Rtl};
    for role in [AccessibilityRole::TabList, AccessibilityRole::Toolbar] {
        for (row, direction, key, from, to) in [
            (true, Ltr, ArrowRight, "b0", Some("b1")),
            (true, Ltr, ArrowRight, "b1", Some("b3")),
            (true, Ltr, ArrowRight, "b3", Some("b0")),
            (true, Ltr, ArrowLeft, "b0", Some("b3")),
            (true, Rtl, ArrowLeft, "b0", Some("b1")),
            (true, Rtl, ArrowRight, "b0", Some("b3")),
            (true, Ltr, ArrowDown, "b0", None),
            (false, Ltr, ArrowDown, "b0", Some("b1")),
            (false, Rtl, ArrowUp, "b1", Some("b0")),
            (false, Ltr, ArrowRight, "b0", None),
            (true, Ltr, ArrowRight, "a", None),
            (true, Ltr, KeyCode::Home, "b3", None),
        ] {
            let snapshot = bar(role, row);
            let none = KeyModifiers::default();
            let from_id = NodeId::from_key(from);
            let next = snapshot.next_in_group(from_id, key, none, direction, |_| true, |_| true);
            let expected = to.map(NodeId::from_key).map(|target| {
                (target, (role == AccessibilityRole::TabList).then_some(Event::Click { target }))
            });
            assert_eq!(next, expected, "{role:?}, row: {row}, {direction:?}, {key:?} at {from}");
        }
    }
}

/// Three rows, of which `stops` take the focus, in a list or a tree.
fn chosen_rows(list: AccessibilityRole, row: AccessibilityRole, stops: &[usize]) -> TreeSnapshot {
    let rows = (0..3).map(|index| {
        let info = AccessibilityInfo::new(row).focusable(stops.contains(&index));
        Node::button(format!("r{index}"), "x").with_accessibility(info)
    });
    let rows = Node::column("rows", rows.collect::<Vec<_>>());
    TreeSnapshot::from_node(&rows.with_accessibility(AccessibilityInfo::new(list))).unwrap()
}

#[test]
fn a_component_goes_along_the_rows_of_which_one_takes_the_focus() {
    use AccessibilityRole::{List, ListItem, Tree, TreeItem};
    let along = |rows: &TreeSnapshot, key, modifiers| {
        rows.goes_along_rows(NodeId::from_key("r1"), key, modifiers)
    };
    let none = KeyModifiers::default();
    let list = chosen_rows(List, ListItem, &[1]);
    let tree = chosen_rows(Tree, TreeItem, &[1]);
    for key in [KeyCode::ArrowDown, KeyCode::ArrowLeft, KeyCode::Home, KeyCode::End] {
        assert!(along(&list, key, none) && along(&tree, key, none), "{key:?}");
        assert!(!along(&list, key, KeyModifiers { ctrl: true, ..none }), "Ctrl and {key:?}");
        // Each row is a stop: the host goes from one to the next itself.
        assert!(
            !along(&chosen_rows(List, ListItem, &[0, 1, 2]), key, none),
            "{key:?}, all of them stops"
        );
        assert!(
            !along(&chosen_rows(List, TreeItem, &[1]), key, none),
            "{key:?}, not rows of a list"
        );
    }
    // A tree has no page of its own, so its container is scrolled by one.
    for key in [KeyCode::PageUp, KeyCode::PageDown] {
        assert!(along(&list, key, none) && !along(&tree, key, none), "{key:?}");
    }
    for key in [KeyCode::Enter, KeyCode::Space, KeyCode::Tab] {
        assert!(!along(&list, key, none) && !along(&tree, key, none), "{key:?}");
    }
}

// Found in review: the keys of a list of texts with one button in it went to a
// component that did nothing with them, and nothing scrolled.
#[test]
fn a_list_with_nothing_else_to_press_leaves_its_keys_to_the_host() {
    let info = || AccessibilityInfo::new(AccessibilityRole::ListItem);
    let text = |key: &str| Node::row(key, [Node::label(format!("{key}-text"), "News")]);
    let stop = || Node::button("r1", "More").with_accessibility(info().focusable(true));
    let off = Node::button("r2", "Off").disabled(true);
    for other in [text("r2"), off] {
        let others = [text("r0"), other].map(|row| row.with_accessibility(info().focusable(false)));
        let list = Node::column("rows", others.into_iter().chain([stop()]))
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::List));
        let list = TreeSnapshot::from_node(&list).unwrap();
        for key in [KeyCode::ArrowDown, KeyCode::PageDown, KeyCode::End] {
            let goes = list.goes_along_rows(NodeId::from_key("r1"), key, KeyModifiers::default());
            assert!(!goes, "{key:?}");
        }
    }
}

// Found by the Live list in a browser: until the host had said what is in sight,
// the first arrow scrolled the page and the component heard of none.
#[test]
fn the_only_row_a_longer_list_has_built_yet_has_its_keys() {
    let row = |key: &str, stop| {
        let info = AccessibilityInfo::new(AccessibilityRole::ListItem).focusable(stop);
        Node::button(key, "x").with_accessibility(info)
    };
    let text = || {
        let info = AccessibilityInfo::new(AccessibilityRole::ListItem).focusable(false);
        Node::label("r2", "x").with_accessibility(info)
    };
    for (count, others, expected) in [
        (40, vec![], true),
        (1, vec![], false),
        (40, vec![row("r2", false)], true),
        // What is there says what the rest are.
        (40, vec![text()], false),
    ] {
        let named = format!("{count}, {} others", others.len());
        let rows = [row("r1", true)].into_iter().chain(others).enumerate();
        let rows = rows.map(|(index, row)| row.with_item_index(index)).collect::<Vec<_>>();
        let style = VirtualListStyle::new(count, ItemExtent::Fixed(20));
        let list = Node::virtual_list("rows", style, rows)
            .with_accessibility(AccessibilityInfo::new(AccessibilityRole::List));
        let list = TreeSnapshot::from_node(&list).unwrap();
        for key in [KeyCode::ArrowDown, KeyCode::PageDown, KeyCode::End] {
            let goes = list.goes_along_rows(NodeId::from_key("r1"), key, KeyModifiers::default());
            assert_eq!(goes, expected, "{key:?}, {named}");
        }
    }
}
