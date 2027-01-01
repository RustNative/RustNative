//! Native windows kept between the removal of a virtual list's row and the
//! insertion of another that can reuse them.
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
//! kind it is, and a matching insertion takes it back.
//!
//! Only virtual-list items are pooled. Recycling silently changes which
//! node a live `HWND` belongs to, which is safe when the two are
//! interchangeable rows of the same list and is not something to do to the
//! rest of a tree on the chance it helps.
//!
//! # When a window may be another row's
//!
//! A message names a window and not a row. What waits in the queue when a row
//! leaves (a click on its button, what that button tells its parent, a key)
//! would be the next row's if that got the window at once: a press on one
//! row's Delete would delete another.
//!
//! - A row nobody can press anything in is taken back by the same render
//!   ([`ControlPool::put`]), and what that does not take is destroyed as it
//!   ends. `realization::handed_on_at_once` decides what that is.
//! - Any other row is taken back by the same render, too, where it is certain
//!   that nothing is left that could be for it ([`nothing_is_left`]). As a rule
//!   nothing is: Windows hands out what is posted before what the person does
//!   with the mouse, the wheel or the keyboard.
//! - Where something waits, it rests first, whole, with what is in it
//!   ([`ControlPool::rest`]). It is hidden, so it is nowhere on the screen,
//!   in the tab order or for assistive technology, and no node is behind it:
//!   a message for it reaches nobody. The render posts
//!   [`WM_FRAMEWORK_RESTED`] to the window as it ends. Posted messages come in
//!   the order they were posted in, so when this one does, none that waited
//!   then is left, and the row can be taken.
//!
//! Each render that lets rows rest has a number, which its message carries:
//! the answer to one waiting message can change the rows again, and the first
//! message is not the second's. Where it cannot be posted the rows are
//! destroyed. It goes to the window and not to the thread, as a dialog, a menu
//! or the moving of a window runs a loop of its own, which drops a thread's.
//!
//! At most one spare set rests for each list: as many rows as the list has, or
//! as left it at once. The oldest beyond that are destroyed. So where something waits at
//! the first change of page, that makes a second set of windows, and those
//! after it none.
//!
//! A program that kept a window of a row, and sends it something after all
//! this, reaches the row that has it then.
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
use std::sync::atomic::{AtomicUsize, Ordering};

use rustnative_core::NodeKind;
use windows_sys::Win32::Foundation::{HWND, WAIT_TIMEOUT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_ALLPOSTMESSAGE, QS_POSTMESSAGE,
    QS_SENDMESSAGE, WM_APP,
};

use super::super::context::{answers_inside_another, postponed_for, used};
use super::super::input::pointer::{capturing_window, end_capture};
use super::super::registry::NativeObject;
use super::super::util::{is_window, post_number, within};
use super::super::win32::best_effort;
use super::placing::show_and_hide;
use super::realization::{is_shown, set_visible};

/// Comes back to the window that lets rows rest when every message posted
/// before has been handled; `wParam` is the number of the change.
pub(crate) const WM_FRAMEWORK_RESTED: u32 = WM_APP + 12;

/// The number of the last change that let rows rest. The process's, and not a
/// pool's: a message can still be on its way to the pool of a renderer that
/// started over.
static CHANGES: AtomicUsize = AtomicUsize::new(0);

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

/// A parked object of a row that rests.
#[derive(Debug)]
struct Resting {
    parked: Parked,
    /// The change that let it rest; none until the render ends.
    since: Option<usize>,
    /// Whether it is the row itself, and not what is in one.
    is_row: bool,
    /// The windows of the row that were in the middle of a message as it left
    /// ([`used_in`]).
    used: Vec<HWND>,
    /// Whether it was shown, and is to be again.
    shown: bool,
    /// Whether [`ControlPool::swap`] has hidden it since.
    hidden: bool,
}

/// A row that was taken back and is shown as its render ends.
#[derive(Debug)]
struct Arriving {
    /// The window the row is in.
    parent: HWND,
    hwnd: HWND,
    /// The one its control has beside it, which is shown when that is.
    companion: Option<HWND>,
}

/// Native objects of rows that left.
#[derive(Debug, Default)]
pub(crate) struct ControlPool {
    /// For an insertion in the same render.
    free: HashMap<(usize, Slot), Vec<Parked>>,
    /// For one after their rest, oldest first.
    resting: HashMap<(usize, Slot), Vec<Resting>>,
    /// The last change whose rows have rested.
    rested: usize,
    /// The rows taken back in this render, which [`Self::swap`] shows.
    arriving: Vec<Arriving>,
    /// Whether this render let any rest, or took any back.
    touched: bool,
    /// [`nothing_is_left`], asked as the first row is taken: a render removes
    /// all rows that leave before it makes one (`TreeDiff::operations`), so
    /// they all have no node by then, and what comes later is for none of them.
    quiet: Option<bool>,
    /// Whether a window had the mouse captured as this render began: one that
    /// leaves loses it.
    captured: bool,
}

