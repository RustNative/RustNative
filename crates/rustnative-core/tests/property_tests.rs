//! Property-based tests (standards audit P2.34).
//!
//! Unlike the example-based unit/integration tests elsewhere in this crate
//! (which pin down specific, hand-picked scenarios — including
//! deliberately extreme ones, e.g. `layout::engine`'s
//! `extreme_constraints_do_not_panic_or_produce_negative_geometry`), these
//! tests generate hundreds of *randomized* inputs per run and check that a
//! small set of invariants holds for all of them. That is a meaningfully
//! different kind of coverage: it catches interaction bugs between inputs
//! no one thought to hand-write a test for, at the cost of being slower and
//! less specific about *which* input failed (`proptest` prints a minimized
//! failing case when one is found, which mitigates this).

use std::collections::HashSet;

use proptest::prelude::*;

use rustnative_core::{
    Alignment, ColumnStyle, Constraints, ContentSize, DefaultIntrinsicMeasurer, LayoutEngine,
    LayoutStyle, Node, NodeId, Overflow, RowStyle, Size, SizeMode, TreeDiff, TreeOp, TreeSnapshot,
};

// ---------------------------------------------------------------------
// Identity: distinct keys never collide (crate::identity, P0.1).
// ---------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// For any set of distinct key strings, [`NodeId::from_key`] must never
    /// map two of them to the same id. This is the property the interning
    /// design in `crate::identity` exists to make *structurally*
    /// impossible (see that module's docs) rather than merely unlikely;
    /// this test exercises it against proptest-generated input rather than
    /// only the hand-picked sequential keys in `identity`'s own unit test.
    #[test]
    fn distinct_keys_never_collide(keys in proptest::collection::hash_set("[a-zA-Z0-9_-]{1,16}", 1..64)) {
        let mut seen = HashSet::new();
        for key in &keys {
            let id = NodeId::from_key(key);
            prop_assert!(seen.insert(id), "key {key:?} collided with a previously interned key");
        }
    }
}

// ---------------------------------------------------------------------
// Reconciliation: a diff's operations, replayed against a plain model,
// always reconstruct exactly the target snapshot's node set
// (crate::reconcile, P1.11/P1.12).
// ---------------------------------------------------------------------

/// A small, bounded vocabulary of keys so generated trees produce a
/// meaningful number of structural overlaps (shared keys, reordering, ...)
/// between "previous" and "next" instead of almost always being two
/// entirely disjoint trees.
fn small_key() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("a".to_string()),
        Just("b".to_string()),
        Just("c".to_string()),
        Just("d".to_string()),
    ]
}

fn small_text() -> impl Strategy<Value = String> {
    prop_oneof![Just("x".to_string()), Just("y".to_string()), Just("xy".to_string())]
}

fn arbitrary_tree() -> impl Strategy<Value = Node> {
    let leaf = (small_key(), small_text()).prop_map(|(key, text)| Node::label(key, text));
    leaf.prop_recursive(3, 16, 4, |inner| {
        proptest::collection::vec(inner, 0..4).prop_map(|children| Node::column("root", children))
    })
}

fn node_ids(node: &Node) -> HashSet<NodeId> {
    let mut ids = HashSet::new();
    node.visit(&mut |n, _, _| {
        ids.insert(n.id());
    });
    ids
}

