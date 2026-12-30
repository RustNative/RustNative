//! Platform-independent layout: geometry, per-node constraints, intrinsic
//! measurement, and the layout engine itself.
//!
//! This is one of the clearest "feature module" boundaries in the crate
//! (see the standards audit's P1.21/P2.22 findings): everything here is
//! pure data and pure computation over a [`crate::reconcile::TreeSnapshot`].
//! Nothing in this module knows about components, effects, scheduling, or
//! any platform — a platform backend consumes [`engine::LayoutResult`] and
//! applies it to native objects, but this module never reaches back toward
//! the platform.
//!
//! The values it reads and writes ([`Rect`], [`Constraints`],
//! [`LayoutStyle`], ...) are defined apart from the engine, above the node
//! tree that carries them, and re-exported here at their public paths.

mod directions;
mod engine;
mod measure;

pub use crate::geometry::{
    Alignment, ColumnStyle, Constraints, ContentSize, EdgeInsets, GridPlacement, GridStyle,
    LayoutDirection, LayoutStyle, Margin, Overflow, Point, Rect, RowStyle, ScrollOffset,
    ScrollPort, Size, SizeMode, Track, content_clip, scroll_into_view,
};
pub use directions::Directions;
pub use engine::{LayoutCache, LayoutEngine, LayoutInvalidation, LayoutResult, MeasuredItem};
pub use measure::{DefaultIntrinsicMeasurer, IntrinsicMeasurer};