/// Whether this thread's queue holds a message that names a window: one that
/// was posted, or one that another thread has sent and waits for. What the
/// person does with the mouse and the keyboard does not count: Windows decides
/// which window that is for when it is taken out.
///
/// It takes nothing out and delivers nothing. `GetQueueStatus` and
/// `PeekMessageW` would mark what is there as seen, and a loop that waits with
/// `MsgWaitForMultipleObjects` then sleeps with a message in the queue.
pub(crate) fn something_waits() -> bool {
    let kinds = QS_POSTMESSAGE | QS_ALLPOSTMESSAGE | QS_SENDMESSAGE;
    // SAFETY: no handles, and no time to wait.
    let answer =
        unsafe { MsgWaitForMultipleObjectsEx(0, std::ptr::null(), 0, kinds, MWMO_INPUTAVAILABLE) };
    // A failure counts as waiting, too.
    answer != WAIT_TIMEOUT
}

/// Whether nothing is left that could be for a row that has just left.
///
/// The answer being given is not inside another one, whose windows nobody knows
/// here; nobody had the mouse `captured` as the render began; and no message
/// waits.
fn nothing_is_left(captured: bool) -> bool {
    !(captured || answers_inside_another() || something_waits())
}

/// The windows of `row` that are in the middle of a message: the control that
/// was pressed goes on with that after its row has gone, and until then the row
/// goes to no other. Asked before any of the row is removed: a control with the
/// keyboard is destroyed (`realization::has_focus`).
pub(super) fn used_in(row: &NativeObject) -> Vec<HWND> {
    used(|hwnd| is_of(row, hwnd))
}

/// Whether `hwnd` is a window of `row`, or inside one.
fn is_of(row: &NativeObject, hwnd: HWND) -> bool {
    let (row, companion) = windows_of(row);
    !hwnd.is_null()
        && ([Some(row), companion].contains(&Some(hwnd))
            || !within(row, std::iter::once(hwnd as isize)).is_empty())
}

fn key(parent: HWND, kind: NodeKind, object: &NativeObject) -> (usize, Slot) {
    let tag = match object {
        NativeObject::Control { tag, .. } => Some(*tag),
        _ => None,
    };
    (parent as usize, slot(kind, tag))
}

impl ControlPool {
    /// Begins a render, before it removes anything.
    pub(crate) fn begin(&mut self) {
        self.captured = !capturing_window().is_null();
    }

    /// Parks `object`, which lived under `parent` and on which `mappers`
    /// ran.
    pub(crate) fn put(
        &mut self,
        parent: HWND,
        kind: NodeKind,
        object: NativeObject,
        mappers: BTreeSet<u64>,
    ) {
        self.free.entry(key(parent, kind, &object)).or_default().push(Parked { object, mappers });
    }

    /// As [`Self::put`], for a render after the object has rested. One that
    /// is a row, and not in one, comes with its windows that are in use
    /// ([`used_in`]). It is hidden as this render ends ([`Self::swap`]), and
    /// with it what is inside.
    pub(crate) fn rest(
        &mut self,
        parent: HWND,
        kind: NodeKind,
        object: NativeObject,
        mappers: BTreeSet<u64>,
        row: Option<Vec<HWND>>,
    ) {
        let (hwnd, companion) = windows_of(&object);
        let capture = capturing_window();
        if !capture.is_null() && [Some(hwnd), companion].contains(&Some(capture)) {
            end_capture("the next press on another window ends it");
        }
        let shown = is_shown(hwnd);
        let parked = Parked { object, mappers };
        self.touched = true;
        self.quiet = None;
        self.resting.entry(key(parent, kind, &parked.object)).or_default().push(Resting {
            parked,
            since: None,
            is_row: row.is_some(),
            used: row.unwrap_or_default(),
            shown,
            hidden: false,
        });
    }

