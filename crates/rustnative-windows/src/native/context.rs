//! The one place this backend turns a raw Win32 handle or a stored raw
//! pointer back into a live Rust reference.
//!
//! # What this module is for
//!
//! The standards audit's P0.2 finding is not that any single dereference in
//! this crate is obviously wrong — it is that *too many* of them were
//! spread across the backend, each re-deriving the same global lifetime
//! argument in its own `SAFETY` comment:
//!
//! > The issue is that too many invariants are global, informal, and
//! > reentrancy-dependent. [...] Native callback code should be designed so
//! > that incorrect lifetime usage is difficult or impossible to express,
//! > rather than relying on hundreds of local safety comments to maintain
//! > one global invariant.
//!
//! The audit compares three fixes and recommends the third:
//!
//! - **A — more comments.** Rejected: does not shrink the unsafe surface.
//! - **B — `NonNull` newtypes plus centralized access.** "A good
//!   intermediate step."
//! - **C — a native context object callbacks resolve through
//!   (`NativeWindowContext::from_hwnd()`), with all raw-pointer
//!   manipulation in a very small module.** Recommended.
//!
//! This module implements both B and C together: [`HostRef`] is the
//! `NonNull` newtype (B) that replaces `Runtime`'s bare `*mut Application`
//! and `*mut WindowRegistry` back-references, and [`with_runtime`] is
//! the callback-facing resolution step (C) that
//! replaces the "read the slot, null-check it, `unsafe { &mut * }` it"
//! sequence every `WNDPROC` arm used to write out by hand.
//!
//! # The invariant, stated once
//!
//! Everything here rests on a small set of facts about this backend's
//! structure, which is why they can be stated once here instead of at every
//! call site:
//!
//! 1. `WindowsPlatform::run` owns the `Application` and does not return
//!    until the message loop has exited, so the `Application` outlives
//!    every `Runtime`, every native window, and every message dispatched
//!    to one.
//! 2. `native::runtime::Run` owns the single `WindowRegistry`, in the stack
//!    frame that runs the message loop or a host's, so it outlives that loop.
//! 3. Each `Runtime` is boxed and inserted into `WindowRegistry::runtimes`,
//!    and is *never removed while the loop runs* — a window that closes is
//!    only marked so (`Stage`; see `WindowRegistry`'s type documentation
//!    for why removing it would be a use-after-free against a caller
//!    further up a reentrant call stack). So a `*mut Runtime` published
//!    into `GWLP_USERDATA` at `WM_NCCREATE` stays valid for the whole loop.
//! 4. The Win32 message loop is single-threaded. Win32 can *reenter* it
//!    (a synchronous `SendMessageW` during `CreateWindowExW`, for example),
//!    but it cannot run two dispatches in parallel.
//!
//! Point 4 is the sharp one. Closure scope alone does not answer it: a
//! `SetWindowTextW` inside `f` sends `EN_CHANGE` back into the window
//! procedure before it returns, and a second `with_runtime` there made a
//! second `&mut Runtime` while the first was live (L6-F21). So every
//! resolution here goes through **one entry**, [`exclusive`]: while one
//! callback uses the framework's state, a nested one is refused rather
//! than given an aliasing reference. What a refused callback had to do is
//! postponed ([`when_free`]) and runs, in order, as soon as the outer
//! callback ends — a click the person makes in another window while a
//! component runs a modal loop, a click a component synthesizes with
//! `SendMessageW`. Only a notification a control sends about a write the
//! framework itself is making to it ([`quietly`]) is dropped, so a
//! programmatic set is never reported as the person's edit. This is GTK's
//! design (queued work, a `busy` flag, quiet updates; L6-F15) and Android's
//! `Bridge.muted`.
//!
//! One consequence for application authors: a modal loop inside a
//! component's `update` (`MessageBoxW`, a synchronous call that pumps)
//! holds the state for its whole extent, so the framework's windows do not
//! render, animate, or deliver events until it returns; what arrived is
//! delivered then. The framework runs none of its own modal loops while
//! holding the state (the tray menu and the development error box run
//! after their borrow ends).
//!
//! The `WindowRegistry` walks every `Runtime`, so it is reconciled only
//! when no runtime is borrowed: a dispatch asks for it, and it runs as
//! postponed work once the dispatch's hold ends.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::ptr::NonNull;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_PARENT, GA_ROOT, GET_ANCESTOR_FLAGS, GetAncestor, IsWindowVisible,
};

