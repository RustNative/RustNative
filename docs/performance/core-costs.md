# Core cost characteristics

`PLAN.md` Milestone 52. Measured by `crates/rustnative-core/tests/core_costs.rs`
(`RUSTNATIVE_WRITE_COSTS=1 cargo test -p rustnative-core --test core_costs --release`),
not estimated. The heap figures are checked on every run of the test suite.
Times are the slowest of 20 runs on the machine that wrote this page, in a
release build: read them as orders of magnitude, not as budgets.
The budgets are in `budgets/`.

## Heap

A flat tree of 10,000 labels, and its snapshot:

| Figure | Value |
|---|---|
| Tree, per node | 1225 B |
| Snapshot, per node | 2367 B |
| Allocations, per node | 5.0 |

A snapshot also keeps each container's child list alive, so the tree it was
built from stays in memory while the snapshot does (it is what lets an update
skip an unchanged subtree); a runtime that renders through a snapshot keeps
that tree anyway, but a host that built a tree only to snapshot it no longer
frees it. The snapshot row does not count it.

## Stack

The smallest thread stack, to 4 KiB, on which a snapshot, a diff, a layout, and
the tree's drop complete for a chain of nested columns:

| Depth | Stack |
|---|---|
| 100 | 67 KiB |
| 128 (`Node::MAX_DEPTH`) | 131 KiB |

Rendering, layout, and diffing recurse once per level, so a deep
enough tree would overflow any stack, which aborts the process. The core refuses
a tree deeper than `Node::MAX_DEPTH`: `TreeSnapshot::from_node` returns
`TreeError::TooDeep`, and a component's output is cut at that depth with
`RenderError::TooDeep`. The deepest accepted tree needs the second figure, on top
of which a backend realizing the tree adds its own frames per level; the limit
leaves most of the default 1 MiB main-thread stack on Windows for those, and
`tests/depth.rs` runs every core pass at the limit on a 1 MiB thread in a debug
build. A real screen is tens of levels deep.

Walking, copying, and dropping a tree do not recurse, so what remains per level
is the passes that do: at 100 levels that stays under the measurement's floor
(about the smallest thread stack), and at 128 the layout pass, whose frame
grew with the incremental cache's bookkeeping, shows above it — still an
eighth of the default 1 MiB main-thread stack. What sets the limit is a debug build,
measured by bisection at 256 levels: a render needed 1,039 KiB and a layout
655 KiB, so at 128 levels a render takes about half of 1 MiB and a layout about
a third.

Components nest too, and a render recurses through each, the application's own
`render` included. A debug build takes about 7 KiB for a component and 13 KiB for
a boundary with a component in it. So as well as `Node::MAX_DEPTH` components in
one another there is a limit in bytes: a component's child is refused, with the
same `RenderError::TooDeep`, once its ancestors have taken 768 KiB of the stack.
That is three quarters of 1 MiB, the smallest stack a tree is rendered on (the
main thread of a Windows program and of an iPhone's, and a WebAssembly module's);
the rest is for the backend's frames above the render, for what the last component
does, and for a panic's unwinding. In a debug build it lets 102 small components
nest, or 56 boundaries with one in each. Adding, updating, styling, and removing
such a chain takes no more. In WebAssembly only what the module keeps in its own
memory counts towards the bytes, not the calls the engine keeps; there the number
of components is the limit that holds.

A tree that arrives over the wire is limited to `WireNode::MAX_DEPTH`, 60
levels, because serde_json refuses the 128th nested value and a level takes
two. What the passes over such a tree take in a debug build, measured on an
Apple silicon Mac to 16 KiB:

| Pass | 60 levels | A level |
|---|---|---|
| Read (serde_json) | 919 KiB | 15.2 KiB |
| `WireNode::from_node` | 183 KiB | 3.2 KiB |
| `WireNode::into_node` | 231 KiB | 3.2 KiB |
| Write | 167 KiB | 2.8 KiB |

Reading comes near a stack of 1 MiB in a debug build, with little left for the
caller. The 2 MiB that Rust gives a thread it starts are enough.

## Worst-case time

Measured while other builds loaded the machine, so these times are upper
bounds: load accounts for most of the 1.6 times the earlier quiet figures that
the diff and layout rows show, and the full layout pass also gained per-node
bookkeeping for the incremental cache. A quiet re-measure is owed (`OWED.md`).

| Path | 1,000 nodes | 10,000 nodes |
|---|---|---|
| Snapshot | 6.77 ms | 79.59 ms |
| Diff (one leaf changed) | 1.02 ms | 16.36 ms |
| Layout | 1.56 ms | 19.56 ms |

Those three are the full pipeline a backend that rebuilds each render runs.
Incrementally (`TreeSnapshot::update` and `LayoutEngine::relayout`, L3-F30),
one leaf of a balanced tree ten children wide changing to text of the same
length costs the path to it and the siblings along that path, so the time
barely grows with the tree:

| Path | 1,111 nodes | 11,111 nodes |
|---|---|---|
| Update and relayout (one leaf changed) | 0.39 ms | 0.51 ms |

A change that moves its neighbours lays out what it moves (siblings sharing a
row's space, say), and a flat list of n children re-plans all n on any change
among them; a long list belongs in a virtual list. The step-count ratio is the
budget `update_ratio_1e4_1e3` in `budgets/core.toml`.
