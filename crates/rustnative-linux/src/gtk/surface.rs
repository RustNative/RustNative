//! Native surfaces (Milestone 29's escape hatch): a rendered `Surface` node
//! gets a surface of the display server's own, which an application's GPU
//! renderer (wgpu, ash, glutin) attaches to through `raw-window-handle`.
//!
//! | Display server | Surface |
//! |---|---|
//! | Wayland | a `wl_subsurface` of the toplevel's `wl_surface`, desynchronized, positioned at the node |
//! | X11 | a child X window of the toplevel, mapped at the node's rectangle |
//!
//! The surface follows its node: it is placed each time GTK allocates the
//! node's widget and reported to the component as `Event::SurfaceResized`
//! when its size or scale changes.
//!
//! # Lifetime
//!
//! The node's and, while any is held, its [`SurfaceHandle`]s': a removed
//! node takes its surface off the screen, and the display server's object
//! goes with the last thing that refers to it, wherever that is dropped. So
//! a render thread never presents into an object the UI thread destroyed
//! under it (L6-F31).

use std::collections::HashMap;
use std::ffi::c_void;
use std::hash::{Hash, Hasher};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, Mutex, Weak};

use gtk::prelude::*;
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle,
    RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle, WindowHandle, XlibDisplayHandle,
    XlibWindowHandle,
};
use rustnative_core::{NodeId, Rect, SurfaceId};
use wayland_client::protocol::{
    wl_compositor, wl_registry, wl_subcompositor, wl_subsurface, wl_surface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};

/// The surfaces that exist, for [`native_surface`]. Weak: what is held here
/// keeps nothing alive.
static SURFACES: Mutex<Option<HashMap<u64, Weak<Kept>>>> = Mutex::new(None);

/// A display server's surface, destroyed when the last holder (its node, or
/// a [`SurfaceHandle`]) lets it go.
#[derive(Debug)]
struct Kept {
    id: SurfaceId,
    /// Whether its node still exists.
    placed: AtomicBool,
    native: Native,
}

#[derive(Debug)]
enum Native {
    Wayland {
        connection: Connection,
        surface: wl_surface::WlSurface,
    },
    X11 {
        /// GDK's Xlib display, which GDK keeps open until the process ends.
        display: AtomicPtr<x11::xlib::Display>,
        window: x11::xlib::Window,
    },
}

impl Drop for Kept {
    fn drop(&mut self) {
        match &self.native {
            // The Wayland client library takes requests from any thread.
            Native::Wayland { connection, surface } => {
                surface.destroy();
                flush(connection);
            }
            // GDK owns the X connection, so the request waits for its
            // thread (the process' end takes the window otherwise).
            Native::X11 { display, window } => {
                let (display, window) = (AtomicPtr::new(display.load(Ordering::Relaxed)), *window);
                gtk::glib::idle_add_once(crate::gtk::callbacks::callback!(
                    @unbound
                    "native surface drop",
                    None,
                    || (),
                    move || x11_request(&display, |display| {
                        // SAFETY: the display is open, and `window` is this
                        // module's: nothing refers to it any more.
                        unsafe { x11::xlib::XDestroyWindow(display, window) };
                    })
                ));
            }
        }
    }
}

/// A native surface, in the form every Rust graphics library accepts: it
/// implements [`HasWindowHandle`] and [`HasDisplayHandle`].
///
/// `Send` and `Sync`, so it can be given to a render thread. The surface
/// lasts as long as the handle does: when the node is removed, or its window
/// closed, while a handle is held, the surface leaves the screen and
/// [`HasWindowHandle::window_handle`] reports [`HandleError::Unavailable`],
/// but what already borrowed it goes on presenting into it (on Wayland
/// nothing asks an unseen surface for frames, so a renderer that waits for
/// one should stop). Drop the handle, and whatever was made from it, to let
/// the surface go.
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
}

