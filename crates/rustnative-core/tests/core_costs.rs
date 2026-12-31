//! The core's cost characteristics (`PLAN.md` Milestone 52), measured
//! rather than estimated: heap per node, the stack the hot paths need, and
//! worst-case times at 1k and 10k nodes.
//!
//! `RUSTNATIVE_WRITE_COSTS=1 cargo test -p rustnative-core --test core_costs
//! --release` rewrites `docs/performance/core-costs.md` from a fresh
//! measurement. Otherwise the test measures again and fails when the
//! committed heap figures no longer hold, or when anything else on the page
//! is not as written here: allocation is deterministic, times are not, so of
//! what is measured only the heap is checked. Whoever writes it anew says in
//! [`page`] on which machine and which tree.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_precision_loss,
    reason = "a failed expectation in an integration test is the test failing; figures are reported, not computed with"
)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rustnative_core::{
    DefaultIntrinsicMeasurer, LayoutCache, LayoutEngine, Node, Size, TreeDiff, TreeSnapshot,
};

/// Counts live and total heap bytes.
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards to the system allocator unchanged, only counting.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size(), Ordering::SeqCst);
        ALLOCATIONS.fetch_add(1, Ordering::SeqCst);
        // SAFETY: the caller's contract, passed through.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::SeqCst);
        // SAFETY: the caller's contract, passed through.
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn flat(count: usize, changed: bool) -> Node {
    Node::column(
        "root",
        (0..count)
            .map(|index| {
                Node::label(
                    format!("item-{index}"),
                    if changed && index + 1 == count { "changed" } else { "item" },
                )
            })
            .collect::<Vec<_>>(),
    )
}

fn chain(depth: usize) -> Node {
    let mut node = Node::label("leaf", "leaf");
    for level in 0..depth {
        node = Node::column(format!("level-{level}"), [node]);
    }
    node
}

/// Bytes held per node by a tree and its snapshot, and allocations per node.
fn heap_per_node(count: usize) -> (f64, f64, f64) {
    let (before, calls) = (LIVE.load(Ordering::SeqCst), ALLOCATIONS.load(Ordering::SeqCst));
    let tree = flat(count, false);
    let after_tree = LIVE.load(Ordering::SeqCst);
    let snapshot = TreeSnapshot::from_node(&tree).unwrap();
    let after_snapshot = LIVE.load(Ordering::SeqCst);
    let allocations = ALLOCATIONS.load(Ordering::SeqCst) - calls;
    let per = |bytes: usize| bytes as f64 / count as f64;
    let result = (
        per(after_tree - before),
        per(after_snapshot - after_tree),
        allocations as f64 / count as f64,
    );
    drop((tree, snapshot));
    result
}

/// The slowest of 20 runs of `work`.
fn worst(mut work: impl FnMut()) -> Duration {
    (0..20)
        .map(|_| {
            let started = Instant::now();
            work();
            started.elapsed()
        })
        .max()
        .unwrap_or_default()
}

/// A tree `depth` levels deep, ten children per container, every key its
/// path: about 10^`depth` nodes, as a screen of sections, rows, and cells.
fn balanced(depth: u32, path: &str) -> Node {
    if depth == 0 {
        return Node::label(path, "cell");
    }
    let children = (0..10).map(|index| balanced(depth - 1, &format!("{path}.{index}")));
    if depth.is_multiple_of(2) { Node::row(path, children) } else { Node::column(path, children) }
}

/// `node` with the leaf down the path of third children given new text of
/// the same length, sharing every other subtree, as a component runtime
/// hands it over after one leaf's component rendered again.
fn with_leaf_changed(node: &Node, path: &str) -> Node {
    let rebuild = |children: &rustnative_core::Children| {
        children
            .iter()
            .enumerate()
            .map(|(index, child)| {
                if index == 3 {
                    with_leaf_changed(child, &format!("{path}.{index}"))
                } else {
                    child.clone()
                }
            })
            .collect::<Vec<_>>()
    };
    match node {
        Node::Column(column) => Node::column(path, rebuild(column.children())),
        Node::Row(row) => Node::row(path, rebuild(row.children())),
        _ => Node::label(path, "CELL"),
    }
}