use super::runtime::Runtime;
use super::user_data::RuntimeSlot;

/// A non-null, non-owning reference to a value the Win32 message loop
/// borrows for the entire duration of its run — currently the
/// `Application` (owned by `WindowsPlatform::run`'s caller) and the
/// `WindowRegistry` (owned by `native::app::run_application`'s stack
/// frame).
///
/// This exists instead of a bare `*mut T` for three reasons: nullability
/// becomes a type-level fact rather than a runtime check repeated at every
/// use; the `PhantomData<*mut T>` keeps the type correctly invariant in
/// `T` and correctly `!Send`/`!Sync`, so a `Runtime` holding one cannot
/// accidentally be moved to another thread; and every dereference is
/// funnelled through [`HostRef::with`], whose safety contract is stated
/// once, here.
pub(crate) struct HostRef<T> {
    ptr: NonNull<T>,
    /// Makes this type invariant in `T` and neither `Send` nor `Sync`,
    /// matching the aliasing and thread-affinity rules of the `&mut T` it
    /// stands in for.
    _owner: PhantomData<*mut T>,
}

impl<T> Clone for HostRef<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for HostRef<T> {}

impl<T> std::fmt::Debug for HostRef<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostRef").field("type", &std::any::type_name::<T>()).finish()
    }
}

impl<T> HostRef<T> {
    /// Captures a borrow the message loop will hold for its whole run.
    ///
    /// Taking `&mut T` rather than a raw pointer is deliberate: the caller
    /// must actually *have* the unique borrow it is promising, so this
    /// constructor cannot be reached from a dangling or shared pointer by
    /// accident.
    ///
    /// # Safety
    ///
    /// The referent must outlive every use of this `HostRef` and of every
    /// copy of it — in this crate, that means it must outlive the message
    /// loop, which point 1 of the module documentation establishes for the
    /// `Application`. While any copy of this `HostRef` may still be
    /// dereferenced, the caller must not use the original `&mut T` (or
    /// create another `&mut T` to the same value by any other route);
    /// [`HostRef::with`] is the only sanctioned access path. (The
    /// `WindowRegistry`, which its owner also reads, is made with
    /// [`HostRef::from_box`] instead, so that the owner reads through the
    /// same pointer.)
    pub(crate) unsafe fn new(value: &mut T) -> Self {
        Self { ptr: NonNull::from(value), _owner: PhantomData }
    }

    /// Takes ownership of `value` and hands out the one pointer every
    /// access to it — its owner's included — goes through, so no access
    /// through one path invalidates another (`native::runtime::OwnedRegistry`).
    /// Its owner frees it (`OwnedRegistry`'s `Drop`).
    pub(crate) fn from_box(value: Box<T>) -> Self {
        Self { ptr: NonNull::from(Box::leak(value)), _owner: PhantomData }
    }

    /// One of nothing, which must not be used.
    #[cfg(test)]
    pub(crate) const fn nowhere() -> Self {
        Self { ptr: NonNull::dangling(), _owner: PhantomData }
    }

    /// The pointer itself, for the owner of a referent made by
    /// [`HostRef::from_box`]: to read through it, and to free it.
    pub(crate) const fn as_ptr(self) -> *mut T {
        self.ptr.as_ptr()
    }