impl HasWindowHandle for SurfaceHandle {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        if !self.kept.placed.load(Ordering::Acquire) {
            return Err(HandleError::Unavailable);
        }
        let raw = match &self.kept.native {
            Native::Wayland { surface, .. } => NonNull::new(surface.id().as_ptr().cast::<c_void>())
                .map(|surface| RawWindowHandle::Wayland(WaylandWindowHandle::new(surface)))
                .ok_or(HandleError::Unavailable)?,
            Native::X11 { window, .. } => RawWindowHandle::Xlib(XlibWindowHandle::new(*window)),
        };
        // SAFETY: the surface exists, and is destroyed only once nothing
        // holds `kept`, which `self` does for the whole borrow.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

impl HasDisplayHandle for SurfaceHandle {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        let raw = match &self.kept.native {
            Native::Wayland { connection, .. } => {
                NonNull::new(connection.backend().display_ptr().cast::<c_void>())
                    .map(|display| RawDisplayHandle::Wayland(WaylandDisplayHandle::new(display)))
            }
            Native::X11 { display, .. } => {
                NonNull::new(display.load(Ordering::Relaxed).cast::<c_void>())
                    .map(|display| RawDisplayHandle::Xlib(XlibDisplayHandle::new(Some(display), 0)))
            }
        };
        // SAFETY: GDK keeps the display's connection open until the process
        // ends, longer than any surface on it.
        raw.map(|raw| unsafe { DisplayHandle::borrow_raw(raw) }).ok_or(HandleError::Unavailable)
    }
}

/// The native surface `surface`, while its node exists — what a component
/// hands its renderer when `Event::SurfaceResized` arrives.
///
/// ```no_run
/// use rustnative_core::Event;
///
/// # fn update(event: Event) {
/// if let Event::SurfaceResized { surface, size, .. } = event {
///     if let Some(handle) = rustnative_linux::native_surface(surface) {
///         // e.g. `instance.create_surface(handle)` with wgpu, sized to `size`.
///         let _ = (handle, size);
///     }
/// }
/// # }
/// ```
#[must_use]
pub fn native_surface(surface: SurfaceId) -> Option<SurfaceHandle> {
    let kept = SURFACES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()?
        .get(&surface.raw())?
        .upgrade()?;
    kept.placed.load(Ordering::Acquire).then_some(SurfaceHandle { kept })
}

/// The Wayland globals this module needs, bound once for the display and
/// shared by every surface on it (L6-F42).
struct WaylandBinding {
    connection: Connection,
    queue: std::cell::RefCell<wayland_client::EventQueue<Dispatcher>>,
    compositor: wl_compositor::WlCompositor,
    subcompositor: wl_subcompositor::WlSubcompositor,
}

impl WaylandBinding {
    /// The binding for `connection`, made on the first call.
    fn of(connection: &Connection) -> Option<Rc<Self>> {
        thread_local! {
            static BINDING: std::cell::RefCell<Option<Rc<WaylandBinding>>> =
                const { std::cell::RefCell::new(None) };
        }
        BINDING.with(|slot| {
            let mut slot = slot.borrow_mut();
            if let Some(binding) = slot.as_ref().filter(|it| it.connection == *connection) {
                return Some(Rc::clone(binding));
            }
            let (globals, queue) =
                wayland_client::globals::registry_queue_init::<Dispatcher>(connection).ok()?;
            let handle: QueueHandle<Dispatcher> = queue.handle();
            let binding = Rc::new(Self {
                connection: connection.clone(),
                compositor: globals.bind(&handle, 1..=4, ()).ok()?,
                subcompositor: globals.bind(&handle, 1..=1, ()).ok()?,
                queue: std::cell::RefCell::new(queue),
            });
            *slot = Some(Rc::clone(&binding));
            Some(binding)
        })
    }

    /// Drops the events that arrived for this module's objects, and sends
    /// what was asked of them.
    fn sync(&self) {
        crate::gtk::best_effort(
            self.queue.borrow_mut().dispatch_pending(&mut Dispatcher),
            "read the native surfaces' Wayland events",
            "the connection is GTK's, which reports its failure",
        );
        flush(&self.connection);
    }
}

fn flush(connection: &Connection) {
    crate::gtk::best_effort(
        connection.flush(),
        "send a native surface's Wayland requests",
        "the connection is GTK's, which reports its failure",
    );
}

/// What holds a surface at its node's place, which the node's removal ends.
enum Place {
    Wayland { binding: Rc<WaylandBinding>, subsurface: wl_subsurface::WlSubsurface },
    X11,
}

struct Placed {
    kept: Arc<Kept>,
    place: Place,
    rect: Rect,
    /// What was last reported: device-pixel size and scale.
    reported: Option<(rustnative_core::Size, f64)>,
}

/// Every native surface of one window.
#[derive(Default)]
pub(crate) struct NativeSurfaces {
    surfaces: HashMap<NodeId, Placed>,
}

