//! The Windows backend's answers to the inspection protocol (`PLAN.md`
//! Milestone 44), and the in-application overlay.
//!
//! The realized objects are the renderer's registry — each with its window
//! class and `HWND`, and its rectangle as Win32 has it — so the mapping
//! between the declarative tree and the host objects is read, not
//! reconstructed. Rectangles for the layout explanation are the ones the
//! renderer positioned the windows at.
//!
//! The overlay is a canvas window — the same class, and the same Direct2D
//! path, a [`rustnative_core::Node::canvas`] draws through — made a layered,
//! click-through, topmost popup over the window's client area, its
//! background keyed transparent.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ptr::null;

use rustnative_core::inspect::{InspectBackend, Lifetimes, MapperEntry, RealizedObject, node_name};
use rustnative_core::{Color, NodeId, Platform, PlatformCapabilities, Rect, WindowId};
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::Graphics::Gdi::MapWindowPoints;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GetParent, HWND_TOPMOST, LWA_COLORKEY, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SetLayeredWindowAttributes, SetWindowPos, ShowWindow, WM_CLOSE, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use super::graphics::canvas;
use super::rendering::Renderer;
use super::rendering::shape::box_of;
use super::runtime::Runtime;
use super::util::{
    client_rect, client_to_screen, destroy_window, is_window, module_instance, post, wide,
    window_rect,
};
use super::win32::{best_effort, ignored_by_contract};

/// The overlay's key colour: drawn where nothing is, and keyed out.
const KEY: Color = Color::rgb(255, 0, 255);

thread_local! {
    /// Each top-level window's overlay popup, by the window's handle.
    static OVERLAYS: RefCell<HashMap<isize, isize>> = RefCell::new(HashMap::new());
}

/// One window's renderer, answering for that window.
pub(crate) struct WindowsInspect<'a> {
    pub(crate) window: WindowId,
    pub(crate) renderer: &'a Renderer,
}

/// Where the node on `hwnd` is in the window around it: all of it, also of a
/// container whose window is a part of it.
fn parent_rect(hwnd: HWND) -> Option<[i32; 4]> {
    let rect = window_rect(hwnd)?;
    let mut points = [POINT { x: rect.left, y: rect.top }, POINT { x: rect.right, y: rect.bottom }];
    // SAFETY: the parent of a live child window is live (or
    // null, which maps to screen coordinates); `points` holds the two
    // points the count names.
    unsafe { MapWindowPoints(std::ptr::null_mut(), GetParent(hwnd), points.as_mut_ptr(), 2) };
    let (all, window) = (box_of(hwnd)?, client_rect(hwnd)?);
    let (before, above) = (all.left - window.left, all.top - window.top);
    let (after, below) = (all.right - window.right, all.bottom - window.bottom);
    let (left, top) = (points[0].x + before, points[0].y + above);
    Some([left, top, points[1].x + after - left, points[1].y + below - top])
}

impl WindowsInspect<'_> {
    /// Every laid-out node at its window rectangle: its own offset plus
    /// every ancestor's (scroll offsets are not applied).
    fn window_rects(&self) -> HashMap<NodeId, Rect> {
        let layout = self.renderer.layout_rects();
        let snapshot = self.renderer.snapshot();
        layout
            .iter()
            .map(|(id, rect)| {
                let (mut x, mut y) = (rect.x, rect.y);
                let mut parent = snapshot.get(*id).and_then(|node| node.parent);
                while let Some(ancestor) = parent {
                    if let Some(offset) = layout.get(&ancestor) {
                        x += offset.x;
                        y += offset.y;
                    }
                    parent = snapshot.get(ancestor).and_then(|node| node.parent);
                }
                (*id, Rect::new(x, y, rect.width, rect.height))
            })
            .collect()
    }
}

impl InspectBackend for WindowsInspect<'_> {
    fn name(&self) -> &'static str {
        "windows"
    }

    fn realized(&self, window: WindowId) -> Vec<RealizedObject> {
        if window != self.window {
            return Vec::new();
        }
        let mut objects: Vec<RealizedObject> = self
            .renderer
            .registry
            .iter()
            .map(|(id, object)| RealizedObject {
                node: node_name(*id),
                key: id.local_key(),
                host_type: object.host_type(),
                handle: Some(format!("{:#x}", object.hwnd() as usize)),
                rect: parent_rect(object.hwnd()),
            })
            .collect();
        objects.sort_by(|a, b| a.node.cmp(&b.node));
        objects
    }

    fn rects(&self, window: WindowId) -> Option<HashMap<NodeId, Rect>> {
        (window == self.window).then(|| self.renderer.layout_rects().clone())
    }

    fn lifetimes(&self) -> Lifetimes {
        self.renderer.registry.lifetimes()
    }

    fn capabilities(&self) -> PlatformCapabilities {
        crate::WindowsPlatform::new().capabilities()
    }

    fn style_capabilities(&self) -> rustnative_style::StyleCapabilities {
        rustnative_style::WINDOWS
    }

    fn unit_mapping(&self) -> Option<rustnative_style::UnitMapping> {
        Some(rustnative_style::WINDOWS_UNITS)
    }

    fn mappers(&self) -> Vec<MapperEntry> {
        crate::mappers::active_mappers()
            .into_iter()
            .map(|mapper| MapperEntry {
                target: match mapper.target {
                    crate::MapperTarget::Kind(kind) => format!("every {kind:?}"),
                    crate::MapperTarget::Key(key) => format!("the node `{key}`"),
                },
                property: format!("{:?}", mapper.property),
                mode: format!("{:?}", mapper.mode).to_lowercase(),
            })
            .collect()
    }
}

