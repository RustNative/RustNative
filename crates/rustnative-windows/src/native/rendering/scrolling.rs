//! Scroll offsets and the viewport transform that realizes them.
//!
//! Scrolling is deliberately *not* part of layout. A scrollable container
//! is realized as two nested native windows — a fixed-size viewport and a
//! content host sized to the full content — and scrolling moves only the
//! content host inside the viewport. That keeps a scroll a pure native
//! transform: no component rerender, no reconciliation, no layout pass, no
//! matter how far or how fast the person scrolls.
//!
//! Win32 keeps a child window's place in 16 bits: `SetWindowPos` holds a
//! coordinate at 32 767 device pixels without saying so. The content host
//! therefore begins at a *base* near where the container is scrolled, and
//! not at the start of its content ([`ScrollState::base`]): its children are
//! placed from there, and placed again on the rare scroll that moves it.
//!
//! What is itself longer than that is a container, too, and one that need not
//! scroll: a column of two thousand rows in a scrolled one. Its window leaves
//! out the part before its parent's base ([`Part::cut`]), and its content
//! host begins there as well, so that what lies in it is near again, however
//! deep. All of it follows from the parent's base, and so a scroll still
//! moves one window, but for the rare one that moves the base.
//!
//! This module owns the state that makes that work (where each container is
//! scrolled to, and how far it *can* scroll) and nothing else. It knows
//! about `HWND`s and `NodeId`s but not about controls, styles, or the
//! component tree — see this subsystem's `mod.rs` for why the boundary is
//! drawn here.

use std::collections::HashMap;

use rustnative_core::{ContentSize, NodeId, Point, Rect, ScrollOffset, Size};

use super::super::dpi::BASELINE_DPI;

/// Converts a Win32 `RECT`-derived dimension (`i32`, and documented by
/// every caller here to already be non-negative in the cases that matter)
/// to the unsigned `Size`/scroll-range representation this framework's
/// layout types use. A negative input — which should not occur for a real
/// window's client-area dimensions — is treated defensively as zero rather
/// than panicking or wrapping.
#[expect(clippy::cast_sign_loss, reason = "negative values are clamped to zero first")]
pub(crate) fn dimension_to_u32(value: i32) -> u32 {
    value.max(0) as u32
}

/// The inverse of [`dimension_to_u32`]: saturates at `i32::MAX` rather than
/// wrapping if a `u32` dimension from this framework's layout types
/// somehow exceeded it, which no real window or scroll range legitimately
/// does.
pub(crate) fn dimension_to_i32(value: u32) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

/// How finely a content host's base moves, in logical pixels: at most 8192
/// device pixels, so that what is in view is less than two of these from it
/// and 16 bits reach as far again past that. A multiple of 96, which is a
/// whole number of device pixels at every DPI: moving the base moves nothing
/// on the screen, as `rect_to_device` rounds the same on both sides of it.
fn base_step(dpi: u32) -> i32 {
    let dpi = if dpi == 0 { BASELINE_DPI } else { dpi };
    dimension_to_i32((8192 / dpi).max(1) * BASELINE_DPI)
}

/// The multiple of 96 at or below `length`, which is no less than 0: a whole
/// number of device pixels at every DPI.
fn whole(length: i32) -> i32 {
    let baseline = dimension_to_i32(BASELINE_DPI);
    length / baseline * baseline
}

/// How far a window reaches, in logical pixels: 32 767 device pixels, the
/// most that Windows keeps of a place.
fn reach(dpi: u32) -> i32 {
    let dpi = if dpi == 0 { BASELINE_DPI } else { dpi };
    dimension_to_i32((32_767 / dpi).max(1) * BASELINE_DPI)
}

/// How finely the content host moves of a container that is scrolled inside
/// `depth` others that are too long to be one window: each adds up to two
/// steps to how far from its host's start what is in view may be. An eighth
/// each time: together they stay below 2.8 of the first.
fn step_at(dpi: u32, depth: u8) -> i32 {
    whole(base_step(dpi) >> (3 * u32::from(depth.min(8)))).max(dimension_to_i32(BASELINE_DPI))
}

/// Of a container's window on one axis: how much of the container's start it
/// leaves out, and how long it is, for one `length` long that lies `start`
/// from where its parent's content host begins.
///
/// One that is not `long` is its window. A cut end is out of sight: what is
/// in view begins half a step from the parent's base, or at the start.
fn part(start: i32, length: i32, long: bool, reach: i32) -> (i32, i32) {
    if !long {
        return (0, length);
    }
    let cut = whole(start.saturating_neg().clamp(0, length));
    let from = start.saturating_add(cut).max(0);
    (cut, (length - cut).min(reach.saturating_sub(from)).max(0))
}

