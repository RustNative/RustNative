//! The keys a node carries beside its own (its virtual elements', its shared
//! id, a node outside the tree that it is labelled by) live as long as the
//! node, however many keys come and go beside it, and no longer.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use rustnative_core::wire::{WireKeys, WireNode, key_of};
use rustnative_core::{
    AccessibilityInfo, AccessibilityRole, AccessibleAction, AccessibleActionKind, Component,
    ComponentContext, ComponentTree, Event, Node, NodeId, Rect, RelationTarget, VirtualElement,
};

/// What the page shows beside the list.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shows {
    Nothing,
    /// A chart with the element `q1`, and `peak` in it.
    Chart,
    /// Two of them.
    Charts,
    /// A chart without any, on which the page sets them.
    SetByThePage,
    /// A label with the shared id `q1`.
    Shared,
    /// The same, read off a wire.
    Arrived,
    /// A label that is labelled by a node of another tree, as it reads it.
    Labelled,
}

fn elements() -> AccessibilityInfo {
    let element = |key, info| VirtualElement::new(key, info, Rect::new(0, 0, 9, 9));
    let button = AccessibilityInfo::new(AccessibilityRole::Button);
    let peak = element("peak", button.clone());
    let q1 = element("q1", button.action(AccessibleActionKind::Invoke).element(peak));
    AccessibilityInfo::new(AccessibilityRole::Canvas).element(q1)
}

struct Chart {
    shows: Shows,
    pressed: u32,
}

impl Component for Chart {
    type Props = Shows;
    type Message = ();
    fn new(shows: Shows) -> Self {
        Self { shows, pressed: 0 }
    }
    fn props(&self) -> &Shows {
        &self.shows
    }
    fn set_props(&mut self, shows: Shows) {
        self.shows = shows;
    }
    fn view(&self) -> Node {
        let chart = Node::label("chart", format!("pressed {}", self.pressed));
        match self.shows {
            Shows::Nothing | Shows::SetByThePage => chart,
            Shows::Chart | Shows::Charts => chart.with_accessibility(elements()),
            Shows::Shared => chart.with_shared_id("q1"),
            Shows::Arrived => WireNode::from_node(&chart.with_shared_id("q1")).into_node(),
            Shows::Labelled => {
                let title = serde_json::from_str::<RelationTarget>("\"#^q1\"").unwrap();
                let info = AccessibilityInfo::new(AccessibilityRole::Canvas);
                chart.with_accessibility(info.labelled_by(title))
            }
        }
    }
    fn update(&mut self, event: Event) {
        if let Event::AccessibilityAction { element: Some(element), .. } = event
            && element == NodeId::from_key("q1")
        {
            self.pressed += 1;
        }
    }
}

/// Rows whose keys are new at each click. `drawn`, they are elements of one
/// node and no nodes.
struct List {
    drawn: bool,
    click: usize,
}

/// As many keys as [`List`] makes at a click, and clicks enough for a sweep.
const ROWS: usize = if cfg!(miri) { 50 } else { 300 };
const CLICKS: usize = if cfg!(miri) { 6 } else { 40 };

impl Component for List {
    type Props = bool;
    type Message = ();
    fn new(drawn: bool) -> Self {
        Self { drawn, click: 0 }
    }
    fn props(&self) -> &bool {
        &self.drawn
    }
    fn set_props(&mut self, drawn: bool) {
        self.drawn = drawn;
    }
    fn view(&self) -> Node {
        let next = Node::button("next", "Next");
        let keys = (0..ROWS).map(|row| format!("row-{}-{row}", self.click));
        if self.drawn {
            let row = |key| {
                let info = AccessibilityInfo::new(AccessibilityRole::Button);
                VirtualElement::new(key, info, Rect::new(0, 0, 9, 9))
            };
            let canvas = AccessibilityInfo::new(AccessibilityRole::Canvas);
            let drawn = keys.map(row).fold(canvas, AccessibilityInfo::element);
            return Node::column("list", [next.with_accessibility(drawn)]);
        }
        let rows = keys.map(|key| Node::label(key, "row"));
        Node::column("list", std::iter::once(next).chain(rows).collect::<Vec<_>>())
    }
    fn update(&mut self, _event: Event) {
        self.click += 1;
    }
}