/// The slowest of 20 incremental updates and relayouts after one leaf
/// changed in a balanced tree `depth` levels deep.
fn incremental(depth: u32) -> Duration {
    let (tree, extents) = (balanced(depth, "n"), std::collections::HashMap::new());
    let changed = with_leaf_changed(&tree, "n");
    let snapshot = TreeSnapshot::from_node(&tree).unwrap();
    let engine = LayoutEngine::new();
    let mut cache = LayoutCache::default();
    let size = Size::new(4000, 3000);
    engine.relayout(&mut cache, &snapshot, size, &DefaultIntrinsicMeasurer, &extents, None);
    (0..20)
        .map(|_| {
            let (mut snapshot, mut cache) = (snapshot.clone(), cache.clone());
            let started = Instant::now();
            let diff = snapshot.update(&changed, None).unwrap();
            engine.relayout(
                &mut cache,
                &snapshot,
                size,
                &DefaultIntrinsicMeasurer,
                &extents,
                Some(&diff),
            );
            started.elapsed()
        })
        .max()
        .unwrap_or_default()
}

fn timings(count: usize) -> [Duration; 3] {
    let (tree, changed) = (flat(count, false), flat(count, true));
    let previous = TreeSnapshot::from_node(&tree).unwrap();
    let next = TreeSnapshot::from_node(&changed).unwrap();
    let engine = LayoutEngine::new();
    [
        worst(|| drop(TreeSnapshot::from_node(&tree).unwrap())),
        worst(|| drop(TreeDiff::between(&previous, &next))),
        worst(|| drop(engine.layout(&previous, Size::new(1200, 40_000)))),
    ]
}

/// The child side of the stack measurement: snapshot, diff, and lay out a
/// chain `RUSTNATIVE_COSTS_DEPTH` deep on a thread with a stack of
/// `RUSTNATIVE_COSTS_STACK` bytes. A stack overflow ends the process.
#[test]
fn stack_child() {
    let (Ok(stack), Ok(depth)) =
        (std::env::var("RUSTNATIVE_COSTS_STACK"), std::env::var("RUSTNATIVE_COSTS_DEPTH"))
    else {
        return;
    };
    let (stack, depth): (usize, usize) = (stack.parse().unwrap(), depth.parse().unwrap());
    // The chain is built on the main thread: only the core's paths run on
    // the measured stack.
    let (previous, next) = (
        TreeSnapshot::from_node(&chain(depth)).unwrap(),
        TreeSnapshot::from_node(&chain(depth)).unwrap(),
    );
    std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            let tree = chain(depth);
            drop(TreeSnapshot::from_node(&tree).unwrap());
            drop(TreeDiff::between(&previous, &next));
            drop(LayoutEngine::new().layout(&previous, Size::new(800, 600)));
            // The chain's own drop is recursive too, and part of the cost.
            drop(tree);
        })
        .unwrap()
        .join()
        .unwrap();
}

/// The smallest stack (to 4 KiB) on which the core's paths handle a chain
/// `depth` deep.
fn stack_needed(depth: usize) -> usize {
    let fits = |stack: usize| {
        std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "stack_child", "--nocapture", "--test-threads=1"])
            .env("RUSTNATIVE_COSTS_STACK", stack.to_string())
            .env("RUSTNATIVE_COSTS_DEPTH", depth.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    };
    let (mut low, mut high) = (4 * 1024, 64 * 1024 * 1024);
    assert!(fits(high), "a chain {depth} deep does not fit 64 MiB");
    while high - low > 4 * 1024 {
        let middle = usize::midpoint(low, high);
        if fits(middle) {
            high = middle;
        } else {
            low = middle;
        }
    }
    high
}

fn millis(duration: Duration) -> String {
    format!("{:.2} ms", duration.as_secs_f64() * 1000.0)
}

