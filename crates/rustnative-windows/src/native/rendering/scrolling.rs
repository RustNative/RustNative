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
//! This module owns the state that makes that work (where each container is
//! scrolled to, and how far it *can* scroll) and nothing else. It knows
//! about `HWND`s and `NodeId`s but not about controls, styles, or the
//! component tree — see this subsystem's `mod.rs` for why the boundary is
//! drawn here.

use std::collections::HashMap;

use rustnative_core::{ContentSize, NodeId, Point, Rect, ScrollOffset, Size};
use windows_sys::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};

use super::super::dpi::BASELINE_DPI;
use super::super::registry::{NativeObject, NativeObjectRegistry};
use super::super::win32::best_effort;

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
#[expect(clippy::cast_possible_wrap, reason = "the value is clamped to `i32::MAX` first")]
pub(crate) fn dimension_to_i32(value: u32) -> i32 {
    value.min(i32::MAX as u32) as i32
}

/// How finely a content host's base moves, in logical pixels: at most 8192
/// device pixels, so that what is in view is less than two of these from it
/// and 16 bits reach as far again past that. A multiple of 96, which is a
/// whole number of device pixels at every DPI: moving the base moves nothing
/// on the screen.
fn base_step(dpi: u32) -> i32 {
    let dpi = if dpi == 0 { BASELINE_DPI } else { dpi };
    dimension_to_i32((8192 / dpi).max(1) * BASELINE_DPI)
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
    /// The window's DPI: offsets and extents are logical, and are converted
    /// to device pixels where the content host is moved (`native::dpi`).
    dpi: u32,
}

impl ScrollState {
    /// Records the window's DPI, which [`Self::apply`] converts by.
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
    /// pass laid out or removed (L3-F30). `scrolls` says whether a node does,
    /// if it is there: one that no longer does is back at its start, for
    /// nobody could scroll it there.
    pub(crate) fn adopt_changes<'a>(
        &mut self,
        result: &rustnative_core::LayoutResult,
        ids: impl IntoIterator<Item = &'a NodeId>,
        scrolls: impl Fn(NodeId) -> Option<bool>,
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
            let Some(scrolls) = scrolls(*id) else {
                self.offsets.remove(id);
                self.bases.remove(id);
                continue;
            };
            let range = self.ranges.get(id).copied().filter(|_| scrolls).unwrap_or_default();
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
    /// the viewport it sits in.
    ///
    /// Falling back to the viewport rectangle when no content size was
    /// recorded keeps a container that has not been measured yet from
    /// collapsing its children to nothing.
    fn content_extent(&self, id: NodeId, viewport: Rect) -> (i32, i32) {
        let viewport_size = viewport.size();
        let content = self.host_sizes.get(&id).copied().unwrap_or(viewport_size);
        let (base, reach) = (self.base(id), 4 * base_step(self.dpi));
        let extent = |content, base, viewport| {
            let left = dimension_to_i32(content).saturating_sub(base).min(reach);
            left.max(dimension_to_i32(viewport))
        };
        (
            extent(content.width, base.x, viewport_size.width),
            extent(content.height, base.y, viewport_size.height),
        )
    }

    /// Applies `id`'s scroll offset to its native content host.
    ///
    /// Only the content host moves; the viewport stays exactly where layout
    /// put it. That is what makes a scroll invisible to the rest of the
    /// framework.
    ///
    /// Reports whether the host now begins elsewhere, in which case the
    /// caller places the container's children again.
    #[must_use]
    pub(crate) fn apply(
        &mut self,
        id: NodeId,
        registry: &NativeObjectRegistry,
        viewport: Rect,
    ) -> bool {
        let Some(NativeObject::Container { content, .. }) = registry.get(id) else {
            return false;
        };
        let shift = self.offset(id).shift(self.origin(id));
        let (before, step) = (self.base(id), base_step(self.dpi));
        let base = Point::new(
            base_near(before.x, shift.x.saturating_neg(), step),
            base_near(before.y, shift.y.saturating_neg(), step),
        );
        if base == Point::default() {
            self.bases.remove(&id);
        } else {
            self.bases.insert(id, base);
        }
        let shift = Point::new(shift.x.saturating_add(base.x), shift.y.saturating_add(base.y));
        let (width, height) = self.content_extent(id, viewport);
        let to_device = |value: i32| super::super::dpi::to_device(value, self.dpi);
        let (x, y, width, height) =
            (to_device(shift.x), to_device(shift.y), to_device(width), to_device(height));

        // SAFETY: `content` is a live HWND owned by this node's registry
        // entry (matched above); a null `hWndInsertAfter` combined with
        // `SWP_NOZORDER` is the documented way to leave z-order untouched,
        // so no window-handle argument beyond `*content` itself is
        // dereferenced by this call.
        let moved = unsafe {
            SetWindowPos(
                *content,
                std::ptr::null_mut(),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        } != 0;
        // Best effort: a failed reposition leaves the content host where it
        // was, so the container shows a stale scroll position until the next
        // scroll or relayout — degraded, but not incorrect, and there is no
        // caller that could act on the failure.
        best_effort(moved, "SetWindowPos(scroll content)", "the viewport shows a stale offset");
        base != before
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
