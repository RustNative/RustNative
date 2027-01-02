//! The `AppKit` toolkit: what the shared engine (`rustnative_apple::runtime`)
//! makes its views, windows, and measurements with.

mod accessibility;
pub(crate) mod app;
mod canvas;
mod controls;
mod date;
mod events;
mod focus;
mod frames;
mod keys;
mod measure;
mod parts;
mod shadow;
mod styling;
mod traits;
mod view;
mod window;

#[cfg(test)]
mod guarantees;
#[cfg(test)]
mod integration;
#[cfg(test)]
mod looks;
#[cfg(test)]
mod person;
#[cfg(test)]
pub(crate) mod testing;

use std::cell::RefCell;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, Message as _};
use objc2_app_kit::{
    NSApplication, NSEvent, NSEventModifierFlags, NSEventSubtype, NSEventType, NSPasteboard,
    NSPasteboardTypeString, NSTextView, NSView, NSViewBoundsDidChangeNotification, NSWorkspace,
    NSWorkspaceDidWakeNotification, NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{NSArray, NSNotification, NSNotificationCenter, NSPoint, NSSize};
use rustnative_apple::runtime::{
    self, Backend, Exposed, HostTraits, Objects, Painted, Registry, Slot, Toolkit, WindowRuntime,
    WindowSpec,
};
use rustnative_core::{
    ClipboardAction, LayoutDirection, Lifecycle, NodeId, NodeKind, Rect, Scalar, ScrollOffset,
    Size, TreeNode, VirtualElement, WindowId, WindowPresentation,
};

use self::controls::{HostObject, Part};
use self::focus::Focus;
use self::measure::{Measurer, Prototypes};
use self::styling::Fonts;
use self::view::RnView;
use self::window::{Delegate, RnWindow};
use crate::Error;

/// This backend's work.
pub(crate) type Work = runtime::Work<AppKit>;

/// Work only this toolkit has.
#[derive(Debug)]
pub(crate) enum Own {
    /// What holds a surface has another size.
    SurfaceResized(WindowId),
    /// The pointer or the keyboard came to a box, or left it.
    StateChanged(Retained<RnView>),
}

/// Whether the person sees the windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Presence {
    /// They do.
    Seen,
    /// They are a test's, and disturb nobody: on no screen, without the
    /// keyboard, and the application never comes to the front.
    #[allow(dead_code, reason = "only tests open such windows")]
    Unseen,
}

thread_local! {
    static SLOT: RefCell<Option<Rc<Backend<AppKit>>>> = const { RefCell::new(None) };
}

/// Queues `work` and runs it if nothing else is running.
pub(crate) fn post(work: Work) {
    runtime::post::<AppKit>(work);
}

/// Queues `work` for the loop's next turn.
pub(crate) fn post_later(work: Work) {
    runtime::post_later::<AppKit>(work);
}

/// Runs `f` now, for a callback whose answer `AppKit` waits for.
pub(crate) fn answer<R>(
    window: WindowId,
    f: impl FnOnce(&mut Registry<AppKit>) -> Result<R, Error>,
) -> Option<R> {
    runtime::answer::<AppKit, R>(window, f)
}

/// Runs the body of a method that `AppKit` calls, holding back a panic.
pub(crate) fn guarded<R>(
    entry: &'static str,
    window: Option<WindowId>,
    fallback: impl FnOnce() -> R,
    f: impl FnOnce() -> R,
) -> R {
    runtime::guarded::<AppKit, R>(entry, window, fallback, f)
}

/// The container `view` is in.
fn parent_of(view: &NSView) -> Option<Retained<NSView>> {
    // SAFETY: read on the main thread, where every view lives.
    unsafe { view.superview() }
}

/// A window and what it tells of itself through.
#[derive(Debug)]
pub(crate) struct HostWindow {
    pub(crate) window: Retained<RnWindow>,
    _delegate: Retained<Delegate>,
}

/// The `AppKit` toolkit of one run.
#[derive(Debug)]
pub(crate) struct AppKit {
    main: MainThreadMarker,
    presence: Presence,
    fonts: Fonts,
    prototypes: Prototypes,
    /// Hear the system fall asleep and wake.
    _watches: [Watch; 2],
}