    /// Runs `f` with a unique borrow of the referent.
    ///
    /// # Safety
    ///
    /// No other borrow of the referent may be live for the duration of
    /// `f`. Concretely, `f` must not reach back into a code path that
    /// calls `with` on a `HostRef` to the same value — for the
    /// `Application` and `WindowRegistry` this crate stores, that means a
    /// nested Win32 dispatch inside `f` must not re-enter the same
    /// accessor. So `with` must run inside [`exclusive`] (through
    /// [`with_runtime`], `sync_registry`, or `OwnedRegistry::with`): there a
    /// nested dispatch is refused before it could reach the same value. The
    /// one exception is `OwnedRegistry::new`, which calls it on the registry
    /// it has just made, before any copy of the pointer exists elsewhere.
    pub(crate) unsafe fn with<R>(self, f: impl FnOnce(&mut T) -> R) -> R {
        // SAFETY: `ptr` is non-null by construction and, per this
        // function's documented contract plus points 1-3 of the module
        // documentation, still points at a live `T` that nothing else
        // currently borrows.
        f(unsafe { &mut *self.ptr.as_ptr() })
    }
}

/// Resolves `hwnd` — which must be one of this crate's **top-level**
/// windows — to its owning [`Runtime`] and runs `f` against it, returning
/// `None` if the window has no runtime published yet.
///
/// The `None` case is normal, not exceptional: `WM_NCCREATE` is what
/// publishes the pointer (see `message_loop::window_proc`), so the handful
/// of messages Win32 delivers before it legitimately find an empty slot.
///
/// This is the audit's recommended `NativeWindowContext::from_hwnd()` step.
/// Every `WNDPROC` arm that used to read `RuntimeSlot::get`, null-check the
/// result, and write its own `unsafe { &mut *runtime_ptr }` now calls this
/// instead, so the dereference exists in exactly one place.
pub(crate) fn with_runtime<R>(hwnd: HWND, f: impl FnOnce(&mut Runtime) -> R) -> Option<R> {
    runtime_ref(hwnd)?.with(f)
}

/// A window's `Runtime`, resolved from its handle but not yet borrowed —
/// what postponed work holds, so that it still reaches the runtime when it
/// runs after the window itself is gone (`WM_DESTROY` postponed past its
/// own destruction).
///
/// Valid for the run: per point 3 of the module documentation a `Runtime`
/// is dropped only when its registry is, and the work that holds one is
/// discarded before that ([`discard_postponed`]).
#[derive(Clone, Copy)]
pub(crate) struct RuntimeRef(NonNull<Runtime>);

/// Resolves `hwnd`, a top-level window of this thread, to its runtime.
pub(crate) fn runtime_ref(hwnd: HWND) -> Option<RuntimeRef> {
    // Point 4 below — "the loop is single-threaded" — is only true of calls
    // made *on the loop's thread*. Anything else that can reach a window
    // handle (a COM object called from another apartment, a service on a
    // worker) must not get a `&mut Runtime`, however it came by the handle.
    // Checked rather than assumed since Milestone 26 found COM objects this
    // crate implemented being called on UI Automation's threads (they were
    // agile by default; see `native::uia::provider`).
    match window_thread(hwnd) {
        owner if owner == current_thread() => {}
        // A null or destroyed handle belongs to no thread: nothing to
        // resolve, and nothing wrong with having asked.
        0 => return None,
        _ => {
            debug_assert!(
                false,
                "a runtime was resolved from a thread that does not own its window"
            );
            return None;
        }
    }
    NonNull::new(RuntimeSlot::get(hwnd)).map(RuntimeRef)
}

impl RuntimeRef {
    /// Runs `f` against the runtime through the one entry, [`exclusive`]:
    /// `None` when a callback further up already holds the state.
    pub(crate) fn with<R>(self, f: impl FnOnce(&mut Runtime) -> R) -> Option<R> {
        // SAFETY: the pointer is the one `WM_NCCREATE` published for a
        // window of this thread (`runtime_ref`): a `Box<Runtime>` in
        // `WindowRegistry::runtimes` that, per point 3 of the module
        // documentation, outlives the run, and every `RuntimeRef` is used
        // within the run. Exclusivity: the loop is single-threaded, and
        // `exclusive` runs `f` only when no other callback on this thread
        // holds any of the framework's state, so a dispatch nested inside
        // `f` is refused instead of aliasing it.
        exclusive(|| {
            let _held = RuntimeHeld::enter();
            // SAFETY: as stated above.
            f(unsafe { &mut *self.0.as_ptr() })
        })
    }
}

