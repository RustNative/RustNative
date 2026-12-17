//! Right-to-left, realized with Windows' own mirroring.
//!
//! The core's layout rectangles are *logical*: start is always the parent's
//! left edge (`rustnative_core::LayoutResult::physical_rects`). Windows
//! mirrors for itself — a window with `WS_EX_LAYOUTRTL` measures its
//! children's positions from its right edge, draws its own non-client area
//! (title bar, scroll bars) reversed, and its text controls read
//! right-to-left — so this backend hands Windows the logical rectangles and
//! sets the style on each window whose effective direction is
//! right-to-left. Mirroring happens once, in the host, and the core's
//! rectangles are never flipped here as well.
//!
//! Direction is per native object, not per window: a subtree may override
//! it (`LayoutStyle::direction`), and Windows inherits the style into a
//! child only at creation, so every object's style is set explicitly and
//! re-set when it changes. Styles are applied *before* positions, because a
//! parent's mirroring decides how the positions given to its children are
//! read.

use std::collections::HashMap;

use rustnative_core::{LayoutDirection, LayoutResult, NodeId, TreeDiff, TreeOp, TreeSnapshot};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::InvalidateRect;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongPtrW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, WS_EX_LAYOUTRTL, WS_EX_RTLREADING,
};

use super::super::registry::NativeObjectRegistry;
use super::super::win32::{best_effort, ignored_by_contract};

/// What was last applied, so only changes touch the native objects.
#[derive(Debug, Default)]
pub(crate) struct DirectionState {
    base: LayoutDirection,
    window_rtl: Option<bool>,
    applied: HashMap<NodeId, bool>,
    /// Nodes whose direction a render may have changed, each with whether
    /// its subtree's may have too (L3-F30).
    pending: Vec<(NodeId, bool)>,
    /// Whether every object's direction must be read again: the base
    /// changed.
    whole: bool,
}

impl DirectionState {
    /// Records the window's base direction; returns whether it changed.
    pub(crate) fn set_base(&mut self, base: LayoutDirection) -> bool {
        let changed = self.base != base;
        self.base = base;
        self.whole |= changed;
        changed
    }

    /// Records which nodes `diff` may have given a new direction: inserted
    /// ones, moved ones and their subtrees, and updated ones whose own
    /// direction changed, with their subtrees.
    pub(crate) fn note(&mut self, diff: &TreeDiff) {
        for operation in diff.operations() {
            match operation {
                TreeOp::Remove(node) => {
                    self.applied.remove(&node.id);
                }
                TreeOp::Insert(node) => self.pending.push((node.id, false)),
                TreeOp::Move { id, .. } => self.pending.push((*id, true)),
                TreeOp::Update(node) => {
                    let before = diff.previous(node.id).and_then(|old| old.layout.direction);
                    if before != node.layout.direction {
                        self.pending.push((node.id, true));
                    }
                }
            }
        }
    }

    /// Sets or clears the right-to-left styles on `window` and on the
    /// realized objects whose effective direction may have changed since
    /// the last call: every object after a base change, otherwise those
    /// [`Self::note`] recorded.
    pub(crate) fn apply(
        &mut self,
        window: HWND,
        snapshot: &TreeSnapshot,
        registry: &NativeObjectRegistry,
    ) {
        let window_rtl = self.base.is_rtl();
        if self.window_rtl != Some(window_rtl) {
            set_rtl(window, window_rtl);
            self.window_rtl = Some(window_rtl);
        }
        if !std::mem::take(&mut self.whole) {
            for (id, subtree) in std::mem::take(&mut self.pending) {
                let Some(node) = snapshot.get(id) else { continue };
                // What the node inherits: the nearest ancestor's own
                // direction, else the base.
                let mut inherited = self.base;
                let mut current = node.parent.and_then(|parent| snapshot.get(parent));
                while let Some(at) = current {
                    if let Some(own) = at.layout.direction {
                        inherited = own;
                        break;
                    }
                    current = at.parent.and_then(|parent| snapshot.get(parent));
                }
                let mut stack = vec![(id, inherited)];
                while let Some((at, inherited)) = stack.pop() {
                    let Some(node) = snapshot.get(at) else { continue };
                    let direction = node.layout.direction.unwrap_or(inherited);
                    self.set(registry, at, direction.is_rtl());
                    if subtree {
                        stack.extend(snapshot.children_of(at).map(|child| (child.id, direction)));
                    }
                }
            }
            return;
        }
        self.pending.clear();
        let directions = LayoutResult::directions(snapshot, self.base);
        self.applied.retain(|id, _| snapshot.contains(*id));
        for (id, direction) in directions {
            self.set(registry, id, direction.is_rtl());
        }
    }

    /// Gives `id`'s object (and its content window) the style `rtl` asks
    /// for, unless it already has it.
    fn set(&mut self, registry: &NativeObjectRegistry, id: NodeId, rtl: bool) {
        let Some(object) = registry.get(id) else { return };
        if self.applied.get(&id) == Some(&rtl) {
            return;
        }
        set_rtl(object.hwnd(), rtl);
        if let Some(content) = object.content_hwnd() {
            set_rtl(content, rtl);
        }
        self.applied.insert(id, rtl);
    }
}

/// Whether `hwnd` currently has `WS_EX_LAYOUTRTL`.
#[cfg(test)]
pub(crate) fn is_rtl(hwnd: HWND) -> bool {
    // SAFETY: `hwnd` is a live window; reading its extended style has no
    // other precondition.
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    style & isize::try_from(WS_EX_LAYOUTRTL).unwrap_or(0) != 0
}

fn set_rtl(hwnd: HWND, rtl: bool) {
    // SAFETY: as in `is_rtl`.
    let current = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let bits = isize::try_from(WS_EX_LAYOUTRTL | WS_EX_RTLREADING).unwrap_or(0);
    let next = if rtl { current | bits } else { current & !bits };
    if next == current {
        return;
    }
    // SAFETY: `hwnd` is live; writing a style bit mask back to
    // `GWL_EXSTYLE` is the documented way to change it, after which
    // `SWP_FRAMECHANGED` makes the window apply it.
    unsafe {
        ignored_by_contract(SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next));
        let refreshed = SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        ) != 0;
        best_effort(
            refreshed,
            "SetWindowPos(frame changed)",
            "the old direction shows until repaint",
        );
        let invalidated = InvalidateRect(hwnd, std::ptr::null(), 1) != 0;
        best_effort(
            invalidated,
            "InvalidateRect(direction)",
            "the old direction shows until repaint",
        );
    }
}