/// Replays `diff` against a plain `HashSet<NodeId>` model seeded with
/// `previous`'s node ids, exactly as a minimal backend would track "which
/// native objects currently exist".
fn apply_diff_to_model(model: &mut HashSet<NodeId>, diff: &TreeDiff) {
    for op in diff.operations() {
        match op {
            TreeOp::Insert(node) => {
                model.insert(node.id);
            }
            TreeOp::Remove(node) => {
                model.remove(&node.id);
            }
            TreeOp::Update(_) | TreeOp::Move { .. } => {
                // Neither operation changes *which* ids exist, only their
                // data or position — nothing for a pure existence model to
                // do.
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn diff_operations_reconstruct_exactly_the_next_node_set(
        previous_tree in arbitrary_tree(),
        next_tree in arbitrary_tree(),
    ) {
        // Skip the (rare, since keys are drawn from a 4-symbol vocabulary
        // shared across siblings) inputs where a single tree reuses the
        // same local key twice — that is a distinct, separately-tested
        // condition (`node::tests::duplicate_local_keys_are_detected`), not
        // what this property is about.
        let Ok(previous) = TreeSnapshot::from_node(&previous_tree) else { return Ok(()) };
        let Ok(next) = TreeSnapshot::from_node(&next_tree) else { return Ok(()) };

        let mut model: HashSet<NodeId> = node_ids(&previous_tree);
        let diff = TreeDiff::between(&previous, &next);
        apply_diff_to_model(&mut model, &diff);

        prop_assert_eq!(model, node_ids(&next_tree));
    }

    /// Every `Update`/`Move` operation's node id must already have existed
    /// in the previous snapshot (an `Update`/`Move` for a node the backend
    /// never created would be a use-after-free-shaped bug in any real
    /// backend), and every `Remove`'s node id must not appear in `next`.
    #[test]
    fn diff_operations_target_only_nodes_that_could_legitimately_exist(
        previous_tree in arbitrary_tree(),
        next_tree in arbitrary_tree(),
    ) {
        let Ok(previous) = TreeSnapshot::from_node(&previous_tree) else { return Ok(()) };
        let Ok(next) = TreeSnapshot::from_node(&next_tree) else { return Ok(()) };
        let previous_ids = node_ids(&previous_tree);
        let next_ids = node_ids(&next_tree);

        let diff = TreeDiff::between(&previous, &next);
        for op in diff.operations() {
            match op {
                TreeOp::Update(node) => {
                    prop_assert!(previous_ids.contains(&node.id));
                }
                TreeOp::Move { id, .. } => {
                    prop_assert!(previous_ids.contains(id));
                }
                TreeOp::Remove(node) => {
                    prop_assert!(!next_ids.contains(&node.id));
                }
                TreeOp::Insert(_) => {}
            }
        }
    }
}

// ---------------------------------------------------------------------
// Layout: geometry is always non-negative and finite, across a wide
// randomized parameter space (crate::layout, P1.19).
// ---------------------------------------------------------------------

fn size_mode() -> impl Strategy<Value = SizeMode> {
    prop_oneof![Just(SizeMode::Auto), Just(SizeMode::Fill), (0u32..2000).prop_map(SizeMode::Fixed)]
}

fn layout_style() -> impl Strategy<Value = LayoutStyle> {
    (size_mode(), size_mode(), 0u32..64, 0u32..64).prop_map(|(width, height, min_w, min_h)| {
        LayoutStyle::new()
            .width(width)
            .height(height)
            .constraints(Constraints::new().with_min_width(min_w).with_min_height(min_h))
    })
}

fn leaf_with_layout() -> impl Strategy<Value = Node> {
    (small_key(), small_text(), layout_style())
        .prop_map(|(key, text, layout)| Node::label_with_layout(key, text, layout))
}

fn arbitrary_layout_tree() -> impl Strategy<Value = Node> {
    leaf_with_layout().prop_recursive(3, 20, 5, |inner| {
        (
            proptest::collection::vec(inner, 0..5),
            0u32..32,
            prop_oneof![
                Just(Alignment::Start),
                Just(Alignment::Center),
                Just(Alignment::End),
                Just(Alignment::Stretch),
            ],
            prop_oneof![Just(Overflow::Visible), Just(Overflow::Clip), Just(Overflow::Scroll)],
            any::<bool>(),
        )
            .prop_map(|(children, gap, align, overflow, is_row)| {
                if is_row {
                    Node::row_with_layout(
                        "container",
                        children,
                        LayoutStyle::new(),
                        RowStyle::new().gap(gap).align_items(align).overflow(overflow),
                    )
                } else {
                    Node::column_with_layout(
                        "container",
                        children,
                        LayoutStyle::new(),
                        ColumnStyle::new().gap(gap).align_items(align).overflow(overflow),
                    )
                }
            })
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn layout_geometry_is_always_non_negative(
        tree in arbitrary_layout_tree(),
        width in 0u32..4000,
        height in 0u32..4000,
    ) {
        let Ok(snapshot) = TreeSnapshot::from_node(&tree) else { return Ok(()) };
        let engine = LayoutEngine::new();
        let rects = engine.layout(&snapshot, Size::new(width, height));
        for rect in rects.values() {
            prop_assert!(rect.width >= 0, "negative width: {rect:?}");
            prop_assert!(rect.height >= 0, "negative height: {rect:?}");
        }
    }
}

// ---------------------------------------------------------------------
// Layout: declared constraints are respected, and scroll ranges only exist
// where content actually overflows (P2.34's remaining named properties).
// ---------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// A node's resolved rectangle must honor the minimum and maximum
    /// bounds its `Constraints` declare.
    ///
    /// This is a different claim from `layout_geometry_is_always_non_negative`
    /// above: that one says the engine never produces nonsense, this one
    /// says it produces the *specific* geometry the caller asked for. A
    /// clamp applied in one branch of the engine but not another — the
    /// realistic way this breaks, given how many branches
    /// `column`/`row`/`Fill`/`Fixed`/`Auto` multiply into — passes the first
    /// property and fails this one.
    ///
    /// The maximum is checked against the constraint itself, not against the
    /// available space: a node whose minimum exceeds the viewport is
    /// legitimately allowed to overflow it (that is what a scrollable
    /// container is for), so asserting containment would assert the wrong
    /// thing.
    #[test]
    fn layout_respects_declared_constraints(
        min_width in 0i32..500,
        extra_width in 0i32..500,
        min_height in 0i32..500,
        extra_height in 0i32..500,
        viewport_width in 0u32..2000,
        viewport_height in 0u32..2000,
    ) {
        let max_width = min_width + extra_width;
        let max_height = min_height + extra_height;
        let constraints = Constraints::new()
            .with_min_width(min_width.unsigned_abs())
            .with_max_width(max_width.unsigned_abs())
            .with_min_height(min_height.unsigned_abs())
            .with_max_height(max_height.unsigned_abs());
        let tree = Node::column(
            "root",
            [Node::label_with_layout(
                "item",
                "text",
                LayoutStyle::new()
                    .width(SizeMode::Fill)
                    .height(SizeMode::Fill)
                    .constraints(constraints),
            )],
        );

        let Ok(snapshot) = TreeSnapshot::from_node(&tree) else { return Ok(()) };
        let rects =
            LayoutEngine::new().layout(&snapshot, Size::new(viewport_width, viewport_height));
        let Some(rect) = rects.get(&NodeId::from_key("item")) else { return Ok(()) };

        prop_assert!(
            rect.width >= min_width,
            "width {} is below the declared minimum {}",
            rect.width,
            min_width
        );
        prop_assert!(
            rect.width <= max_width,
            "width {} exceeds the declared maximum {}",
            rect.width,
            max_width
        );
        prop_assert!(
            rect.height >= min_height,
            "height {} is below the declared minimum {}",
            rect.height,
            min_height
        );
        prop_assert!(
            rect.height <= max_height,
            "height {} exceeds the declared maximum {}",
            rect.height,
            max_height
        );
    }

    /// A node only reports a scroll range where it scrolls and its content
    /// genuinely overflows its own rectangle.
    ///
    /// A backend clamps a scroll offset into `0..=range` (see
    /// `rustnative-windows`'s `native::rendering::scrolling`). A range
    /// invented for a node whose content fits would let the viewport scroll
    /// past its own content into blank space, and a range derived from
    /// arithmetic that underflowed would produce an inverted clamp range —
    /// which `i32::clamp` panics on rather than silently mishandling,
    /// turning a layout slip into a crash on an ordinary mouse wheel.
    #[test]
    fn scroll_ranges_exist_only_where_content_overflows(
        tree in arbitrary_layout_tree(),
        width in 0u32..2000,
        height in 0u32..2000,
    ) {
        let Ok(snapshot) = TreeSnapshot::from_node(&tree) else { return Ok(()) };
        let output = LayoutEngine::new().layout_result_with(
            &snapshot,
            Size::new(width, height),
            &DefaultIntrinsicMeasurer,
            &std::collections::HashMap::new(),
        );
        for (id, range) in &output.scroll_ranges {
            let overflow = snapshot.get(*id).and_then(rustnative_core::TreeNode::overflow);
            prop_assert!(
                overflow == Some(Overflow::Scroll) || *range == ContentSize::default(),
                "node {:?} does not scroll and reports a range of {:?}",
                id,
                range
            );
            let content = output.content_sizes.get(id).copied().unwrap_or_default();
            // A scroll range for a node with no rectangle would itself be
            // a bug, but this property is about the range/content
            // relationship; treat a missing rectangle as zero-sized so the
            // assertion below still says something rather than skipping.
            let (rect_width, rect_height) = output
                .rects
                .get(id)
                .map_or((0, 0), |rect| {
                    (u64::from(rect.size().width), u64::from(rect.size().height))
                });
            prop_assert!(
                range.width == 0 || content.width > rect_width,
                "node {:?} reports a horizontal scroll range of {} with content {} in a \
                 {}-wide rectangle",
                id,
                range.width,
                content.width,
                rect_width
            );
            prop_assert!(
                range.height == 0 || content.height > rect_height,
                "node {:?} reports a vertical scroll range of {} with content {} in a \
                 {}-tall rectangle",
                id,
                range.height,
                content.height,
                rect_height
            );
        }
    }
}

// ---------------------------------------------------------------------
// Layout properties with an incremental-vs-full oracle (Task 3.3): the
// sharing pass and placement agree, sizes grow and shrink the way they
// should, mirroring is exact, and cost and depth have stated bounds.
// ---------------------------------------------------------------------

#[allow(clippy::expect_used, reason = "a failed expectation in a test is the test failing")]
mod layout_laws {
    use std::collections::HashMap;

    use proptest::prelude::*;

    use rustnative_core::{
        Alignment, ColumnStyle, Constraints, DefaultIntrinsicMeasurer, ExtentCache, GridPlacement,
        GridStyle, IntrinsicMeasurer, ItemExtent, LayoutDirection, LayoutEngine, LayoutResult,
        LayoutStyle, Margin, Node, NodeId, NodeKind, RowStyle, Size, SizeMode, Track, TreeSnapshot,
        VirtualListStyle,
    };

    /// A tree's shape; keys are assigned when it is built, so every
    /// generated tree is valid.
    #[derive(Debug, Clone)]
    enum Shape {
        Leaf {
            text: usize,
            layout: LayoutStyle,
        },
        Container {
            row: bool,
            gap: u32,
            align: Alignment,
            layout: LayoutStyle,
            children: Vec<Shape>,
        },
    }

    fn mode() -> impl Strategy<Value = SizeMode> {
        prop_oneof![
            Just(SizeMode::Auto),
            Just(SizeMode::Fill),
            (0u32..400).prop_map(SizeMode::Fixed)
        ]
    }

    fn style() -> impl Strategy<Value = LayoutStyle> {
        (mode(), mode(), 0i32..12, 0i32..12).prop_map(|(width, height, horizontal, vertical)| {
            LayoutStyle::new().width(width).height(height).margin(Margin {
                top: vertical,
                end: horizontal,
                bottom: vertical,
                start: horizontal,
            })
        })
    }

    fn shape() -> impl Strategy<Value = Shape> {
        let leaf = (0usize..40, style()).prop_map(|(text, layout)| Shape::Leaf { text, layout });
        leaf.prop_recursive(4, 40, 5, |inner| {
            (
                any::<bool>(),
                0u32..16,
                prop_oneof![
                    Just(Alignment::Start),
                    Just(Alignment::Center),
                    Just(Alignment::End),
                    Just(Alignment::Stretch),
                ],
                style(),
                proptest::collection::vec(inner, 0..5),
            )
                .prop_map(|(row, gap, align, layout, children)| Shape::Container {
                    row,
                    gap,
                    align,
                    layout,
                    children,
                })
        })
    }

    fn build(shape: &Shape, next: &mut usize) -> Node {
        *next += 1;
        let key = format!("n{next}");
        match shape {
            Shape::Leaf { text, layout } => {
                Node::label_with_layout(key, "word ".repeat(*text), *layout)
            }
            Shape::Container { row, gap, align, layout, children } => {
                let children = children.iter().map(|child| build(child, next)).collect::<Vec<_>>();
                if *row {
                    Node::row_with_layout(
                        key,
                        children,
                        *layout,
                        RowStyle::new().gap(*gap).align_items(*align),
                    )
                } else {
                    Node::column_with_layout(
                        key,
                        children,
                        *layout,
                        ColumnStyle::new().gap(*gap).align_items(*align),
                    )
                }
            }
        }
    }

    fn tracks() -> impl Strategy<Value = Vec<Track>> {
        let track = prop_oneof![
            1 => (0u32..90).prop_map(Track::Fixed),
            3 => Just(Track::Auto),
            1 => (1u16..5).prop_map(Track::Fraction),
        ];
        proptest::collection::vec(track, 1..5)
    }

    /// Whether `covered` tracks are as long as what lies across them: with
    /// a `Fraction` only in a grid that has the `whole` size it asked for.
    fn holds(covered: &[Track], whole: bool) -> bool {
        if covered.iter().any(|track| matches!(track, Track::Fraction(_))) {
            return whole;
        }
        covered.contains(&Track::Auto)
    }

    /// The root is always a filling column, as a window's root is.
    fn tree(children: &[Shape]) -> TreeSnapshot {
        let mut next = 0;
        let root = Node::column("root", children.iter().map(|child| build(child, &mut next)));
        TreeSnapshot::from_node(&root).expect("generated keys are unique")
    }

    fn layout(snapshot: &TreeSnapshot, width: u32, height: u32) -> LayoutResult {
        LayoutEngine::new().layout_result_with(
            snapshot,
            Size::new(width, height),
            &DefaultIntrinsicMeasurer,
            &HashMap::new(),
        )
    }

    /// For each column or row: its padding, gap, and whether it lays out
    /// along x.
    fn flow(node: &rustnative_core::TreeNode) -> Option<(Margin, i32, bool)> {
        match node.kind {
            NodeKind::Row => {
                node.row_style.map(|style| (style.padding.into(), SizeMode::px(style.gap), true))
            }
            NodeKind::Column => node
                .column_style
                .map(|style| (style.padding.into(), SizeMode::px(style.gap), false)),
            _ => None,
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// L3-RP7 / Task 0.30: along a container's main axis, every child
        /// starts after the previous one ends (margins and gap included):
        /// what the sharing pass planned is what placement did, so siblings
        /// never overlap.
        #[test]
        fn siblings_never_overlap_along_the_main_axis(
            children in proptest::collection::vec(shape(), 1..5),
            width in 0u32..2000,
            height in 0u32..2000,
        ) {
            let snapshot = tree(&children);
            let output = layout(&snapshot, width, height);
            for node in snapshot.nodes() {
                let Some((padding, gap, along_x)) = flow(node) else { continue };
                let mut end = if along_x { padding.start } else { padding.top };
                for child in snapshot.children_of(node.id).filter(|child| !child.hidden) {
                    let rect = output.rects[&child.id];
                    let margin = child.layout.margin;
                    let (start, size, before, after) = if along_x {
                        (rect.x, rect.width, margin.start, margin.end)
                    } else {
                        (rect.y, rect.height, margin.top, margin.bottom)
                    };
                    prop_assert!(start >= end + before, "{:?} overlaps its previous sibling", child.id);
                    end = start + size + after + gap;
                }
            }
        }

        /// L3-RP7: in a window large enough for everything, the child that
        /// fills a row's or a column's main axis ends exactly at its edge —
        /// fixed siblings take their space out of the share rather than
        /// pushing the filling child past the edge.
        #[test]
        fn a_filling_child_takes_exactly_what_is_left(
            row in any::<bool>(),
            fixed in proptest::collection::vec(0u32..300, 0..4),
            gap in 0u32..16,
            margin in 0i32..12,
        ) {
            let along = |size| {
                let style = LayoutStyle::new();
                if row { style.width(size) } else { style.height(size) }
            };
            let mut children = fixed
                .iter()
                .map(|size| Shape::Leaf { text: 1, layout: along(SizeMode::Fixed(*size)) })
                .collect::<Vec<_>>();
            children.push(Shape::Leaf {
                text: 1,
                layout: along(SizeMode::Fill).margin(Margin::all(margin)),
            });
            let snapshot = tree(&[Shape::Container {
                row,
                gap,
                align: Alignment::Start,
                layout: LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fill),
                children,
            }]);
            let output = layout(&snapshot, 5000, 5000);
            let container = snapshot.children_of(NodeId::from_key("root")).next().expect("one");
            let filling = snapshot.children_of(container.id).last().expect("pushed");
            let (outer, rect) = (output.rects[&container.id], output.rects[&filling.id]);
            let (padding, _, _) = flow(container).expect("a row or a column");
            let root = Margin::from(ColumnStyle::new().padding);
            if row {
                prop_assert_eq!(outer.width, 5000 - root.start - root.end);
                prop_assert_eq!(rect.x + rect.width + margin + padding.end, outer.width);
            } else {
                prop_assert_eq!(outer.height, 5000 - root.top - root.bottom);
                prop_assert_eq!(rect.y + rect.height + margin + padding.bottom, outer.height);
            }
        }

        /// L3-RP7, in a grid: a child as long as it says, across however
        /// many tracks, is not cut by them if one of them follows its
        /// content. A `Fraction` does while the grid has the size it asked
        /// for, an `Auto` track in any window.
        #[test]
        fn a_grid_holds_what_lies_across_its_tracks(
            columns in tracks(),
            rows in tracks(),
            gap in 0u32..9,
            children in proptest::collection::vec(
                ((0usize..6, 0usize..6), (1usize..6, 1usize..6), (0u32..300, 0u32..300), 0i32..9),
                1..7,
            ),
            window in 1u32..900,
        ) {
            let items = children.iter().enumerate().map(|(index, (at, span, size, margin))| {
                Node::label_with_layout(
                    format!("item-{index}"),
                    "x",
                    LayoutStyle::new()
                        .width(SizeMode::Fixed(size.0))
                        .height(SizeMode::Fixed(size.1))
                        .margin(Margin::all(*margin))
                        .grid(GridPlacement::at(at.0, at.1).span(span.0, span.1)),
                )
            });
            let grid = Node::grid(
                "grid",
                GridStyle::new(columns.clone()).rows(rows.clone()).gap(gap),
                LayoutStyle::new().width(SizeMode::Auto),
                items,
            );
            let row = RowStyle::new().align_items(Alignment::Start);
            let root = Node::column("root", [Node::row_with_layout("row", [grid], LayoutStyle::new(), row)]);
            let snapshot = TreeSnapshot::from_node(&root).expect("unique keys");
            for (window, whole) in [(200_000, true), (window, false)] {
                let output = layout(&snapshot, window, window);
                for (index, ((row, column), span, size, _)) in children.iter().enumerate() {
                    let rect = output.rects[&NodeId::from_key(&format!("item-{index}"))];
                    // As `place` moves it into the grid.
                    let column = (*column).min(columns.len() - 1);
                    let across = &columns[column..(column + span.1).min(columns.len())];
                    let down = (*row..row + span.0)
                        .map(|row| rows.get(row).copied().unwrap_or(Track::Auto))
                        .collect::<Vec<_>>();
                    if holds(across, whole) {
                        prop_assert_eq!(rect.width, i32::try_from(size.0).expect("small"));
                    }
                    if holds(&down, whole) {
                        prop_assert_eq!(rect.height, i32::try_from(size.1).expect("small"));
                    }
                }
            }
        }

        /// Monotonicity: a wider window never makes wrapped text taller.
        #[test]
        fn wider_is_never_taller(words in 0usize..200, narrow in 1u32..1500, extra in 0u32..1500) {
            let snapshot = tree(&[Shape::Leaf { text: words, layout: LayoutStyle::new() }]);
            let leaf = snapshot.children_of(NodeId::from_key("root")).next().expect("one").id;
            let height = |width| layout(&snapshot, width, 400).rects[&leaf].height;
            prop_assert!(height(narrow + extra) <= height(narrow));
        }

        /// Idempotence: layout keeps no state across passes (its memo
        /// lives for one pass), so laying out the same tree twice, or after
        /// laying out another tree, gives the same result.
        #[test]
        fn laying_out_twice_changes_nothing(
            children in proptest::collection::vec(shape(), 1..5),
            other in proptest::collection::vec(shape(), 1..5),
            width in 0u32..2000,
            height in 0u32..2000,
        ) {
            let snapshot = tree(&children);
            let first = layout(&snapshot, width, height);
            let _ = layout(&tree(&other), width, height);
            prop_assert_eq!(first, layout(&snapshot, width, height));
        }

        /// Incremental = full (Task 3.3): the state layout does carry across
        /// passes is a virtual list's extents, learned one realized window
        /// at a time. Laying a list out the way a backend does — lay out,
        /// record what was measured, lay out again — through an edit that
        /// resizes one item, ends in exactly the layout a cache built fresh
        /// from the final sizes gives.
        #[test]
        fn incremental_list_relayout_equals_a_full_one(
            count in 1usize..60,
            estimate in 1u32..40,
            first in 0usize..60,
            heights in proptest::collection::vec((0u32..50, 0i32..8), 1..12),
            edit in (0usize..12, 0u32..50),
        ) {
            let first = first.min(count - 1);
            let window = heights.len().min(count - first);
            let list = NodeId::from_key("list");
            let build = |heights: &[(u32, i32)]| {
                let items = heights[..window].iter().enumerate().map(|(offset, (height, margin))| {
                    Node::column_with_layout(
                        format!("item-{}", first + offset),
                        [],
                        LayoutStyle::new()
                            .height(SizeMode::Fixed(*height))
                            .margin(Margin { top: *margin, end: 0, bottom: 1, start: 0 }),
                        ColumnStyle::new(),
                    )
                    .with_item_index(first + offset)
                });
                let root = Node::column(
                    "root",
                    [Node::virtual_list("list", VirtualListStyle::new(count, ItemExtent::Estimated(estimate)), items)],
                );
                TreeSnapshot::from_node(&root).expect("unique keys")
            };
            let pass = |snapshot: &TreeSnapshot, cache: &ExtentCache| {
                LayoutEngine::new().layout_result_with(
                    snapshot,
                    Size::new(400, 600),
                    &DefaultIntrinsicMeasurer,
                    &HashMap::from([(list, cache.clone())]),
                )
            };
            // Incrementally: what a backend does, before and after the edit.
            let mut cache = ExtentCache::new(count, ItemExtent::Estimated(estimate));
            let mut edited = heights.clone();
            let (at, height) = edit;
            edited[at.min(window - 1)].0 = height;
            for snapshot in [build(&heights), build(&edited)] {
                let measured = pass(&snapshot, &cache).measured_items;
                for item in measured {
                    cache.record(item.index, item.extent);
                }
            }
            let snapshot = build(&edited);
            let incremental = pass(&snapshot, &cache);
            // In full: a cache that knows every final slot from the start.
            let mut fresh = ExtentCache::new(count, ItemExtent::Estimated(estimate));
            for (offset, (height, margin)) in edited[..window].iter().enumerate() {
                fresh.record(first + offset, height + margin.unsigned_abs() + 1);
            }
            prop_assert_eq!(incremental.rects, pass(&snapshot, &fresh).rects);
        }
        /// RTL mirror equality: mirroring keeps every size, reflects every
        /// child within its parent exactly, and mirroring the mirror gives
        /// back the logical layout.
        #[test]
        fn mirroring_is_an_exact_reflection(
            children in proptest::collection::vec(shape(), 1..5),
            width in 0u32..2000,
            height in 0u32..2000,
        ) {
            let snapshot = tree(&children);
            let output = layout(&snapshot, width, height);
            let mirrored = output.physical_rects(&snapshot, LayoutDirection::Rtl);
            let twice = LayoutResult { rects: mirrored.clone(), ..output.clone() }
                .physical_rects(&snapshot, LayoutDirection::Rtl);
            for node in snapshot.nodes() {
                let (logical, physical) = (output.rects[&node.id], mirrored[&node.id]);
                prop_assert_eq!((logical.width, logical.height, logical.y), (physical.width, physical.height, physical.y));
                prop_assert_eq!(twice[&node.id], logical);
            }
        }

        /// Saturation: the extremes of every size and constraint lay out
        /// without panicking and without negative geometry.
        #[test]
        fn extreme_sizes_saturate(
            pick in proptest::collection::vec(0usize..4, 7),
            viewport in 0usize..3,
        ) {
            const EXTREMES: [i32; 4] = [0, 1, i32::MAX, i32::MAX - 1];
            let value = |index: usize| EXTREMES[pick[index]];
            let layout_style = LayoutStyle::new()
                .width(SizeMode::Fixed(value(0).unsigned_abs()))
                .height(SizeMode::Fixed(value(1).unsigned_abs()))
                .margin(Margin::all(value(2)))
                .constraints(
                    Constraints::new()
                        .with_min_width(value(3).unsigned_abs())
                        .with_max_width(value(4).unsigned_abs())
                        .with_min_height(value(5).unsigned_abs())
                        .with_max_height(value(6).unsigned_abs()),
                );
            let shapes = [
                Shape::Leaf { text: 3, layout: layout_style },
                Shape::Container {
                    row: true,
                    gap: value(2).unsigned_abs(),
                    align: Alignment::Center,
                    layout: layout_style,
                    children: vec![Shape::Leaf { text: 1, layout: LayoutStyle::new() }],
                },
            ];
            let snapshot = tree(&shapes);
            let side = [0, u32::MAX, i32::MAX as u32][viewport];
            let output = layout(&snapshot, side, side);
            for rect in output.rects.values() {
                prop_assert!(rect.width >= 0 && rect.height >= 0, "{:?}", rect);
            }
        }
    }

    /// Counts calls into the measurer.
    #[derive(Default)]
    struct Counting(std::cell::Cell<usize>);

    impl IntrinsicMeasurer for Counting {
        fn measure(&self, kind: NodeKind, text: Option<&str>, max_width: Option<i32>) -> Size {
            self.0.set(self.0.get() + 1);
            DefaultIntrinsicMeasurer.measure(kind, text, max_width)
        }
    }

    /// A balanced tree `depth` levels deep, two children per container,
    /// rows and columns alternating, with wrapping labels at the bottom:
    /// wide and deep at once, so a measure that repeats per ancestor level
    /// grows faster than the node count.
    fn wide_and_deep(depth: u32) -> TreeSnapshot {
        fn level(path: String, depth: u32) -> Node {
            if depth == 0 {
                return Node::label(path, "words that wrap in a narrow cell");
            }
            let children =
                [level(format!("{path}a"), depth - 1), level(format!("{path}b"), depth - 1)];
            if depth.is_multiple_of(2) {
                Node::row(path, children)
            } else {
                Node::column(path, children)
            }
        }
        TreeSnapshot::from_node(&level("n".to_owned(), depth)).expect("unique")
    }

    /// `(measure calls, nodes)` for one layout of `snapshot`.
    fn measure_calls(snapshot: &TreeSnapshot) -> (usize, usize) {
        let counting = Counting::default();
        let _ = LayoutEngine::new().layout_with(snapshot, Size::new(4000, 3000), &counting);
        (counting.0.get(), snapshot.nodes().count())
    }

    /// Cost (Task 3.3, L3-F27): measuring is linear in the tree however
    /// deep it is. From about 10^3 nodes 9 levels deep to about 10^4 nodes
    /// 13 levels deep, measure calls grow no faster than nodes, within
    /// `layout_ratio_1e4_1e3` — counted rather than timed, so the bound
    /// holds on any machine.
    #[test]
    #[cfg_attr(miri, ignore = "it counts what a large tree costs, which is the same there")]
    fn ten_times_the_nodes_costs_at_most_twelve_times_the_measuring() {
        let budget = include_str!("../../../budgets/core.toml");
        let max: usize = budget
            .lines()
            .find(|line| line.starts_with("layout_ratio_1e4_1e3"))
            .and_then(|line| line.split("max = ").nth(1))
            .and_then(|rest| rest.split([',', ' ', '}']).next())
            .and_then(|max| max.parse().ok())
            .expect("budgets/core.toml has layout_ratio_1e4_1e3 = { max = N, ... }");
        let (small_calls, small_nodes) = measure_calls(&wide_and_deep(9));
        let (large_calls, large_nodes) = measure_calls(&wide_and_deep(13));
        assert!((1_000..2_000).contains(&small_nodes) && large_nodes > 10_000);
        assert!(small_calls > 0, "nothing was measured");
        assert!(
            large_calls * small_nodes * 10 <= small_calls * large_nodes * max,
            "{small_calls} calls for {small_nodes} nodes, {large_calls} for {large_nodes} (budget ×{max} for ten times the nodes)"
        );
    }
    /// Depth: a tree as deep as `Node::MAX_DEPTH` lays out on a 2 MiB
    /// stack; a deeper one is refused before layout with the documented
    /// `TreeError::TooDeep`.
    #[test]
    fn the_deepest_allowed_tree_lays_out_on_a_two_mib_stack() {
        // `nest(n)` is `n + 1` levels deep, the leaf included.
        let nest = |depth: usize| {
            let mut node = Node::label("leaf", "deep");
            for level in 0..depth {
                node = if level % 2 == 0 {
                    Node::column(format!("c{level}"), [node])
                } else {
                    Node::row(format!("r{level}"), [node])
                };
            }
            node
        };
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || {
                let snapshot =
                    TreeSnapshot::from_node(&nest(Node::MAX_DEPTH - 1)).expect("allowed depth");
                let rects = LayoutEngine::new().layout(&snapshot, Size::new(800, 600));
                assert!(rects.contains_key(&NodeId::from_key("leaf")));
                assert!(matches!(
                    TreeSnapshot::from_node(&nest(if cfg!(miri) { 200 } else { 10_000 })),
                    Err(rustnative_core::TreeError::TooDeep { .. })
                ));
            })
            .expect("thread")
            .join()
            .expect("laid out within the stack");
    }
}
// ---------------------------------------------------------------------
// Incremental = full (L3-F30): updating a snapshot in place with the next
// tree gives exactly the snapshot and the operations a fresh snapshot and
// a full diff give, and relaying out from the last pass's cache gives
// exactly a fresh layout, whatever was edited — text that changes length,
// nodes hidden and shown, layout styles, kinds changed under a kept key,
// grids, and virtual lists whose measured extents change between passes.
// ---------------------------------------------------------------------

#[allow(clippy::expect_used, reason = "a failed expectation in a test is the test failing")]
mod incremental_reconcile {
    use proptest::prelude::*;

    use rustnative_core::{
        AccessibilityInfo, AccessibilityRole, AccessibilityTree, Alignment, ColumnStyle,
        DefaultIntrinsicMeasurer, GridPlacement, GridStyle, ItemExtent, LayoutCache,
        LayoutDirection, LayoutEngine, LayoutStyle, Margin, Node, RowStyle, Size, SizeMode, Theme,
        Track, TreeDiff, TreeSnapshot, VirtualListStyle, VirtualLists,
    };

    /// What a container lays its children out as.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Kind {
        Column,
        Row,
        Grid,
        List,
    }

    /// A tree's shape with its keys; `build` turns it into nodes, and
    /// `rebuild` does the same while sharing every subtree that did not
    /// change with an earlier build, as a component runtime does.
    #[derive(Debug, Clone, PartialEq)]
    enum Shape {
        Leaf { key: u32, text: u8, hidden: bool, style: u8 },
        Container { key: u32, kind: Kind, hidden: bool, style: u8, children: Vec<Shape> },
    }

    /// One of a handful of layout styles, by number.
    fn layout(style: u8) -> LayoutStyle {
        let plain = LayoutStyle::new();
        match style % 11 {
            1 => plain.width(SizeMode::Fixed(50)),
            2 => plain.width(SizeMode::Auto).margin(Margin::all(3)),
            3 => plain.height(SizeMode::Fixed(40)),
            4 => plain.width(SizeMode::Auto).align_self(Alignment::End),
            5 => plain.direction(LayoutDirection::Rtl),
            6 => plain.height(SizeMode::Fill),
            7 => plain.margin(Margin { top: 1, end: 4, bottom: 2, start: 0 }),
            8 => plain.width(SizeMode::Auto).align_self(Alignment::Center),
            // In a grid; anywhere else it says nothing.
            9 => plain.grid(GridPlacement::at(0, 0).span(2, 1)),
            10 => plain.grid(GridPlacement::at(1, 0).span(2, 3)),
            _ => plain,
        }
    }

    impl Shape {
        fn key(&self) -> u32 {
            match self {
                Self::Leaf { key, .. } | Self::Container { key, .. } => *key,
            }
        }

        fn build(&self) -> Node {
            self.assemble(self.child_shapes().iter().map(Self::build).collect())
        }

        fn child_shapes(&self) -> &[Self] {
            match self {
                Self::Leaf { .. } => &[],
                Self::Container { children, .. } => children,
            }
        }

        /// This node around `children`, already built.
        fn assemble(&self, children: Vec<Node>) -> Node {
            match self {
                Self::Leaf { key, text, hidden, style } => Node::label_with_layout(
                    format!("k{key}"),
                    "w".repeat(usize::from(*text % 12) + 1),
                    layout(*style),
                )
                .hidden(*hidden),
                Self::Container { key, kind, hidden, style, .. } => {
                    let key = format!("k{key}");
                    let layout = layout(*style);
                    let node = match kind {
                        Kind::Column => {
                            Node::column_with_layout(key, children, layout, ColumnStyle::new())
                        }
                        Kind::Row => Node::row_with_layout(key, children, layout, RowStyle::new()),
                        Kind::Grid => Node::grid(
                            key,
                            GridStyle::new([Track::Auto, Track::Fraction(1), Track::Fixed(30)])
                                .gap(2),
                            layout,
                            children,
                        ),
                        Kind::List => {
                            let count = children.len() + 5;
                            let items = children
                                .into_iter()
                                .enumerate()
                                .map(|(index, child)| child.with_item_index(index));
                            Node::virtual_list_with_layout(
                                key,
                                VirtualListStyle::new(count, ItemExtent::Estimated(20)),
                                layout.height(SizeMode::Fixed(120)),
                                items,
                            )
                        }
                    };
                    node.hidden(*hidden)
                }
            }
        }

        /// `self` built, reusing `old` (built from `before`) wherever the
        /// two shapes agree; a container whose own fields are unchanged is
        /// rebuilt around its children, sharing those that did not change.
        fn rebuild(&self, before: &Self, old: &Node) -> Node {
            if self == before {
                return old.clone();
            }
            let (
                Self::Container { key, kind, children, .. },
                Self::Container { key: old_key, kind: old_kind, children: old_children, .. },
            ) = (self, before)
            else {
                return self.build();
            };
            if key != old_key || kind != old_kind || *kind == Kind::List {
                return self.build();
            }
            let empty = rustnative_core::Children::default();
            let old_nodes = match old {
                Node::Column(column) => column.children(),
                Node::Row(row) => row.children(),
                _ => &empty,
            };
            let children = children
                .iter()
                .map(|child| {
                    old_children
                        .iter()
                        .zip(old_nodes)
                        .find(|(shape, _)| shape.key() == child.key())
                        .map_or_else(|| child.build(), |(shape, node)| child.rebuild(shape, node))
                })
                .collect();
            self.assemble(children)
        }
    }

    fn shape() -> impl Strategy<Value = Shape> {
        let leaf = (0u8..12, any::<bool>(), 0u8..11).prop_map(|(text, hidden, style)| {
            Shape::Leaf { key: 0, text, hidden: hidden && text % 4 == 0, style }
        });
        leaf.prop_recursive(4, 40, 5, |inner| {
            (
                prop_oneof![
                    4 => Just(Kind::Column),
                    4 => Just(Kind::Row),
                    1 => Just(Kind::Grid),
                    1 => Just(Kind::List),
                ],
                any::<bool>(),
                0u8..11,
                proptest::collection::vec(inner, 0..5),
            )
                .prop_map(|(kind, hidden, style, children)| Shape::Container {
                    key: 0,
                    kind,
                    hidden: hidden && style % 5 == 0,
                    style,
                    children,
                })
        })
    }

    /// Gives every node a distinct key, counting from `next`.
    fn number(shape: &mut Shape, next: &mut u32) {
        match shape {
            Shape::Leaf { key, .. } => {
                *key = *next;
                *next += 1;
            }
            Shape::Container { key, children, .. } => {
                *key = *next;
                *next += 1;
                for child in children {
                    number(child, next);
                }
            }
        }
    }

    /// One edit, chosen by `choice`, at a container picked by `at` (in
    /// preorder): change a leaf's text length; add, remove, swap, move, or
    /// replace a child; change a child's kind under its key (a list
    /// becoming a label, a row becoming a column); hide or show a child;
    /// or change a child's layout style.
    fn edit(shape: &mut Shape, choice: u8, at: usize, other: usize, fresh: &Shape, next: &mut u32) {
        let containers = count_containers(shape);
        if containers == 0 {
            if let Shape::Leaf { text, .. } = shape {
                *text = text.wrapping_add(5);
            }
            return;
        }
        let mut moved = None;
        with_container(shape, at % containers, &mut |children| {
            let len = children.len();
            let pick = other % len.max(1);
            match choice % 9 {
                0 => {
                    if let Some(Shape::Leaf { text, .. }) = children.get_mut(pick) {
                        *text = text.wrapping_add(5);
                    }
                }
                1 => {
                    let mut fresh = fresh.clone();
                    number(&mut fresh, next);
                    children.insert(other % (len + 1), fresh);
                }
                2 if len > 0 => {
                    children.remove(pick);
                }
                3 if len > 1 => children.swap(pick, (other / 7) % len),
                4 if len > 0 => moved = Some(children.remove(pick)),
                5 if len > 0 => {
                    let mut fresh = fresh.clone();
                    number(&mut fresh, next);
                    children[pick] = fresh;
                }
                6 if len > 0 => {
                    let child = &mut children[pick];
                    *child = match child {
                        Shape::Leaf { key, style, .. } => Shape::Container {
                            key: *key,
                            kind: Kind::Column,
                            hidden: false,
                            style: *style,
                            children: Vec::new(),
                        },
                        Shape::Container { key, kind: Kind::Row, hidden, style, children } => {
                            Shape::Container {
                                key: *key,
                                kind: Kind::Column,
                                hidden: *hidden,
                                style: *style,
                                children: std::mem::take(children),
                            }
                        }
                        Shape::Container { key, style, .. } => {
                            Shape::Leaf { key: *key, text: 3, hidden: false, style: *style }
                        }
                    };
                }
                7 if len > 0 => match &mut children[pick] {
                    Shape::Leaf { hidden, .. } | Shape::Container { hidden, .. } => {
                        *hidden = !*hidden;
                    }
                },
                8 if len > 0 => match &mut children[pick] {
                    Shape::Leaf { style, .. } | Shape::Container { style, .. } => {
                        *style =
                            style.wrapping_add(1 + u8::try_from(other % 10).expect("below 10"));
                    }
                },
                _ => {}
            }
        });
        if let Some(moved) = moved {
            let containers = count_containers(shape);
            let mut placed = Some(moved);
            with_container(shape, (other / 3) % containers.max(1), &mut |children| {
                if let Some(node) = placed.take() {
                    children.push(node);
                }
            });
        }
    }

    fn count_containers(shape: &Shape) -> usize {
        match shape {
            Shape::Leaf { .. } => 0,
            Shape::Container { children, .. } => {
                1 + children.iter().map(count_containers).sum::<usize>()
            }
        }
    }

    /// Calls `act` on the children of the `target`-th container in
    /// preorder; returns how many containers it passed, or `usize::MAX`
    /// once it has acted.
    fn with_container(
        shape: &mut Shape,
        target: usize,
        act: &mut dyn FnMut(&mut Vec<Shape>),
    ) -> usize {
        let Shape::Container { children, .. } = shape else { return 0 };
        if target == 0 {
            act(children);
            return usize::MAX;
        }
        let mut seen = 1;
        for child in children.iter_mut() {
            let passed = with_container(child, target - seen, act);
            if passed == usize::MAX {
                return usize::MAX;
            }
            seen += passed;
        }
        seen
    }

    /// A diff's operations in a comparable order.
    fn sorted(diff: &TreeDiff) -> Vec<String> {
        let mut operations =
            diff.operations().iter().map(|op| format!("{op:?}")).collect::<Vec<_>>();
        operations.sort();
        operations
    }

    type Edits = Vec<(u8, usize, usize, Shape)>;

    fn edits() -> impl Strategy<Value = Edits> {
        proptest::collection::vec((any::<u8>(), any::<usize>(), any::<usize>(), shape()), 1..4)
    }

    /// The root, numbered, wrapped in a plain column so the root key never
    /// changes kind.
    fn root(mut shape: Shape, next: &mut u32) -> Shape {
        number(&mut shape, next);
        Shape::Container {
            key: u32::MAX,
            kind: Kind::Column,
            hidden: false,
            style: 0,
            children: vec![shape],
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn an_updated_snapshot_equals_a_fresh_one_and_says_the_same(
            before in shape(),
            edits in edits(),
            themed in any::<bool>(),
        ) {
            let mut next = 0;
            let before = root(before, &mut next);
            let theme = Theme::default();
            let theme = themed.then_some(&theme);
            let old = before.build();
            let mut snapshot = match theme {
                Some(theme) => TreeSnapshot::from_node_with_theme(&old, theme),
                None => TreeSnapshot::from_node(&old),
            }
            .expect("unique keys");
            let mut accessible = AccessibilityTree::from_snapshot(&snapshot);
            let mut after = before.clone();
            for (choice, at, other, fresh) in edits {
                edit(&mut after, choice, at, other, &fresh, &mut next);
            }
            let new = after.rebuild(&before, &old);
            let full = match theme {
                Some(theme) => TreeSnapshot::from_node_with_theme(&new, theme),
                None => TreeSnapshot::from_node(&new),
            }
            .expect("unique keys");
            let expected = TreeDiff::between(&snapshot, &full);
            let diff = snapshot.update(&new, theme).expect("unique keys");
            prop_assert_eq!(&snapshot, &full);
            prop_assert_eq!(sorted(&diff), sorted(&expected));
            prop_assert_eq!(diff.invalidates_layout(), expected.invalidates_layout());
            accessible.update(&snapshot, &diff);
            prop_assert_eq!(accessible, AccessibilityTree::from_snapshot(&full));
        }

        /// Incremental relayout = full layout: after any edits, laying out
        /// again from the cache of the previous pass, told only the diff,
        /// gives exactly a fresh layout of the edited tree — at the same
        /// window size or a new one, with every virtual list's extents
        /// learning from what was measured in between.
        #[test]
        fn an_incremental_relayout_equals_a_full_layout(
            before in shape(),
            rounds in proptest::collection::vec((edits(), 0u32..900, 0u32..900), 1..4),
        ) {
            let mut next = 0;
            let mut before = root(before, &mut next);
            let engine = LayoutEngine::new();
            let mut lists = VirtualLists::default();
            let mut tree = before.build();
            let mut snapshot = TreeSnapshot::from_node(&tree).expect("unique keys");
            lists.sync(&snapshot);
            let mut cache = LayoutCache::default();
            let start = Size::new(500, 400);
            let first = engine
                .relayout(&mut cache, &snapshot, start, &DefaultIntrinsicMeasurer, lists.extents(), None)
                .clone();
            lists.record(&first.measured_items);
            for (edits, width, height) in rounds {
                let mut after = before.clone();
                for (choice, at, other, fresh) in edits {
                    edit(&mut after, choice, at, other, &fresh, &mut next);
                }
                tree = after.rebuild(&before, &tree);
                before = after;
                let diff = snapshot.update(&tree, None).expect("unique keys");
                lists.sync(&snapshot);
                let size = Size::new(width, height);
                let incremental = engine
                    .relayout(
                        &mut cache,
                        &snapshot,
                        size,
                        &DefaultIntrinsicMeasurer,
                        lists.extents(),
                        Some(&diff),
                    )
                    .clone();
                let full = engine.layout_result_with(
                    &snapshot,
                    size,
                    &DefaultIntrinsicMeasurer,
                    lists.extents(),
                );
                prop_assert_eq!(&incremental, &full);
                let physical = full.physical_rects(&snapshot, LayoutDirection::Rtl);
                for node in snapshot.nodes() {
                    prop_assert_eq!(
                        incremental.physical_rect(&snapshot, LayoutDirection::Rtl, node.id),
                        physical.get(&node.id).copied()
                    );
                }
                lists.record(&incremental.measured_items);
            }
        }
    }

    /// The structure a role-less container is flattened through.
    #[test]
    fn a_role_less_container_is_flattened_by_an_update_too() {
        let quiet = AccessibilityInfo::new(AccessibilityRole::None);
        let view = |text: &str| {
            Node::column(
                "root",
                [Node::column("wrap", [Node::label("a", text), Node::label("b", "b")])
                    .with_accessibility(quiet.clone())],
            )
        };
        let mut snapshot = TreeSnapshot::from_node(&view("one")).expect("unique");
        let mut accessible = AccessibilityTree::from_snapshot(&snapshot);
        let diff = snapshot.update(&view("two"), None).expect("unique");
        accessible.update(&snapshot, &diff);
        assert_eq!(accessible, AccessibilityTree::from_snapshot(&snapshot));
    }
}

// ---------------------------------------------------------------------
// Reconciliation: identity stability and removal ordering (P2.34).
// ---------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Snapshotting the same tree twice produces the same identities, and
    /// diffing the two produces no work at all.
    ///
    /// "Identity survives rerender" is the assumption every other part of
    /// reconciliation rests on. If a key resolved to a different id on a
    /// second render, every node would look inserted-and-removed, and a
    /// backend would tear down and rebuild its entire native tree on every
    /// frame — while still appearing to work, which is what makes this worth
    /// asserting rather than trusting.
    #[test]
    fn identity_survives_a_rerender_and_produces_an_empty_diff(tree in arbitrary_tree()) {
        let Ok(first) = TreeSnapshot::from_node(&tree) else { return Ok(()) };
        let Ok(second) = TreeSnapshot::from_node(&tree) else { return Ok(()) };
        prop_assert_eq!(node_ids(&tree), node_ids(&tree));

        let diff = TreeDiff::between(&first, &second);
        prop_assert!(
            diff.operations().is_empty(),
            "an unchanged tree must produce no operations, got {:?}",
            diff.operations()
        );
        prop_assert!(!diff.invalidates_layout(), "an unchanged tree must not invalidate layout");
    }

    /// Removals are emitted deepest-first, and every removal precedes every
    /// insertion.
    ///
    /// A backend destroys native objects in the order it receives them.
    /// Destroying a parent before its child means the child's handle is
    /// already dead when its own `Remove` arrives — on Win32 that is a
    /// `DestroyWindow` against a stale `HWND`, exactly the use-after-free
    /// this ordering exists to prevent. The insert side is the mirror: a
    /// child created before its parent has nowhere to be created.
    #[test]
    fn removals_are_ordered_deepest_first_and_precede_insertions(
        previous in arbitrary_tree(),
        next in arbitrary_tree(),
    ) {
        let Ok(previous_snapshot) = TreeSnapshot::from_node(&previous) else { return Ok(()) };
        let Ok(next_snapshot) = TreeSnapshot::from_node(&next) else { return Ok(()) };
        let diff = TreeDiff::between(&previous_snapshot, &next_snapshot);

        let mut removed: HashSet<NodeId> = HashSet::new();
        let mut seen_insert = false;
        for operation in diff.operations() {
            match operation {
                TreeOp::Remove(node) => {
                    prop_assert!(!seen_insert, "removal of {:?} came after an insertion", node.id);
                    if let Some(parent) = node.parent {
                        prop_assert!(
                            !removed.contains(&parent),
                            "node {:?} was removed after its own parent {:?}",
                            node.id,
                            parent
                        );
                    }
                    removed.insert(node.id);
                }
                TreeOp::Insert(node) => {
                    seen_insert = true;
                    if let Some(parent) = node.parent {
                        // A parent that is not itself being inserted must
                        // already exist in the previous tree.
                        let parent_inserted = diff.operations().iter().any(|other| {
                            matches!(other, TreeOp::Insert(other) if other.id == parent)
                        });
                        prop_assert!(
                            parent_inserted || previous_snapshot.contains(parent),
                            "node {:?} is inserted under a parent {:?} that neither exists nor \
                             is being created",
                            node.id,
                            parent
                        );
                    }
                }
                TreeOp::Update(_) | TreeOp::Move { .. } => {}
            }
        }
    }
}

// ---------------------------------------------------------------------
// Gesture recognition (crate::input, Milestone 25).
// ---------------------------------------------------------------------

mod gestures {
    use std::time::Duration;

    use proptest::prelude::*;

    use rustnative_core::{
        Gesture, GesturePhase, GestureRecognizer, Point, PointerEvent, PointerKind, PointerPhase,
    };

    fn phase_strategy() -> impl Strategy<Value = PointerPhase> {
        prop_oneof![
            Just(PointerPhase::Down),
            Just(PointerPhase::Move),
            Just(PointerPhase::Up),
            Just(PointerPhase::Cancel),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        /// Any interleaving of up to three contacts, including physically
        /// impossible ones (an up with no down, a down twice), must never
        /// panic, and once every contact has lifted the recognizer must be
        /// idle again — a stuck recognizer would swallow every later
        /// gesture on that node.
        #[test]
        fn arbitrary_pointer_streams_never_panic_and_always_settle(
            steps in proptest::collection::vec(
                (0u32..3, phase_strategy(), -500i32..500, -500i32..500, 0u64..50),
                0..80,
            )
        ) {
            let mut recognizer = GestureRecognizer::default();
            let mut now = 0u64;
            for (id, phase, x, y, dt) in steps {
                now += dt;
                let sample = PointerEvent::new(
                    id, PointerKind::Touch, Point::new(x, y), Duration::from_millis(now),
                );
                let _ = recognizer.handle(phase, &sample);
                let _ = recognizer.tick(Duration::from_millis(now));
            }
            for id in 0..3 {
                let sample = PointerEvent::new(
                    id, PointerKind::Touch, Point::new(0, 0), Duration::from_millis(now),
                );
                let _ = recognizer.handle(PointerPhase::Up, &sample);
            }
            prop_assert!(!recognizer.is_active());
            prop_assert_eq!(recognizer.next_deadline(), None);
        }

        /// For a single-contact drag, the per-event pan deltas always sum
        /// to the reported total — so a component accumulating deltas and
        /// one reading totals agree on where the content is.
        #[test]
        fn single_contact_pan_deltas_sum_to_the_total(
            path in proptest::collection::vec((-300i32..300, -300i32..300), 1..40)
        ) {
            let mut recognizer = GestureRecognizer::default();
            let at = |x, y, ms| {
                PointerEvent::new(0, PointerKind::Mouse, Point::new(x, y), Duration::from_millis(ms))
            };
            recognizer.handle(PointerPhase::Down, &at(0, 0, 0));
            let mut sum = Point::new(0, 0);
            let mut total = Point::new(0, 0);
            let mut observe = |gestures: Vec<Gesture>| {
                for gesture in gestures {
                    if let Gesture::Pan { delta, total: t, .. } = gesture {
                        sum = Point::new(sum.x + delta.x, sum.y + delta.y);
                        total = t;
                    }
                }
            };
            for (step, (x, y)) in path.iter().enumerate() {
                observe(recognizer.handle(PointerPhase::Move, &at(*x, *y, step as u64 + 1)));
            }
            let (x, y) = *path.last().unwrap();
            let ended = recognizer.handle(PointerPhase::Up, &at(x, y, 1_000));
            let was_pan = ended.iter().any(|g| matches!(g, Gesture::Pan { phase: GesturePhase::Ended, .. }));
            observe(ended);
            if was_pan {
                prop_assert_eq!(sum, total);
                prop_assert_eq!(total, Point::new(x, y));
            }
        }
    }
}

// ---------------------------------------------------------------------
// Animation (crate::animation, Milestone 27).
// ---------------------------------------------------------------------

mod animation {
    use std::time::Duration;

    use proptest::prelude::*;

    use rustnative_core::{
        AnimatedProperty, AnimatedValue, Animation, AnimationOwner, Easing, Fill, NodeId, Point,
        Timeline, Transition,
    };

    fn easing_strategy() -> impl Strategy<Value = Easing> {
        prop_oneof![
            Just(Easing::Linear),
            Just(Easing::EaseIn),
            Just(Easing::EaseOut),
            Just(Easing::EaseInOut),
            (0.0f32..1.0, -2.0f32..2.0, 0.0f32..1.0, -2.0f32..2.0)
                .prop_map(|(x1, y1, x2, y2)| Easing::cubic_bezier(x1, y1, x2, y2)),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// However a curve is shaped, it starts at its start and ends at
        /// its end: an animation that did not actually arrive where the
        /// rendered tree says it belongs would leave the UI permanently
        /// wrong.
        #[test]
        fn every_curve_lands_exactly_on_both_endpoints(easing in easing_strategy()) {
            prop_assert!(easing.progress(0.0).abs() < 1e-3);
            prop_assert!((easing.progress(1.0) - 1.0).abs() < 1e-3);
        }

        /// A timed animation always finishes by the end of its duration,
        /// whatever the curve and however coarse the frames — a timeline
        /// that never finished would animate forever and keep the frame
        /// driver awake.
        #[test]
        fn a_timed_animation_finishes_within_its_duration(
            millis in 1u64..500,
            frame in 1u64..80,
            easing in easing_strategy(),
        ) {
            let node = NodeId::from_key("p");
            let mut timeline = Timeline::new();
            timeline.transition(
                node,
                AnimatedProperty::Translation,
                AnimatedValue::Offset(Point::new(0, 0)),
                AnimatedValue::Offset(Point::new(100, 0)),
                Transition::new(Duration::from_millis(millis)).easing(easing),
                Duration::ZERO,
            );
            let mut now = Duration::ZERO;
            let mut finished = None;
            while now <= Duration::from_millis(millis * 2 + frame) {
                now += Duration::from_millis(frame);
                let output = timeline.tick(now);
                if let Some(done) = output.finished.first() {
                    finished = Some((now, output.frames[0].value));
                    prop_assert_eq!(done.node, node);
                    break;
                }
            }
            let (at, value) = finished.expect("a timed animation must finish");
            prop_assert!(at <= Duration::from_millis(millis + frame));
            // A finished transition releases the property back to the
            // rendered tree rather than pinning its target value.
            prop_assert_eq!(value, None);
            prop_assert!(!timeline.is_active());
        }

        /// Interrupting an animation never makes the value jump: the
        /// replacement starts from exactly where the old one had reached.
        #[test]
        fn retargeting_is_continuous(
            first in 1i32..400,
            second in -400i32..400,
            interrupt_at in 1u64..99,
        ) {
            let node = NodeId::from_key("p");
            let mut timeline = Timeline::new();
            let linear = Transition::new(Duration::from_millis(100)).easing(Easing::Linear);
            let at = |x| AnimatedValue::Offset(Point::new(x, 0));
            timeline.transition(node, AnimatedProperty::Position, at(0), at(first), linear, Duration::ZERO);

            let before = timeline
                .tick(Duration::from_millis(interrupt_at))
                .frames
                .first()
                .and_then(|frame| frame.value)
                .unwrap_or(at(0));
            timeline.transition(
                node,
                AnimatedProperty::Position,
                at(second),
                at(second),
                linear,
                Duration::from_millis(interrupt_at),
            );
            let after = timeline
                .tick(Duration::from_millis(interrupt_at))
                .frames
                .first()
                .and_then(|frame| frame.value)
                .unwrap_or(before);
            prop_assert_eq!(after, before, "the value must not jump when retargeted");
        }

        /// An animation that fills forwards holds its final value, and one
        /// that does not returns the property to rest — either way the
        /// timeline ends up empty rather than leaking a track.
        #[test]
        fn every_animation_ends_and_leaves_the_timeline_empty(
            millis in 1u64..200,
            forwards in any::<bool>(),
        ) {
            let node = NodeId::from_key("p");
            let mut timeline = Timeline::new();
            let animation = Animation::new(
                AnimatedProperty::Translation,
                AnimatedValue::Offset(Point::new(30, 0)),
                Transition::new(Duration::from_millis(millis)).easing(Easing::EaseOut),
            )
            .from(AnimatedValue::Offset(Point::new(0, 0)))
            .fill(if forwards { Fill::Forwards } else { Fill::None });
            timeline.start(node, &animation, AnimationOwner::Transition(node), None, Duration::ZERO);

            let end = timeline.tick(Duration::from_millis(millis));
            prop_assert_eq!(end.finished.len(), 1);
            let expected = if forwards { Point::new(30, 0) } else { Point::new(0, 0) };
            prop_assert_eq!(end.frames[0].value, Some(AnimatedValue::Offset(expected)));
            prop_assert!(timeline.is_empty());
        }
    }
}

// ---------------------------------------------------------------------
// Virtualization (crate::virtualization, Milestone 28).
// ---------------------------------------------------------------------

mod virtualization {
    use proptest::prelude::*;

    use rustnative_core::{ExtentCache, ItemExtent, NodeId, ScrollAnchor, VirtualRange};

    /// A measured cache and the plain extents it should agree with.
    fn measured() -> impl Strategy<Value = (ExtentCache, Vec<u32>)> {
        (1usize..300, 1u32..60).prop_flat_map(|(count, estimate)| {
            proptest::collection::vec((0..count, 0u32..120), 0..64).prop_map(move |measurements| {
                let mut cache = ExtentCache::new(count, ItemExtent::Estimated(estimate));
                let mut plain = vec![estimate; count];
                for (index, extent) in measurements {
                    cache.record(index, extent);
                    plain[index] = extent;
                }
                (cache, plain)
            })
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// The sparse sum tree's offsets are exactly the prefix sums a
        /// naive scan would compute, after any sequence of measurements — the
        /// structure is an optimization, never a different answer.
        #[test]
        fn measured_offsets_equal_naive_prefix_sums((cache, plain) in measured()) {
            let mut sum = 0u64;
            for (index, extent) in plain.iter().enumerate() {
                prop_assert_eq!(cache.offset_of(index), sum);
                sum += u64::from(*extent);
            }
            prop_assert_eq!(cache.total(), sum);
        }

        /// `index_at` finds the item that actually contains an offset.
        #[test]
        fn the_item_at_an_offset_contains_it((cache, _) in measured(), fraction in 0.0f64..1.0) {
            let total = cache.total();
            prop_assume!(total > 0);
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss, reason = "a fraction in 0..1 of a total below 2^53 is a non-negative value below it")]
            let offset = ((total - 1) as f64 * fraction) as u64;
            let index = cache.index_at(offset);
            prop_assert!(cache.offset_of(index) <= offset);
            prop_assert!(offset < cache.offset_of(index) + u64::from(cache.extent_of(index)));
        }

        /// Whatever the scroll position and viewport, the range realizes
        /// every item the viewport touches, and no more than overscan
        /// beyond it.
        #[test]
        fn a_range_always_covers_its_viewport(
            (cache, _) in measured(),
            offset in 0u64..20_000,
            viewport in 1u32..600,
            overscan in 0usize..5,
        ) {
            let range = VirtualRange::compute(offset, viewport, &cache, overscan);
            let count = cache.count();
            prop_assert!(range.last_exclusive <= count);
            let first_visible = cache.index_at(offset);
            let last_visible = cache.index_at(offset + u64::from(viewport - 1));
            for index in first_visible..=last_visible {
                prop_assert!(range.contains(index), "item {} is visible but not realized", index);
            }
            prop_assert!(range.first + overscan >= first_visible);
            prop_assert!(range.last_exclusive <= last_visible + 1 + overscan);
        }

        /// Scrolling further down never moves the range up.
        #[test]
        fn ranges_are_monotone_in_the_scroll_offset(
            (cache, _) in measured(),
            offset in 0u64..20_000,
            delta in 0u64..500,
            viewport in 1u32..600,
        ) {
            let before = VirtualRange::compute(offset, viewport, &cache, 2);
            let after = VirtualRange::compute(offset + delta, viewport, &cache, 2);
            prop_assert!(after.first >= before.first);
            prop_assert!(after.last_exclusive >= before.last_exclusive);
        }

        /// Incremental = full (Task 3.3, L3-F43): any sequence of
        /// measurements and count changes leaves a cache that answers
        /// exactly like one built fresh from the final extents.
        #[test]
        fn an_edited_cache_answers_like_a_fresh_one(
            estimate in 0u32..40,
            start in 0usize..200,
            edits in proptest::collection::vec((any::<bool>(), 0usize..400, 0u32..90), 0..80),
        ) {
            let mut cache = ExtentCache::new(start, ItemExtent::Estimated(estimate));
            let mut plain = vec![estimate; start];
            for (resize, at, extent) in edits {
                if resize {
                    cache.set_count(at);
                    plain.resize(at, estimate);
                } else if at < plain.len() {
                    prop_assert_eq!(cache.record(at, extent), plain[at] != extent);
                    plain[at] = extent;
                } else {
                    prop_assert!(!cache.record(at, extent), "an index past the end is ignored");
                }
            }
            let mut fresh = ExtentCache::new(plain.len(), ItemExtent::Estimated(estimate));
            for (index, extent) in plain.iter().enumerate() {
                fresh.record(index, *extent);
            }
            prop_assert_eq!(cache.count(), plain.len());
            prop_assert_eq!(cache.total(), fresh.total());
            let mut sum = 0u64;
            for index in 0..=plain.len() {
                prop_assert_eq!(cache.offset_of(index), sum, "the naive prefix sum");
                prop_assert_eq!(cache.offset_of(index), fresh.offset_of(index));
                prop_assert_eq!(cache.extent_of(index), fresh.extent_of(index));
                sum += plain.get(index).copied().map_or(0, u64::from);
            }
            for offset in (0..cache.total().saturating_add(5)).step_by(7) {
                prop_assert_eq!(cache.index_at(offset), fresh.index_at(offset), "offset {}", offset);
            }
        }

        /// However many items are inserted above the viewport, the
        /// anchored item resolves to the same distance into itself.
        #[test]
        fn anchoring_survives_insertions_above(
            count in 10usize..500,
            offset in 0u64..5_000,
            inserted in 0usize..200,
        ) {
            let row = |datum: usize| NodeId::from_key(&format!("row-{datum}"));
            let before = ExtentCache::new(count, ItemExtent::Fixed(20));
            let anchor = ScrollAnchor::capture(offset, &before, |index| Some(row(index)))
                .expect("the list has items");
            let anchored_index = before.index_at(offset);
            let within = offset - before.offset_of(anchored_index);

            let after = ExtentCache::new(count + inserted, ItemExtent::Fixed(20));
            let resolved = anchor
                .resolve(&after, |node| (node == row(anchored_index)).then_some(anchored_index + inserted))
                .expect("the anchored row still exists");
            prop_assert_eq!(resolved - after.offset_of(anchored_index + inserted), within);
        }
    }
}

// ---------------------------------------------------------------------
// Routes (crate::navigation, Milestone 30).
// ---------------------------------------------------------------------

mod routes {
    use proptest::prelude::*;

    use rustnative_core::Route;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// Any parameter value that stays one segment — spaces, `%`, `?`,
        /// `#`, non-ASCII — survives building a path and matching it back:
        /// encoding and decoding are inverses, so a deep link built by one
        /// part of an application routes correctly in another. A value
        /// that would not stay one segment (a `/`, `\\` or `:`, `.`, `..`, a
        /// trailing dot or space, a device name) is refused by `build`, as `matches` refuses to capture it (`L3-F39`).
        #[test]
        fn a_built_path_matches_back_to_its_parameters(
            user in r"\PC{1,12}",
            rest in proptest::collection::vec(r"\PC{1,8}", 0..4),
        ) {
            let route = Route::parse("/users/:user/files/*rest").unwrap();
            let rest = rest.into_iter().filter(|part| !part.contains('/')).collect::<Vec<_>>().join("/");
            // One segment on every platform (U37 fix round 1): no `:`, no
            // trailing dot or space, no device name.
            let one_segment = |value: &str| {
                let stem = value.split('.').next().unwrap_or_default().trim_end_matches(' ');
                let stem = stem.to_ascii_uppercase();
                let device = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
                    || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.chars().count() == 4
                        && stem.chars().last().is_some_and(|c| c.is_ascii_digit() || "\u{b9}\u{b2}\u{b3}".contains(c)));
                !device && !value.ends_with(['.', ' ']) && !value.contains(['/', '\\', ':'])
            };
            let rest = rest.split('/').filter(|part| one_segment(part)).collect::<Vec<_>>().join("/");
            if !one_segment(&user) {
                prop_assert_eq!(route.build(&[("user", &user), ("rest", &rest)]), None);
                return Ok(());
            }
            let path = route.build(&[("user", &user), ("rest", &rest)]).expect("every parameter given");
            let matched = route.matches(&path).expect("a built path matches its own route");
            prop_assert_eq!(matched.get("user"), Some(user.as_str()));
            prop_assert_eq!(matched.get("rest"), Some(rest.as_str()));
        }
    }
}

// ---------------------------------------------------------------------
// URL policy (crate::services::url_policy).
// ---------------------------------------------------------------------

mod url_policy {
    use proptest::prelude::*;

    use rustnative_core::UrlPolicy;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1024))]

        /// Any Unicode string — including ones whose multi-byte characters
        /// straddle where a scheme would end — is answered, never a panic;
        /// and whatever is accepted starts with an allowed scheme and holds
        /// no whitespace, control character, or backslash.
        #[test]
        fn any_string_is_answered_and_only_safe_ones_pass(
            prefix in prop::sample::select(vec!["", "http", "https://", "mailto:", "notes:", "h", "€", "😀"]),
            rest in r"\PC{0,24}|.{0,24}",
        ) {
            let url = format!("{prefix}{rest}");
            let policy = UrlPolicy::default().allow_scheme("notes").unwrap();
            if let Ok(accepted) = policy.check(&url) {
                let scheme = accepted.split_once(':').unwrap().0.to_ascii_lowercase();
                prop_assert!(["http", "https", "mailto", "notes"].contains(&scheme.as_str()));
                prop_assert!(!accepted.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\'));
            }
            #[expect(clippy::let_underscore_must_use, reason = "the property is that any scheme is accepted or refused without a panic")]
            let _ = UrlPolicy::default().allow_scheme(&rest);
        }
    }
}