impl AppKit {
    pub(crate) fn new(main: MainThreadMarker, presence: Presence) -> Self {
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: the framework's constants.
        let (sleeps, wakes) =
            unsafe { (NSWorkspaceWillSleepNotification, NSWorkspaceDidWakeNotification) };
        // Handled before the system goes on: it sleeps when all have heard.
        let tells = |name, lifecycle: fn() -> Lifecycle| {
            Watch::of(&center, name, None, move || post(Work::Lifecycle(lifecycle())))
        };
        Self {
            main,
            presence,
            fonts: Fonts::default(),
            prototypes: Prototypes::default(),
            _watches: [
                tells(sleeps, || Lifecycle::Suspending),
                tells(wakes, || Lifecycle::Resuming),
            ],
        }
    }
}

/// How far the content of a scroll view is scrolled from its left and top.
fn scrolled(view: &objc2_app_kit::NSScrollView) -> NSPoint {
    view.contentView().bounds().origin
}

/// The most it can be scrolled by.
fn furthest(view: &objc2_app_kit::NSScrollView) -> NSSize {
    let shown = view.contentView().bounds().size;
    let content = view.documentView().map_or(NSSize::ZERO, |content| content.frame().size);
    NSSize::new((content.width - shown.width).max(0.0), (content.height - shown.height).max(0.0))
}

impl Toolkit for AppKit {
    const NAME: &'static str = "macOS";

    type Container = Retained<NSView>;
    type Object = HostObject;
    type Window = HostWindow;
    type Focus = Focus;
    type Measurer<'a> = Measurer<'a>;
    type Frames = frames::Frames;
    type Work = Own;
    type WindowState = ();

