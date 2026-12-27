//! Native windows kept between a removal and the insertion that can reuse
//! them.
//!
//! # Why recycling, and only here
//!
//! Scrolling a virtual list removes the items that left the viewport and
//! inserts the ones that entered it — the same controls, one row over.
//! Creating and destroying a `HWND` per row per scroll step is the most
//! expensive thing a Win32 list can do, and it is pure churn: the window
//! that just left is exactly the window the new row wants.
//!
//! So a removal that belongs to a virtual list parks its native object here
//! instead of destroying it, keyed by the parent it lived under and the
//! kind it is, and the matching insertion takes it back. Anything still
//! parked when the render ends is destroyed: the pool never outlives the
//! render that filled it, so a window is either reused immediately or gone.
//!
//! Only virtual-list items are pooled. Recycling silently changes which
//! node a live `HWND` belongs to, which is safe when the two are
//! interchangeable rows of the same list and is not something to do to the
//! rest of a tree on the chance it helps.
//!
//! # What a window keeps of its last row
//!
//! Nothing a person could see, or that is freed. The built-in code writes
//! every property over the last row's, but a Replace mapper runs instead of
//! it, so the renderer takes them off as it parks the window, outside every
//! mapper (`realization::undress`, `L6-F27`). What a mapper itself did to a
//! window only that mapper can undo: a window goes to a node the same
//! mappers apply to, for which it is one more update, and to no other.
//!
//! A native surface is not parked: a render thread may hold its window
//! (`graphics::surface`). Nor is a foreign object, which is one factory's,
//! nor a control the keyboard is in, whose next key is its own row's
//! (`realization::has_focus`).
//!
//! # Subtrees
//!
//! A pooled container keeps its own content window, and the pool is keyed
//! by parent handle, so the children removed from it are parked under that
//! same handle and are taken back when the container is. A whole item
//! subtree therefore recycles as a unit, in the order the diff already
//! produces: removals deepest-first, insertions shallowest-first.

use std::collections::{BTreeSet, HashMap};

use rustnative_core::NodeKind;
use windows_sys::Win32::Foundation::HWND;

use super::super::registry::NativeObject;
use super::super::util::{is_window, within};

