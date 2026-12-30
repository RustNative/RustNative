//! Sizes, places, and what a node says about its own: the values layout
//! reads and writes, apart from the engine that computes them.
//!
//! The plain value types are defined in the `no_std` crate
//! `rustnative-types`, so targets without an operating system can share
//! them. The public paths of everything here are the crate root and
//! [`crate::layout`].

mod constraints;
mod grid;
mod scroll;
mod viewport;

pub(crate) use constraints::ResolvedContainerStyle;
pub use constraints::{ColumnStyle, Constraints, LayoutStyle, RowStyle};
pub use grid::{GridPlacement, GridStyle, Track};
pub(crate) use grid::{Spanning, follow_content, place, size_tracks};
pub use rustnative_types::geometry::{
    Alignment, EdgeInsets, LayoutDirection, Margin, Overflow, Point, Rect, Size, SizeMode,
};
pub use scroll::{ContentSize, ScrollOffset};
pub(crate) use scroll::{HOST_LENGTH, MAX_LENGTH, beyond_place, origin_near, place_from};
pub use viewport::{ScrollPort, content_clip, scroll_into_view};