// ---------------------------------------------------------------------
// Reconciliation: moves, and the naive-diff oracle (L3-F9, plan Task 3.1).
// ---------------------------------------------------------------------

#[allow(clippy::expect_used, clippy::panic, reason = "a failed expectation is the test failing")]
mod moves {
    use std::collections::{HashMap, HashSet};

    use proptest::prelude::*;

    use rustnative_core::{
        Control, Cursor, LayoutStyle, Node, NodeId, TreeDiff, TreeNode, TreeOp, TreeSnapshot,
    };

    fn labels(keys: &[usize]) -> Node {
        Node::column(
            "root",
            keys.iter().map(|key| Node::label(format!("item-{key}"), "x")).collect::<Vec<_>>(),
        )
    }

    fn diff(previous: &Node, next: &Node) -> TreeDiff {
        let (Ok(previous), Ok(next)) =
            (TreeSnapshot::from_node(previous), TreeSnapshot::from_node(next))
        else {
            panic!("unique keys");
        };
        TreeDiff::between(&previous, &next)
    }

    /// L3-F9: removing the first of 1 000 children was 1 remove and 999
    /// moves, each a native reorder; the siblings did not change order.
    #[test]
    fn removing_the_first_of_many_children_is_one_operation() {
        let all: Vec<usize> = (0..if cfg!(miri) { 50 } else { 1_000 }).collect();
        let ops = diff(&labels(&all), &labels(&all[1..]));
        assert_eq!(ops.operations().len(), 1, "{} operations", ops.operations().len());
        assert!(matches!(ops.operations()[0], TreeOp::Remove(_)));
    }

