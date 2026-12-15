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

Both release figures are the floor of the measurement (about the smallest
thread stack), now that walking, copying, and dropping a tree do not recurse:
they no longer show a per-level cost. What sets the limit is a debug build,
measured by bisection at 256 levels: a render needed 1,039 KiB and a layout
655 KiB, so at 128 levels a render takes about half of 1 MiB and a layout about
a third.

## Worst-case time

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
