//! Native surfaces (`Node::native_surface`; `docs/interop/surface-handoff.md`)
//! on Android: an `RnSurfaceView` the framework places and never paints,
//! whose `Surface` is handed to the application as an `ANativeWindow` in
//! `raw-window-handle` form — what `wgpu`, `ash-window`, and `glutin` take.
//!
//! The application learns of a surface from `Event::SurfaceResized`, raised
//! when the surface is created and whenever its size changes, with its size
//! in device pixels and the display density as `scale_factor`; it turns the
//! event's `SurfaceId` into a handle with [`native_surface`].
//!
//! Android destroys a surface whenever its window is out of sight (every
//! `onStop`) or its view is hidden, and makes a new one when it is back. The
//! application hears of that too: `Event::SurfaceResized` with a size of
//! 0×0, where it drops its swapchain and stops its render thread (L6-F69).
//! What the framework takes away itself, by a render that hides the node or
//! by letting the activity go, it takes back first ([`withdraw`]): handle,
//! then event, then view. What Android takes is told before
//! `surfaceDestroyed` returns, unless Rust is at work just then; the handle
//! is released there in either case, and the event follows that work. A
//! node that was removed has no component to hear of it: its removal is the
//! notice, and the handle is released before its view goes. A handle kept
//! past any of these does not dangle — it holds the `ANativeWindow`, whose
//! presents then fail — and its `window_handle()` reports
//! `HandleError::Unavailable` (L6-F34).

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use raw_window_handle::{
    AndroidDisplayHandle, AndroidNdkWindowHandle, DisplayHandle, HandleError, HasDisplayHandle,
    HasWindowHandle, RawDisplayHandle, RawWindowHandle, WindowHandle,
};
use rustnative_core::{Event, NodeId, NodeKind, Scalar, Size, SurfaceId, TreeSnapshot};

/// An `ANativeWindow` held by a reference of its own, given back with the
/// last clone of what holds it.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Held(NonNull<c_void>);

// SAFETY: an `ANativeWindow` is reference counted and may be used from any
// thread (the NDK's contract), and `Held` keeps one reference.
unsafe impl Send for Held {}
// SAFETY: as above.
unsafe impl Sync for Held {}

impl Drop for Held {
    fn drop(&mut self) {
        #[cfg(target_os = "android")]
        crate::jni_host::release_native_window(self.0.as_ptr());
    }
}

/// Every live surface's `ANativeWindow`, by surface id.
static WINDOWS: Mutex<Option<HashMap<u64, Arc<Held>>>> = Mutex::new(None);

fn with_windows<R>(f: impl FnOnce(&mut HashMap<u64, Arc<Held>>) -> R) -> R {
    let mut windows = WINDOWS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(windows.get_or_insert_with(HashMap::new))
}

/// A native surface's handle. It holds the surface's `ANativeWindow`, so
/// whatever was made from it may go on using the window until the last clone
/// is dropped, even after the surface is destroyed; presents then fail.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SurfaceHandle {
    id: SurfaceId,
    window: Arc<Held>,
}

impl SurfaceHandle {
    /// The surface it is a handle to.
    #[must_use]
    pub const fn id(&self) -> SurfaceId {
        self.id
    }

    fn alive(&self) -> bool {
        with_windows(|windows| {
            windows.get(&self.id.raw()).is_some_and(|live| Arc::ptr_eq(live, &self.window))
        })
    }
}

impl HasWindowHandle for SurfaceHandle {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        if !self.alive() {
            return Err(HandleError::Unavailable);
        }
        let raw = RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(self.window.0));
        // SAFETY: `self` holds a reference to the window for the whole
        // borrow, whatever happens to the surface meanwhile.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

impl HasDisplayHandle for SurfaceHandle {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        if !self.alive() {
            return Err(HandleError::Unavailable);
        }
        // SAFETY: Android's display handle carries nothing to dangle.
        Ok(unsafe {
            DisplayHandle::borrow_raw(RawDisplayHandle::Android(AndroidDisplayHandle::new()))
        })
    }
}

/// The handle of surface `id`, while it exists.
#[must_use]
pub fn native_surface(id: SurfaceId) -> Option<SurfaceHandle> {
    let window = with_windows(|windows| windows.get(&id.raw()).cloned())?;
    Some(SurfaceHandle { id, window })
}

/// The surface id of the view tagged `tag` in the activity numbered
/// `activity` (`registry::WindowRuntime::activity_id`).
#[allow(clippy::cast_sign_loss, reason = "the tag's bits, as the low half")]
pub(crate) const fn surface_id(activity: u64, tag: i32) -> SurfaceId {
    SurfaceId::from_raw((activity << 32) | (tag as u32 as u64))
}

/// Gives back the `ANativeWindow` of a surface, so no handle to it says it
/// is alive; whether it was still held.
pub(crate) fn release(id: SurfaceId) -> bool {
    let held = with_windows(|windows| windows.remove(&id.raw()));
    held.is_some()
}

