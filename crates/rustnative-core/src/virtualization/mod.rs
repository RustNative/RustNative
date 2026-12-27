//! Showing a list of a hundred thousand items with a screenful of native
//! objects.
//!
//! # What virtualization is here
//!
//! A virtual list is **not a second list runtime**. It is an ordinary
//! container node ([`crate::Node::virtual_list`] builds a scrollable
//! [`Column`](crate::Node::column) or [`Row`](crate::Node::row)) carrying
//! one extra piece of information: how many items it *logically* has. Its
//! children are the window of items currently realized, each tagged with
//! its item index by [`Node::with_item_index`](crate::Node::with_item_index).
//! Everything else — identity, diffing, layout, native object recycling,
//! scrolling, accessibility — is the machinery that was already there.
//!
//! ```text
//!   item_count: 100_000          the list says how long it is
//!          │
//!          ▼
//!   ExtentCache                  where each item starts, measured or estimated
//!          │
//!          ▼
//!   VirtualRange::compute        which items the viewport needs right now
//!          │
//!          ▼
//!   Event::VisibleRangeChanged   the component renders that window of items
//! ```
//!
//! # What scrolling costs
//!
//! Scrolling inside a range costs nothing: the backend moves the container's
//! content window and no component is asked for anything (see
//! `rustnative_windows::native::rendering::scrolling`). Only crossing a range
//! boundary reaches the component, as one
//! [`Event::VisibleRangeChanged`](crate::Event::VisibleRangeChanged), and
//! only the items that entered or left the range are inserted or removed.
//! On Windows those insertions reuse the native windows the removals freed,
//! so a list scrolled from end to end creates a screenful of controls once.
//!
//! # Lists longer than a coordinate
//!
//! A host places its objects by `i32` coordinates, and draws some of them
//! through `f32`. A list can be longer than either holds, so its items are
//! placed from an origin near where it is scrolled
//! ([`LayoutResult::origin`](crate::LayoutResult::origin)), which layout moves
//! along with it whatever items are realized, and an offset into the whole
//! content ([`ScrollOffset`](crate::ScrollOffset)) becomes a coordinate only
//! through it. That costs a screenful of objects placed again about once in a
//! million pixels, and nothing per item.
//!
//! # Placement, padding, and gaps
//!
//! Items are laid end to end from the start of the list's content, each at
//! [`ExtentCache::offset_of`] along the list's axis and filling it across.
//! A virtual list therefore ignores the container padding and gap an
//! ordinary column would apply: those would have to be folded into every
//! offset computation and every hit test. An item that wants space around
//! it gives itself a margin: an item's slot along the axis is its box plus
//! that margin, as in an ordinary column or row, and the slot is what the
//! offsets sum.
//!
//! **Migration note:** the margin used to be ignored along the axis (an
//! estimated item's measured extent was its bare box, and every item sat at
//! its offset with no leading margin). An item's margin now moves it and
//! every item after it, and with [`ItemExtent::Fixed`]`(n)` a margined
//! item's box is `n` less its margin. A list that relied on the old
//! behaviour drops the margin or adds it to `n`. [`crate::Node::virtual_list`] builds a
//! container style with neither, so what is drawn matches what is
//! computed.

mod lists;

pub use lists::{VirtualLists, index_of, item_at};

pub use crate::extents::{
    Axis, ExtentCache, ItemExtent, ScrollAnchor, VirtualListStyle, VirtualRange,
};