/// The part of a container that its window is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Part {
    /// How far from the container's start its window begins, a whole number
    /// of device pixels.
    cut: Point,
    /// How large its window is.
    size: Size,
    /// How many scrolled containers too long for a window are around it, on
    /// each axis, one that is a window by itself starting anew.
    depth: [u8; 2],
}

/// Where a content host begins that is scrolled `from` pixels past its
/// container's origin and began at `base`: where it was, unless that is now
/// too far from `from` or less than half a step before it.
fn base_near(base: i32, from: i32, step: i32) -> i32 {
    let lead = if base == 0 { 0 } else { step / 2 };
    if (lead..2 * step).contains(&from.saturating_sub(base)) {
        return base;
    }
    (from / step * step).saturating_sub(step).max(0)
}

/// Per-container scroll state: how far each scrollable container is
/// scrolled, how far it may scroll, and how large its content is.
#[derive(Debug, Default)]
pub(crate) struct ScrollState {
    offsets: HashMap<NodeId, ScrollOffset>,
    ranges: HashMap<NodeId, ContentSize>,
    /// Where each virtual list's children are placed from, unless it is the
    /// start of the content: where its content host begins
    /// (`LayoutResult::origin`).
    origins: HashMap<NodeId, ScrollOffset>,
    /// How large each content host is (`LayoutResult::host_size`).
    host_sizes: HashMap<NodeId, Size>,
    /// How far past its origin each content host begins, unless it is there.
    bases: HashMap<NodeId, Point>,
    /// The part of each container that its window is, where that is not all
    /// of it, or what is around it matters ([`Part::depth`]).
    parts: HashMap<NodeId, Part>,
    /// The `depth` of what lies in each container, unless it is 0.
    depths: HashMap<NodeId, [u8; 2]>,
    /// The window's DPI: offsets and extents are logical, and are converted
    /// to device pixels where the content host is moved (`native::dpi`).
    dpi: u32,
}

impl ScrollState {
    /// Records the window's DPI, which [`Self::host`] converts by.
    pub(crate) const fn set_dpi(&mut self, dpi: u32) {
        self.dpi = dpi;
    }

    /// Replaces the ranges a layout pass just produced, then reconciles
    /// existing offsets against them.
    ///
    /// Offsets survive layout rather than being recomputed by it: they are
    /// runtime viewport state, not layout output, so a relayout caused by
    /// (say) a text change must not jump a scrolled container back to the
    /// top. They are clamped to the new ranges instead, and dropped
    /// entirely for containers that are gone or no longer scrollable.
    ///
    /// A render adopts only what layout changed (`adopt_changes`); the
    /// whole replacement is the reference its tests read.
    #[cfg(test)]
    pub(crate) fn adopt_layout(
        &mut self,
        ranges: HashMap<NodeId, ContentSize>,
        still_present: impl Fn(NodeId) -> bool,
    ) {
        self.ranges = ranges;
        self.offsets.retain(|id, _| still_present(*id));
        for (id, offset) in &mut self.offsets {
            *offset = offset.within(self.ranges.get(id).copied().unwrap_or_default());
        }
    }