    /// Takes back an object of `kind` (and `tag`, for a native control) that
    /// lived under `parent`, if one is parked on which exactly `mappers` ran,
    /// and it has rested or need not.
    pub(crate) fn take(
        &mut self,
        parent: HWND,
        kind: NodeKind,
        tag: Option<&'static str>,
        mappers: &BTreeSet<u64>,
    ) -> Option<NativeObject> {
        let key = (parent as usize, slot(kind, tag));
        if let Some(objects) = self.free.get_mut(&key) {
            let object = objects.iter().rposition(|parked| parked.mappers == *mappers);
            let object = object.map(|index| objects.remove(index).object);
            if objects.is_empty() {
                self.free.remove(&key);
            }
            if object.is_some() {
                return object;
            }
        }
        let (quiet, captured) = (&mut self.quiet, self.captured);
        let objects = self.resting.get_mut(&key)?;
        // The last, as above: in a list whose rows all change, each window
        // stays where it was.
        let index = objects.iter().rposition(|resting| {
            // What is in a row goes with it: that was asked then.
            let ready = !resting.is_row || {
                let its = |hwnd| is_of(&resting.parked.object, hwnd);
                let used = !used(|hwnd| resting.used.contains(&hwnd)).is_empty();
                !used
                    && match resting.since {
                        Some(since) => since <= self.rested,
                        None => {
                            *quiet.get_or_insert_with(|| nothing_is_left(captured))
                                && !postponed_for(its)
                        }
                    }
            };
            resting.parked.mappers == *mappers && ready
        })?;
        let Resting { parked, is_row, shown, hidden, .. } = objects.remove(index);
        if objects.is_empty() {
            self.resting.remove(&key);
        }
        self.touched = true;
        if is_row && shown && hidden {
            let (hwnd, companion) = windows_of(&parked.object);
            if parked.mappers.is_empty() {
                self.arriving.push(Arriving { parent, hwnd, companion });
            } else {
                // One of them can have a say in whether it is shown.
                set_visible(hwnd, true);
            }
        }
        Some(parked.object)
    }

    /// Ends a render: destroys what it parked for itself and nothing took, and
    /// what rests beyond a spare set, and posts the message after which the
    /// rows that left can be taken.
    ///
    /// `rows` is how many children the node has whose window a parked object
    /// lived in, if that is a node's: it is not where a row rests whole.
    pub(crate) fn settle(
        &mut self,
        window: HWND,
        rows: impl Fn(HWND) -> Option<usize>,
        mut forget: impl FnMut(HWND),
    ) {
        discard(self.free.drain().flat_map(|(_, objects)| objects), &mut forget);
        if !std::mem::take(&mut self.touched) {
            return;
        }
        self.quiet = None;
        let mut lists: HashMap<usize, Vec<(Option<usize>, isize)>> = HashMap::new();
        let mut gone = Vec::new();
        for (&(parent, _), objects) in &self.resting {
            if rows(parent as HWND).is_none() {
                continue;
            }
            for Resting { parked, since, is_row, .. } in objects {
                let hwnd = parked.object.hwnd() as isize;
                if *is_row {
                    lists.entry(parent).or_default().push((*since, hwnd));
                } else {
                    // Left over in a row that was taken back.
                    gone.push(hwnd);
                }
            }
        }
        for (parent, mut resting) in lists {
            let left = resting.iter().filter(|(since, _)| since.is_none()).count();
            let spare = rows(parent as HWND).unwrap_or_default().max(left);
            resting.sort_by_key(|(since, _)| since.unwrap_or(usize::MAX));
            let beyond = resting.len().saturating_sub(spare);
            gone.extend(resting.drain(..beyond).map(|(_, hwnd)| hwnd));
        }
        self.discard_resting(&gone, &mut forget);

        let left = || self.resting.values().flatten().filter(|resting| resting.since.is_none());
        if left().next().is_none() {
            return;
        }
        let change = CHANGES.fetch_add(1, Ordering::Relaxed) + 1;
        let posted = post_number(window, WM_FRAMEWORK_RESTED, change);
        best_effort(posted, "PostMessageW(rested)", "the next rows get windows of their own");
        if !posted {
            let left: Vec<_> =
                left().map(|resting| resting.parked.object.hwnd() as isize).collect();
            self.discard_resting(&left, &mut forget);
            return;
        }
        for resting in self.resting.values_mut().flatten() {
            resting.since.get_or_insert(change);
        }
    }

    /// Whether `hwnd`, which shows a node that `is_hidden` or not, is shown by
    /// [`Self::swap`] when all of it is the new row's.
    pub(crate) fn shows_later(&mut self, hwnd: HWND, is_hidden: bool) -> bool {
        let arrives = self.arriving.iter().position(|arriving| arriving.hwnd == hwnd);
        if let Some(index) = arrives.filter(|_| is_hidden) {
            self.arriving.remove(index);
        }
        arrives.is_some() && !is_hidden
    }

