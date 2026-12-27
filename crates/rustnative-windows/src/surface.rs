//! The public half of the native-surface escape hatch: turning the
//! [`SurfaceId`] an application receives in `Event::SurfaceResized` into a
//! window handle its own renderer can attach to.

use std::hash::{Hash, Hasher};
use std::num::NonZeroIsize;
use std::sync::Arc;

use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle,
    Win32WindowHandle, WindowHandle,
};
use rustnative_core::SurfaceId;

use crate::native::graphics::surface::{Kept, lookup};

/// A native surface's window, in the form every Rust graphics library
/// accepts: it implements [`HasWindowHandle`] and [`HasDisplayHandle`], so
/// it can be handed straight to `wgpu::Instance::create_surface`,
/// `ash-window`, `glutin`, and friends.
///
/// `Send` and `Sync`, so it can be given to a render thread. The window
/// lasts as long as the handle does: when the node is removed, or its window
/// closed, while a handle is held, the surface leaves the screen and
/// [`HasWindowHandle::window_handle`] reports [`HandleError::Unavailable`],
/// but what already borrowed the window goes on presenting into it. Drop the
/// handle (and whatever was made from it) to let the window go. A window
/// cannot outlast its thread, so join the render thread before the thread
/// that called `Platform::run` ends.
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
    /// The raw `HWND` value, for APIs that take one directly (DXGI's
    /// `CreateSwapChainForHwnd`, for instance): valid while this handle is
    /// held.
    #[must_use]
    pub fn hwnd(&self) -> isize {
        self.kept.hwnd.get()
    }
}

impl HasWindowHandle for SurfaceHandle {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        if !self.kept.is_placed() {
            return Err(HandleError::Unavailable);
        }
        let mut raw = Win32WindowHandle::new(self.kept.hwnd);
        raw.hinstance = NonZeroIsize::new(crate::native::util::module_instance() as isize);
        // SAFETY: the window exists, and is destroyed only once nothing
        // holds `kept`, which `self` does for the whole borrow (or with its
        // thread; see the type's documentation).
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(raw)) })
    }
}

impl HasDisplayHandle for SurfaceHandle {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::windows())
    }
}

/// The window behind native surface `surface`, if it still exists.
///
/// Call it on the thread that runs the application — typically from a
/// component's `update` when `Event::SurfaceResized` arrives, which is also
/// where the surface's size is known. Surfaces belong to the UI thread that
/// created them, so this returns `None` on any other thread; hand the
/// resulting [`SurfaceHandle`] to a render thread instead.
///
/// ```no_run
/// use rustnative_core::Event;
///
/// # fn update(event: Event) {
/// if let Event::SurfaceResized { surface, size, .. } = event {
///     if let Some(handle) = rustnative_windows::native_surface(surface) {
///         // e.g. `instance.create_surface(handle)` with wgpu, sized to `size`.
///         let _ = (handle, size);
///     }
/// }
/// # }
/// ```
#[must_use]
pub fn native_surface(surface: SurfaceId) -> Option<SurfaceHandle> {
    lookup(surface).map(|kept| SurfaceHandle { kept })
}