/// The page, with these figures in its tables: tree, snapshot and allocations
/// per node; the stack for 100 levels and for the most; and the times, each for
/// the small tree and then for the large one.
fn page(
    (tree, snapshot, allocations): (f64, f64, f64),
    stack: [usize; 2],
    times: [Duration; 8],
) -> String {
    format!(
        "# Core cost characteristics\n\n\
         `PLAN.md` Milestone 52. Measured by `crates/rustnative-core/tests/core_costs.rs`\n\
         (`RUSTNATIVE_WRITE_COSTS=1 cargo test -p rustnative-core --test core_costs --release`),\n\
         not estimated. The heap figures are checked on every run of the test suite.\n\
         Times are the slowest of 20 runs on the machine that wrote this page, in a\n\
         release build: read them as orders of magnitude, not as budgets.\n\
         The budgets are in `budgets/`.\n\n\
         ## Heap\n\n\
         A flat tree of 10,000 labels, and its snapshot:\n\n\
         | Figure | Value |\n|---|---|\n\
         | Tree, per node | {tree:.0} B |\n\
         | Snapshot, per node | {snapshot:.0} B |\n\
         | Allocations, per node | {allocations:.1} |\n\n\
         A snapshot also keeps each container's child list alive, so the tree it was\n\
         built from stays in memory while the snapshot does (it is what lets an update\n\
         skip an unchanged subtree); a runtime that renders through a snapshot keeps\n\
         that tree anyway, but a host that built a tree only to snapshot it no longer\n\
         frees it. The snapshot row does not count it.\n\n\
         ## Stack\n\n\
         The smallest thread stack, tried in steps of 4 KiB, on which a snapshot, a diff,\n\
         a layout, and the tree's drop complete for a chain of nested columns:\n\n\
         | Depth | Stack |\n|---|---|\n\
         | 100 | {} KiB |\n\
         | {} (`Node::MAX_DEPTH`) | {} KiB |\n\n\
         Rendering, layout, and diffing recurse once per level, so a deep\n\
         enough tree would overflow any stack, which aborts the process. The core refuses\n\
         a tree deeper than `Node::MAX_DEPTH`: `TreeSnapshot::from_node` returns\n\
         `TreeError::TooDeep`, and a component's output is cut at that depth with\n\
         `RenderError::TooDeep`. The deepest accepted tree needs the second figure, on top\n\
         of which a backend realizing the tree adds its own frames per level; the limit\n\
         leaves most of the default 1 MiB main-thread stack on Windows for those, and\n\
         `tests/depth.rs` runs every core pass at the limit on a 1 MiB thread in a debug\n\
         build. A real screen is tens of levels deep.\n\n\
         Windows gives a thread its stack in steps of 64 KiB, so 131 KiB there says more\n\
         than 128 and at most 192. On an Apple silicon Mac, in steps of 16 KiB, 64 KiB\n\
         hold 87 levels and 80 hold 112: about 0.6 KiB a level. Walking, copying, and\n\
         dropping a tree do not recurse, so this is what the other passes take.\n\n\
         What sets the limit is a debug build, measured by bisection at 256 levels: a\n\
         render needed 1,039 KiB and a layout 655 KiB, so at 128 levels a render takes\n\
         about half of 1 MiB and a layout about a third.\n\n\
         Components nest too, and a render recurses through each, the application's own\n\
         `render` included. A debug build on an Apple silicon Mac takes about 8 KiB for a\n\
         component that does next to nothing (`Nested` in `tests/depth.rs`) and 15 KiB for\n\
         a boundary with one in it. So as well as `Node::MAX_DEPTH` components in\n\
         one another there is a limit in bytes: a component's child is refused, with the\n\
         same `RenderError::TooDeep`, once its ancestors have taken 768 KiB of the stack.\n\
         That is three quarters of 1 MiB, the smallest stack a tree is rendered on (the\n\
         main thread of a Windows program and of an iPhone's, and a WebAssembly module's);\n\
         the rest is for the backend's frames above the render, for what the last component\n\
         does, and for a panic's unwinding. In that build it lets 100 of those components\n\
         nest, or 53 boundaries with one in each; of a component whose `render` takes less\n\
         of the stack it was 125. Adding, updating, styling, and removing\n\
         such a chain takes no more. In WebAssembly only what the module keeps in its own\n\
         memory counts towards the bytes, not the calls the engine keeps; there the number\n\
         of components is the limit that holds.\n\n\
         A tree that arrives over the wire is limited to `WireNode::MAX_DEPTH`, 60\n\
         levels, because serde_json refuses the 128th nested value and a level takes\n\
         two. What the passes over such a tree take in a debug build, measured on an\n\
         Apple silicon Mac to 16 KiB:\n\n\
         | Pass | 60 levels | A level |\n|---|---|---|\n\
         | Read (serde_json) | 919 KiB | 15.2 KiB |\n\
         | `WireNode::from_node` | 183 KiB | 3.2 KiB |\n\
         | `WireNode::into_node` | 231 KiB | 3.2 KiB |\n\
         | Write | 167 KiB | 2.8 KiB |\n\n\
         Reading comes near a stack of 1 MiB in a debug build, with little left for the\n\
         caller. The 2 MiB that Rust gives a thread it starts are enough.\n\n\
         ## Worst-case time\n\n\
         Measured on 31 December 2026 on a Windows PC with nothing else running, at\n\
         10fa01d31. The heap's figures and the stack for each depth are from the same run.\n\n\
         | Path | 1,000 nodes | 10,000 nodes |\n|---|---|---|\n\
         | Snapshot | {} | {} |\n\
         | Diff (one leaf changed) | {} | {} |\n\
         | Layout | {} | {} |\n\n\
         Those three are the full pipeline a backend that rebuilds each render runs.\n\
         Incrementally (`TreeSnapshot::update` and `LayoutEngine::relayout`, L3-F30),\n\
         one leaf of a balanced tree ten children wide changing to text of the same\n\
         length costs the path to it and the siblings along that path, so the time\n\
         grows far less than the tree:\n\n\
         | Path | 1,111 nodes | 11,111 nodes |\n|---|---|---|\n\
         | Update and relayout (one leaf changed) | {} | {} |\n\n\
         A change that moves its neighbours lays out what it moves (siblings sharing a\n\
         row's space, say), and a flat list of n children re-plans all n on any change\n\
         among them; a long list belongs in a virtual list. The step-count ratio is the\n\
         budget `update_ratio_1e4_1e3` in `budgets/core.toml`.\n",
        stack[0] / 1024,
        Node::MAX_DEPTH,
        stack[1] / 1024,
        millis(times[0]),
        millis(times[1]),
        millis(times[2]),
        millis(times[3]),
        millis(times[4]),
        millis(times[5]),
        millis(times[6]),
        millis(times[7]),
    )
}