    /// Hides the rows that left and shows those that were taken back, in one
    /// go: nothing of it is seen half done, and it costs what one row does.
    pub(crate) fn swap(&mut self) {
        let mut lists: HashMap<usize, [Vec<HWND>; 2]> = HashMap::new();
        for Arriving { parent, hwnd, companion } in self.arriving.drain(..) {
            let show = &mut lists.entry(parent as usize).or_default()[0];
            show.extend(std::iter::once(hwnd).chain(companion));
        }
        for (&(parent, _), objects) in &mut self.resting {
            for row in objects.iter_mut().filter(|resting| resting.is_row && !resting.hidden) {
                row.hidden = true;
                let (hwnd, companion) = windows_of(&row.parked.object);
                lists.entry(parent).or_default()[1].extend(std::iter::once(hwnd).chain(companion));
            }
        }
        for [show, hide] in lists.into_values() {
            show_and_hide(&show, &hide);
        }
    }

    /// The rows of `change`, and of those before it, have rested.
    pub(crate) fn rested(&mut self, change: usize) {
        self.rested = self.rested.max(change.min(CHANGES.load(Ordering::Relaxed)));
    }

    /// Whether `hwnd` is a window of a row that rests.
    pub(crate) fn rests(&self, hwnd: HWND) -> bool {
        let mut rows = self.resting.values().flatten().filter(|resting| resting.is_row);
        rows.any(|row| is_of(&row.parked.object, hwnd))
    }

    /// Destroys those of the resting objects whose window is one of `windows`
    /// or inside one.
    fn discard_resting(&mut self, windows: &[isize], mut forget: impl FnMut(HWND)) {
        if windows.is_empty() {
            return;
        }
        let goes = |hwnd: HWND| {
            windows.contains(&(hwnd as isize))
                || windows
                    .iter()
                    .any(|root| !within(*root as HWND, std::iter::once(hwnd as isize)).is_empty())
        };
        discard(
            take_out(&mut self.resting, |resting| goes(resting.parked.object.hwnd())),
            &mut forget,
        );
    }

    /// Destroys what is parked inside `root`, which is about to be destroyed:
    /// it would go with it, and Windows could give its handle to a window
    /// created later in this render, which the drain would then destroy.
    pub(crate) fn discard_within(&mut self, root: HWND, forget: impl FnMut(HWND)) {
        let resting = self.resting.values().flatten().map(|resting| &resting.parked);
        let parked = self.free.values().flatten().chain(resting);
        let inside = within(root, parked.map(|parked| parked.object.hwnd() as isize));
        if inside.is_empty() {
            return;
        }
        let goes = |parked: &Parked| inside.contains(&(parked.object.hwnd() as isize));
        let mut gone = take_out(&mut self.free, goes);
        gone.extend(take_out(&mut self.resting, |resting| goes(&resting.parked)));
        discard(gone, forget);
    }

    /// Destroys everything parked, resting or not.
    ///
    /// A parked window whose parent was itself destroyed is already gone —
    /// Win32 destroys a window's children with it — so each handle is
    /// checked before it is destroyed rather than failing a `DestroyWindow`
    /// that was never going to work. What is kept for each handle value is
    /// forgotten either way, by `forget` and here: Windows gives the value to
    /// another window later.
    pub(crate) fn drain(&mut self, forget: impl FnMut(HWND)) {
        let resting = self.resting.drain().flat_map(|(_, objects)| objects);
        let parked = self.free.drain().flat_map(|(_, objects)| objects);
        discard(parked.chain(resting.map(Parked::from)).collect::<Vec<_>>(), forget);
    }

    /// Whether nothing is parked.
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.free.is_empty() && self.resting.is_empty()
    }
}

impl From<Resting> for Parked {
    fn from(resting: Resting) -> Self {
        resting.parked
    }
}

/// The object's window, and the one its control has beside it.
fn windows_of(object: &NativeObject) -> (HWND, Option<HWND>) {
    let companion = match object {
        NativeObject::Control { companion, .. } => *companion,
        _ => None,
    };
    (object.hwnd(), companion)
}

/// Takes those that `goes` names out of `objects`, and leaves no empty entry.
fn take_out<T: Into<Parked>>(
    objects: &mut HashMap<(usize, Slot), Vec<T>>,
    goes: impl Fn(&T) -> bool,
) -> Vec<Parked> {
    let mut gone = Vec::new();
    objects.retain(|_, objects| {
        gone.extend(objects.extract_if(.., |object| goes(object)).map(Into::into));
        !objects.is_empty()
    });
    gone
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
/// starts over (`Renderer::start_over`). And rows rest when their window goes.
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