/// Shows `then` instead of `shows` once its own button is clicked.
struct Page {
    shows: Shows,
    then: Shows,
    drawn: bool,
}

impl Component for Page {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        unreachable!("made with what it shows")
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _event: Event) {
        self.shows = self.then;
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let mut shown = vec![Node::button("then", "Then")];
        if self.shows != Shows::Nothing {
            shown.push(context.child_with_props("one", self.shows, Chart::new));
        }
        if self.shows == Shows::Charts {
            shown.push(context.child_with_props("two", self.shows, Chart::new));
        }
        if self.shows == Shows::SetByThePage {
            let chart = shown.pop().map(|chart| chart.with_accessibility(elements()));
            shown.extend(chart);
        }
        shown.push(context.child_with_props("list", self.drawn, List::new));
        Node::column("page", shown)
    }
}

/// The node `key` of whichever component.
fn node(view: &Node, key: &str) -> NodeId {
    let mut found = None;
    view.visit(&mut |node, _, _| {
        if node.id().local_key().as_deref() == Some(key) {
            found = Some(node.id());
        }
    });
    found.unwrap()
}

fn click(tree: &mut ComponentTree, key: &str) {
    let target = node(&tree.view(), key);
    assert!(tree.dispatch(Event::Click { target }));
}

/// The ids that what the page shows carries, and what each is called.
fn carried(tree: &ComponentTree) -> Vec<(NodeId, String)> {
    fn within(info: &AccessibilityInfo, ids: &mut Vec<NodeId>) {
        ids.extend(info.labelled_by_node());
        for element in info.elements() {
            ids.push(element.id());
            within(element.info(), ids);
        }
    }
    let mut ids = Vec::new();
    tree.view().visit(&mut |node, _, _| {
        ids.extend(node.shared_id());
        within(node.accessibility(), &mut ids);
    });
    ids.into_iter().map(|id| (id, key_of(id))).collect()
}

/// A chart beside a long list: at the 13th click its element had lost its key.
#[test]
fn what_a_node_carries_keeps_its_key_while_other_keys_come_and_go() {
    let all = [
        (Shows::Chart, 2),
        (Shows::Arrived, 1),
        (Shows::Labelled, 1),
        (Shows::Charts, 4),
        (Shows::SetByThePage, 2),
        (Shows::Shared, 1),
    ];
    // Under Miri one for each way to carry a key.
    for (shows, count) in all.into_iter().take(if cfg!(miri) { 3 } else { 6 }) {
        let mut tree = ComponentTree::new(Page { shows, then: shows, drawn: false });
        let before = carried(&tree);
        assert_eq!(before.len(), count, "{shows:?}");
        for n in 1..=CLICKS {
            click(&mut tree, "next");
            assert_eq!(carried(&tree), before, "{shows:?}, after click {n}");
        }
        assert!(NodeId::lookup_key("row-1-0").is_none(), "no sweep: the test shows nothing");
    }
}

/// And so the element is still the one a person presses and the component
/// means.
#[test]
fn an_element_is_found_and_pressed_after_many_keys_came_and_went() {
    let shows = Shows::Chart;
    let mut tree = ComponentTree::new(Page { shows, then: shows, drawn: false });
    for _ in 0..CLICKS {
        click(&mut tree, "next");
    }
    let view = tree.view();
    let target = node(&view, "chart");
    let element = WireKeys::of(&view).element(target, "q1");
    assert!(element.is_some(), "the peer that was sent it names it");
    let action = AccessibleAction::Invoke;
    assert!(tree.dispatch(Event::AccessibilityAction { target, element, action }));
    let mut text = None;
    tree.view().visit(&mut |node, _, _| {
        if let Node::Label(label) = node
            && label.id() == target
        {
            text = Some(label.text().to_owned());
        }
    });
    assert_eq!(text.as_deref(), Some("pressed 1"));
}

