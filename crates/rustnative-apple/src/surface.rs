//! Native surfaces (Milestone 29's escape hatch): a rendered `Surface` node
//! is a view with a Metal layer of its own, which an application's GPU
//! renderer (wgpu, `objc2-metal`, `MoltenVK`) draws in.
//!
//! The layer has the size of its node in physical pixels and the scale of the
//! display it is on before the component hears `Event::SurfaceResized`.
//!
//! # Lifetime
//!
//! The view lasts as long as its node or a [`SurfaceHandle`] does, so a
//! render thread never draws in an object that is gone.

use std::collections::HashMap;
use std::ffi::c_void;
use std::hash::{Hash, Hasher};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle, WindowHandle,
};
use rustnative_core::SurfaceId;

/// The surfaces that exist, for [`native_surface`]. What is held here keeps
/// nothing alive.
static SURFACES: Mutex<Option<HashMap<u64, Weak<Kept>>>> = Mutex::new(None);

/// A view, which only the main thread may use, and lets go of.
#[derive(Debug)]
struct View(Option<Retained<AnyObject>>);

// SAFETY: nothing but its address is read on another thread, and it is let go
// of on the main one.
unsafe impl Send for View {}
// SAFETY: as above.
unsafe impl Sync for View {}

impl Drop for View {
    fn drop(&mut self) {
        if MainThreadMarker::new().is_none() {
            let view = Self(self.0.take());
            DispatchQueue::main().exec_async(move || drop(view));
        }
    }
}

#[derive(Debug)]
struct Kept {
    id: SurfaceId,
    /// Whether its node still exists.
    placed: AtomicBool,
    view: View,
    /// The view's own layer, which lasts as long as it.
    layer: usize,
}

/// A native surface, in the form every Rust graphics library accepts: it
/// implements [`HasWindowHandle`] and [`HasDisplayHandle`].
///
/// `Send` and `Sync`, so it can be given to a render thread. A library that
/// takes the view from it has to be given it on the main thread, as the
/// system asks; [`Self::metal_layer`] is good on any.
///
/// The surface lasts as long as the handle does: when the node is removed, or
/// its window closed, [`HasWindowHandle::window_handle`] reports
/// [`HandleError::Unavailable`], but what already borrowed it goes on drawing
/// into it, unseen. Drop the handle, and whatever was made from it, to let the
/// surface go.
#[derive(Debug, Clone)]
pub struct SurfaceHandle {
    kept: Arc<Kept>,
}

/// Handles are equal when they are for the same surface.
impl PartialEq for SurfaceHandle {
    fn eq(&self, other: &Self) -> bool {
        self.kept.id == other.kept.id
    }
}

impl Eq for SurfaceHandle {}

impl Hash for SurfaceHandle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.kept.id.hash(state);
    }
}

impl SurfaceHandle {
    /// The surface's id.
    #[must_use]
    pub fn id(&self) -> SurfaceId {
        self.kept.id
    }

    /// The `CAMetalLayer` to draw in, for a library that takes one (wgpu's
    /// `SurfaceTargetUnsafe::CoreAnimationLayer`). It lasts as long as this
    /// handle. `None` once the node is gone.
    #[must_use]
    pub fn metal_layer(&self) -> Option<NonNull<c_void>> {
        let placed = self.kept.placed.load(Ordering::Acquire);
        NonNull::new(std::ptr::with_exposed_provenance_mut(self.kept.layer)).filter(|_| placed)
    }
}

impl HasWindowHandle for SurfaceHandle {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let view = self.kept.view.0.as_ref().ok_or(HandleError::Unavailable)?;
        if !self.kept.placed.load(Ordering::Acquire) {
            return Err(HandleError::Unavailable);
        }
        let view = NonNull::from(&**view).cast::<c_void>();
        #[cfg(target_os = "macos")]
        let raw = RawWindowHandle::AppKit(raw_window_handle::AppKitWindowHandle::new(view));
        #[cfg(not(target_os = "macos"))]
        let raw = RawWindowHandle::UiKit(raw_window_handle::UiKitWindowHandle::new(view));
        // SAFETY: the view lasts as long as `kept`, which `self` holds for the
        // whole borrow.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

impl HasDisplayHandle for SurfaceHandle {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        #[cfg(target_os = "macos")]
        let display = DisplayHandle::appkit();
        #[cfg(not(target_os = "macos"))]
        let display = DisplayHandle::uikit();
        Ok(display)
    }
}

/// The native surface `surface`, while its node exists: what a component
/// hands its renderer when `Event::SurfaceResized` arrives.
///
/// ```no_run
/// use rustnative_core::Event;
///
/// # fn attach(_: rustnative_apple::surface::SurfaceHandle, _: rustnative_core::Size) {}
/// # fn update(event: Event) {
/// if let Event::SurfaceResized { surface, size, .. } = event {
///     if let Some(handle) = rustnative_apple::surface::native_surface(surface) {
///         // e.g. `instance.create_surface(handle)` with wgpu, sized to `size`.
///         attach(handle, size);
///     }
/// }
/// # }
/// ```
#[must_use]
pub fn native_surface(surface: SurfaceId) -> Option<SurfaceHandle> {
    let surfaces = SURFACES.lock().unwrap_or_else(PoisonError::into_inner);
    let kept = surfaces.as_ref()?.get(&surface.raw())?.upgrade()?;
    kept.placed.load(Ordering::Acquire).then_some(SurfaceHandle { kept })
}

/// A surface that is its node's. It is found by its id until this is dropped.
#[derive(Debug)]
pub struct Placed(Arc<Kept>);

impl Placed {
    /// Makes `view` a surface, which draws in `layer`, its own.
    #[must_use]
    pub fn new(view: Retained<AnyObject>, layer: &AnyObject, _main: MainThreadMarker) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = SurfaceId::from_raw(NEXT.fetch_add(1, Ordering::Relaxed));
        let layer = std::ptr::from_ref(layer).expose_provenance();
        let placed = AtomicBool::new(true);
        let kept = Arc::new(Kept { id, placed, view: View(Some(view)), layer });
        let mut surfaces = SURFACES.lock().unwrap_or_else(PoisonError::into_inner);
        surfaces.get_or_insert_default().insert(id.raw(), Arc::downgrade(&kept));
        Self(kept)
    }

    /// Its id.
    #[must_use]
    pub fn id(&self) -> SurfaceId {
        self.0.id
    }
}

impl Drop for Placed {
    fn drop(&mut self) {
        self.0.placed.store(false, Ordering::Release);
        let mut surfaces = SURFACES.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(surfaces) = surfaces.as_mut() {
            surfaces.remove(&self.0.id.raw());
        }
    }
}