    fn slot() -> &'static Slot<Self> {
        &SLOT
    }

    fn main(&self) -> MainThreadMarker {
        self.main
    }

    fn run_loop(&self) {
        NSApplication::sharedApplication(self.main).run();
    }

    fn stop_loop(&self) {
        let application = NSApplication::sharedApplication(self.main);
        application.stop(None);
        // The loop looks whether it is to stop after an event.
        let event = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
            NSEventType::ApplicationDefined,
            NSPoint::ZERO,
            NSEventModifierFlags::empty(),
            0.0,
            0,
            None,
            NSEventSubtype::WindowExposed.0,
            0,
            0,
        );
        if let Some(event) = event {
            application.postEvent_atStart(&event, true);
        }
    }

    fn create(&self, node: &TreeNode, window: WindowId) -> Result<HostObject, Error> {
        controls::create(node, window, &self.fonts, self.main)
    }

    fn needs_replacement(&self, object: &HostObject, node: &TreeNode) -> bool {
        object.needs_replacement(node)
    }

    fn is_reusable(&self, object: &HostObject) -> bool {
        // What scrolls remembers where to, and a surface is the application's.
        !matches!(object.part, Part::Scroll(..) | Part::Surface(_) | Part::Text(..))
    }

    fn update(&self, object: &HostObject, node: &TreeNode) {
        object.update(node);
    }

    fn paint(&self, object: &mut HostObject, node: &TreeNode, painted: Painted<'_>) {
        object.paint(node, &painted, &self.fonts);
    }

    fn set_opacity(&self, object: &HostObject, opacity: Scalar) {
        object.set_opacity(f64::from(opacity.get()));
    }

    fn container(&self, object: &HostObject) -> Option<Retained<NSView>> {
        object.part.content().map(|content| Retained::into_super(content.clone()))
    }

    fn attach(&self, container: &Retained<NSView>, object: &HostObject) {
        if let Some(shadow) = object.shadow() {
            container.addSubview(shadow);
        }
        container.addSubview(&object.view());
    }

    fn detach(&self, object: &HostObject) {
        if let Some(shadow) = object.shadow() {
            shadow.removeFromSuperview();
        }
        object.view().removeFromSuperview();
    }

    fn is_in(&self, container: &Retained<NSView>, object: &HostObject) -> bool {
        parent_of(&object.view()).is_some_and(|parent| parent == *container)
    }

    fn arrange(&self, container: &Retained<NSView>, objects: &[&HostObject]) {
        let mut views: Vec<Retained<NSView>> = Vec::with_capacity(objects.len());
        for object in objects {
            views.extend(object.shadow().map(|shadow| Retained::into_super(shadow.clone())));
            views.push(object.view());
        }
        let now = container.subviews();
        if now.len() == views.len() && now.iter().zip(&views).all(|(now, view)| now == *view) {
            return;
        }
        // What is no node's (a surface's own view) stays, in front.
        views.extend(now.iter().filter(|view| !views.contains(view)).collect::<Vec<_>>());
        container.setSubviews(&NSArray::from_retained_slice(&views));
    }

    fn container_key(&self, container: &Retained<NSView>) -> usize {
        Retained::as_ptr(container).addr()
    }

    fn place(&self, object: &HostObject, rect: Rect) {
        object.place(rect);
    }

    fn turn(&self, object: &HostObject, direction: LayoutDirection) {
        object.turn(direction);
    }

    fn size_of(&self, root: &Retained<NSView>) -> Option<Size> {
        Some(view::size_of(root.bounds().size))
    }

    fn set_content(&self, object: &HostObject, size: Size) {
        if let Part::Scroll(_, content) = &object.part {
            content.setFrameSize(NSSize::new(f64::from(size.width), f64::from(size.height)));
        }
    }

    fn scroll_offset(&self, object: &HostObject) -> ScrollOffset {
        let Part::Scroll(scroll, _) = &object.part else { return ScrollOffset::default() };
        let at = scrolled(scroll);
        let x = if object.is_rtl() { furthest(scroll).width - at.x } else { at.x };
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a place in a content of whole points, held at 0 by the cast"
        )]
        ScrollOffset::new(x.round() as u64, at.y.round() as u64)
    }

    fn scroll_to(&self, object: &HostObject, offset: ScrollOffset) {
        let Part::Scroll(scroll, _) = &object.part else { return };
        let most = furthest(scroll);
        let x = points(offset.x).clamp(0.0, most.width);
        let to = NSPoint::new(
            if object.is_rtl() { most.width - x } else { x },
            points(offset.y).clamp(0.0, most.height),
        );
        if scrolled(scroll) != to {
            let clip = scroll.contentView();
            clip.scrollToPoint(to);
            scroll.reflectScrolledClipView(&clip);
        }
    }

    fn measurer(&self) -> Measurer<'_> {
        Measurer { prototypes: &self.prototypes, fonts: &self.fonts, main: self.main }
    }

    fn forget_measurements(&self) {
        self.prototypes.forget();
    }

    fn set_text_scale(&self, scale: Scalar) -> bool {
        self.fonts.set_scale(f64::from(scale.get()))
    }

    fn focus(&self, root: &Retained<NSView>) -> Option<Focus> {
        Focus::of(&*root.window()?)
    }

    fn focus_node(&self, focus: &Focus, _objects: &Objects<Self>) -> Option<NodeId> {
        node_of(&focus.view)
    }

    fn restore_focus(
        &self,
        root: &Retained<NSView>,
        focus: Focus,
        node: NodeId,
        objects: &Objects<Self>,
    ) {
        let (Some(window), Some(object)) = (root.window(), objects.get(node)) else { return };
        // Something else has it by now.
        let now = Focus::of(&window).and_then(|now| node_of(&now.view));
        if now.is_some_and(|now| now != node) {
            return;
        }
        let same = focus.view.window().is_some() && focus.is_in(&object.view());
        if same && now == Some(node) {
            return;
        }
        if same {
            focus.give_back(&window);
        } else {
            focus.give_to(&object.part.speaker(), &window);
        }
    }

    fn take_focus(&self, object: &HostObject) -> bool {
        let view = object.part.speaker();
        view.window().is_some_and(|window| {
            view.acceptsFirstResponder() && window.makeFirstResponder(Some(&view))
        })
    }

    fn clear_focus(&self, root: &Retained<NSView>) {
        if let Some(window) = root.window() {
            window.makeFirstResponder(None);
        }
    }

    fn is_tab_stop(&self, node: &TreeNode) -> bool {
        if node.disabled || node.hidden || !node.accessibility.is_focusable() {
            return false;
        }
        // Without "Keyboard navigation" in the settings, Tab goes from one
        // text to the next, as in every application of the system.
        let text = node.kind == NodeKind::TextInput
            || runtime::takes_text(node)
            || matches!(
                node.control,
                Some(
                    rustnative_core::Control::MultilineText { .. }
                        | rustnative_core::Control::Spinner { .. }
                )
            );
        text || self.presence == Presence::Unseen
            || NSApplication::sharedApplication(self.main).isFullKeyboardAccessEnabled()
    }

    fn is_native_text(&self, focus: &Focus) -> bool {
        let object: &AnyObject = focus.view.as_ref();
        object.downcast_ref::<NSTextView>().is_some()
            || object
                .downcast_ref::<objc2_app_kit::NSTextField>()
                .is_some_and(objc2_app_kit::NSTextField::isEditable)
    }

    fn end_composition(&self, root: &Retained<NSView>) {
        if let Some(context) = root.window().and_then(|window| {
            let responder = window.firstResponder()?;
            responder.downcast_ref::<NSView>()?.inputContext()
        }) {
            context.discardMarkedText();
        }
    }

    fn set_caret(&self, _object: &HostObject, _area: Rect) {}

    fn forget_typed(&self, _object: &HostObject) {}

    fn pasted(&self) -> ClipboardAction {
        // SAFETY: the type is the framework's constant.
        let text =
            unsafe { NSPasteboard::generalPasteboard().stringForType(NSPasteboardTypeString) };
        ClipboardAction::Paste { text: text.map(|text| text.to_string()) }
    }

    fn hit(
        &self,
        root: &Retained<NSView>,
        at: (f64, f64),
        _objects: &Objects<Self>,
    ) -> Option<NodeId> {
        let around = parent_of(root);
        let at = root.convertPoint_toView(NSPoint::new(at.0, at.1), around.as_deref());
        node_of(&*root.hitTest(at)?)
    }

    fn local(&self, root: &Retained<NSView>, object: &HostObject, at: (f64, f64)) -> (f64, f64) {
        let view = object.view();
        let at = root.convertPoint_toView(NSPoint::new(at.0, at.1), Some(&view));
        let y = if view.isFlipped() { at.y } else { view.bounds().size.height - at.y };
        (at.x, y)
    }

    fn expose(
        &self,
        object: &HostObject,
        node: &TreeNode,
        _previous: Option<&Exposed>,
        next: &Exposed,
        objects: &Objects<Self>,
    ) {
        accessibility::expose(object, node, next, objects);
    }

    fn expose_elements(
        &self,
        _object: &HostObject,
        _node: &TreeNode,
        _elements: &[VirtualElement],
        _window: WindowId,
    ) {
    }

    fn announce(&self, object: &HostObject, text: &str, assertive: bool) {
        accessibility::announce(object, text, assertive);
    }

    fn open(
        registry: &mut Registry<Self>,
        id: WindowId,
        spec: &WindowSpec,
    ) -> Result<(HostWindow, Retained<NSView>), Error> {
        let (main, presence) = (registry.toolkit().main, registry.toolkit().presence);
        let (window, root) = RnWindow::open(id, spec, presence, main);
        let delegate = Delegate::of(&window, main);
        Ok((HostWindow { window, _delegate: delegate }, Retained::into_super(root)))
    }

    fn show(registry: &mut Registry<Self>, id: WindowId) {
        let window = registry.windows.get(&id).and_then(|runtime| runtime.window.as_ref());
        if let Some(window) = window {
            window.window.appear();
        }
    }

    fn close(_registry: &mut Registry<Self>, runtime: WindowRuntime<Self>) {
        if let Some(window) = runtime.window {
            window.window.setDelegate(None);
            window.window.close();
        }
    }

    fn presentation(&self, window: &HostWindow) -> WindowPresentation {
        window.window.presentation()
    }

    fn frames(&self, root: &Retained<NSView>, window: WindowId) -> frames::Frames {
        frames::Frames::of(root, window, self.main)
    }

    fn host_traits(&self) -> HostTraits {
        traits::read(self.main)
    }

    fn handle(registry: &mut Registry<Self>, work: Own) -> Result<(), Error> {
        match work {
            Own::SurfaceResized(..) => {}
            Own::StateChanged(face) => {
                let toolkit = Rc::clone(registry.toolkit());
                for runtime in registry.windows.values() {
                    for (_, object) in runtime.renderer.objects.iter() {
                        if object
                            .face()
                            .is_some_and(|its| Retained::as_ptr(its) == Retained::as_ptr(&face))
                        {
                            object.dress(&toolkit.fonts);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn window_of(work: &Own) -> Option<WindowId> {
        match work {
            Own::SurfaceResized(window) => Some(*window),
            Own::StateChanged(_) => None,
        }
    }

    fn rendered(_registry: &mut Registry<Self>, _window: WindowId) {}

    fn synced(_registry: &mut Registry<Self>) {}

    fn next_typed(&self) -> Option<Work> {
        None
    }

    fn release(&self) {}
}

/// What hears a notification, until it is dropped.
#[derive(Debug)]
pub(crate) struct Watch {
    center: Retained<NSNotificationCenter>,
    watch: Retained<AnyObject>,
}

impl Watch {
    /// Runs `heard` on the main thread whenever `object` sends `name`.
    pub(crate) fn of(
        center: &NSNotificationCenter,
        name: &objc2_foundation::NSNotificationName,
        object: Option<&AnyObject>,
        heard: impl Fn() + 'static,
    ) -> Self {
        let heard = block2::RcBlock::new(move |_: std::ptr::NonNull<NSNotification>| heard());
        // SAFETY: the block runs on the main queue, and so on the thread that
        // made it and lets go of it.
        let watch = unsafe {
            center.addObserverForName_object_queue_usingBlock(Some(name), object, None, &heard)
        };
        Self { center: center.retain(), watch: watch.into() }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: it is an observer that this centre made.
        unsafe { self.center.removeObserver(&self.watch) };
    }
}

/// Has `scroll` tell `window` when it scrolls.
fn watch_scrolling(scroll: &objc2_app_kit::NSScrollView, window: WindowId) -> Watch {
    let clip = scroll.contentView();
    clip.setPostsBoundsChangedNotifications(true);
    // SAFETY: the framework's constant.
    let name = unsafe { NSViewBoundsDidChangeNotification };
    Watch::of(&NSNotificationCenter::defaultCenter(), name, Some(&clip), move || {
        post_later(Work::Scrolled(window));
    })
}

thread_local! {
    /// The node that each object's outermost view realizes, by its address:
    /// an object takes its own out as it is dropped.
    static NODES: RefCell<std::collections::HashMap<usize, NodeId>> = RefCell::default();
}

fn address(view: &NSView) -> usize {
    std::ptr::from_ref(view).addr()
}

/// Notes which node `view` realizes, or that it realizes none any more.
fn note_node(view: &NSView, node: Option<NodeId>) {
    // At the thread's end the table may be gone before a view is, and then
    // there is nothing left to note.
    let _gone = NODES.try_with(|nodes| {
        let mut nodes = nodes.borrow_mut();
        match node {
            Some(node) => nodes.insert(address(view), node),
            None => nodes.remove(&address(view)),
        };
    });
}

/// The node that `view`, or the nearest view around it, realizes.
fn node_of(view: &NSView) -> Option<NodeId> {
    let mut at = Some(objc2::Message::retain(view));
    while let Some(view) = at {
        if let Some(node) = NODES.with(|nodes| nodes.borrow().get(&address(&view)).copied()) {
            return Some(node);
        }
        at = parent_of(&view);
    }
    None
}

/// A place in a content as the system's own number for it.
#[allow(
    clippy::cast_precision_loss,
    reason = "a content of more than 2^52 points could not be shown by the system either"
)]
const fn points(place: u64) -> f64 {
    place as f64
}