thread_local! {
    /// Whether a `&mut Runtime` is live on this thread: what
    /// `WindowRegistry::sync` checks, because it walks every runtime.
    static RUNTIME_HELD: Cell<bool> = const { Cell::new(false) };
}

/// Marks a `&mut Runtime` live for its extent, also when it unwinds.
struct RuntimeHeld(bool);

impl RuntimeHeld {
    fn enter() -> Self {
        Self(RUNTIME_HELD.with(|held| held.replace(true)))
    }
}

impl Drop for RuntimeHeld {
    fn drop(&mut self) {
        RUNTIME_HELD.with(|held| held.set(self.0));
    }
}

/// Whether a `&mut Runtime` is live on this thread.
pub(crate) fn runtime_held() -> bool {
    RUNTIME_HELD.with(Cell::get)
}

thread_local! {
    /// Whether a callback on this thread holds the framework's state.
    static BUSY: Cell<bool> = const { Cell::new(false) };
    /// Whether the postponed work is being run, so a callback it runs does
    /// not start a second, nested drain.
    static DRAINING: Cell<bool> = const { Cell::new(false) };
    /// Work refused while the state was held, in arrival order.
    static LATER: RefCell<VecDeque<Postponed>> = const { RefCell::new(VecDeque::new()) };
}

/// What [`when_free`] runs later.
struct Postponed {
    /// The window it is about: the top-level one, or a control in it that it
    /// looks for again when it runs ([`with_runtime_when_free_for`]).
    about: HWND,
    work: Box<dyn FnOnce()>,
}

/// The one entry to the framework's state on this thread: runs `f` as the
/// only holder of every `Runtime`, the `WindowRegistry`, and the
/// `Application` they borrow, or returns `None` — without running `f` —
/// when a callback further up the stack already holds them.
///
/// When the outermost holder finishes, the work [`when_free`] postponed in
/// the meantime runs, in order.
pub(crate) fn exclusive<R>(f: impl FnOnce() -> R) -> Option<R> {
    if BUSY.with(|busy| busy.replace(true)) {
        return None;
    }
    let release = Release;
    let result = f();
    drop(release);
    Some(result)
}

/// Ends an [`exclusive`] hold, also when `f` unwinds.
struct Release;

impl Drop for Release {
    fn drop(&mut self) {
        BUSY.with(|busy| busy.set(false));
        // Not while unwinding: postponed work is application code, and a
        // panic in it now would abort. It runs when the next hold ends.
        if !std::thread::panicking() {
            run_postponed();
        }
    }
}

/// Runs `f`, a read of the framework's state from outside every callback,
/// as its only holder, or returns `None` when a callback holds it. Unlike
/// [`exclusive`], ending the read runs nothing postponed: a getter does not
/// deliver the application's queued work.
pub(crate) fn reading<R>(f: impl FnOnce() -> R) -> Option<R> {
    /// Ends the read, also when `f` unwinds.
    struct Read;
    impl Drop for Read {
        fn drop(&mut self) {
            BUSY.with(|busy| busy.set(false));
        }
    }
    if BUSY.with(|busy| busy.replace(true)) {
        return None;
    }
    let _read = Read;
    Some(f())
}

/// Whether a callback on this thread holds the framework's state, so a
/// callback that runs now is nested inside it.
pub(crate) fn busy() -> bool {
    BUSY.with(Cell::get)
}

/// Runs `f` now, or — inside a callback that holds the framework's state —
/// once that callback is done, under the panic guard as `entry` on `hwnd`.
/// For a message that must not be lost but cannot be handled under another
/// callback's borrow.
///
/// Order is kept: while earlier work is still waiting (or being run), `f`
/// waits behind it rather than overtaking it.
pub(crate) fn when_free(entry: &'static str, hwnd: HWND, f: impl FnOnce() + 'static) {
    when_free_for(entry, hwnd, hwnd, f);
}