    #[test]
    fn inserting_at_the_front_is_one_operation() {
        let all: Vec<usize> = (0..100).collect();
        let ops = diff(&labels(&all[1..]), &labels(&all));
        assert_eq!(ops.operations().len(), 1, "{} operations", ops.operations().len());
        assert!(matches!(ops.operations()[0], TreeOp::Insert(_)));
    }

    /// The length of the longest increasing subsequence: the siblings a
    /// reorder can leave where they are.
    fn longest_increasing(values: &[usize]) -> usize {
        let mut tails: Vec<usize> = Vec::new();
        for &value in values {
            let at = tails.partition_point(|&tail| tail < value);
            if at == tails.len() {
                tails.push(value);
            } else {
                tails[at] = value;
            }
        }
        tails.len()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// A keyed reorder keeps every object (no remove and insert of a
        /// surviving key) and moves only the fewest siblings it must.
        #[test]
        fn a_keyed_reorder_is_only_the_fewest_moves(
            order in Just((0..24usize).collect::<Vec<_>>()).prop_shuffle()
        ) {
            let ops = diff(&labels(&(0..24).collect::<Vec<_>>()), &labels(&order));
            let only_moves = ops.operations().iter().all(|op| matches!(op, TreeOp::Move { .. }));
            prop_assert!(only_moves, "a surviving key was removed or inserted");
            prop_assert_eq!(ops.operations().len(), 24 - longest_increasing(&order));
        }
    }