/// The tags (each the low half of its id) of the views in activity `activity` whose surface is held.
fn held_in(activity: u64) -> Vec<i32> {
    with_windows(|windows| {
        windows
            .keys()
            .filter(|raw| **raw >> 32 == activity)
            .filter_map(|raw| i32::try_from(raw & 0xffff_ffff).ok())
            .collect()
    })
}

/// Whether `node` is a surface that `tree` shows.
pub(crate) fn shown(tree: &TreeSnapshot, node: NodeId) -> bool {
    let mut at = tree.get(node);
    if at.is_none_or(|node| node.kind != NodeKind::Surface || node.foreign.is_some()) {
        return false;
    }
    while let Some(node) = at {
        if node.hidden {
            return false;
        }
        at = node.parent.and_then(|parent| tree.get(parent));
    }
    true
}

/// Takes back the surfaces of activity `activity` that `tree`, about to be
/// realized, does not show, before Android does: each is released, then its
/// node told through `tell` that it is 0×0. Returns those nodes. `node_of`
/// is the node of a view's tag. A node that is not in the tree has no
/// component to hear of it; being taken out was its notice.
pub(crate) fn withdraw(
    activity: u64,
    tree: &TreeSnapshot,
    node_of: impl Fn(i32) -> Option<NodeId>,
    density: f32,
    mut tell: impl FnMut(Event),
) -> Vec<NodeId> {
    let mut told = Vec::new();
    for tag in held_in(activity) {
        let node = node_of(tag);
        if node.is_some_and(|node| shown(tree, node)) {
            continue;
        }
        let id = surface_id(activity, tag);
        release(id);
        if let Some(node) = node.filter(|node| tree.contains(*node)) {
            tell(lost(node, id, density));
            told.push(node);
        }
    }
    told
}

/// What a node hears when its surface is taken.
fn lost(node: NodeId, surface: SurfaceId, density: f32) -> Event {
    Event::SurfaceResized {
        target: node,
        surface,
        size: Size::new(0, 0),
        scale_factor: Scalar::new(density),
    }
}

/// `RnSurfaceView.CREATED`.
#[cfg(target_os = "android")]
pub(crate) const CREATED: i64 = 1;
/// `RnSurfaceView.DESTROYED`.
#[cfg(target_os = "android")]
pub(crate) const DESTROYED: i64 = 3;

#[cfg(target_os = "android")]
pub(crate) use platform::{changed, release_all, shown_again, take_all};

#[cfg(target_os = "android")]
mod platform {
    use rustnative_core::{Event, NodeId, Scalar, Size, WindowId};

    use std::ptr::NonNull;
    use std::sync::Arc;

    use super::{
        CREATED, DESTROYED, Held, held_in, lost, release, shown, surface_id, with_windows,
    };
    use crate::Error;
    use crate::jni_host::{Arg, Class, call_static};
    use crate::registry::WindowRegistry;

    const CHANGED: i64 = 2;

    /// The surface of the view tagged `tag` (`node`'s, while it is in the
    /// tree) was created, resized, or destroyed. A destroyed one was
    /// released as Android said so (`backend::view_event`).
    pub(crate) fn changed(
        registry: &mut WindowRegistry,
        window: WindowId,
        node: Option<NodeId>,
        tag: i32,
        what: i64,
        packed: i64,
    ) -> Result<(), Error> {
        let Some(node) = node else { return Ok(()) };
        let Some(runtime) = registry.windows.get_mut(&window) else { return Ok(()) };
        let id = surface_id(runtime.activity_id, tag);
        let density = runtime.density;
        if what == DESTROYED {
            // This runs inside `surfaceDestroyed`, so what the application
            // stops here has stopped before Android takes the surface.
            return registry.dispatch(window, lost(node, id, density));
        }
        let Some(renderer) = runtime.renderer.as_mut() else { return Ok(()) };
        if !shown(&renderer.snapshot, node) {
            // Made before what it is in was hidden, and heard of since: it
            // is told when it is shown (`shown_again`).
            renderer.withhold(node);
            return Ok(());
        }
        let Some(view) = renderer.view(node).cloned() else { return Ok(()) };
        if what == CREATED || with_windows(|windows| !windows.contains_key(&id.raw())) {
            let surface = call_static(
                Class::Surface,
                "surface",
                "(Landroid/view/View;)Landroid/view/Surface;",
                &[Arg::Obj(&view)],
            )?
            .obj();
            let Some(surface) = surface else { return Ok(()) };
            let Some(native) = NonNull::new(crate::jni_host::native_window(&surface)?) else {
                return Ok(());
            };
            let held = Arc::new(Held(native));
            drop(with_windows(|windows| windows.insert(id.raw(), held)));
        }
        let width = u32::try_from((packed >> 32) & 0xffff_ffff).unwrap_or(0);
        let height = u32::try_from(packed & 0xffff_ffff).unwrap_or(0);
        registry.dispatch(
            window,
            Event::SurfaceResized {
                target: node,
                surface: id,
                size: Size::new(width, height),
                scale_factor: Scalar::new(density),
            },
        )
    }

