//! A tree deeper than [`Node::MAX_DEPTH`] is refused with an error instead of
//! overflowing the stack (an abort, not a panic), and one at the limit runs
//! every core path on a 1 MiB thread — the default main-thread stack on
//! Windows (L3-F8, L3-F31).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};

use rustnative_core::environment::keys::TEXT_SCALE;
use rustnative_core::{
    Component, ComponentContext, ComponentTree, Event, LayoutEngine, Node, RenderError, Size,
    Store, SupervisionPolicy, TreeDiff, TreeError, TreeSnapshot,
};

const ONE_MIB: usize = 1024 * 1024;

/// A tree far too deep. Miri has no stack that ends, and time for no more.
const FAR_TOO_DEEP: usize = if cfg!(miri) { 2 * Node::MAX_DEPTH } else { 10_000 };

/// Columns nested `depth` deep (the root is depth 1), built without
/// recursion.
fn chain(depth: usize) -> Node {
    let mut node = Node::label("leaf", "deepest");
    for level in (1..depth).rev() {
        node = Node::column(format!("level-{level}"), [node]);
    }
    node
}

/// Where on its stack this thread is.
#[inline(never)]
fn stack_position() -> usize {
    let here = 0_u8;
    std::ptr::from_ref(std::hint::black_box(&here)).addr()
}

fn on_one_mib(work: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new().stack_size(ONE_MIB).spawn(work).unwrap().join().unwrap();
}

struct Deep(usize);

impl Component for Deep {
    type Props = usize;
    type Message = ();
    fn new(depth: usize) -> Self {
        Self(depth)
    }
    fn props(&self) -> &usize {
        &self.0
    }
    fn set_props(&mut self, depth: usize) {
        self.0 = depth;
    }
    fn view(&self) -> Node {
        chain(self.0)
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, _: &mut ComponentContext<'_, ()>) -> Node {
        chain(self.0)
    }
}

// L3-F8: the depth that aborted the process at 2 000–4 000 levels.
#[test]
fn a_tree_ten_thousand_deep_is_refused_on_a_one_mib_stack() {
    on_one_mib(|| {
        let tree = chain(FAR_TOO_DEEP);
        assert_eq!(
            TreeSnapshot::from_node(&tree),
            Err(TreeError::TooDeep { limit: Node::MAX_DEPTH })
        );
        drop(tree);

        let mut components = ComponentTree::new(Deep::new(FAR_TOO_DEEP));
        let error = components.render().expect_err("too deep to render");
        assert!(matches!(error, RenderError::TooDeep { limit: Node::MAX_DEPTH, .. }), "{error:?}");
        // What is kept is the tree cut at the limit, still on screen.
        let view = components.view();
        assert_eq!(view.depth(), Node::MAX_DEPTH);
        let snapshot = TreeSnapshot::from_node(&view).expect("the cut tree is valid");
        drop(LayoutEngine::new().layout(&snapshot, Size::new(800, 600)));
    });
}

// L3-F31: the limit is what the documented stack cost allows.
#[test]
fn a_tree_at_the_limit_runs_every_core_path_on_a_one_mib_stack() {
    on_one_mib(|| {
        let mut components = ComponentTree::new(Deep::new(Node::MAX_DEPTH));
        components.render().expect("at the limit renders");
        let view = components.view();
        assert_eq!(view.depth(), Node::MAX_DEPTH);
        let previous = TreeSnapshot::from_node(&view).unwrap();
        let next = TreeSnapshot::from_node(&chain(Node::MAX_DEPTH)).unwrap();
        drop(TreeDiff::between(&previous, &next));
        drop(LayoutEngine::new().layout(&previous, Size::new(800, 600)));
        drop(components);
        drop(view);
    });
}

// ---------------------------------------------------------------------
// Components nested in one another (L3-F31): every pass over them recurses
// once for each, however shallow the tree of nodes they make is.
// ---------------------------------------------------------------------

/// How the components of a chain hold the next one.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    /// It is their output: a chain of any length is one node deep.
    Bare,
    /// It is in a column of theirs.
    Boxed,
    /// It is in an error boundary, a component as well.
    Guarded,
}

thread_local! {
    static MOUNTED: Cell<usize> = const { Cell::new(0) };
    static UNMOUNTED: Cell<usize> = const { Cell::new(0) };
    static DROPPED: Cell<usize> = const { Cell::new(0) };
    /// The farthest a render reached down the stack ([`stack_position`]).
    static LOWEST: Cell<usize> = const { Cell::new(usize::MAX) };
    /// What the last component of a chain shows; at 13 it panics.
    static SHOWN: Store<u32> = Store::new("shown", 0);
}