/// Answers waiting inspection requests for `runtime`'s window. Returns
/// whether any was answered.
pub(crate) fn poll(runtime: &Runtime) -> bool {
    let backend = WindowsInspect { window: runtime.window_id, renderer: &runtime.renderer };
    runtime.with_application(|application| application.poll_inspection(&backend))
}

/// Asked to close, by the development loop restarting it or by a component:
/// the primary window is closed as the person closing it would, so state is
/// flushed and placement saved.
pub(crate) fn close_primary() {
    if let Some(primary) = super::window_handles::get(WindowId::PRIMARY) {
        let posted = post(primary as HWND, WM_CLOSE);
        best_effort(posted, "PostMessageW(quit)", "the application stays open");
    }
}

/// Shows, moves, redraws, or removes `runtime`'s overlay to match the
/// application's overlay mode.
pub(crate) fn sync_overlay(runtime: &Runtime) {
    let backend = WindowsInspect { window: runtime.window_id, renderer: &runtime.renderer };
    let draw = |rects: &HashMap<NodeId, Rect>| {
        runtime
            .with_application(|application| application.overlay_draw_list(runtime.window_id, rects))
    };
    // Every node's window rectangle is a walk of the whole tree, so it is
    // taken only while an overlay is shown (L3-F30): with none, an empty
    // map answers whether one is.
    let list = draw(&HashMap::new()).and_then(|_| draw(&backend.window_rects()));
    let root = runtime.window;
    let existing = OVERLAYS.with(|overlays| overlays.borrow().get(&(root as isize)).copied());
    let existing = existing.map(|hwnd| hwnd as HWND).filter(|hwnd| is_window(*hwnd));
    let Some(list) = list else {
        if let Some(overlay) = existing {
            destroy_window(overlay);
            OVERLAYS.with(|overlays| overlays.borrow_mut().remove(&(root as isize)));
        }
        return;
    };
    let overlay = if let Some(overlay) = existing {
        overlay
    } else {
        let Some(overlay) = create_overlay(root) else { return };
        OVERLAYS.with(|overlays| overlays.borrow_mut().insert(root as isize, overlay as isize));
        overlay
    };
    canvas::set_draw_list(overlay, &list);
    place(root, overlay);
}

fn create_overlay(root: HWND) -> Option<HWND> {
    let class = wide(canvas::CANVAS_CLASS_NAME);
    // SAFETY: the canvas class is registered before any window exists;
    // `root` is a live top-level window, which owns the popup (so the popup
    // is destroyed with it); a null `lpParam` is not read by the class.
    let overlay = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class.as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            root,
            std::ptr::null_mut(),
            module_instance(),
            null(),
        )
    };
    best_effort(!overlay.is_null(), "CreateWindowExW(overlay)", "the overlay is not shown");
    if overlay.is_null() {
        return None;
    }
    canvas::attach(overlay, rustnative_core::DrawList::new());
    canvas::set_background(overlay, Some(KEY));
    let key = u32::from(KEY.red) | (u32::from(KEY.green) << 8) | (u32::from(KEY.blue) << 16);
    // SAFETY: `overlay` was just created with `WS_EX_LAYERED`.
    let keyed = unsafe { SetLayeredWindowAttributes(overlay, key, 0, LWA_COLORKEY) } != 0;
    best_effort(keyed, "SetLayeredWindowAttributes(overlay)", "the overlay hides the window");
    // SAFETY: `overlay` is live; showing without activating keeps focus
    // where the person had it.
    ignored_by_contract(unsafe { ShowWindow(overlay, SW_SHOWNOACTIVATE) });
    Some(overlay)
}

/// Puts `overlay` exactly over `root`'s client area.
fn place(root: HWND, overlay: HWND) {
    let (Some(client), Some(origin)) =
        (client_rect(root), client_to_screen(root, POINT { x: 0, y: 0 }))
    else {
        return;
    };
    // SAFETY: both windows are live.
    let placed = unsafe {
        SetWindowPos(
            overlay,
            HWND_TOPMOST,
            origin.x,
            origin.y,
            client.right - client.left,
            client.bottom - client.top,
            SWP_NOACTIVATE,
        )
    } != 0;
    best_effort(placed, "SetWindowPos(overlay)", "the overlay stays where it was");
}

/// The overlay popup over `root`, if one is shown.
#[cfg(test)]
pub(crate) fn overlay_of(root: HWND) -> Option<HWND> {
    OVERLAYS
        .with(|overlays| overlays.borrow().get(&(root as isize)).map(|hwnd| *hwnd as HWND))
        .filter(|hwnd| is_window(*hwnd))
}