/// Which parked objects a node can take back: the two container kinds are
/// realized by the same pair of windows, so a row and a column are
/// interchangeable; every other kind is its own window class and is not.
/// A native control is of the class its tag says: a check box's window is no
/// slider's.
type Slot = (NodeKind, Option<&'static str>);

fn slot(kind: NodeKind, tag: Option<&'static str>) -> Slot {
    match kind {
        NodeKind::Row => (NodeKind::Column, None),
        other => (other, tag),
    }
}

/// A parked object, and the mappers that have run on it
/// (`mappers::applying`).
#[derive(Debug)]
struct Parked {
    object: NativeObject,
    mappers: BTreeSet<u64>,
}

/// Native objects removed during this render that an insertion in the same
/// render may take back.
#[derive(Debug, Default)]
pub(crate) struct ControlPool {
    free: HashMap<(usize, Slot), Vec<Parked>>,
}

impl ControlPool {
    /// Parks `object`, which lived under `parent` and on which `mappers`
    /// ran.
    pub(crate) fn put(
        &mut self,
        parent: HWND,
        kind: NodeKind,
        object: NativeObject,
        mappers: BTreeSet<u64>,
    ) {
        let tag = match object {
            NativeObject::Control { tag, .. } => Some(tag),
            _ => None,
        };
        self.free
            .entry((parent as usize, slot(kind, tag)))
            .or_default()
            .push(Parked { object, mappers });
    }

    /// Takes back an object of `kind` (and `tag`, for a native control) that
    /// lived under `parent`, if one is parked on which exactly `mappers` ran.
    pub(crate) fn take(
        &mut self,
        parent: HWND,
        kind: NodeKind,
        tag: Option<&'static str>,
        mappers: &BTreeSet<u64>,
    ) -> Option<NativeObject> {
        let key = (parent as usize, slot(kind, tag));
        let objects = self.free.get_mut(&key)?;
        let object = objects.iter().rposition(|parked| parked.mappers == *mappers);
        let object = object.map(|index| objects.remove(index).object);
        if objects.is_empty() {
            self.free.remove(&key);
        }
        object
    }

    /// Destroys what is parked inside `root`, which is about to be destroyed:
    /// it would go with it, and Windows could give its handle to a window
    /// created later in this render, which the drain would then destroy.
    pub(crate) fn discard_within(&mut self, root: HWND, forget: impl FnMut(HWND)) {
        let parked = self.free.values().flatten().map(|parked| parked.object.hwnd() as isize);
        let inside = within(root, parked);
        if inside.is_empty() {
            return;
        }
        let mut gone = Vec::new();
        self.free.retain(|_, objects| {
            for parked in std::mem::take(objects) {
                let goes = inside.contains(&(parked.object.hwnd() as isize));
                (if goes { &mut gone } else { &mut *objects }).push(parked);
            }
            !objects.is_empty()
        });
        discard(gone, forget);
    }

    /// Destroys everything still parked, ending the render with no window
    /// that belongs to no node.
    ///
    /// A parked window whose parent was itself destroyed is already gone —
    /// Win32 destroys a window's children with it — so each handle is
    /// checked before it is destroyed rather than failing a `DestroyWindow`
    /// that was never going to work. What is kept for each handle value is
    /// forgotten either way, by `forget` and here: Windows gives the value to
    /// another window later.
    pub(crate) fn drain(&mut self, forget: impl FnMut(HWND)) {
        discard(self.free.drain().flat_map(|(_, objects)| objects), forget);
    }

    /// Whether anything is parked.
    pub(crate) fn is_empty(&self) -> bool {
        self.free.is_empty()
    }
}

fn discard(parked: impl IntoIterator<Item = Parked>, mut forget: impl FnMut(HWND)) {
    for Parked { object, .. } in parked {
        forget(object.hwnd());
        super::native_controls::forget(object.hwnd());
        // `NativeObject` has no `Drop`, so skipping a dead one releases the
        // handle value and nothing else.
        if is_window(object.hwnd()) {
            object.destroy();
        }
    }
}

/// A render that stopped half-way leaves windows parked, and its renderer
/// starts over (`Renderer::start_over`).
impl Drop for ControlPool {
    fn drop(&mut self) {
        self.drain(|_| ());
    }
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindow;

    use super::*;
    use crate::native::test_support::TestWindow;

    const NO_MAPPERS: BTreeSet<u64> = BTreeSet::new();

    fn parent() -> HWND {
        0x1234 as HWND
    }

    #[test]
    fn a_parked_window_comes_back_for_the_same_parent_and_kind() {
        let window = TestWindow::new();
        let mut pool = ControlPool::default();
        pool.put(parent(), NodeKind::Label, NativeObject::Label(window.hwnd), NO_MAPPERS);

        let mut take = |parent, kind, mappers| pool.take(parent, kind, None, &mappers);
        assert!(take(parent(), NodeKind::Button, NO_MAPPERS).is_none(), "a button is not a label");
        assert!(
            take(0x5678 as HWND, NodeKind::Label, NO_MAPPERS).is_none(),
            "nor another list's row"
        );
        assert!(
            take(parent(), NodeKind::Label, BTreeSet::from([1])).is_none(),
            "nor what another mapper expects"
        );

        let reused = take(parent(), NodeKind::Label, NO_MAPPERS).expect("the parked label");
        assert_eq!(reused.hwnd(), window.hwnd, "the same window, not a new one");
        assert!(pool.is_empty(), "taken back, so nothing is left to destroy");
    }

    #[test]
    fn anything_left_parked_at_the_end_of_a_render_is_destroyed() {
        let window = TestWindow::new();
        let hwnd = window.hwnd;
        let mut pool = ControlPool::default();
        pool.put(parent(), NodeKind::Label, NativeObject::Label(hwnd), NO_MAPPERS);
        pool.drain(|_| ());
        // SAFETY: `IsWindow` accepts any handle value, live or not.
        assert!(unsafe { IsWindow(hwnd) } == 0, "a window nothing took back must not leak");
        std::mem::forget(window);
    }

    // Re-review R2: a row's container that is not parked takes what is
    // parked inside with it.
    #[test]
    fn what_is_parked_inside_a_window_goes_before_it() {
        let (row, elsewhere) = (TestWindow::new(), TestWindow::new());
        let create = || {
            let control = rustnative_core::Control::Separator;
            let created = super::super::native_controls::create(&control, row.hwnd);
            created.expect("a rule").0
        };
        let label = NativeObject::Label;
        let (first, second) = (create(), create());
        let mut pool = ControlPool::default();
        pool.put(row.hwnd, NodeKind::Label, label(first), NO_MAPPERS);
        pool.put(row.hwnd, NodeKind::Label, label(second), NO_MAPPERS);
        pool.put(parent(), NodeKind::Label, label(elsewhere.hwnd), NO_MAPPERS);
        let mut forgotten = Vec::new();
        pool.discard_within(row.hwnd, |hwnd| forgotten.push(hwnd));
        assert_eq!(forgotten, [first, second]);
        assert!(!is_window(first) && !is_window(second));
        let kept = pool.take(parent(), NodeKind::Label, None, &NO_MAPPERS);
        assert_eq!(kept.map(|object| object.hwnd()), Some(elsewhere.hwnd));
        assert!(pool.is_empty());
    }

    // Review B9: one that died with its parent was skipped, and the window
    // Windows gave its handle to later took its state for its own.
    #[test]
    fn a_parked_window_that_is_already_gone_is_forgotten_too() {
        let parent = TestWindow::new();
        let control = rustnative_core::Control::Checkbox { label: "On".into(), checked: true };
        let (hwnd, companion) =
            super::super::native_controls::create(&control, parent.hwnd).expect("a check box");
        let object = NativeObject::Control { hwnd, companion, tag: "check" };
        let mut pool = ControlPool::default();
        pool.put(parent.hwnd, NodeKind::Control, object, NO_MAPPERS);
        assert!(super::super::native_controls::remembers(hwnd));
        // SAFETY: a window of this thread.
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd) };
        let mut forgotten = Vec::new();
        pool.drain(|hwnd| forgotten.push(hwnd));
        assert_eq!(forgotten, [hwnd], "by the renderer's tables");
        assert!(!super::super::native_controls::remembers(hwnd), "and by the controls' own");
    }
}