    // The oracle: a backend that applies the real diff ends with exactly the
    // tree a backend that removes everything and inserts everything ends
    // with, which is the next tree.

    /// What a backend holds: each object's data and each parent's children.
    #[derive(Debug, Default, PartialEq)]
    struct Model {
        objects: HashMap<NodeId, TreeNode>,
        children: HashMap<Option<NodeId>, Vec<NodeId>>,
    }

    impl Model {
        /// Applies `ops` as the native backends do, then reorders every
        /// touched parent from `next` (their `reorder`). Position fields are
        /// cleared: an object's place is its parent's child list.
        fn apply(&mut self, ops: &[TreeOp], next: &TreeSnapshot) {
            let mut touched = HashSet::new();
            for op in ops {
                match op {
                    TreeOp::Insert(node) => {
                        touched.insert(node.parent);
                        self.children.entry(node.parent).or_default().push(node.id);
                        self.objects.insert(node.id, TreeNode { index: 0, ..node.clone() });
                    }
                    TreeOp::Update(node) => {
                        let object = self.objects.get_mut(&node.id).expect("updated object exists");
                        *object = TreeNode { index: 0, parent: object.parent, ..node.clone() };
                    }
                    TreeOp::Move { id, parent, .. } => {
                        let object = self.objects.get_mut(id).expect("moved object exists");
                        let previous = std::mem::replace(&mut object.parent, *parent);
                        if let Some(siblings) = self.children.get_mut(&previous) {
                            siblings.retain(|child| child != id);
                        }
                        self.children.entry(*parent).or_default().push(*id);
                        touched.insert(previous);
                        touched.insert(*parent);
                    }
                    TreeOp::Remove(node) => {
                        let object = self.objects.remove(&node.id).expect("removed object exists");
                        if let Some(siblings) = self.children.get_mut(&object.parent) {
                            siblings.retain(|child| *child != node.id);
                        }
                        self.children.remove(&Some(node.id));
                        touched.insert(object.parent);
                    }
                }
            }
            for parent in touched.into_iter().flatten() {
                let order: Vec<NodeId> = next.children_of(parent).map(|child| child.id).collect();
                if let Some(children) = self.children.get_mut(&Some(parent)) {
                    children.sort_by_key(|id| order.iter().position(|other| other == id));
                }
            }
            self.children.retain(|_, children| !children.is_empty());
        }