fn when_free_for(entry: &'static str, hwnd: HWND, about: HWND, f: impl FnOnce() + 'static) {
    let waiting = DRAINING.with(Cell::get) || LATER.with(|later| !later.borrow().is_empty());
    if !busy() && !waiting {
        f();
        return;
    }
    let window = hwnd as usize;
    LATER.with(|later| {
        let work = Box::new(move || {
            super::message_loop::guarded(entry, window as HWND, || (), f);
        });
        later.borrow_mut().push_back(Postponed { about, work });
    });
    if !busy() {
        run_postponed();
    }
}

/// Runs `f` with the postponed work held back, also when `f` ends a hold:
/// the panic boundary decides and applies the panic policy before any
/// queued application work runs (and discards it when the run ends).
pub(crate) fn holding_postponed<R>(f: impl FnOnce() -> R) -> R {
    let outer = DRAINING.with(|draining| draining.replace(true));
    let result = f();
    DRAINING.with(|draining| draining.set(outer));
    if !outer && !busy() {
        run_postponed();
    }
    result
}

thread_local! {
    /// How many [`quietly`] scopes are open on this thread.
    static QUIET: Cell<u32> = const { Cell::new(0) };
}

/// Runs `f`, a write of the framework's own to its native controls, with
/// the notifications those controls send about it muted: a programmatic
/// set is never reported as the person's edit (L6-F21, U31). GTK's
/// `NativeRegistry::quietly`, Android's `Bridge.muted`.
pub(crate) fn quietly<R>(f: impl FnOnce() -> R) -> R {
    struct Loud;
    impl Drop for Loud {
        fn drop(&mut self) {
            QUIET.with(|quiet| quiet.set(quiet.get() - 1));
        }
    }
    QUIET.with(|quiet| quiet.set(quiet.get() + 1));
    let _loud = Loud;
    f()
}

/// Whether a control notification arriving now was caused by one of the
/// framework's own writes ([`quietly`]).
pub(crate) fn quiet() -> bool {
    QUIET.with(Cell::get) > 0
}

/// [`with_runtime`] through [`when_free`]: the work runs against `hwnd`'s
/// runtime now, or once the callback holding the state is done — resolved
/// now, so it arrives even if the window is gone by then.
pub(crate) fn with_runtime_when_free(
    entry: &'static str,
    hwnd: HWND,
    f: impl FnOnce(&mut Runtime) + 'static,
) {
    with_runtime_when_free_for(entry, hwnd, hwnd, f);
}

/// As [`with_runtime_when_free`], for work that keeps the window of a
/// `control` in `hwnd` and looks for its node when it runs: until then no other
/// node may get that window ([`postponed_for`]).
pub(crate) fn with_runtime_when_free_for(
    entry: &'static str,
    hwnd: HWND,
    control: HWND,
    f: impl FnOnce(&mut Runtime) + 'static,
) {
    let Some(runtime) = runtime_ref(hwnd) else { return };
    when_free_for(entry, hwnd, control, move || {
        let _ = runtime.with(f);
    });
}

thread_local! {
    /// How many messages are being answered on this thread, each inside the
    /// answer to the one before.
    static ANSWERS: Cell<u32> = const { Cell::new(0) };
    /// The windows this thread is in the middle of a message of: theirs is
    /// being handled, or they are telling of something.
    static IN_USE: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
}

/// Runs `f`, which answers a message or a client's call. Whatever can render
/// goes through here once: our loop before it passes a message on and after
/// that, a top-level window's procedure, what an input method tells a
/// container, the save timer, UI Automation and a drag of OLE's, and postponed
/// work.
///
/// Left out is what renders nothing. The procedures of our other windows (the
/// ear, the listener for a second launch, canvases, surfaces and, but for the
/// input method, containers) and those put before a control's own (padding, UI
/// Automation) paint, measure, make a provider, or pass a message on, to a
/// top-level window for one. The first render of a run has no row that could
/// leave, and its end takes every window along. What a host calls
/// (`native::embed`) hands us a message, places a window of ours, which tells
/// us of it in a message, or reads.
pub(crate) fn answering<R>(f: impl FnOnce() -> R) -> R {
    struct Answered;
    impl Drop for Answered {
        fn drop(&mut self) {
            ANSWERS.with(|answers| answers.set(answers.get() - 1));
        }
    }
    ANSWERS.with(|answers| answers.set(answers.get() + 1));
    let _answered = Answered;
    f()
}

