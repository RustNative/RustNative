//! A tree deeper than [`Node::MAX_DEPTH`] is refused with an error instead of
//! overflowing the stack (an abort, not a panic), and one at the limit runs
//! every core path on a 1 MiB thread — the default main-thread stack on
//! Windows (L3-F8, L3-F31).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use rustnative_core::{
    Component, ComponentContext, ComponentTree, Event, LayoutEngine, Node, RenderError, Size,
    TreeDiff, TreeError, TreeSnapshot,
};

const ONE_MIB: usize = 1024 * 1024;

/// Columns nested `depth` deep (the root is depth 1), built without
/// recursion.
fn chain(depth: usize) -> Node {
    let mut node = Node::label("leaf", "deepest");
    for level in (1..depth).rev() {
        node = Node::column(format!("level-{level}"), [node]);
    }
    node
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
        let tree = chain(10_000);
        assert_eq!(
            TreeSnapshot::from_node(&tree),
            Err(TreeError::TooDeep { limit: Node::MAX_DEPTH })
        );
        drop(tree);

        let mut components = ComponentTree::new(Deep::new(10_000));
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