        fn of(snapshot: &TreeSnapshot) -> Self {
            let mut model = Self::default();
            let all: Vec<TreeOp> =
                snapshot.ordered_nodes().into_iter().cloned().map(TreeOp::Insert).collect();
            model.apply(&all, snapshot);
            model
        }
    }

    fn leaf() -> impl Strategy<Value = Node> {
        let key = prop_oneof![Just("a"), Just("b"), Just("c"), Just("d"), Just("e")];
        (key, 0u8..6, any::<bool>()).prop_map(|(key, variant, flag)| match variant {
            0 => Node::label(key, if flag { "x" } else { "y" }),
            1 => Node::checkbox(key, "check", flag),
            2 => Node::select(key, ["one", if flag { "two" } else { "three" }], Some(0)),
            3 => {
                Node::label(key, "c").with_cursor(if flag { Cursor::Pointer } else { Cursor::Text })
            }
            4 => Node::foreign(key, if flag { "clock" } else { "map" }, LayoutStyle::new()),
            _ => Node::control(key, Control::Toggle { label: "t".into(), on: flag }),
        })
    }

    fn tree() -> impl Strategy<Value = Node> {
        leaf().prop_recursive(3, 24, 5, |inner| {
            let key = prop_oneof![Just("p"), Just("q"), Just("r"), Just("s")];
            (key, proptest::collection::vec(inner, 0..5), any::<bool>()).prop_map(
                |(key, children, row)| {
                    if row { Node::row(key, children) } else { Node::column(key, children) }
                },
            )
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(1_024))]

        #[test]
        fn the_real_diff_builds_the_same_tree_as_the_naive_one(
            previous in tree(),
            next in tree(),
        ) {
            let root = |node| Node::column("root", [node]);
            let (Ok(previous), Ok(next)) =
                (TreeSnapshot::from_node(&root(previous)), TreeSnapshot::from_node(&root(next)))
            else {
                return Ok(());
            };
            let mut real = Model::of(&previous);
            real.apply(TreeDiff::between(&previous, &next).operations(), &next);

            let mut naive = Model::of(&previous);
            let mut everything: Vec<TreeOp> =
                previous.ordered_nodes().into_iter().rev().cloned().map(TreeOp::Remove).collect();
            everything.extend(next.ordered_nodes().into_iter().cloned().map(TreeOp::Insert));
            naive.apply(&everything, &next);

            prop_assert_eq!(&naive, &Model::of(&next));
            prop_assert_eq!(real, naive);
        }
    }
}