impl std::fmt::Debug for NativeSurfaces {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeSurfaces").field("count", &self.surfaces.len()).finish()
    }
}

fn next_id() -> SurfaceId {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    SurfaceId::from_raw(NEXT.fetch_add(1, Ordering::Relaxed))
}

/// A change to report to the node's component.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct SurfaceChange {
    pub(crate) node: NodeId,
    pub(crate) surface: SurfaceId,
    pub(crate) size: rustnative_core::Size,
    pub(crate) scale: f64,
}

impl NativeSurfaces {
    /// Creates (or moves) `node`'s surface to where `host` is now
    /// allocated in `window`. Returns what changed for the component.
    pub(crate) fn place(
        &mut self,
        node: NodeId,
        host: &gtk::Widget,
        window: &gtk::Window,
    ) -> Option<SurfaceChange> {
        let surface = window.surface()?;
        let (offset_x, offset_y) = window.surface_transform();
        let origin = host.compute_point(window, &gtk::graphene::Point::new(0.0, 0.0))?;
        #[allow(
            clippy::cast_possible_truncation,
            reason = "a pixel position inside one window, rounded"
        )]
        let rect = Rect::new(
            (f64::from(origin.x()) + offset_x).round() as i32,
            (f64::from(origin.y()) + offset_y).round() as i32,
            host.width().max(1),
            host.height().max(1),
        );
        let scale = surface.scale();
        if let std::collections::hash_map::Entry::Vacant(slot) = self.surfaces.entry(node) {
            let (native, place) = create(&surface, rect, scale)?;
            let id = next_id();
            let kept = Arc::new(Kept { id, placed: AtomicBool::new(true), native });
            SURFACES
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_or_insert_with(HashMap::new)
                .insert(id.raw(), Arc::downgrade(&kept));
            slot.insert(Placed { kept, place, rect, reported: None });
        }
        let placed = self.surfaces.get_mut(&node)?;
        if placed.rect != rect {
            reposition(placed, rect, scale);
            placed.rect = rect;
        }
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a widget size times a display scale: small, positive, rounded"
        )]
        let device = |value: i32| (f64::from(value.max(1)) * scale).round() as u32;
        let size = rustnative_core::Size::new(device(rect.width), device(rect.height));
        if placed.reported == Some((size, scale)) {
            return None;
        }
        placed.reported = Some((size, scale));
        Some(SurfaceChange { node, surface: placed.kept.id, size, scale })
    }

    /// Lets go the surfaces of nodes no longer in `keep`.
    pub(crate) fn retain(&mut self, keep: impl Fn(NodeId) -> bool) {
        let gone: Vec<NodeId> = self.surfaces.keys().copied().filter(|node| !keep(*node)).collect();
        for node in gone {
            if let Some(placed) = self.surfaces.remove(&node) {
                unplace(placed);
            }
        }
    }

    /// The nodes that have a surface.
    pub(crate) fn nodes(&self) -> Vec<NodeId> {
        self.surfaces.keys().copied().collect()
    }

    /// Lets every surface go.
    pub(crate) fn release(&mut self) {
        self.retain(|_| false);
    }

    /// The Wayland globals of each surface; none on X11, which has none.
    #[cfg(test)]
    pub(crate) fn bindings(&self) -> Vec<*const ()> {
        let of = |placed: &Placed| match &placed.place {
            Place::Wayland { binding, .. } => Some(Rc::as_ptr(binding).cast()),
            Place::X11 => None,
        };
        self.surfaces.values().filter_map(of).collect()
    }
}

/// Makes `request` on the X connection `display`, unless GDK has closed it.
fn x11_request(
    display: &AtomicPtr<x11::xlib::Display>,
    request: impl FnOnce(*mut x11::xlib::Display),
) {
    if let Some(display) = super::x11::display_of(display.load(Ordering::Relaxed)) {
        super::x11::request(&display, request);
    }
}