/// Of two nodes that carry one key each holds it: it goes with the last.
#[test]
fn a_carried_key_goes_with_the_last_node_that_carries_it() {
    for (then, stays) in [(Shows::Chart, true), (Shows::Nothing, false)] {
        let mut tree = ComponentTree::new(Page { shows: Shows::Charts, then, drawn: false });
        click(&mut tree, "then");
        for _ in 0..CLICKS {
            click(&mut tree, "next");
        }
        for key in ["q1", "peak"] {
            assert_eq!(NodeId::lookup_key(key).is_some(), stays, "{key}, {then:?}");
        }
    }
}

/// A component that renders again with other elements lets the last ones go,
/// and so does a tree.
#[test]
fn carried_keys_do_not_pile_up() {
    let shows = Shows::Nothing;
    // The table is swept from 4,096 keys on. Under Miri from 256 on, and the
    // few rows there are 354 keys at most, if they do pile up.
    let most = if cfg!(miri) { 256 + ROWS } else { 4_096 + 2 * ROWS };
    for _ in 0..3 {
        let mut tree = ComponentTree::new(Page { shows, then: shows, drawn: true });
        for _ in 0..CLICKS {
            click(&mut tree, "next");
            let keys = NodeId::interned_keys();
            assert!(keys < most, "{keys} keys");
        }
        assert!(NodeId::lookup_key(&format!("row-{CLICKS}-0")).is_some(), "the last are shown");
    }
}

/// How a window's render goes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Pass {
    Ends,
    /// What is in the window has rendered, then the window panics.
    Fails,
    /// The same, and what was shown before is not asked for any more.
    LeavesOutAndFails,
}

/// Shows a [`Middle`], with `plan` for which frame each click asks for, and how
/// its render goes.
struct Window {
    clicks: usize,
    plan: fn(usize) -> (usize, Pass),
}

/// Shows what carries the keys of `.0`, and something new at each frame, both
/// unless `.1` is to leave them out.
struct Middle((usize, Pass));

/// Carries [`DRAWN`] elements, whose keys are new at each frame.
struct Drawn((usize, &'static str));

const DRAWN: usize = if cfg!(miri) { 30 } else { 50 };

impl Component for Window {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        unreachable!("made with its plan")
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _event: Event) {
        self.clicks += 1;
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (frame, pass) = (self.plan)(self.clicks);
        let middle = context.child_with_props("middle", (frame, pass), Middle);
        assert!(pass == Pass::Ends, "the window's render failed");
        Node::column("window", [Node::button("next", "Next"), middle])
    }
}

impl Component for Middle {
    type Props = (usize, Pass);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self(props)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, props: Self::Props) {
        self.0 = props;
    }
    fn view(&self) -> Node {
        unreachable!("rendered through `render`")
    }
    fn update(&mut self, _event: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let (frame, pass) = self.0;
        if pass == Pass::LeavesOutAndFails {
            return Node::column("middle", []);
        }
        let stays = context.child_with_props("stays", (frame, "stays"), Drawn);
        let comes = context.child_with_props(format!("{frame}"), (frame, "comes"), Drawn);
        Node::column("middle", [stays, comes])
    }
}

