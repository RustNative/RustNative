//! Native surfaces: bare child windows an application renders into itself.
//!
//! The framework creates the window, positions and sizes it with layout,
//! and otherwise leaves it alone — no painting, no background erase — so a
//! swapchain attached to it owns every pixel. The window is identified to
//! the application by a [`SurfaceId`], handed out in
//! `Event::SurfaceResized`, which [`crate::native_surface`] turns back into
//! a handle. The lookup goes through a per-thread table rather than through
//! the window's `Runtime`, so it works from inside a component's `update`,
//! where the runtime is already borrowed.
//!
//! # Whose window it is
//!
//! The node's and, while any is held, its [`crate::SurfaceHandle`]s': a
//! render thread may be presenting into it when the UI thread removes the
//! node. Both hold the same [`Kept`]. The node letting go first hides the
//! window and moves it out of the tree, and the last handle dropped has it
//! destroyed (L6-F31). Only the end of the UI thread, with which Windows
//! destroys every window of that thread, comes before that.

use std::cell::RefCell;
use std::collections::HashMap;
use std::num::NonZeroIsize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use rustnative_core::SurfaceId;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ValidateRect;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, HWND_MESSAGE, PostMessageW, SW_HIDE, SetParent, ShowWindow,
    WM_APP, WM_ERASEBKGND, WM_GETOBJECT, WM_NCDESTROY, WM_PAINT,
};

use crate::native::util::within;
use crate::native::win32::{best_effort, ignored_by_contract};

/// The registered class name for native-surface windows.
pub(crate) const SURFACE_CLASS_NAME: &str = "RustNativeFrameworkSurface";

/// Posted to a surface whose last handle was dropped after its node; its
/// own handle in `wParam` says it is for this window.
const WM_FRAMEWORK_SURFACE_RELEASED: u32 = WM_APP + 9;

/// A surface's window, for as long as something holds this.
#[derive(Debug)]
pub(crate) struct Kept {
    pub(crate) id: SurfaceId,
    pub(crate) hwnd: NonZeroIsize,
    /// Whether the node still has it: no handle is given out after.
    placed: AtomicBool,
    /// Whether the window exists.
    exists: AtomicBool,
}

impl Kept {
    /// Whether the surface is still its node's.
    pub(crate) fn is_placed(&self) -> bool {
        self.placed.load(Ordering::Acquire) && self.exists.load(Ordering::Acquire)
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        if self.exists.load(Ordering::Acquire) {
            let hwnd = self.hwnd.get() as HWND;
            // Only its own thread may destroy a window, and this is whatever
            // thread held the last handle.
            // SAFETY: `PostMessageW` takes any window handle, and no pointer.
            let posted =
                unsafe { PostMessageW(hwnd, WM_FRAMEWORK_SURFACE_RELEASED, hwnd as usize, 0) } != 0;
            best_effort(posted, "PostMessageW(surface)", "it lasts as long as its thread");
        }
    }
}

struct Surface {
    /// The node's hold on it, until the node goes.
    node: Option<Arc<Kept>>,
    kept: Weak<Kept>,
}

thread_local! {
    static SURFACES: RefCell<HashMap<isize, Surface>> = RefCell::new(HashMap::new());
}

/// Registers a newly created surface window, returning its identifier.
pub(crate) fn register(hwnd: NonZeroIsize) -> SurfaceId {
    /// Across threads, as a handle and its surface's id are.
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = SurfaceId::from_raw(NEXT.fetch_add(1, Ordering::Relaxed));
    let kept =
        Arc::new(Kept { id, hwnd, placed: AtomicBool::new(true), exists: AtomicBool::new(true) });
    let surface = Surface { kept: Arc::downgrade(&kept), node: Some(kept) };
    SURFACES.with(|surfaces| surfaces.borrow_mut().insert(hwnd.get(), surface));
    id
}

/// The window for `id`, if a node of this thread still has it.
pub(crate) fn lookup(id: SurfaceId) -> Option<Arc<Kept>> {
    SURFACES.with(|surfaces| {
        surfaces
            .borrow()
            .values()
            .filter_map(|surface| surface.node.as_ref())
            .find(|kept| kept.id == id && kept.is_placed())
            .cloned()
    })
}