static HALF: [rustnative_style::ConditionalDeclaration; 1] =
    [rustnative_style::ConditionalDeclaration {
        condition: rustnative_style::Condition::ALWAYS,
        declaration: rustnative_style::Declaration {
            property: rustnative_style::StyleProperty::Opacity,
            value: rustnative_style::StyleValue::Number(rustnative_style::Fixed::from_milli(500)),
        },
    }];

/// A component with so many more of its kind nested in it, or, with no
/// number, one that always composes itself.
struct Nested((Option<usize>, Way));

impl Component for Nested {
    type Props = (Option<usize>, Way);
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
        Node::column("nested", [])
    }
    fn update(&mut self, _: Event) {}
    fn mounted(&mut self) {
        MOUNTED.set(MOUNTED.get() + 1);
    }
    fn unmounted(&mut self) {
        UNMOUNTED.set(UNMOUNTED.get() + 1);
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        LOWEST.set(LOWEST.get().min(stack_position()));
        let (left, way) = self.0;
        if left == Some(0) {
            let shown = context.select(&SHOWN.with(Store::clone), |shown| *shown);
            assert!(shown != 13, "the last one failed on purpose");
            return Node::label("last", format!("shows {shown}"))
                .with_class(rustnative_style::DeclarationSet::from_static(&HALF));
        }
        let next = (left.map(|left| left - 1), way);
        match way {
            Way::Bare => context.child_with_props("next", next, Self::new),
            Way::Boxed => {
                let next = context.child_with_props("next", next, Self::new);
                // The key of its own node is that of its child, too.
                Node::column("next", [next])
            }
            Way::Guarded => {
                context.boundary::<Self>("next", next, SupervisionPolicy::Escalate, |_| {
                    Node::label("failed", "failed")
                })
            }
        }
    }
}

impl Drop for Nested {
    fn drop(&mut self) {
        DROPPED.set(DROPPED.get() + 1);
    }
}

/// Holds a chain of [`Nested`] in a boundary while [`SHOWN`] is not 7, so it
/// is mounted, updated, and taken away below a component that stays.
struct Holder((Option<usize>, Way));

impl Component for Holder {
    type Props = (Option<usize>, Way);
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
        Node::column("holder", [])
    }
    fn update(&mut self, _: Event) {}
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let holds = context.select(&SHOWN.with(Store::clone), |shown| *shown != 7);
        let chain = holds.then(|| {
            context.boundary::<Nested>("chain", self.0, SupervisionPolicy::Isolate, |_| {
                Node::label("failed", "failed")
            })
        });
        Node::column("holder", chain)
    }
}

/// The texts of `tree`'s labels.
fn texts(tree: &ComponentTree) -> Vec<String> {
    let mut texts = Vec::new();
    tree.view().visit(&mut |node, _, _| {
        if let Node::Label(label) = node {
            texts.push(label.text().to_owned());
        }
    });
    texts
}

/// Shows `shown`, and what the screen says then.
fn show(tree: &mut ComponentTree, shown: u32) -> Vec<String> {
    SHOWN.with(|store| store.set(shown));
    let _ = tree.pump_tasks();
    texts(tree)
}

/// Everything that goes down a chain of components, one after the other.
fn every_pass_over(chain: (Option<usize>, Way)) {
    std::panic::set_hook(Box::new(|_| {}));
    let mut tree = ComponentTree::new(Holder::new(chain));
    assert_eq!(texts(&tree), ["shows 0"]);
    // The last one alone, spliced into every output above it.
    assert_eq!(show(&mut tree, 1), ["shows 1"]);
    // Every one of them; then none, but every style is resolved again.
    tree.render().unwrap();
    tree.set_environment(&TEXT_SCALE, 2.0_f32.into());
    // Taken away by the component above them, and made again.
    assert_eq!(show(&mut tree, 7), Vec::<String>::new());
    assert_eq!(UNMOUNTED.get(), MOUNTED.get());
    assert_eq!(DROPPED.get(), MOUNTED.get());
    assert_eq!(show(&mut tree, 2), ["shows 2"]);
    // A panic from the last one's render up to the boundary, which takes
    // them away.
    assert_eq!(show(&mut tree, 13), ["failed"]);
    assert_eq!(UNMOUNTED.get(), MOUNTED.get());
    assert_eq!(show(&mut tree, 7), Vec::<String>::new());
    assert_eq!(show(&mut tree, 3), ["shows 3"]);
    assert_eq!(tree.take_render_errors(), []);
    // And with their window.
    drop(tree);
    assert_eq!(UNMOUNTED.get(), MOUNTED.get());
    assert_eq!(DROPPED.get(), MOUNTED.get());
    // Out to the host, with no boundary to stop it.
    SHOWN.with(|store| store.set(13));
    let made = catch_unwind(AssertUnwindSafe(|| ComponentTree::new(Nested::new(chain))));
    assert!(made.is_err());
}

