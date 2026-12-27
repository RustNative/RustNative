//! What moves the focus shows it as fully as the containers around it allow,
//! however they are nested, whichever way each reads, and however far into
//! its content each is scrolled.

use rustnative_core::{
    Axis, ColumnStyle, Component, EdgeInsets, Event, ItemExtent, KeyCode, KeyModifiers,
    LayoutDirection, LayoutStyle, Node, Overflow, RowStyle, Size, SizeMode, VirtualListStyle,
    Window,
};
use rustnative_headless::{HeadlessApp, RealizedNode};

/// How long the lists are that no coordinate reaches the end of.
const FAR: usize = 300_000_000;

/// A stream of numbers that is the same for the same seed on every machine.
struct Numbers(u64);

impl Numbers {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    /// One of `from..to`.
    fn next(&mut self, from: u32, to: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        let within = self.0 % u64::from(to - from);
        from + u32::try_from(within).unwrap_or_default()
    }

    /// One time in `times`.
    fn once_in(&mut self, times: u32) -> bool {
        self.next(0, times) == 0
    }

    fn layout(&mut self, width: (u32, u32), height: (u32, u32)) -> LayoutStyle {
        let mut length = |(from, to)| SizeMode::Fixed(self.next(from, to));
        LayoutStyle::new().width(length(width)).height(length(height))
    }

    fn direction(&mut self) -> LayoutDirection {
        if self.once_in(2) { LayoutDirection::Rtl } else { LayoutDirection::Ltr }
    }

    fn inset(&mut self) -> EdgeInsets {
        EdgeInsets::all(if self.once_in(3) { 4 } else { 0 })
    }

    /// Scrolling containers in one another, `depth` at most, around buttons:
    /// some larger than any of them.
    fn nest(&mut self, key: &str, depth: u32) -> Node {
        if depth == 0 || self.once_in(4) {
            let layout = if self.once_in(4) {
                self.layout((20, 520), (10, 310))
            } else {
                self.layout((20, 50), (10, 30))
            };
            return Node::button_with_layout(key, "", layout);
        }
        let mut children: Vec<_> =
            (0..self.next(1, 6)).map(|n| self.nest(&format!("{key}.{n}"), depth - 1)).collect();
        let direction = self.direction();
        let layout = self.layout((60, 210), (40, 160)).direction(direction);
        match self.next(0, 4) {
            0 => {
                let style = ColumnStyle::new().gap(4).padding(self.inset());
                Node::column_with_layout(key, children, layout, style.overflow(Overflow::Scroll))
            }
            1 => {
                let style = RowStyle::new().gap(4).padding(self.inset());
                Node::row_with_layout(key, children, layout, style.overflow(Overflow::Scroll))
            }
            _ => {
                // Its first items, and its last.
                let last = children.pop().map(|child| child.with_item_index(FAR - 1));
                let first = children.into_iter().enumerate();
                let items = first.map(|(index, child)| child.with_item_index(index)).chain(last);
                let axis = if self.once_in(2) { Axis::Horizontal } else { Axis::Vertical };
                let style = VirtualListStyle::new(FAR, ItemExtent::Fixed(45)).axis(axis);
                Node::virtual_list_with_layout(key, style, layout, items)
            }
        }
    }
}

/// The window of a seed, which stays as it is.
struct Nest(u64);

impl Component for Nest {
    type Props = u64;
    type Message = ();
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn props(&self) -> &u64 {
        &self.0
    }
    fn set_props(&mut self, seed: u64) {
        self.0 = seed;
    }
    fn view(&self) -> Node {
        let mut numbers = Numbers::new(self.0);
        let nests: Vec<_> = (0..3).map(|n| numbers.nest(&n.to_string(), 3)).collect();
        let layout = LayoutStyle::new().width(SizeMode::Fill).height(SizeMode::Fill);
        let layout = layout.direction(numbers.direction());
        Node::column_with_layout(
            "page",
            nests,
            layout,
            ColumnStyle::new().overflow(Overflow::Scroll),
        )
    }
    fn update(&mut self, _: Event) {}
}

/// The focused node and what is around it, the nearest first.
fn focused(app: &HeadlessApp) -> Vec<&RealizedNode> {
    let tree = app.realized();
    let focused = tree.focused().and_then(|id| tree.get(id));
    std::iter::successors(focused, |node| node.parent.and_then(|id| tree.get(id))).collect()
}

/// The largest part of the focused node that every container around it has
/// room for, and the part of it that shows.
fn room_and_seen(around: &[&RealizedNode]) -> Option<(Size, Size)> {
    let least = |length: fn(&RealizedNode) -> u32| around.iter().map(|node| length(node)).min();
    let room = Size::new(
        least(|node| node.window_rect.width.unsigned_abs())?,
        least(|node| node.window_rect.height.unsigned_abs())?,
    );
    let seen = around.first()?.visible_rect;
    Some((room, Size::new(seen.width.unsigned_abs(), seen.height.unsigned_abs())))
}

// U51c fifth review 1: a move back towards the start by more than a held row
// is held at was cut short for the containers around the list.
#[test]
fn the_focus_is_seen_as_fully_as_the_containers_around_it_allow() {
    let (mut moves, mut hidden) = (0, vec![]);
    for seed in 1..=40 {
        let mut app =
            HeadlessApp::launch(Window::new("nests", Size::new(200, 160)), move || Nest(seed));
        let mut numbers = Numbers::new(!seed);
        for step in 0..60 {
            let shift = numbers.once_in(3);
            app.press(KeyCode::Tab, KeyModifiers { shift, ..KeyModifiers::default() });
            let around = focused(&app);
            let Some((room, seen)) = room_and_seen(&around) else { continue };
            moves += 1;
            if seen != room {
                let key = around[0].key.as_deref().unwrap_or_default();
                hidden.push(format!("seed {seed}, step {step}: {seen:?} of {room:?} of {key}"));
            }
        }
    }
    assert!(hidden.is_empty(), "{} of {moves} moves:\n{}", hidden.len(), hidden.join("\n"));
    assert_eq!(moves, 40 * 60, "each had somewhere to go");
}