/// Whether the answer being given is inside another: in a loop that one runs
/// (a dialog, a menu, the moving of a window), to a message it sent, or of work
/// it postponed. A scroll is the answer to its own message and inside none.
pub(crate) fn answers_inside_another() -> bool {
    ANSWERS.with(Cell::get) > 1
}

/// Runs `f` while `hwnd` is in the middle of a message: its procedure goes on
/// with that afterwards, as a button's does when what it told of is answered.
pub(crate) fn in_use<R>(hwnd: HWND, f: impl FnOnce() -> R) -> R {
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            IN_USE.with(|windows| super::win32::ignored_by_contract(windows.borrow_mut().pop()));
        }
    }
    IN_USE.with(|windows| windows.borrow_mut().push(hwnd));
    let _done = Done;
    f()
}

/// Those of the windows [`in_use`] that are `which`.
pub(crate) fn used(which: impl Fn(HWND) -> bool) -> Vec<HWND> {
    IN_USE.with(|windows| windows.borrow().iter().copied().filter(|hwnd| which(*hwnd)).collect())
}

fn run_postponed() {
    /// Ends the drain, also when postponed work unwinds.
    struct Drained;
    impl Drop for Drained {
        fn drop(&mut self) {
            DRAINING.with(|draining| draining.set(false));
        }
    }
    if DRAINING.with(|draining| draining.replace(true)) {
        return;
    }
    let _drained = Drained;
    while let Some(Postponed { work, .. }) = LATER.with(|later| later.borrow_mut().pop_front()) {
        answering(work);
    }
}

/// Whether work is postponed that is about a window that is `which`.
pub(crate) fn postponed_for(which: impl Fn(HWND) -> bool) -> bool {
    LATER.with(|later| later.borrow().iter().any(|postponed| which(postponed.about)))
}

/// Whether no work is postponed on this thread.
#[cfg(test)]
pub(crate) fn postponed_is_empty() -> bool {
    LATER.with(|later| later.borrow().is_empty())
}

/// Drops postponed work that was never run, when the windows it was for
/// are gone (the end of a run or of a guest loop): a later run on this
/// thread must not receive it.
pub(crate) fn discard_postponed() {
    LATER.with(|later| later.borrow_mut().clear());
}

/// The id of the thread that created `hwnd`, or `0` for a null or
/// destroyed handle.
pub(crate) fn window_thread(hwnd: HWND) -> u32 {
    // SAFETY: `GetWindowThreadProcessId` accepts any handle value,
    // returning 0 for an invalid one, and a null process-id pointer is
    // documented as "not requested".
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
            hwnd,
            std::ptr::null_mut(),
        )
    }
}

pub(crate) fn current_thread() -> u32 {
    // SAFETY: takes no arguments.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }
}

/// The top-level ancestor of `hwnd`, or a null handle if there is none.
///
/// Returning the null handle rather than an `Option` matches how the
/// callers here use it: every consumer feeds the result straight into
/// [`with_runtime`]/[`RuntimeSlot::get`], both of which already treat a
/// null handle as "no runtime" — `GetWindowLongPtrW` is documented to
/// accept any handle value, including an invalid one, and simply return
/// `0`.
///
/// "Top-level" means the nearest ancestor (or `hwnd` itself) that is one of
/// this backend's root windows — which, for a tree embedded in a host's
/// window (`EmbeddedRoot`), is a child window, not `GA_ROOT`'s answer (the
/// host's own top-level window, which has no runtime). The window that hears
/// for such a tree (`native::ear`) has its root too. A window with no
/// such ancestor answers as `GA_ROOT` does.
pub(crate) fn root_window(hwnd: HWND) -> HWND {
    if let Some(root) = super::ear::root_of(hwnd) {
        return root;
    }
    let mut current = hwnd;
    while !current.is_null() {
        if is_framework_root(current) {
            return current;
        }
        current = ancestor(current, GA_PARENT);
    }
    ancestor(hwnd, GA_ROOT)
}

