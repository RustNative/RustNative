//! What a mounted tree costs in memory beside the nodes it shows
//! (`budgets/core.toml` `runtime_bytes_ratio_*`, L3-F13): the runtime keeps
//! each component's last output, to reuse it and to resolve its styles again.
//!
//! One test in its own binary, so the allocator below counts it alone.

#![allow(clippy::expect_used, reason = "a failed expectation is the test failing")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use rustnative_core::{Component, ComponentContext, ComponentTree, Event, Node, classes};

/// The system allocator, counting the bytes in use.
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is forwarded unchanged to `System`, which upholds
// `GlobalAlloc`'s contract; the only additions are atomic counters. What is
// not overridden goes through these two.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size(), Ordering::Relaxed);
        // SAFETY: the caller's obligations for `alloc` pass through as is.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: `ptr` came from `System` with this `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// A row, and whether its nodes are styled by classes.
#[derive(Clone, PartialEq)]
struct Of {
    index: usize,
    styled: bool,
}

struct Row(Of);

impl Component for Row {
    type Props = Of;
    type Message = ();
    fn new(props: Of) -> Self {
        Self(props)
    }
    fn props(&self) -> &Of {
        &self.0
    }
    fn set_props(&mut self, props: Of) {
        self.0 = props;
    }
    fn update(&mut self, _: Event) {}
    fn view(&self) -> Node {
        let name = Node::label("name", format!("Name of row {}", self.0.index));
        let count = Node::label("count", self.0.index.to_string());
        let open = Node::button("open", "Open");
        if self.0.styled {
            let name = name.with_class(classes!("text-lg"));
            Node::row("row", [name, count, open]).with_class(classes!("p-2"))
        } else {
            Node::row("row", [name, count, open])
        }
    }
}

/// So many rows, each a component of its own.
struct Screen {
    rows: usize,
    styled: bool,
}

impl Component for Screen {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { rows: 0, styled: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn update(&mut self, _: Event) {}
    fn view(&self) -> Node {
        Node::column("list", [])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let styled = self.styled;
        let rows = (0..self.rows).map(|index| {
            context.child_with_props::<Row, _>(format!("row-{index}"), Of { index, styled }, Row)
        });
        let rows = rows.collect::<Vec<_>>();
        Node::column("list", rows)
    }
}

/// The bytes of a mounted screen, and of the nodes it shows alone.
fn bytes(rows: usize, styled: bool) -> (usize, usize) {
    let start = LIVE.load(Ordering::Relaxed);
    let tree = ComponentTree::new(Screen { rows, styled });
    let all = LIVE.load(Ordering::Relaxed) - start;
    let shown = tree.view();
    drop(tree);
    let nodes = LIVE.load(Ordering::Relaxed) - start;
    let mut count = 0;
    shown.visit(&mut |_, _, _| count += 1);
    assert_eq!(count, 1 + 4 * rows, "the list, and a row of three in each component");
    (all, nodes)
}

/// `key`'s `max` in `budgets/core.toml`, in hundredths.
fn budget(key: &str) -> usize {
    let max: f64 = include_str!("../../../budgets/core.toml")
        .lines()
        .find(|line| line.split(' ').next() == Some(key))
        .and_then(|line| line.split("max = ").nth(1)?.split([',', ' ', '}']).next()?.parse().ok())
        .expect("budgets/core.toml has the key with a max");
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a small ratio")]
    let hundredths = (max * 100.0).round() as usize;
    hundredths
}

#[test]
fn a_mounted_tree_costs_at_most_the_budgeted_ratio_of_its_nodes() {
    // What is made once in a process is not the screen's.
    drop(ComponentTree::new(Screen { rows: 1, styled: true }));
    let over: Vec<String> =
        [("runtime_bytes_ratio_plain_1e4", false), ("runtime_bytes_ratio_styled_1e4", true)]
            .into_iter()
            .filter_map(|(key, styled)| {
                let (all, nodes) = bytes(if cfg!(miri) { 50 } else { 10_000 }, styled);
                let ratio = (all * 100).div_ceil(nodes);
                let said =
                    format!("{key}: {all} bytes over {nodes}, {}.{:02}", ratio / 100, ratio % 100);
                eprintln!("{said}");
                (ratio > budget(key)).then_some(said)
            })
            .collect();
    assert!(over.is_empty(), "over budget: {over:?}");
}