    /// Adopts a layout pass's ranges, as `adopt_layout` does, and its
    /// content hosts, for the containers `ids` names alone — those a layout
    /// pass laid out or removed (L3-F30). One that no longer scrolls has no
    /// range ([`rustnative_core::LayoutResult::scroll_ranges`]) and is back at
    /// its start, for nobody could scroll it there.
    pub(crate) fn adopt_changes<'a>(
        &mut self,
        result: &rustnative_core::LayoutResult,
        ids: impl IntoIterator<Item = &'a NodeId>,
        still_present: impl Fn(NodeId) -> bool,
    ) {
        for id in ids {
            match result.scroll_ranges.get(id) {
                Some(range) => self.ranges.insert(*id, *range),
                None => self.ranges.remove(id),
            };
            let origin = result.origin(*id);
            if origin == ScrollOffset::default() {
                self.origins.remove(id);
            } else {
                self.origins.insert(*id, origin);
            }
            if result.content_sizes.contains_key(id) {
                self.host_sizes.insert(*id, result.host_size(*id, origin));
            } else {
                self.host_sizes.remove(id);
            }
            if !still_present(*id) {
                self.offsets.remove(id);
                self.bases.remove(id);
                self.parts.remove(id);
                self.depths.remove(id);
                continue;
            }
            let range = self.range(*id);
            if let Some(offset) = self.offsets.get_mut(id) {
                *offset = offset.within(range);
            }
        }
    }

    /// This container's current scroll offset, defaulting to the origin.
    pub(crate) fn offset(&self, id: NodeId) -> ScrollOffset {
        self.offsets.get(&id).copied().unwrap_or_default()
    }

    /// How far this container scrolls.
    pub(crate) fn range(&self, id: NodeId) -> ContentSize {
        self.ranges.get(&id).copied().unwrap_or_default()
    }

    /// The place in this container's content its children count from.
    pub(crate) fn origin(&self, id: NodeId) -> ScrollOffset {
        self.origins.get(&id).copied().unwrap_or_default()
    }

    /// How far past [`Self::origin`] this container's content host begins:
    /// what its children's rectangles are placed less.
    pub(crate) fn base(&self, id: NodeId) -> Point {
        self.bases.get(&id).copied().unwrap_or_default()
    }

    /// The part of the container `id` that its window is to be, which lies at
    /// `rect` from where the content host of `parent` begins: a rectangle
    /// from there, too. [`Self::settle`] places what is in it by the same.
    pub(crate) fn place(&mut self, id: NodeId, parent: Option<NodeId>, rect: Rect) -> Rect {
        let around = parent.and_then(|parent| self.depths.get(&parent)).copied();
        let around = around.unwrap_or_default();
        // One no longer than this cannot be out of reach by itself.
        let (short, reach) = (base_step(self.dpi) / 2, reach(self.dpi));
        let long = [rect.width > short, rect.height > short];
        let (left, width) = part(rect.x, rect.width, long[0], reach);
        let (top, height) = part(rect.y, rect.height, long[1], reach);
        let size = Rect::new(0, 0, width, height).size();
        let depth = [0, 1].map(|axis: usize| if long[axis] { around[axis] } else { 0 });
        let part = Part { cut: Point::new(left, top), size, depth };
        if size == rect.size() && depth == [0, 0] {
            self.parts.remove(&id);
        } else {
            self.parts.insert(id, part);
        }
        Rect::new(rect.x.saturating_add(left), rect.y.saturating_add(top), width, height)
    }

    /// Puts `id` at `offset`, clamped to its scroll range, and reports
    /// whether the offset actually changed.
    ///
    /// Used by scroll anchoring, which computes where a container has to be
    /// for the item a person is looking at to stay where it is (see
    /// `rendering::virtual_list`).
    pub(crate) fn scroll_to(&mut self, id: NodeId, offset: ScrollOffset) -> bool {
        let next = offset.within(self.range(id));
        if next == self.offset(id) {
            return false;
        }
        self.offsets.insert(id, next);
        true
    }

    /// Moves `id` by `(delta_x, delta_y)`, clamped to its scroll range,
    /// and reports whether the offset actually changed.
    pub(crate) fn scroll_by(&mut self, id: NodeId, delta_x: i32, delta_y: i32) -> bool {
        self.scroll_to(id, self.offset(id).scrolled_by(delta_x, delta_y))
    }

    /// The size the content host should be given for `id`: that of what it
    /// holds from its base on, as far as a window reaches, never smaller than
    /// the window it sits in, `part`.
    ///
    /// Falling back to the viewport rectangle when no content size was
    /// recorded keeps a container that has not been measured yet from
    /// collapsing its children to nothing.
    fn content_extent(&self, id: NodeId, viewport: Rect, part: Part) -> (i32, i32) {
        let content = self.host_sizes.get(&id).copied().unwrap_or_else(|| viewport.size());
        let (base, reach) = (self.base(id), reach(self.dpi));
        let extent = |content, base, window| {
            let left = dimension_to_i32(content).saturating_sub(base).min(reach);
            left.max(dimension_to_i32(window))
        };
        (
            extent(content.width, base.x, part.size.width),
            extent(content.height, base.y, part.size.height),
        )
    }

    /// Settles where the content host of the container `id`, laid out as large
    /// as `viewport`, begins now ([`Self::base`]).
    ///
    /// Reports whether that is elsewhere, or what is in it is placed by
    /// another step, in which case the caller places the container's children
    /// again.
    #[must_use]
    pub(crate) fn settle(&mut self, id: NodeId, viewport: Rect) -> bool {
        let part = self.part(id, viewport);
        let shift = self.offset(id).shift(self.origin(id));
        let before = self.base(id);
        // Counted from where its window begins.
        let near = |before: i32, cut: i32, shift: i32, depth| {
            let before = before.saturating_sub(cut).max(0);
            cut.saturating_add(base_near(before, shift.saturating_neg(), step_at(self.dpi, depth)))
        };
        let base = Point::new(
            near(before.x, part.cut.x, shift.x, part.depth[0]),
            near(before.y, part.cut.y, shift.y, part.depth[1]),
        );
        let range = self.range(id);
        let scrolls = [range.width > 0, range.height > 0];
        let inside =
            [0, 1].map(|axis: usize| part.depth[axis].saturating_add(u8::from(scrolls[axis])));
        let around =
            if inside == [0, 0] { self.depths.remove(&id) } else { self.depths.insert(id, inside) };
        if base == Point::default() {
            self.bases.remove(&id);
        } else {
            self.bases.insert(id, base);
        }
        base != before || around.unwrap_or_default() != inside
    }

    /// The part of the container `id` that its window is: all of it, unless
    /// [`Self::place`] said otherwise.
    fn part(&self, id: NodeId, viewport: Rect) -> Part {
        let all = || Part { cut: Point::default(), size: viewport.size(), depth: [0, 0] };
        self.parts.get(&id).copied().unwrap_or_else(all)
    }

    /// How large the window of the container `id` is, laid out as large as
    /// `viewport` ([`Self::place`]).
    pub(crate) fn window_size(&self, id: NodeId, viewport: Rect) -> Size {
        self.part(id, viewport).size
    }

    /// Where `id`'s content host is to be in its window, in device pixels, by
    /// how far it is scrolled and where it begins ([`Self::settle`]).
    ///
    /// Only the content host moves; the viewport, laid out as large as
    /// `viewport`, stays exactly where it is ([`Self::place`]). That is what
    /// makes a scroll invisible to the rest of the framework.
    pub(crate) fn host(&self, id: NodeId, viewport: Rect) -> Rect {
        let part = self.part(id, viewport);
        let (shift, base) = (self.offset(id).shift(self.origin(id)), self.base(id));
        let from_window = |shift: i32, base: i32, cut: i32| shift.saturating_add(base - cut);
        let (width, height) = self.content_extent(id, viewport, part);
        let to_device = |value: i32| super::super::dpi::to_device(value, self.dpi);
        Rect::new(
            to_device(from_window(shift.x, base.x, part.cut.x)),
            to_device(from_window(shift.y, base.y, part.cut.y)),
            to_device(width),
            to_device(height),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_with_range(id: NodeId, range: ContentSize) -> ScrollState {
        let mut state = ScrollState::default();
        state.adopt_layout(HashMap::from([(id, range)]), |_| true);
        state
    }

    /// A long container's window begins and ends out of sight, on a whole
    /// device pixel, and where 16 bits reach, wherever its container is
    /// scrolled to and however many are around it; a short one is its window.
    #[test]
    fn the_part_of_a_container_that_is_its_window_holds_what_is_in_view() {
        for dpi in [0, 96, 120, 144, 168, 192, 288, 384, 480] {
            let reach = reach(dpi);
            let device = |value| super::super::super::dpi::to_device(value, dpi);
            assert!(device(reach) <= i32::from(i16::MAX), "{dpi}");
            assert_eq!(part(-90_000, 300, false, reach), (0, 300), "a short one is its window");
            assert_eq!(part(20, 3_000, true, reach), (0, 3_000), "and one that all is near");
            // What is in view begins no further than this from a host's start,
            // the steps of all that is around it together.
            let steps = (0..8).map(|depth| 2 * step_at(dpi, depth)).sum::<i32>();
            // As tall a screen as there is, in device pixels.
            let screen = 8_192 / device(96).max(1) * 96;
            assert!(steps + screen <= reach, "{dpi}: {steps} and {screen} are past {reach}");
            for length in [5_000, 40_000, 2_000_000] {
                for start in (-length - 500..steps).step_by(977) {
                    let (cut, long) = part(start, length, true, reach);
                    assert_eq!(cut % 96, 0, "a whole number of device pixels");
                    assert!((0..=length).contains(&cut) && long >= 0 && cut + long <= length);
                    assert!(long <= reach, "{dpi}: {length} at {start}: a window {long} long");
                    assert!(device(start + cut) + device(long) <= i32::from(i16::MAX));
                    // It leaves out nothing between the host's start and what
                    // is in view.
                    let (from, to) = (start.max(0), (start + length).min(steps + screen));
                    let there = start + cut <= from && start + cut + long >= to;
                    assert!(to <= from || there, "{dpi}: {length} at {start}: {cut}, {long}");
                }
            }
        }
    }

    /// Whatever is in view is placed where 16 bits reach, at every scale,
    /// and a person who scrolls to and fro does not move the base each time.
    #[test]
    fn a_content_host_begins_near_where_it_is_scrolled() {
        for dpi in [0, 96, 120, 144, 168, 192, 288, 384, 480] {
            let step = base_step(dpi);
            let device = |value| super::super::super::dpi::to_device(value, dpi);
            assert_eq!(step % 96, 0, "a whole number of device pixels at {dpi}");
            let mut base = 0;
            for from in (0..20 * step).chain((0..20 * step).rev()).step_by(100) {
                base = base_near(base, from, step);
                assert!((0..=from).contains(&base), "{from} at {dpi}");
                assert!(device(from - base) <= 16_384, "{from} at {dpi} is out of reach");
                assert!(base == 0 || from - base >= step / 2, "{from} at {dpi}: no room above");
            }
            assert_eq!(base, 0, "back at the start");
            let moved = base_near(0, 2 * step, step);
            assert_eq!(moved, step);
            assert_eq!(base_near(moved, 2 * step - 1, step), moved, "it stays on the way back");
            assert_eq!(base_near(1 << 20, 5, step), 0, "a jump to the start");
        }
    }

    // L3-F43: an offset stopped at 2^31 pixels.
    #[test]
    fn a_range_longer_than_a_coordinate_is_scrolled_to_its_end() {
        let id = NodeId::from_key("list");
        let mut state = state_with_range(id, ContentSize::new(0, 5_000_000_000));
        for _ in 0..3 {
            state.scroll_by(id, 0, i32::MAX);
        }
        assert_eq!(state.offset(id), ScrollOffset::new(0, 5_000_000_000));
        assert!(state.scroll_by(id, 0, -1), "and back a pixel at a time");
        assert_eq!(state.offset(id).y, 4_999_999_999);
    }

    #[test]
    fn scrolling_clamps_to_the_range_rather_than_running_past_it() {
        let id = NodeId::from_key("list");
        let mut state = state_with_range(id, ContentSize::new(0, 100));
        assert!(state.scroll_by(id, 0, 250));
        assert_eq!(
            state.offset(id),
            ScrollOffset::new(0, 100),
            "must stop at the bottom of the range"
        );
        assert!(!state.scroll_by(id, 0, 50), "already clamped, so nothing changed");
    }

    #[test]
    fn scrolling_never_goes_above_the_origin() {
        let id = NodeId::from_key("list");
        let mut state = state_with_range(id, ContentSize::new(0, 100));
        assert!(!state.scroll_by(id, 0, -10), "already at the top");
        assert_eq!(state.offset(id), ScrollOffset::new(0, 0));
    }

    #[test]
    fn a_pathological_delta_saturates_instead_of_overflowing() {
        let id = NodeId::from_key("list");
        let mut state = state_with_range(id, ContentSize::new(0, 100));
        state.scroll_by(id, 0, 50);
        state.scroll_by(id, i32::MAX, i32::MAX);
        assert_eq!(state.offset(id), ScrollOffset::new(0, 100));
        state.scroll_by(id, i32::MIN, i32::MIN);
        assert_eq!(state.offset(id), ScrollOffset::new(0, 0));
    }

    #[test]
    fn a_relayout_clamps_an_existing_offset_into_the_new_range() {
        let id = NodeId::from_key("list");
        let mut state = state_with_range(id, ContentSize::new(0, 500));
        state.scroll_by(id, 0, 400);
        // The container grew, so less of it now overflows.
        state.adopt_layout(HashMap::from([(id, ContentSize::new(0, 120))]), |_| true);
        assert_eq!(
            state.offset(id),
            ScrollOffset::new(0, 120),
            "a shrinking scroll range must pull the offset back in, not leave it out of bounds"
        );
    }

    #[test]
    fn a_container_that_stopped_scrolling_returns_to_the_origin() {
        let id = NodeId::from_key("list");
        let mut state = state_with_range(id, ContentSize::new(0, 500));
        state.scroll_by(id, 0, 400);
        state.adopt_layout(HashMap::new(), |_| true);
        assert_eq!(state.offset(id), ScrollOffset::new(0, 0));
    }

    #[test]
    fn a_removed_container_stops_being_tracked() {
        let id = NodeId::from_key("list");
        let mut state = state_with_range(id, ContentSize::new(0, 500));
        state.scroll_by(id, 0, 400);
        state.adopt_layout(HashMap::new(), |_| false);
        assert_eq!(
            state.offset(id),
            ScrollOffset::new(0, 0),
            "state for a gone node must not linger"
        );
    }
}
