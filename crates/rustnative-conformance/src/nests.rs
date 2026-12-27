//! Random nests of containers, for a backend's own test that what moves the
//! focus shows it as fully as the containers around it allow, whichever way
//! each reads and however far into its content each is scrolled.

use rustnative_core::{
    AppError, Axis, ColumnStyle, Component, EdgeInsets, Event, ItemExtent, LayoutDirection,
    LayoutStyle, Node, Overflow, Rect, RowStyle, SizeMode, VirtualListStyle,
};

/// How long the lists are: no coordinate reaches their end.
const FAR: usize = 300_000_000;

/// What the key of a container that clips ends in.
const CLIPS: &str = "clips";

/// A stream of numbers that is the same for the same seed on every machine.
#[derive(Debug)]
pub struct Numbers(u64);

impl Numbers {
    /// The stream of `seed`.
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    /// The next one, of `from..to`.
    pub fn next(&mut self, from: u32, to: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        let within = self.0 % u64::from((to - from).max(1));
        from + u32::try_from(within).unwrap_or_default()
    }

    /// One time in `times`.
    pub fn once_in(&mut self, times: u32) -> bool {
        self.next(0, times) == 0
    }

    fn layout(&mut self, width: (u32, u32), height: (u32, u32)) -> LayoutStyle {
        let mut length = |(from, to)| SizeMode::Fixed(self.next(from, to));
        LayoutStyle::new().width(length(width)).height(length(height))
    }

    fn direction(&mut self) -> LayoutDirection {
        if self.once_in(2) { LayoutDirection::Rtl } else { LayoutDirection::Ltr }
    }

    /// Containers in one another, `depth` at most, around buttons: some
    /// buttons larger than any container, some containers of no width or
    /// height, and some that clip and do not scroll.
    fn nest(&mut self, key: &str, depth: u32) -> Node {
        if depth == 0 || self.once_in(4) {
            let layout = if self.once_in(4) {
                self.layout((20, 520), (10, 310))
            } else {
                self.layout((20, 50), (10, 30))
            };
            return Node::button_with_layout(key, "", layout);
        }
        let kind = self.next(0, 4);
        let overflow = if kind < 2 && self.once_in(3) { Overflow::Clip } else { Overflow::Scroll };
        let key =
            &if overflow == Overflow::Clip { format!("{key}{CLIPS}") } else { key.to_owned() };
        let mut children: Vec<_> =
            (0..self.next(1, 6)).map(|n| self.nest(&format!("{key}.{n}"), depth - 1)).collect();
        let (wide, high) = ((60, 210), (40, 160));
        let layout = match self.next(0, 24) {
            0 => self.layout((0, 1), high),
            1 => self.layout(wide, (0, 1)),
            _ => self.layout(wide, high),
        };
        let layout = layout.direction(self.direction());
        let padding = EdgeInsets::all(if self.once_in(3) { 4 } else { 0 });
        match kind {
            0 => {
                let style = ColumnStyle::new().gap(4).padding(padding).overflow(overflow);
                Node::column_with_layout(key, children, layout, style)
            }
            1 => {
                let style = RowStyle::new().gap(4).padding(padding).overflow(overflow);
                Node::row_with_layout(key, children, layout, style)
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

/// A page of three nests, those of a seed, which stays as it is.
#[derive(Debug)]
pub struct Nests(pub u64);

impl Component for Nests {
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
        let style = ColumnStyle::new().overflow(Overflow::Scroll);
        Node::column_with_layout("page", nests, layout, style)
    }
    fn update(&mut self, _: Event) {}
}

/// A container around the focused node, as its backend placed it.
#[derive(Debug, Clone, Copy)]
pub struct Around {
    /// Where it shows its content, in the window's coordinates.
    pub port: Rect,
    /// Which way its content reads.
    pub direction: LayoutDirection,
    /// Whether it scrolls; one that does not clips.
    pub scrolls: bool,
}

impl Around {
    /// The container of [`Nests`] keyed `key`, placed so.
    #[must_use]
    pub fn new(key: Option<&str>, port: Rect, direction: LayoutDirection) -> Self {
        Self { port, direction, scrolls: !key.is_some_and(|key| key.ends_with(CLIPS)) }
    }
}

/// Whether the focused node, placed at `node` and seen at `seen`, both in
/// the window's coordinates, shows as fully as the containers around it, the
/// nearest first, allow.
///
/// Each that scrolls has to show of what the one inside it shows as much as
/// it has room for, from its start when that is not all; one that clips shows
/// what happens to lie in it.
///
/// # Errors
///
/// What is wrong.
pub fn check(node: Rect, seen: Rect, around: &[Around]) -> Result<(), AppError> {
    let span = |at: i32, length: i32| (i64::from(at), i64::from(at) + i64::from(length));
    let (mut x, mut y) = (span(node.x, node.width), span(node.y, node.height));
    for (depth, Around { port, direction, scrolls }) in around.iter().enumerate() {
        for (shown, port, from_end) in [
            (&mut x, span(port.x, port.width), direction.is_rtl()),
            (&mut y, span(port.y, port.height), false),
        ] {
            let whole = *shown;
            *shown = (whole.0.clamp(port.0, port.1), whole.1.clamp(port.0, port.1));
            let (length, room) = (whole.1 - whole.0, port.1 - port.0);
            if *scrolls && shown.1 - shown.0 != length.min(room) {
                return Err(
                    format!("container {depth} shows {shown:?} of {whole:?} in {port:?}").into()
                );
            }
            let start = if from_end { whole.1 == port.1 } else { whole.0 == port.0 };
            if *scrolls && length > room && !start {
                return Err(format!(
                    "container {depth} shows {whole:?} in {port:?} not from its start"
                )
                .into());
            }
        }
        if x.0 == x.1 || y.0 == y.1 {
            // Nothing of it is left to show, wherever that is.
            return if seen.width == 0 || seen.height == 0 {
                Ok(())
            } else {
                Err(format!("{seen:?} is seen past container {depth}").into())
            };
        }
    }
    if (span(seen.x, seen.width), span(seen.y, seen.height)) == (x, y) {
        Ok(())
    } else {
        Err(format!("{seen:?} is seen, not {x:?} by {y:?}").into())
    }
}