/// `hwnd`'s ancestor of kind `flags` (`GA_PARENT`, `GA_ROOT`, …), or null
/// when there is none.
pub(crate) fn ancestor(hwnd: HWND, flags: GET_ANCESTOR_FLAGS) -> HWND {
    // SAFETY: `GetAncestor` accepts any window handle, including a null or
    // already-destroyed one, and returns null when there is no such
    // ancestor; it takes no pointer arguments.
    unsafe { GetAncestor(hwnd, flags) }
}

/// Whether `hwnd` itself is enabled, and whether it is shown (its own
/// `WS_VISIBLE` and every ancestor's); both false for a null or destroyed
/// handle.
pub(crate) fn window_state(hwnd: HWND) -> (bool, bool) {
    // SAFETY: `IsWindowEnabled` and `IsWindowVisible` accept any window
    // handle, including a null or already-destroyed one (answering false),
    // and take no pointer arguments.
    unsafe { (IsWindowEnabled(hwnd) != 0, IsWindowVisible(hwnd) != 0) }
}

/// Whether `hwnd` is of this backend's root window class.
pub(crate) fn is_framework_root(hwnd: HWND) -> bool {
    let mut name = [0_u16; 64];
    // SAFETY: `name` is a writable buffer of the length passed; the call
    // accepts any window handle and returns 0 for an invalid one.
    let length = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW(hwnd, name.as_mut_ptr(), 64)
    };
    // Compared without allocating: every guarded callback asks this.
    usize::try_from(length).is_ok_and(|length| {
        name.get(..length)
            .is_some_and(|name| name.iter().copied().eq(super::WINDOW_CLASS_NAME.encode_utf16()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_ref_round_trips_a_borrow_it_was_built_from() {
        let mut value = 41_u32;
        // SAFETY: `value` outlives `host` (both are locals of this test,
        // and `host` is dropped first), and the original `&mut value` is
        // not touched again while `host` is alive.
        let host = unsafe { HostRef::new(&mut value) };
        // SAFETY: no other borrow of `value` is live here.
        unsafe { host.with(|slot| *slot += 1) };
        // SAFETY: as above.
        let observed = unsafe { host.with(|slot| *slot) };
        assert_eq!(observed, 42);
    }

    #[test]
    fn with_runtime_on_a_window_that_never_published_one_is_none() {
        let window = super::super::test_support::TestWindow::new();
        assert!(
            with_runtime(window.hwnd, |_| ()).is_none(),
            "a window whose GWLP_USERDATA was never set must resolve to no runtime"
        );
    }

    #[test]
    fn a_runtime_is_never_resolved_from_a_thread_that_does_not_own_the_window() {
        // A window of the crate's own class, owned by this thread. From any
        // other thread it must never resolve — in a debug build that is a
        // loud programming error, in release a quiet `None`; never a
        // `&mut Runtime` on the wrong thread.
        let window = super::super::test_support::TestWindow::top_level_class();
        let hwnd = window.hwnd as usize;
        let outcome =
            std::thread::spawn(move || with_runtime(hwnd as HWND, |_| ()).is_none()).join();
        if cfg!(debug_assertions) {
            assert!(outcome.is_err(), "a debug build reports the misuse");
        } else {
            assert_eq!(outcome.ok(), Some(true));
        }
    }

    #[test]
    fn with_runtime_on_a_null_handle_is_none_rather_than_a_crash() {
        assert!(with_runtime(std::ptr::null_mut(), |_| ()).is_none());
    }

    #[test]
    fn root_window_of_a_message_only_window_is_itself() {
        let window = super::super::test_support::TestWindow::new();
        assert_eq!(
            root_window(window.hwnd),
            window.hwnd,
            "a message-only window has no further top-level ancestor, so GA_ROOT is itself"
        );
    }
}