fn create(surface: &gtk::gdk::Surface, rect: Rect, scale: f64) -> Option<(Native, Place)> {
    if let Some(x11) = surface.downcast_ref::<gdk4_x11::X11Surface>() {
        let display = x11.display().downcast::<gdk4_x11::X11Display>().ok()?;
        let device = device_rect(rect, scale);
        let (display, window) = super::x11::request(&display, |display| {
            let DeviceRect { x, y, width, height } = device;
            // SAFETY: the display is open; `xid` is this window's toplevel;
            // the geometry is clamped to at least one pixel.
            let window = unsafe {
                let window = x11::xlib::XCreateSimpleWindow(
                    display,
                    x11.xid(),
                    x,
                    y,
                    width,
                    height,
                    0,
                    0,
                    0,
                );
                x11::xlib::XMapWindow(display, window);
                window
            };
            (AtomicPtr::new(display), window)
        });
        return Some((Native::X11 { display, window }, Place::X11));
    }
    let display = surface.display().downcast::<gdk4_wayland::WaylandDisplay>().ok()?;
    let parent = gdk4_wayland::prelude::WaylandSurfaceExtManual::wl_surface(
        surface.downcast_ref::<gdk4_wayland::WaylandSurface>()?,
    )?;
    let connection = Connection::from_backend(display.wl_display()?.backend().upgrade()?);
    let binding = WaylandBinding::of(&connection)?;
    let handle = binding.queue.borrow().handle();
    let child = binding.compositor.create_surface(&handle, ());
    let subsurface = binding.subcompositor.get_subsurface(&child, &parent, &handle, ());
    subsurface.set_position(rect.x, rect.y);
    // The application's renderer presents on its own schedule, not GTK's.
    subsurface.set_desync();
    child.commit();
    binding.sync();
    Some((Native::Wayland { connection, surface: child }, Place::Wayland { binding, subsurface }))
}

fn device_rect(rect: Rect, scale: f64) -> DeviceRect {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "window coordinates times a display scale: small, rounded, sizes at least one"
    )]
    let device = |value: i32| (f64::from(value) * scale).round() as i32;
    DeviceRect {
        x: device(rect.x),
        y: device(rect.y),
        width: u32::try_from(device(rect.width).max(1)).unwrap_or(1),
        height: u32::try_from(device(rect.height).max(1)).unwrap_or(1),
    }
}

struct DeviceRect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

fn reposition(placed: &Placed, rect: Rect, scale: f64) {
    match (&placed.place, &placed.kept.native) {
        (Place::Wayland { binding, subsurface }, _) => {
            // Subsurface positions are in the parent's (logical) coordinates
            // and take effect with the parent's next commit, which GTK makes
            // for the frame this allocation belongs to.
            subsurface.set_position(rect.x, rect.y);
            binding.sync();
        }
        (Place::X11, Native::X11 { display, window }) => {
            let DeviceRect { x, y, width, height } = device_rect(rect, scale);
            x11_request(display, |display| {
                // SAFETY: the display is open and `window` is this surface's
                // live child window.
                unsafe {
                    x11::xlib::XMoveResizeWindow(display, *window, x, y, width, height);
                }
            });
        }
        (Place::X11, Native::Wayland { .. }) => {}
    }
}

/// Takes a removed node's surface off the screen and lets it go: it is
/// destroyed here unless a [`SurfaceHandle`] still holds it.
fn unplace(placed: Placed) {
    let Placed { kept, place, .. } = placed;
    kept.placed.store(false, Ordering::Release);
    if let Some(surfaces) =
        SURFACES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_mut()
    {
        surfaces.remove(&kept.id.raw());
    }
    match (place, &kept.native) {
        (Place::Wayland { binding, subsurface }, _) => {
            subsurface.destroy();
            binding.sync();
        }
        (Place::X11, Native::X11 { display, window }) => x11_request(display, |display| {
            // The toplevel takes its children with it, so the surface leaves
            // it for the root, unseen.
            // SAFETY: the display is open and `window` is this surface's
            // live child window.
            unsafe {
                x11::xlib::XUnmapWindow(display, *window);
                let root = x11::xlib::XDefaultRootWindow(display);
                x11::xlib::XReparentWindow(display, *window, root, 0, 0);
            }
        }),
        (Place::X11, Native::Wayland { .. }) => {}
    }
}

/// Events on the objects this module creates; none needs an answer.
struct Dispatcher;

impl Dispatch<wl_registry::WlRegistry, wayland_client::globals::GlobalListContents> for Dispatcher {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &wayland_client::globals::GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

macro_rules! ignore_events {
    ($($proxy:ty),*) => {
        $(impl Dispatch<$proxy, ()> for Dispatcher {
            fn event(_: &mut Self, _: &$proxy, _: <$proxy as Proxy>::Event, (): &(), _: &Connection, _: &QueueHandle<Self>) {}
        })*
    };
}

ignore_events!(
    wl_compositor::WlCompositor,
    wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface,
    wl_surface::WlSurface
);