/// How many of a chain with no end are made in a [`Holder`], each in the one
/// before, until the next is refused: there are as many the next time.
fn as_many_as_fit(way: Way) -> usize {
    let mut tree = ComponentTree::new(Holder::new((None, way)));
    assert!(matches!(&*tree.take_render_errors(), [RenderError::TooDeep { .. }]));
    drop(tree);
    UNMOUNTED.set(0);
    DROPPED.set(0);
    MOUNTED.replace(0)
}

/// Runs every pass over the longest chain that a 1 MiB stack takes in a
/// debug build, which has to be of `least` components.
fn the_longest_chain_runs_every_pass(way: Way, least: usize) {
    on_one_mib(move || {
        // Under Miri no stack ends, and a component costs much: a few then.
        let fit = if cfg!(miri) { 6 } else { as_many_as_fit(way) };
        assert!(cfg!(miri) || fit >= least, "{fit} components, one in the other, use up the stack");
        every_pass_over((Some(fit - 1), way));
    });
}

#[test]
fn nested_components_run_every_pass_on_a_one_mib_stack() {
    the_longest_chain_runs_every_pass(Way::Bare, 80);
}

#[test]
fn nested_boundaries_run_every_pass_on_a_one_mib_stack() {
    the_longest_chain_runs_every_pass(Way::Guarded, 40);
}

#[test]
fn components_nested_in_columns_run_every_pass_on_a_one_mib_stack() {
    the_longest_chain_runs_every_pass(Way::Boxed, 80);
}

/// Composes a chain with no end that this stack takes, which is refused once
/// and cut there. How many of it there are.
fn a_chain_is_cut(chain: (Option<usize>, Way)) -> usize {
    let mut tree = ComponentTree::new(Nested::new(chain));
    let errors = tree.take_render_errors();
    let [RenderError::TooDeep { limit, .. }, output @ ..] = &*errors else { panic!("{errors:?}") };
    // In a release build as many components fit as levels of nodes, and what
    // they render with a column around each is cut as too deep a tree is.
    let cut = |error: &RenderError| matches!(error, RenderError::TooDeep { limit, .. } if *limit == Node::MAX_DEPTH);
    assert!(output.len() <= 1 && output.iter().all(cut), "{errors:?}");
    // Every second component of a guarded chain is a boundary.
    let boundaries = if chain.1 == Way::Guarded { limit / 2 } else { 0 };
    let made = MOUNTED.get();
    assert_eq!(made + boundaries, *limit, "components");
    let view = tree.view();
    assert!(view.depth() <= Node::MAX_DEPTH, "{} levels", view.depth());
    TreeSnapshot::from_node(&view).expect("the cut tree is valid");
    assert!(matches!(tree.render(), Err(RenderError::TooDeep { .. })), "still reported");
    assert_eq!(MOUNTED.get(), made, "none of them was made again");
    drop(tree);
    assert_eq!((UNMOUNTED.replace(0), DROPPED.replace(0)), (made, made));
    MOUNTED.replace(0)
}

/// Where there is more stack than on the smallest main thread, as much of it
/// is used: what is cut on one system is cut on every other.
#[test]
#[cfg_attr(miri, ignore = "its addresses do not say how much of a stack is used")]
fn a_component_that_nests_itself_takes_as_much_stack_wherever_it_is() {
    let roomy = std::thread::Builder::new().stack_size(16 * ONE_MIB);
    let run = || {
        for way in [Way::Bare, Way::Boxed, Way::Guarded] {
            let start = stack_position();
            LOWEST.set(usize::MAX);
            a_chain_is_cut((None, way));
            let used = start - LOWEST.get();
            assert!(used < ONE_MIB / 8 * 7, "{used} bytes of the stack");
        }
    };
    roomy.spawn(run).unwrap().join().unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "no stack ends there, and the 128 levels it is cut at take minutes")]
fn a_component_that_nests_itself_is_cut_before_the_stack_ends() {
    for way in [Way::Bare, Way::Boxed, Way::Guarded] {
        on_one_mib(move || {
            assert!(a_chain_is_cut((None, way)) <= Node::MAX_DEPTH);
        });
    }
}

#[test]
#[cfg_attr(miri, ignore = "no stack ends there, and the 128 levels it is cut at take minutes")]
fn a_long_chain_of_components_is_cut_before_the_stack_ends() {
    for way in [Way::Bare, Way::Boxed, Way::Guarded] {
        on_one_mib(move || {
            assert!(a_chain_is_cut((Some(FAR_TOO_DEEP), way)) <= Node::MAX_DEPTH);
        });
    }
}