// ---------------------------------------------------------------------
// The engine against a CSS flexbox engine (OWED: Task 3.3 step 4). The web
// backend has the browser compute the layout, from the CSS that
// `docs/web/layout-mapping.md` states; `taffy` computes the same CSS here.
// ---------------------------------------------------------------------

#[allow(clippy::expect_used, reason = "a failed expectation in a test is the test failing")]
mod flexbox {
    use proptest::prelude::*;
    use taffy::prelude::{
        AlignSelf, AvailableSpace, FlexDirection, FromLength, TaffyMaxContent as _, TaffyTree,
        TraversePartialTree as _, auto, length, percent, zero,
    };

    use rustnative_core::{
        Alignment, ColumnStyle, EdgeInsets, IntrinsicMeasurer, LayoutEngine, LayoutStyle, Margin,
        Node, NodeId, NodeKind, RowStyle, Size, SizeMode, TreeSnapshot,
    };

    /// Every length is a multiple of this, so that space shared by two or
    /// four children in each of four levels, and halved to centre one, stays
    /// a whole number: the engine gives whole pixels and a browser does not
    /// ("Pixel distribution" in the mapping).
    const UNIT: u32 = 512;
    const LETTER: u32 = 8 * UNIT;
    const LINE: u32 = 32 * UNIT;

    /// Text that is one word, breaks at any letter and has at least one to a
    /// line.
    struct Letters;

    impl IntrinsicMeasurer for Letters {
        // In a row too narrow for them, texts give way down to their widest
        // word: the longest first here, in proportion on the page ("Flexbox"
        // in the mapping). These have nothing to give.
        fn breaks_inside_words(&self) -> bool {
            false
        }

        fn measure(&self, _: NodeKind, text: Option<&str>, max_width: Option<i32>) -> Size {
            let letters = u32::try_from(text.map_or(0, str::len)).expect("short");
            let room = max_width.map_or(u32::MAX, |width| u32::try_from(width).unwrap_or(0));
            let per_line = (room / LETTER).max(1);
            Size::new((letters * LETTER).min(room), letters.div_ceil(per_line) * LINE)
        }
    }

    #[derive(Debug, Clone)]
    struct Item {
        layout: LayoutStyle,
        content: Content,
    }

    #[derive(Debug, Clone)]
    enum Content {
        Text(usize),
        Flow { row: bool, gap: u32, padding: EdgeInsets, align: Alignment, items: Vec<Item> },
    }

    fn units(range: std::ops::Range<u32>) -> impl Strategy<Value = u32> {
        range.prop_map(|count| count * UNIT)
    }

    fn insets() -> impl Strategy<Value = EdgeInsets> {
        let side = || units(0..12);
        (side(), side(), side(), side()).prop_map(|(top, end, bottom, start)| EdgeInsets {
            top,
            end,
            bottom,
            start,
        })
    }