#[test]
#[cfg_attr(miri, ignore = "it starts a process")]
fn the_documented_costs_hold() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/performance/core-costs.md");
    let (tree, snapshot, allocations) = heap_per_node(10_000);
    if std::env::var_os("RUSTNATIVE_WRITE_COSTS").is_none() {
        let text =
            std::fs::read_to_string(&path).expect("docs/performance/core-costs.md is committed");
        let committed = |label: &str| -> f64 {
            let line =
                text.lines().find(|line| line.starts_with(&format!("| {label} |"))).expect(label);
            line.split('|').nth(2).unwrap().trim().split(' ').next().unwrap().parse().unwrap()
        };
        // Allocation is deterministic for a given build; a change past a
        // tenth either way is a change the document must record.
        for (label, measured) in [
            ("Tree, per node", tree),
            ("Snapshot, per node", snapshot),
            ("Allocations, per node", allocations),
        ] {
            let documented = committed(label);
            assert!(
                (measured - documented).abs() <= documented / 10.0,
                "{label}: measured {measured:.1}, documented {documented:.1}"
            );
        }
        // A line that two sets of figures leave alone is words, a table's too;
        // of one with figures only the label is compared.
        let written = page((0.0, 0.0, 0.0), [0; 2], [Duration::ZERO; 8]);
        let other = page((1.0, 1.0, 1.0), [1024; 2], [Duration::from_secs(1); 8]);
        let label = |row: &str| row.split('|').nth(1).map(str::to_owned);
        for (at, ((line, words), other)) in
            text.lines().zip(written.lines()).zip(other.lines()).enumerate()
        {
            assert!(
                if words == other { line == words } else { label(line) == label(words) },
                "docs/performance/core-costs.md:{}: the page says\n  {line}\nand `page` in \
                 tests/core_costs.rs says\n  {words}\nChange both, or the next measurement \
                 undoes it",
                at + 1
            );
        }
        assert_eq!(text.lines().count(), written.lines().count(), "the page's lines, and `page`'s");
        return;
    }
    let (small, large) = (timings(1_000), timings(10_000));
    let (updated_small, updated_large) = (incremental(3), incremental(4));
    // `chain(depth)` nests `depth + 1` levels: the second is the deepest
    // tree the core accepts.
    let (stack_100, stack_limit) = (stack_needed(99), stack_needed(Node::MAX_DEPTH - 1));
    let times =
        [small[0], large[0], small[1], large[1], small[2], large[2], updated_small, updated_large];
    let document = page((tree, snapshot, allocations), [stack_100, stack_limit], times);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, document).unwrap();
}
