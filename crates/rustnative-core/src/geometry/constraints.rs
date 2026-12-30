//! Per-node layout parameters: size constraints and container styling.

use super::{Alignment, EdgeInsets, Margin, Overflow, SizeMode};

/// Min/max size bounds for a node's layout.
///
/// Fields are private and every constructor/setter enforces
/// `0 <= min <= max` (when a max is set), so an invalid `Constraints` (for
/// example `max_width < min_width`) can never be constructed at all, rather
/// than being silently re-clamped at every place a value is measured against
/// it. This is the model this crate follows wherever a type's fields carry a
/// real invariant — contrast with the plain data carriers in
/// `rustnative_types::geometry`, which have none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(from = "ConstraintsRepr")]
pub struct Constraints {
    min_width: i32,
    max_width: Option<i32>,
    min_height: i32,
    max_height: Option<i32>,
}

/// The wire form of [`Constraints`], rebuilt through its setters so a
/// transmitted value cannot break the `min <= max` invariant, and a negative
/// one is 0.
#[derive(serde::Deserialize)]
struct ConstraintsRepr {
    min_width: i32,
    max_width: Option<i32>,
    min_height: i32,
    max_height: Option<i32>,
}

impl From<ConstraintsRepr> for Constraints {
    fn from(repr: ConstraintsRepr) -> Self {
        let bound = |stored: i32| u32::try_from(stored).unwrap_or(0);
        let mut constraints = Self::new()
            .with_min_width(bound(repr.min_width))
            .with_min_height(bound(repr.min_height));
        if let Some(max) = repr.max_width {
            constraints = constraints.with_max_width(bound(max));
        }
        if let Some(max) = repr.max_height {
            constraints = constraints.with_max_height(bound(max));
        }
        constraints
    }
}

impl Constraints {
    /// Creates unconstrained bounds (`min == 0`, no `max`).
    #[must_use]
    pub const fn new() -> Self {
        Self { min_width: 0, max_width: None, min_height: 0, max_height: None }
    }

    /// Sets the minimum width, held at `i32::MAX`; raises the
    /// maximum width to match if it would otherwise fall below the new
    /// minimum.
    #[must_use]
    pub const fn with_min_width(mut self, value: u32) -> Self {
        self.min_width = SizeMode::px(value);
        self.max_width = raise_to(self.max_width, self.min_width);
        self
    }

    /// Sets the maximum width, held at `i32::MAX` and no lower than
    /// the current minimum width.
    #[must_use]
    pub const fn with_max_width(mut self, value: u32) -> Self {
        let value = SizeMode::px(value);
        self.max_width = Some(if value > self.min_width { value } else { self.min_width });
        self
    }

    /// Sets the minimum height, held at `i32::MAX`; raises the
    /// maximum height to match if it would otherwise fall below the new
    /// minimum.
    #[must_use]
    pub const fn with_min_height(mut self, value: u32) -> Self {
        self.min_height = SizeMode::px(value);
        self.max_height = raise_to(self.max_height, self.min_height);
        self
    }

    /// Sets the maximum height, held at `i32::MAX` and no lower
    /// than the current minimum height.
    #[must_use]
    pub const fn with_max_height(mut self, value: u32) -> Self {
        let value = SizeMode::px(value);
        self.max_height = Some(if value > self.min_height { value } else { self.min_height });
        self
    }

    /// Returns the minimum width.
    #[must_use]
    pub const fn min_width(&self) -> i32 {
        self.min_width
    }

    /// Returns the maximum width, if set.
    #[must_use]
    pub const fn max_width(&self) -> Option<i32> {
        self.max_width
    }

    /// Returns the minimum height.
    #[must_use]
    pub const fn min_height(&self) -> i32 {
        self.min_height
    }

    /// Returns the maximum height, if set.
    #[must_use]
    pub const fn max_height(&self) -> Option<i32> {
        self.max_height
    }

    /// Clamps `value` into `[min_width, max_width]`.
    #[must_use]
    pub const fn clamp_width(self, value: i32) -> i32 {
        let value = if value < self.min_width { self.min_width } else { value };
        match self.max_width {
            // Invariant established by the constructors above:
            // `max_width >= min_width` always holds here, so no defensive
            // re-clamp of `max` against `min` is needed at this use site.
            Some(max) if value > max => max,
            _ => value,
        }
    }

    /// Clamps `value` into `[min_height, max_height]`.
    #[must_use]
    pub const fn clamp_height(self, value: i32) -> i32 {
        let value = if value < self.min_height { self.min_height } else { value };
        match self.max_height {
            Some(max) if value > max => max,
            _ => value,
        }
    }
}

const fn raise_to(max: Option<i32>, min: i32) -> Option<i32> {
    match max {
        Some(max) if max < min => Some(min),
        other => other,
    }
}