    fn mode() -> impl Strategy<Value = SizeMode> {
        prop_oneof![
            Just(SizeMode::Auto),
            Just(SizeMode::Fill),
            units(0..400).prop_map(SizeMode::Fixed)
        ]
    }

    fn alignment() -> impl Strategy<Value = Alignment> {
        prop_oneof![
            Just(Alignment::Start),
            Just(Alignment::Center),
            Just(Alignment::End),
            Just(Alignment::Stretch),
        ]
    }

    fn layout() -> impl Strategy<Value = LayoutStyle> {
        (mode(), mode(), insets(), proptest::option::of(alignment())).prop_map(
            |(width, height, margin, align)| {
                let layout = LayoutStyle::new().width(width).height(height).margin(margin);
                align.map_or(layout, |align| layout.align_self(align))
            },
        )
    }

    fn item() -> impl Strategy<Value = Item> {
        let text = (layout(), 0..60_usize)
            .prop_map(|(layout, letters)| Item { layout, content: Content::Text(letters) });
        text.prop_recursive(3, 24, 4, |inner| {
            let items = proptest::collection::vec(inner, 0..5);
            (layout(), any::<bool>(), units(0..16), insets(), alignment(), items).prop_map(
                |(layout, row, gap, padding, align, mut items)| {
                    // Three equal shares are no whole number.
                    let fills = |item: &Item| {
                        (if row { item.layout.width } else { item.layout.height }) == SizeMode::Fill
                    };
                    if items.iter().filter(|item| fills(item)).count() == 3 {
                        items.retain(|item| !fills(item));
                    }
                    Item { layout, content: Content::Flow { row, gap, padding, align, items } }
                },
            )
        })
    }

    fn window() -> impl Strategy<Value = (u32, u32)> {
        (units(0..1500), units(0..1500))
    }

    /// An item as the framework's node and as the element the page makes of
    /// it, with the identity of each node made so far.
    struct Pair {
        web: TaffyTree<String>,
        ids: Vec<(NodeId, taffy::NodeId, Margin)>,
    }

    impl Pair {
        fn add(&mut self, item: &Item, row: bool, align: Alignment) -> (Node, taffy::NodeId) {
            let key = format!("n{}", self.ids.len());
            let id = NodeId::from_key(&key);
            let at = self.ids.len();
            self.ids.push((id, taffy::NodeId::new(0), Margin::all(0)));
            let (layout, mut style) = css(item.layout, row, align);
            let (node, made) = match &item.content {
                Content::Text(letters) => {
                    let text = "x".repeat(*letters);
                    let made = self.web.new_leaf_with_context(style, text.clone());
                    (Node::label_with_layout(key, text, layout), made)
                }
                Content::Flow { row, gap, padding, align, items } => {
                    let (nodes, ids): (Vec<_>, Vec<_>) =
                        items.iter().map(|item| self.add(item, *row, *align)).unzip();
                    self.ids[at].2 = Margin::from(*padding);
                    style.padding = sides(self.ids[at].2);
                    let between = SizeMode::px(*gap);
                    style.gap = taffy::Size { width: px(between), height: px(between) };
                    let node = if *row {
                        let style = RowStyle::new().gap(*gap).padding(*padding).align_items(*align);
                        Node::row_with_layout(key, nodes, layout, style)
                    } else {
                        style.flex_direction = FlexDirection::Column;
                        let style =
                            ColumnStyle::new().gap(*gap).padding(*padding).align_items(*align);
                        Node::column_with_layout(key, nodes, layout, style)
                    };
                    (node, self.web.new_with_children(style, &ids))
                }
            };
            self.ids[at].1 = made.expect("a new element");
            (node, self.ids[at].1)
        }
    }

    #[allow(clippy::cast_precision_loss, reason = "every length is a small multiple of `UNIT`")]
    fn px<T: FromLength>(value: i32) -> T {
        length(value as f32)
    }

    fn sides<T: FromLength>(insets: Margin) -> taffy::Rect<T> {
        taffy::Rect {
            left: px(insets.start),
            right: px(insets.end),
            top: px(insets.top),
            bottom: px(insets.bottom),
        }
    }

    /// The table "A child in a column" of the mapping, as
    /// `rustnative_web::css::layout_css` writes it, but for what a parent
    /// offers across it: that is `stretch` on the page, which taffy does not
    /// know. `100%` is the same where there are no margins, so a child that
    /// does not stretch has none there, and where the parent's own size is
    /// not natural (for a height: `too_little_room`). The web's
    /// `tests/browser_dom.rs` holds the rest to the engine in a browser.
    fn css(mut layout: LayoutStyle, row: bool, align: Alignment) -> (LayoutStyle, taffy::Style) {
        let (main, cross) =
            if row { (layout.width, layout.height) } else { (layout.height, layout.width) };
        let align = layout.align_self.unwrap_or(align);
        let stretches =
            cross == SizeMode::Fill || (cross == SizeMode::Auto && align == Alignment::Stretch);
        let natural_height = row && cross == SizeMode::Auto;
        let most = if stretches || natural_height { auto() } else { percent(1.0_f32) };
        if !stretches {
            let margin = &mut layout.margin;
            let across = if row {
                [&mut margin.top, &mut margin.bottom]
            } else {
                [&mut margin.start, &mut margin.end]
            };
            for side in across {
                *side = 0;
            }
        }
        let size = |mode| match mode {
            SizeMode::Fixed(value) => px(SizeMode::px(value)),
            SizeMode::Auto | SizeMode::Fill => auto(),
        };
        let style = taffy::Style {
            size: taffy::Size { width: size(layout.width), height: size(layout.height) },
            min_size: zero(),
            max_size: if row {
                taffy::Size { width: auto(), height: most }
            } else {
                taffy::Size { width: most, height: auto() }
            },
            margin: sides(layout.margin),
            align_self: Some(match align {
                _ if stretches => AlignSelf::STRETCH,
                Alignment::Start | Alignment::Stretch => AlignSelf::FLEX_START,
                Alignment::Center => AlignSelf::CENTER,
                Alignment::End => AlignSelf::FLEX_END,
            }),
            flex_grow: if main == SizeMode::Fill { 1.0 } else { 0.0 },
            flex_shrink: 0.0,
            ..taffy::Style::DEFAULT
        };
        (layout, style)
    }

    /// The width a box with a natural one came to, where its children's
    /// `max-width:100%` counts from it. A browser lays them out in that width;
    /// taffy takes their heights before it has it (measured in Edge 159).
    fn natural_width(web: &TaffyTree<String>, element: taffy::NodeId) -> Option<f32> {
        let parent = web.parent(element).expect("inside the window");
        let [style, of_parent] = [element, parent].map(|of| web.style(of).expect("a style"));
        let given = if of_parent.flex_direction == FlexDirection::Row {
            style.flex_grow > 0.0
        } else {
            style.align_self == Some(AlignSelf::STRETCH)
        };
        let natural = !given && style.size.width == auto() && web.child_count(element) > 0;
        natural.then(|| web.layout(element).expect("placed").size.width)
    }

    /// The room a row has for a child whose natural height is more than that,
    /// where the engine caps the child and the page does not.
    fn too_little_room(web: &TaffyTree<String>, element: taffy::NodeId) -> Option<f32> {
        let row = web.parent(element).expect("inside the window");
        let [style, of_row] = [element, row].map(|of| web.style(of).expect("a style"));
        let [own, room] = [element, row].map(|of| web.layout(of).expect("placed"));
        let room = room.content_box_height().max(0.0);
        let natural = of_row.flex_direction == FlexDirection::Row
            && style.size.height == auto()
            && style.align_self != Some(AlignSelf::STRETCH);
        (natural && own.size.height > room).then_some(room)
    }

    /// Text in the browser: as wide as its letters or as the room there is.
    #[allow(clippy::cast_possible_truncation, reason = "whole numbers, far below `i32::MAX`")]
    fn measure(text: &str, known: Option<f32>, room: AvailableSpace) -> taffy::Size<f32> {
        let width = known.or(match room {
            AvailableSpace::Definite(width) => Some(width),
            AvailableSpace::MinContent => Some(0.0),
            AvailableSpace::MaxContent => None,
        });
        let size = Letters.measure(NodeKind::Label, Some(text), width.map(|width| width as i32));
        taffy::Size { width: size.width, height: size.height }.map(|side| px(SizeMode::px(side)))
    }

    proptest! {
        // One tree in twenty is left out below, and the night draws 100,000.
        #![proptest_config(ProptestConfig {
            max_global_rejects: 20_000,
            ..ProptestConfig::with_cases(2_000)
        })]

        // Task 3.3 step 4: the mapping says a browser's flexbox computes what
        // the engine would.
        #[test]
        #[allow(clippy::float_cmp, reason = "whole numbers on both sides")]
        fn a_page_places_columns_and_rows_where_the_engine_does(
            item in item(),
            (width, height) in window(),
        ) {
            let mut pair = Pair { web: TaffyTree::new(), ids: Vec::new() };
            pair.web.disable_rounding();
            let (node, element) = pair.add(&item, false, Alignment::Stretch);

            let bare = ColumnStyle::new().gap(0).padding(EdgeInsets::all(0));
            let root = Node::column_with_layout("root", [node], LayoutStyle::new(), bare);
            let snapshot = TreeSnapshot::from_node(&root).expect("unique keys");
            let window = Size::new(width, height);
            let ours = LayoutEngine::new().layout_with(&snapshot, window, &Letters);
            // The mapping names this difference too: a CSS box holds its
            // padding. (`proptest` fails when it leaves out too many.)
            if pair.ids.iter().any(|(id, _, padding)| {
                ours[id].width < padding.horizontal() || ours[id].height < padding.vertical()
            }) {
                return Err(TestCaseError::reject("a box smaller than its padding"));
            }

            let body = taffy::Style {
                flex_direction: FlexDirection::Column,
                size: taffy::Size { width, height }.map(|side| px(SizeMode::px(side))),
                ..taffy::Style::DEFAULT
            };
            let body = pair.web.new_with_children(body, &[element]).expect("a new element");
            place(&mut pair.web, body);
            // From the outermost in, widths first: a height follows them.
            for (_, element, _) in &pair.ids {
                if let Some(width) = natural_width(&pair.web, *element) {
                    let mut style = pair.web.style(*element).expect("a style").clone();
                    style.size.width = length(width);
                    pair.web.set_style(*element, style).expect("a known element");
                    place(&mut pair.web, body);
                }
            }
            // From the outermost in: `max-height:100%` would not do, as it is
            // nothing where the row's own height is natural.
            for (_, element, _) in &pair.ids {
                if let Some(room) = too_little_room(&pair.web, *element) {
                    let mut style = pair.web.style(*element).expect("a style").clone();
                    style.size.height = length(room);
                    pair.web.set_style(*element, style).expect("a known element");
                    place(&mut pair.web, body);
                }
            }

            for (id, element, _) in &pair.ids {
                let taffy::Layout { location, size, .. } = pair.web.layout(*element).expect("placed");
                let rect = ours[id];
                let engine = [rect.x, rect.y, rect.width, rect.height].map(f64::from);
                let page = [location.x, location.y, size.width, size.height].map(f64::from);
                prop_assert_eq!(engine, page, "{:?}", id);
            }
        }
    }

    /// Lays the page out as a browser does.
    fn place(web: &mut TaffyTree<String>, body: taffy::NodeId) {
        web.compute_layout_with_measure(
            body,
            taffy::Size::MAX_CONTENT,
            |inputs, _, text, style| {
                taffy::compute_leaf_layout(
                    inputs,
                    style,
                    |_, _| 0.0,
                    |known, room| {
                        let size = text.map_or(taffy::Size::ZERO, |text| {
                            measure(text, known.width, room.width)
                        });
                        known.unwrap_or(size)
                    },
                )
            },
        )
        .expect("a layout");
    }
}