impl Component for Drawn {
    type Props = (usize, &'static str);
    type Message = ();
    fn new(props: Self::Props) -> Self {
        Self(props)
    }
    fn props(&self) -> &Self::Props {
        &self.0
    }
    fn set_props(&mut self, props: Self::Props) {
        self.0 = props;
    }
    fn view(&self) -> Node {
        let (frame, name) = self.0;
        let element = |n| {
            let info = AccessibilityInfo::new(AccessibilityRole::Button);
            VirtualElement::new(format!("{name}-{frame}-{n}"), info, Rect::new(0, 0, 9, 9))
        };
        let canvas = AccessibilityInfo::new(AccessibilityRole::Canvas);
        let info = (0..DRAWN).map(element).fold(canvas, AccessibilityInfo::element);
        Node::label("drawn", "").with_accessibility(info)
    }
    fn update(&mut self, _event: Event) {}
}

/// Another tree on this thread comes, is clicked and goes. Its commits sweep.
fn another_tree(clicks: usize) {
    let shows = Shows::Nothing;
    let mut tree = ComponentTree::new(Page { shows, then: shows, drawn: false });
    for _ in 0..clicks {
        click(&mut tree, "next");
    }
}

fn fails(tree: &mut ComponentTree) {
    let click = std::panic::AssertUnwindSafe(|| click(tree, "next"));
    std::panic::catch_unwind(click).expect_err("the render fails");
}

/// A render that fails shows nothing of its own: the last good view stays, and
/// what it carries with it, whatever of it had rendered again. And what had
/// rendered is taken as it is by the next one.
#[test]
fn a_render_that_fails_lets_go_of_no_key_that_is_shown() {
    lets_go_of_no_key_that_is_shown(|clicks| match clicks {
        1..4 => (clicks, Pass::Fails),
        _ => (clicks.min(3), Pass::Ends),
    });
}

/// The same where what carries the keys had gone.
#[test]
fn a_render_that_leaves_out_and_fails_lets_go_of_no_key_that_is_shown() {
    lets_go_of_no_key_that_is_shown(|clicks| match clicks {
        1..4 => (clicks, Pass::LeavesOutAndFails),
        _ => (clicks.min(3), Pass::Ends),
    });
}

/// `plan` fails at the first three clicks.
fn lets_go_of_no_key_that_is_shown(plan: fn(usize) -> (usize, Pass)) {
    let mut tree = ComponentTree::new(Window { clicks: 0, plan });
    let before = carried(&tree);
    assert_eq!(before.len(), 2 * DRAWN);
    for n in 1..4 {
        fails(&mut tree);
        // Under Miri one sweep for the three: what one of them had let go of
        // is gone at the last as well.
        if !cfg!(miri) || n == 3 {
            another_tree(CLICKS);
        }
        assert_eq!(carried(&tree), before, "{n} failed");
    }
    // The next good one shows the frame of the last that failed.
    click(&mut tree, "next");
    another_tree(if cfg!(miri) { 2 * CLICKS } else { CLICKS });
    for key in ["stays-0-0", "comes-0-0", "stays-1-0", "comes-1-0"] {
        assert!(NodeId::lookup_key(key).is_none(), "{key}");
    }
    let after = carried(&tree);
    assert_eq!(after.len(), 2 * DRAWN);
    assert!(after.iter().all(|(_, key)| key.contains("-3-")), "{after:?}");
}

/// A window that fails at each render keeps what it shows, and nothing of all
/// that it tried to.
#[test]
fn renders_that_fail_one_after_the_other_pile_up_no_keys() {
    let plan = |clicks| (clicks, if clicks == 0 { Pass::Ends } else { Pass::Fails });
    let mut tree = ComponentTree::new(Window { clicks: 0, plan });
    let before = carried(&tree);
    let mut most = |passes: usize| {
        let after = |_| {
            fails(&mut tree);
            another_tree(0);
            NodeId::interned_keys()
        };
        (0..passes).map(after).max()
    };
    let renders = if cfg!(miri) { 5 } else { 1_000 };
    let (first, later) = (most(renders), most(2 * renders));
    assert!(later <= first, "{later:?} keys, and {first:?} in the first {renders} renders");
    assert_eq!(carried(&tree), before);
}