/// Takes the surface out of the tree, which is about to go: no more handles
/// are given out, and one that is held keeps the window through the
/// destruction of the one it was in.
pub(crate) fn withdraw(hwnd: HWND) {
    let kept = SURFACES.with(|surfaces| surfaces.borrow().get(&(hwnd as isize))?.node.clone());
    let Some(kept) = kept else { return };
    // Handles come from `lookup`, on this thread, so from here on their
    // number only falls: the table's own and `kept` are the other two.
    if kept.placed.swap(false, Ordering::AcqRel) && Arc::strong_count(&kept) > 2 {
        // SAFETY: a live window of this thread, and the documented parent of
        // message-only windows. `ShowWindow` answers what it was before.
        let moved = unsafe {
            ignored_by_contract(ShowWindow(hwnd, SW_HIDE));
            !SetParent(hwnd, HWND_MESSAGE).is_null()
        };
        best_effort(moved, "SetParent(surface)", "the surface goes with its window");
    }
}

/// The surfaces inside `root`, which is about to be destroyed: Windows
/// destroys the children with it, so whatever destroys a window lets go of
/// these first, by one of the two functions below.
fn inside(root: HWND) -> impl Iterator<Item = HWND> {
    let inside = SURFACES.with(|surfaces| within(root, surfaces.borrow().keys().copied()));
    inside.into_iter().map(|hwnd| hwnd as HWND)
}

/// [`withdraw`], for a container (`registry::NativeObject::destroy`): the
/// nodes of what is inside may still be there, and let go of it themselves.
pub(crate) fn withdraw_within(root: HWND) {
    inside(root).for_each(withdraw);
}

/// [`release`], for the `WM_DESTROY` of a top-level or embedded window,
/// whoever sent it there and also when the runtime that knows its surfaces
/// is held further up the stack (review B3). The nodes go with the window,
/// but its runtime is kept until the run ends, and would hold the window of
/// a surface nobody draws to until then.
pub(crate) fn release_within(root: HWND) {
    inside(root).for_each(release);
}

/// The node's hold on its surface ends: the window is destroyed, now or
/// when the last handle is dropped.
pub(crate) fn release(hwnd: HWND) {
    withdraw(hwnd);
    let node =
        SURFACES.with(|surfaces| surfaces.borrow_mut().get_mut(&(hwnd as isize))?.node.take());
    if let Some(kept) = node.and_then(Arc::into_inner) {
        // So dropping it does not ask for what is done here.
        kept.exists.store(false, Ordering::Release);
        destroy(hwnd);
    }
}

fn destroy(hwnd: HWND) {
    // SAFETY: a window of this thread that nothing else holds. Sends
    // `WM_NCDESTROY`, which drops it from the table; nothing is borrowed.
    let destroyed = unsafe { DestroyWindow(hwnd) } != 0;
    best_effort(destroyed, "DestroyWindow(surface)", "it was destroyed with its window");
}

/// The window is gone, whoever destroyed it.
fn unregister(hwnd: HWND) {
    let surface = SURFACES.with(|surfaces| surfaces.borrow_mut().remove(&(hwnd as isize)));
    if let Some(kept) = surface.as_ref().and_then(|surface| surface.kept.upgrade()) {
        kept.exists.store(false, Ordering::Release);
    }
}

pub(crate) unsafe extern "system" fn surface_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    crate::native::message_loop::guarded(
        "surface_proc",
        hwnd,
        // SAFETY: exactly what Win32 delivered; the default handling is
        // valid for any message.
        || unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
        || surface_proc_impl(hwnd, message, wparam, lparam),
    )
}

fn surface_proc_impl(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: exactly what Win32 delivered; the default handling is valid
    // for any message.
    let default = || unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    match message {
        // The application's renderer owns every pixel: the framework
        // neither erases nor paints, only acknowledges the paint so Windows
        // stops asking for one.
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            // SAFETY: `hwnd` is live; a null rectangle validates the whole
            // client area.
            unsafe { ValidateRect(hwnd, std::ptr::null()) };
            0
        }
        WM_GETOBJECT => crate::native::uia::get_object(
            hwnd,
            windows::Win32::Foundation::WPARAM(wparam),
            windows::Win32::Foundation::LPARAM(lparam),
        )
        .map_or_else(default, |result| result.0),
        WM_FRAMEWORK_SURFACE_RELEASED if wparam == hwnd as usize => {
            destroy(hwnd);
            0
        }
        WM_NCDESTROY => {
            unregister(hwnd);
            default()
        }
        _ => default(),
    }
}