/// A node's own sizing, margin, alignment, and constraints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LayoutStyle {
    /// How this node's width is determined.
    pub width: SizeMode,
    /// How this node's height is determined.
    pub height: SizeMode,
    /// Space reserved outside this node's border, on each edge; a negative
    /// one pulls the node over what is beside it.
    pub margin: Margin,
    /// This node's own cross-axis alignment override, if any, taking
    /// precedence over its parent container's `align_items`.
    pub align_self: Option<Alignment>,
    /// Min/max size bounds applied after `width`/`height` are resolved.
    pub constraints: Constraints,
    /// This node's layout direction, overriding the one it inherits: how
    /// a subtree of one script is embedded in a screen of another. `None`
    /// inherits from the parent, and the window root from the
    /// environment's [`crate::keys::LAYOUT_DIRECTION`].
    pub direction: Option<super::LayoutDirection>,
    /// Where this node goes in a parent grid (see [`crate::Node::grid`]);
    /// ignored by every other container.
    pub grid: Option<super::GridPlacement>,
}

impl Default for LayoutStyle {
    fn default() -> Self {
        Self {
            width: SizeMode::Fill,
            height: SizeMode::Auto,
            margin: Margin::default(),
            align_self: None,
            constraints: Constraints::default(),
            direction: None,
            grid: None,
        }
    }
}

impl LayoutStyle {
    /// Creates a layout style with the default width/height modes, no
    /// margin, no self-alignment override, and unconstrained bounds.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            width: SizeMode::Fill,
            height: SizeMode::Auto,
            margin: Margin::all(0),
            align_self: None,
            constraints: Constraints::new(),
            direction: None,
            grid: None,
        }
    }

    /// Sets the width mode.
    #[must_use]
    pub const fn width(mut self, width: SizeMode) -> Self {
        self.width = width;
        self
    }

    /// Sets the height mode.
    #[must_use]
    pub const fn height(mut self, height: SizeMode) -> Self {
        self.height = height;
        self
    }

    /// Sets the margin: a [`Margin`], or [`EdgeInsets`] where none of it is
    /// negative.
    #[must_use]
    pub fn margin(mut self, margin: impl Into<Margin>) -> Self {
        self.margin = margin.into();
        self
    }

    /// Sets this node's cross-axis self-alignment override.
    #[must_use]
    pub const fn align_self(mut self, alignment: Alignment) -> Self {
        self.align_self = Some(alignment);
        self
    }

    /// Sets the size constraints.
    #[must_use]
    pub const fn constraints(mut self, constraints: Constraints) -> Self {
        self.constraints = constraints;
        self
    }

    /// Places this node in its parent grid (see [`crate::Node::grid`]).
    #[must_use]
    pub const fn grid(mut self, placement: super::GridPlacement) -> Self {
        self.grid = Some(placement);
        self
    }

    /// Sets this node's layout direction, overriding the inherited one.
    #[must_use]
    pub const fn direction(mut self, direction: super::LayoutDirection) -> Self {
        self.direction = Some(direction);
        self
    }
}

/// A macro-free way to keep [`ColumnStyle`] and [`RowStyle`] — the two
/// axis-specific container styles — from drifting apart, without going as
/// far as merging them into one type and losing the "this is a column vs.
/// this is a row" distinction the rest of the layout/reconciliation code
/// relies on ([`crate::node::Node::column`] vs.
/// [`crate::node::Node::row`]).
macro_rules! container_style {
    ($name:ident) => {
        /// Padding, gap, and cross-axis alignment for a container node along
        /// one axis (see [`ColumnStyle`]/[`RowStyle`]).
        #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
        pub struct $name {
            /// Space reserved between this container's border and its
            /// children, on each edge.
            pub padding: EdgeInsets,
            /// Space reserved between adjacent children along the main
            /// axis; never negative, as in CSS.
            #[serde(with = "rustnative_types::as_i32")]
            pub gap: u32,
            /// How children are aligned along the cross axis.
            pub align_items: Alignment,
            /// How content that exceeds this container's bounds is
            /// handled.
            pub overflow: Overflow,
        }

        impl Default for $name {
            fn default() -> Self {
                Self {
                    padding: EdgeInsets::all(24),
                    gap: 12,
                    align_items: Alignment::Stretch,
                    overflow: Overflow::Clip,
                }
            }
        }

        impl $name {
            /// Creates a container style with the default padding, gap,
            /// alignment, and overflow behavior.
            pub const fn new() -> Self {
                Self {
                    padding: EdgeInsets { top: 24, end: 24, bottom: 24, start: 24 },
                    gap: 12,
                    align_items: Alignment::Stretch,
                    overflow: Overflow::Clip,
                }
            }

            /// Sets the padding.
            #[must_use]
            pub const fn padding(mut self, padding: EdgeInsets) -> Self {
                self.padding = padding;
                self
            }

            /// Sets the gap between children.
            #[must_use]
            pub const fn gap(mut self, gap: u32) -> Self {
                self.gap = gap;
                self
            }

            /// Sets the cross-axis alignment of children.
            #[must_use]
            pub const fn align_items(mut self, alignment: Alignment) -> Self {
                self.align_items = alignment;
                self
            }

            /// Sets the overflow behavior.
            #[must_use]
            pub const fn overflow(mut self, overflow: Overflow) -> Self {
                self.overflow = overflow;
                self
            }
        }
    };
}