    /// A surface taken back from `node` is in the tree again: if Android
    /// never took it, it is the node's again.
    pub(crate) fn shown_again(
        registry: &mut WindowRegistry,
        window: WindowId,
        node: NodeId,
    ) -> Result<(), Error> {
        let Some(runtime) = registry.windows.get(&window) else { return Ok(()) };
        let object = runtime.renderer.as_ref().and_then(|renderer| renderer.registry.get(node));
        let Some(object) = object else { return Ok(()) };
        let tag = object.tag;
        if with_windows(|windows| windows.contains_key(&surface_id(runtime.activity_id, tag).raw()))
        {
            // Android made another, and has said so.
            return Ok(());
        }
        let [_, _, width, height] = crate::rendering::controls::frame(&object.view);
        let packed = (i64::from(width) << 32) | i64::from(height);
        changed(registry, window, Some(node), tag, CHANGED, packed)
    }

    /// Takes every surface of `window` back while Android still has it, and
    /// tells its node, unless the application has ended: the activity goes,
    /// or its views do.
    pub(crate) fn take_all(registry: &mut WindowRegistry, window: WindowId) {
        let Some(runtime) = registry.windows.get(&window) else { return };
        let (activity, density) = (runtime.activity_id, runtime.density);
        let node_of = |tag| runtime.renderer.as_ref()?.registry.node_for_tag(tag);
        let held: Vec<_> = held_in(activity).into_iter().map(|tag| (tag, node_of(tag))).collect();
        for (tag, node) in held {
            let id = surface_id(activity, tag);
            release(id);
            if let Some(node) = node.filter(|_| !registry.ended) {
                crate::registry::tell(&registry.application, window, lost(node, id, density));
            }
        }
    }

    /// Releases every surface of activity `activity` (its views are going).
    pub(crate) fn release_all(activity: u64) {
        for tag in held_in(activity) {
            release(surface_id(activity, tag));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_surface_with_no_window_has_no_handle() {
        let id = surface_id(7, 3);
        assert_eq!(id.raw(), (7 << 32) | 3);
        assert!(native_surface(id).is_none());
        // A handle whose window was released reports it, rather than
        // handing out a dangling pointer.
        let handle = SurfaceHandle { id, window: Arc::new(Held(NonNull::dangling())) };
        assert!(matches!(handle.window_handle(), Err(HandleError::Unavailable)));
    }

    // The node of a surface its own render hid or removed heard of it, and
    // its handle said so, only once Android had taken it.
    #[test]
    fn a_surface_the_next_tree_does_not_show_is_taken_back_and_its_node_told() {
        use rustnative_core::{LayoutStyle, Node};
        let surface = |key: &str| Node::native_surface(key, LayoutStyle::default());
        let hold = |tag| {
            let id = surface_id(9, tag);
            with_windows(|windows| windows.insert(id.raw(), Arc::new(Held(NonNull::dangling()))));
            id
        };
        let [shown, hidden, inside, gone] = [1, 2, 3, 4].map(hold);
        let other = surface_id(10, 1);
        with_windows(|windows| windows.insert(other.raw(), Arc::new(Held(NonNull::dangling()))));
        let mut tree = TreeSnapshot::default();
        let children = [
            surface("shown"),
            surface("hidden").hidden(true),
            Node::column("box", [surface("inside")]).hidden(true),
        ];
        tree.update(&Node::column("root", children), None).unwrap();
        let keys = ["shown", "hidden", "inside", "gone"].map(NodeId::from_key);
        let node_of = |tag: i32| keys.get(usize::try_from(tag).ok()? - 1).copied();
        let mut heard = Vec::new();
        let mut told = withdraw(9, &tree, node_of, 1.0, |event| {
            let Event::SurfaceResized { target, surface, size, .. } = event else {
                panic!("{event:?}")
            };
            assert_eq!(size, Size::new(0, 0));
            assert!(native_surface(surface).is_none(), "released before its node hears");
            heard.push(target);
        });
        let mut expected = keys[1..3].to_vec();
        for nodes in [&mut told, &mut heard, &mut expected] {
            nodes.sort_unstable();
        }
        assert_eq!((&told, &heard), (&expected, &expected));
        assert!(native_surface(shown).is_some());
        assert!([hidden, inside, gone].iter().all(|id| native_surface(*id).is_none()));
        assert!(native_surface(other).is_some(), "another activity's");
        assert!(release(shown) && release(other) && !release(gone));
    }

    // L6-F34: the window was only an address, so a render thread's borrow
    // could outlive it.
    #[test]
    fn a_handle_holds_its_window_after_the_surface_is_gone() {
        let id = surface_id(8, 4);
        with_windows(|windows| windows.insert(id.raw(), Arc::new(Held(NonNull::dangling()))));
        let handle = native_surface(id).unwrap();
        assert!(handle.window_handle().is_ok());
        let held = Arc::downgrade(&handle.window);
        drop(with_windows(|windows| windows.remove(&id.raw())));
        assert!(matches!(handle.window_handle(), Err(HandleError::Unavailable)));
        assert!(held.upgrade().is_some(), "the handle still holds the window");
        drop(handle);
        assert!(held.upgrade().is_none(), "and gives it back");
    }
}