container_style!(ColumnStyle);
container_style!(RowStyle);

/// The resolved container layout parameters the layout engine's
/// axis-generic helpers need. Grouping `padding`/`gap`/`align_items` here
/// (rather than passing each positionally) removes an argument-order
/// footgun between two same-typed `i32`/`Alignment` parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResolvedContainerStyle {
    /// In the signed lengths layout counts in, held at `i32::MAX`.
    pub(crate) padding: Margin,
    pub(crate) gap: i32,
    pub(crate) align_items: Alignment,
    /// Whether what does not fit is scrolled to.
    pub(crate) scrolls: bool,
}

impl From<ColumnStyle> for ResolvedContainerStyle {
    fn from(style: ColumnStyle) -> Self {
        let ColumnStyle { padding, gap, align_items, overflow } = style;
        let scrolls = overflow == Overflow::Scroll;
        Self { padding: padding.into(), gap: SizeMode::px(gap), align_items, scrolls }
    }
}

impl From<RowStyle> for ResolvedContainerStyle {
    fn from(style: RowStyle) -> Self {
        let RowStyle { padding, gap, align_items, overflow } = style;
        let scrolls = overflow == Overflow::Scroll;
        Self { padding: padding.into(), gap: SizeMode::px(gap), align_items, scrolls }
    }
}

/// For every value there is, not for a sample (gap E.6): run by
/// `cargo kani -p rustnative-core`.
#[cfg(kani)]
mod proofs {
    use super::Constraints;

    /// One more setter, any of the four, with any value.
    fn set(to: Constraints) -> Constraints {
        let value = kani::any();
        match kani::any::<u8>() % 4 {
            0 => to.with_min_width(value),
            1 => to.with_max_width(value),
            2 => to.with_min_height(value),
            _ => to.with_max_height(value),
        }
    }

    fn holds(min: i32, max: Option<i32>) -> bool {
        0 <= min && max.is_none_or(|max| min <= max)
    }

    /// Any constraints for which the invariant holds.
    fn any() -> Constraints {
        let any = Constraints {
            min_width: kani::any(),
            max_width: kani::any(),
            min_height: kani::any(),
            max_height: kani::any(),
        };
        kani::assume(holds(any.min_width, any.max_width) && holds(any.min_height, any.max_height));
        any
    }

    /// `0 <= min <= max` holds at the start and after each setter, so after
    /// any number of them.
    #[kani::proof]
    fn every_setter_keeps_the_least_under_the_most() {
        for next in [Constraints::new(), set(any())] {
            assert!(holds(next.min_width, next.max_width));
            assert!(holds(next.min_height, next.max_height));
        }
    }

    /// A clamped value is within the bounds, and one that was is unchanged.
    #[kani::proof]
    fn clamping_ends_within_the_bounds_and_moves_nothing_that_was() {
        let (bounds, value) = (any(), kani::any());
        for (min, max, clamped) in [
            (bounds.min_width, bounds.max_width, bounds.clamp_width(value)),
            (bounds.min_height, bounds.max_height, bounds.clamp_height(value)),
        ] {
            let within = |value: i32| min <= value && max.is_none_or(|max| value <= max);
            assert!(within(clamped));
            assert!(!within(value) || clamped == value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constraints_cannot_represent_max_below_min() {
        let constraints = Constraints::new().with_min_width(100).with_max_width(10);
        assert_eq!(constraints.min_width(), 100);
        assert_eq!(constraints.max_width(), Some(100));

        let constraints = Constraints::new().with_max_width(10).with_min_width(100);
        assert_eq!(constraints.max_width(), Some(100));
    }

    #[test]
    fn a_negative_bound_that_was_stored_is_nothing_and_the_largest_is_layouts() {
        let stored = r#"{"min_width":-5,"max_width":null,"min_height":0,"max_height":-1}"#;
        let constraints: Constraints = serde_json::from_str(stored).unwrap();
        assert_eq!(constraints, Constraints::new().with_max_height(0));
        let largest = Constraints::new().with_min_width(u32::MAX).with_max_height(u32::MAX);
        assert_eq!((largest.min_width(), largest.max_height()), (i32::MAX, Some(i32::MAX)));
    }
}
