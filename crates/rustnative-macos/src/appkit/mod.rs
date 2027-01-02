//! The `AppKit` toolkit: what the shared engine (`rustnative_apple::runtime`)
//! makes its views, windows, and measurements with.

mod accessibility;
pub(crate) mod app;
mod canvas;
#[cfg(test)]
mod changes;
mod controls;
mod date;
mod delegate;
mod drop;
mod elements;
pub(crate) mod embed;
mod events;
mod focus;
pub(crate) mod foreign;
mod frames;
mod keys;
mod measure;
mod menu;
pub(crate) mod metal;
mod overlay;
mod parts;
mod placement;
mod shadow;
mod styling;
pub(crate) mod surfaces;
mod traits;
mod typing;
mod view;
mod window;

#[cfg(test)]
mod adopted;
#[cfg(test)]
mod bar;
#[cfg(test)]
mod drawn_text;
#[cfg(test)]
mod embedded;
#[cfg(test)]
mod gestures;
#[cfg(test)]
mod guarantees;
#[cfg(test)]
mod inspected;
#[cfg(test)]
mod integration;
#[cfg(test)]
mod life;
#[cfg(test)]
mod looks;
#[cfg(test)]
mod person;
#[cfg(test)]
mod reader;
#[cfg(test)]
mod spoken;
#[cfg(test)]
pub(crate) mod testing;

use std::cell::RefCell;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol as _};
use objc2::{MainThreadMarker, Message as _, ProtocolType};
use objc2_app_kit::{
    NSApplication, NSEvent, NSEventModifierFlags, NSEventSubtype, NSEventType, NSPasteboard,
    NSPasteboardTypeString, NSSystemColorsDidChangeNotification, NSTextInputClient, NSTextView,
    NSView, NSViewBoundsDidChangeNotification, NSWindow, NSWorkspace,
    NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification, NSWorkspaceDidWakeNotification,
    NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{
    NSArray, NSCurrentLocaleDidChangeNotification, NSNotification, NSNotificationCenter, NSPoint,
    NSRect, NSSize,
};
use rustnative_apple::mappers::MappedProperty;
use rustnative_apple::runtime::{
    self, Backend, Described, Exposed, HostTraits, Objects, Painted, Registry, Slot, Tables,
    Toolkit, WindowRuntime, WindowSpec,
};
use rustnative_core::{
    Capability, ClipboardAction, DrawList, Event, LayoutDirection, Lifecycle, NodeId, NodeKind,
    PlatformCapabilities, Rect, Scalar, ScrollOffset, Size, SurfaceKind, TreeNode, VirtualElement,
    WindowId, WindowPresentation,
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
    /// A surface has another size, or is on another display.
    SurfaceResized(Retained<metal::RnSurface>),
    /// The pointer or the keyboard came to a box, or left it.
    StateChanged(Retained<RnView>),
    /// Another window came to the front, and the menu bar is for that one.
    InFront,
}

/// What this backend realizes, on every Mac.
///
/// There is no `Touch`: a trackpad moves the pointer and scrolls, and no Mac
/// has a touch screen.
pub(crate) fn capabilities() -> PlatformCapabilities {
    PlatformCapabilities::new([
        Capability::MultipleWindows,
        Capability::WindowManagement,
        Capability::WindowPlacement,
        Capability::ServerSideDecorations,
        // The bar at the top of the screen (`menu`).
        Capability::Menus,
        Capability::GlobalMenuBar,
        // `delegate`, and the watches of [`AppKit`].
        Capability::Lifecycle,
        Capability::DeepLinks,
        Capability::HostTraits,
        Capability::SystemAppearance,
        Capability::ReducedMotionPreference,
        Capability::RightToLeft,
        // `events`, `typing`, `drop`, and the shared engine's input.
        Capability::CommandShortcuts,
        Capability::DragAndDrop,
        Capability::Pen,
        Capability::Ime,
        Capability::Cursors,
        Capability::Hover,
        Capability::Animations,
        Capability::CustomDrawing,
        // `metal`, and `foreign` with the content that Apple's systems share.
        Capability::NativeSurfaces,
        Capability::WebContent,
        Capability::MediaPlayback,
        // There, whether a camera is connected now or not.
        Capability::CameraPreview,
        // `crate::services`, and those that it shares.
        Capability::Clipboard,
        Capability::FileDialogs,
        Capability::UrlLaunch,
        Capability::Notifications,
        Capability::SystemShare,
        Capability::Http,
        Capability::Storage,
        Capability::StatePersistence,
        Capability::Permissions,
        Capability::Printing,
        Capability::SerialPorts,
        // `surfaces`.
        Capability::Surface(SurfaceKind::TrayExtra),
        Capability::Surface(SurfaceKind::JumpList),
        Capability::Surface(SurfaceKind::TaskbarProgress),
    ])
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

impl Presence {
    /// That of an application in another program.
    const fn of_guests() -> Self {
        if cfg!(test) { Self::Unseen } else { Self::Seen }
    }
}

/// Where the application is in its process.
#[derive(Debug)]
pub(crate) enum Place {
    /// The process is its own.
    Alone,
    /// Another program runs the process, and its windows are beside that
    /// one's.
    Beside,
    /// Likewise, and its primary window is in one of that program's.
    In(Rc<embed::Attachment>),
}

impl Place {
    const fn attachment(&self) -> Option<&Rc<embed::Attachment>> {
        if let Self::In(attachment) = self { Some(attachment) } else { None }
    }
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

/// The window `id` of the application that runs, for a service to show
/// something over. `None` too while the application is being worked on.
pub(crate) fn window_of(id: WindowId) -> Option<Retained<NSWindow>> {
    runtime::current::<AppKit>()?;
    answer(id, |registry| {
        let Some(runtime) = registry.windows.get(&id) else { return Ok(None) };
        Ok(match &runtime.window {
            Some(window) => Some(Retained::into_super(window.window.clone())),
            None => runtime.root.window(),
        })
    })?
}

/// What realizes `node` in window `id`, likewise.
pub(crate) fn view_of(id: WindowId, node: NodeId) -> Option<Retained<NSView>> {
    runtime::current::<AppKit>()?;
    answer(id, |registry| {
        let runtime = registry.windows.get(&id);
        Ok(runtime.and_then(|it| Some(it.renderer.objects.get(node)?.view())))
    })?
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
    /// Whether its place may be kept as it closes: what is kept could be read.
    keeps_place: bool,
    _delegate: Retained<Delegate>,
}

/// The `AppKit` toolkit of one run.
#[derive(Debug)]
pub(crate) struct AppKit {
    main: MainThreadMarker,
    presence: Presence,
    place: Place,
    fonts: Fonts,
    prototypes: Prototypes,
    /// The person's own, or a test's.
    pasteboard: Retained<NSPasteboard>,
    menus: menu::Menus,
    surfaces: surfaces::Surfaces,
    /// Hear the system fall asleep and wake, and its settings change.
    _watches: [Watch; 5],
    _memory: delegate::MemoryWatch,
}

impl AppKit {
    /// The toolkit of an application that has the process to itself.
    pub(crate) fn new(main: MainThreadMarker, presence: Presence) -> Self {
        Self::in_place(main, presence, Place::Alone)
    }

    /// Whether another program runs the process.
    const fn is_guest(&self) -> bool {
        !matches!(self.place, Place::Alone)
    }

    /// The host's window around the primary one's tree.
    const fn attachment(&self) -> Option<&Rc<embed::Attachment>> {
        self.place.attachment()
    }

    fn in_place(main: MainThreadMarker, presence: Presence, place: Place) -> Self {
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: the framework's constants.
        let (sleeps, wakes) =
            unsafe { (NSWorkspaceWillSleepNotification, NSWorkspaceDidWakeNotification) };
        // (A view says that the appearance changed: `RnView`.)
        // SAFETY: as above.
        let (display, colors, locale) = unsafe {
            (
                NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
                NSSystemColorsDidChangeNotification,
                NSCurrentLocaleDidChangeNotification,
            )
        };
        let changes = |center: &NSNotificationCenter, name| {
            Watch::of(center, name, None, || post(Work::HostTraitsChanged))
        };
        // Handled before the system goes on: it sleeps when all have heard.
        let tells = |name, lifecycle: fn() -> Lifecycle| {
            Watch::of(&center, name, None, move || post(Work::Lifecycle(lifecycle())))
        };
        Self {
            main,
            presence,
            place,
            fonts: Fonts::default(),
            prototypes: Prototypes::default(),
            pasteboard: match presence {
                Presence::Seen => NSPasteboard::generalPasteboard(),
                Presence::Unseen => NSPasteboard::pasteboardWithUniqueName(),
            },
            menus: menu::Menus::default(),
            surfaces: surfaces::Surfaces::default(),
            _watches: [
                tells(sleeps, || Lifecycle::Suspending),
                tells(wakes, || Lifecycle::Resuming),
                changes(&center, display),
                changes(&NSNotificationCenter::defaultCenter(), colors),
                changes(&NSNotificationCenter::defaultCenter(), locale),
            ],
            _memory: delegate::MemoryWatch::start(main),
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
    const NAME: &'static str = "macos-appkit";

    type Container = Retained<NSView>;
    type Object = HostObject;
    type Window = HostWindow;
    type Focus = Focus;
    type Measurer<'a> = Measurer<'a>;
    type Frames = frames::Frames;
    type Work = Own;
    type Overlay = Retained<overlay::RnOverlay>;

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
        !matches!(
            object.part,
            Part::Scroll(..) | Part::Surface(..) | Part::Foreign(_) | Part::Text(..)
        )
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
        object.detach();
    }

    fn is_in(&self, container: &Retained<NSView>, object: &HostObject) -> bool {
        parent_of(&object.view()).is_some_and(|parent| parent == *container)
    }

    fn arrange(&self, container: &Retained<NSView>, objects: &[&HostObject]) {
        let mut views: Vec<Retained<NSView>> = Vec::with_capacity(objects.len());
        for object in objects {
            views.extend(object.shadow().map(|shadow| Retained::into_super(shadow.clone())));
            // (The system refuses a view that is named twice.)
            views.extend((!object.is_empty()).then(|| object.view()));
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
        let Part::Scroll(scroll, content) = &object.part else { return };
        let size = NSSize::new(f64::from(size.width), f64::from(size.height));
        // The bars come and go with it, and leave more room or less.
        content.setFrameSize(size);
        let shown = scroll.contentView().bounds().size;
        let whole = NSSize::new(size.width.max(shown.width), size.height.max(shown.height));
        content.setFrameSize(whole);
        // Right to left, a bar stands where the layout counts from.
        let beside = scroll.bounds().size.width.max(size.width) - whole.width;
        let beside = if object.is_rtl() { beside.max(0.0) } else { 0.0 };
        content.setBoundsOrigin(NSPoint::new(beside, 0.0));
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
        let view = match &object.part {
            Part::Foreign(foreign) => foreign::key_views(&foreign.view, None).into_iter().next(),
            part => Some(part.speaker()),
        };
        let Some(view) = view else { return false };
        view.window().is_some_and(|window| {
            view.acceptsFirstResponder() && window.makeFirstResponder(Some(&view))
        })
    }

    fn leave(&self, _root: &Retained<NSView>, backwards: bool) -> bool {
        self.attachment().is_some_and(|attachment| attachment.leave(backwards))
    }

    fn clear_focus(&self, root: &Retained<NSView>) {
        // (In a host's window it may be at something of the host's.)
        let here = |window: &NSWindow| Focus::of(window).is_none_or(|focus| focus.is_in(root));
        if let Some(window) = root.window().filter(|window| here(window)) {
            window.makeFirstResponder(None);
        }
    }

    fn tab_inside(&self, focus: &Focus, object: &HostObject, backwards: bool) -> bool {
        let Part::Foreign(foreign) = &object.part else { return false };
        let views = foreign::key_views(&foreign.view, Some(&focus.view));
        let Some(now) = views.iter().position(|view| *view == focus.view) else { return false };
        let next = if backwards { now.checked_sub(1) } else { now.checked_add(1) };
        let (next, window) = (next.and_then(|next| views.get(next)), focus.view.window());
        next.zip(window).is_some_and(|(next, window)| window.makeFirstResponder(Some(next)))
    }

    fn hears_tab(&self, focus: &Focus) -> bool {
        foreign::is_page(&focus.view)
    }

    fn is_tab_stop(&self, object: &HostObject, node: &TreeNode) -> bool {
        if let Part::Foreign(foreign) = &object.part {
            let usable = !node.disabled && !node.hidden;
            return usable && !foreign::key_views(&foreign.view, None).is_empty();
        }
        is_tab_stop(
            node,
            self.presence == Presence::Unseen
                || NSApplication::sharedApplication(self.main).isFullKeyboardAccessEnabled(),
        )
    }

    fn is_native_text(&self, focus: &Focus) -> bool {
        let object: &AnyObject = focus.view.as_ref();
        object.downcast_ref::<NSTextView>().is_some()
            || object
                .downcast_ref::<objc2_app_kit::NSTextField>()
                .is_some_and(objc2_app_kit::NSTextField::isEditable)
            // A view of the application's, or a page, that types by itself.
            || (object.downcast_ref::<RnView>().is_none()
                && <dyn NSTextInputClient as ProtocolType>::protocol()
                    .is_some_and(|typed| focus.view.conformsToProtocol(typed)))
    }

    fn end_composition(&self, root: &Retained<NSView>) {
        let Some(window) = root.window() else { return };
        if Focus::of(&window).is_none_or(|focus| !focus.is_in(root)) {
            return;
        }
        let Some(responder) = window.firstResponder() else { return };
        if let Some(drawn) = responder.downcast_ref::<RnView>() {
            drawn.stop_composing();
        } else if let Some(context) =
            responder.downcast_ref::<NSView>().and_then(NSView::inputContext)
        {
            context.discardMarkedText();
        }
    }

    fn set_caret(&self, object: &HostObject, area: Rect) {
        if let Some(drawn) = object.part.content() {
            let at = NSPoint::new(f64::from(area.x), f64::from(area.y));
            let size = NSSize::new(f64::from(area.width), f64::from(area.height));
            drawn.set_caret(objc2_foundation::NSRect::new(at, size));
        }
    }

    fn forget_typed(&self, object: &HostObject) {
        if let Some(drawn) = object.part.content() {
            drawn.forget_typed();
        }
    }

    fn settle(&self, focus: &Focus) {
        let object: &AnyObject = focus.view.as_ref();
        if let Some(field) = object.downcast_ref::<objc2_app_kit::NSTextField>()
            && let Some(target) = parts::target_of(field)
        {
            target.done(field);
        }
    }

    fn pasted(&self) -> ClipboardAction {
        // SAFETY: the type is the framework's constant.
        let text = unsafe { self.pasteboard.stringForType(NSPasteboardTypeString) };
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
        if !object.has_part() {
            return;
        }
        let view = object.part.speaker();
        elements::telling(|| {
            crate::mappers::apply(&view, node, MappedProperty::Accessibility, || {
                accessibility::expose(object, node, next, objects);
            });
        });
    }

    fn expose_elements(
        &self,
        object: &HostObject,
        node: &TreeNode,
        elements: &[VirtualElement],
        _window: WindowId,
    ) {
        if let Some(host) = object.part.content() {
            host.set_elements(elements, node.disabled);
        }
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
        let mut keeps_place = id == WindowId::PRIMARY;
        if keeps_place {
            match placement::saved(registry) {
                placement::Saved::At(frame) => placement::restore(&window, frame, presence, main),
                placement::Saved::Never => {}
                placement::Saved::Unread => keeps_place = false,
            }
        }
        let delegate = Delegate::of(&window, main);
        Ok((HostWindow { window, keeps_place, _delegate: delegate }, Retained::into_super(root)))
    }

    fn show(registry: &mut Registry<Self>, id: WindowId) {
        let Some(runtime) = registry.windows.get(&id) else { return };
        let Some(window) = &runtime.window else { return };
        match window_under(registry, runtime) {
            Some(Under::Own(under)) => under.cover(&window.window),
            Some(Under::Host(under)) => under.cover(&window.window),
            None => {}
        }
        window.window.appear();
        if let Some(position) = window.window.position() {
            post(Work::Event(id, Event::WindowMoved { window: id, position }));
        }
    }

    fn close(registry: &mut Registry<Self>, runtime: WindowRuntime<Self>) {
        if let Some(window) = &runtime.window {
            match window_under(registry, &runtime) {
                Some(Under::Own(under)) => under.uncover(&window.window),
                Some(Under::Host(under)) => under.uncover(&window.window),
                None => {}
            }
        }
        if let Some(window) = runtime.window {
            if window.keeps_place {
                placement::save(registry, &window.window);
            }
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
            Own::SurfaceResized(surface) => return resized(registry, &surface),
            Own::InFront => registry.toolkit().menus.follow(registry),
            Own::StateChanged(face) => {
                let toolkit = Rc::clone(registry.toolkit());
                for runtime in registry.windows.values() {
                    let renderer = &runtime.renderer;
                    for (id, object) in renderer.objects.iter() {
                        if object
                            .face()
                            .is_some_and(|its| Retained::as_ptr(its) == Retained::as_ptr(&face))
                            && let Some(node) = renderer.snapshot.get(id)
                        {
                            object.styled(node, || object.dress(&toolkit.fonts));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn window_of(work: &Own) -> Option<WindowId> {
        match work {
            Own::SurfaceResized(surface) => Some(surface.window_id()),
            Own::StateChanged(_) | Own::InFront => None,
        }
    }

    fn describe(&self, object: &HostObject) -> Described {
        let view = object.view();
        let speaker = object.part.speaker();
        Described {
            class: speaker.class().name().to_string_lossy().into_owned(),
            address: address(&speaker),
            rect: parent_of(&view).map(|_| rect_of(view.frame())),
        }
    }

    fn rect_within(&self, root: &Retained<NSView>, object: &HostObject) -> Option<Rect> {
        let view = object.view();
        view.isDescendantOf(root)
            .then(|| rect_of(view.convertRect_toView(view.bounds(), Some(root))))
    }

    fn tables(&self) -> Tables {
        Tables {
            capabilities: capabilities(),
            styles: rustnative_style::MACOS,
            units: rustnative_style::MACOS_UNITS,
            mappers: crate::mappers::active_mappers(),
        }
    }

    fn show_overlay(
        &self,
        root: &Retained<NSView>,
        shown: Option<&Retained<overlay::RnOverlay>>,
        list: &DrawList,
    ) -> Retained<overlay::RnOverlay> {
        let overlay = shown.cloned().unwrap_or_else(|| overlay::RnOverlay::over(root, self.main));
        overlay.show(list);
        overlay
    }

    fn hide_overlay(&self, overlay: &Retained<overlay::RnOverlay>) {
        overlay.removeFromSuperview();
    }

    fn synced(registry: &mut Registry<Self>) {
        registry.toolkit().menus.follow(registry);
        registry.toolkit().surfaces.follow(registry);
    }

    fn next_typed(&self) -> Option<Work> {
        None
    }

    fn release(&self) {
        self.menus.release(self.main);
        self.surfaces.release(self.main);
    }
}

/// `rect` in whole points.
fn rect_of(rect: NSRect) -> Rect {
    #[allow(clippy::cast_possible_truncation, reason = "`as` holds a place at the range's end")]
    let whole = |length: f64| length.round() as i32;
    let NSRect { origin, size } = rect;
    Rect::new(whole(origin.x), whole(origin.y), whole(size.width), whole(size.height))
}

/// Tells the component of `surface` how large it is, if it did not know.
fn resized(registry: &mut Registry<AppKit>, surface: &metal::RnSurface) -> Result<(), Error> {
    let window = surface.window_id();
    let found = node_of(surface).and_then(|target| {
        match &registry.windows.get(&window)?.renderer.objects.get(target)?.part {
            Part::Surface(_, drawable)
                if std::ptr::eq(Retained::as_ptr(&drawable.view), surface) =>
            {
                Some((target, drawable.id()?))
            }
            _ => None,
        }
    });
    let Some(((target, surface), (size, scale_factor))) = found.zip(surface.fit()) else {
        return Ok(());
    };
    registry.dispatch(window, Event::SurfaceResized { target, surface, size, scale_factor })
}

/// What a window can be modal to.
enum Under<'a> {
    /// A window of the application's own.
    Own(&'a RnWindow),
    /// The tree in a host's window.
    Host(&'a embed::Attachment),
}

/// What `runtime`'s window is modal to, while both are open.
fn window_under<'a>(
    registry: &'a Registry<AppKit>,
    runtime: &WindowRuntime<AppKit>,
) -> Option<Under<'a>> {
    let under = registry.windows.get(&runtime.modal_parent?)?;
    match &under.window {
        Some(window) => Some(Under::Own(&window.window)),
        None => registry.toolkit().attachment().map(|attachment| Under::Host(attachment)),
    }
}

/// Whether `view` answers nobody: a window is open that is modal to what it is
/// in.
fn is_under(view: &NSView) -> bool {
    let Some(window) = view.window() else { return false };
    window.downcast_ref::<RnWindow>().map_or_else(
        || {
            embed::attached().is_some_and(|attachment| {
                attachment.is_under() && view.isDescendantOf(attachment.root())
            })
        },
        RnWindow::is_under,
    )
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

/// The node that was noted of `view` itself.
fn noted(view: &NSView) -> Option<NodeId> {
    NODES.with(|nodes| nodes.borrow().get(&address(view)).copied())
}

/// Whether Tab stops at `node`. Unless "Keyboard navigation" is on in the
/// settings, so that it stops at `everything`, it goes from one text, list, or
/// date to the next, as in every application of the system.
fn is_tab_stop(node: &TreeNode, everything: bool) -> bool {
    use rustnative_core::Control;
    let always = || {
        node.kind == NodeKind::TextInput
            || runtime::takes_text(node)
            || matches!(
                node.control,
                Some(
                    Control::MultilineText { .. }
                        | Control::Spinner { .. }
                        | Control::ListBox { .. }
                        | Control::DatePicker { .. }
                )
            )
    };
    let usable = !node.disabled && !node.hidden && node.accessibility.is_focusable();
    usable && (everything || always())
}

/// The view that shows the look of the node that `view` is in, if it has one.
fn face_of(view: &NSView) -> Option<Retained<RnView>> {
    let node = node_of(view)?;
    let (mut at, mut face) = (Some(objc2::Message::retain(view)), None);
    while let Some(view) = at {
        // The outermost of the node's own views: a control is in its box.
        match NODES.with(|nodes| nodes.borrow().get(&address(&view)).copied()) {
            Some(noted) if noted == node => {
                face = view.downcast_ref::<RnView>().map(objc2::Message::retain);
            }
            Some(_) => break,
            None => {}
        }
        at = parent_of(&view);
    }
    face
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

#[cfg(test)]
mod tests {
    use rustnative_core::{AccessibilityInfo, AccessibilityRole, CalendarDate, Node, TreeSnapshot};

    use super::*;

    #[test]
    fn tab_stops_at_texts_lists_and_dates_unless_the_person_wants_everything() {
        let text = AccessibilityInfo::new(AccessibilityRole::TextInput).focusable(true);
        let date = CalendarDate::new(2027, 1, 2).expect("a day");
        let tree = Node::column(
            "root",
            [
                Node::text_input("field", "x"),
                Node::multiline_text("text", "x"),
                Node::spinner("number", 1, 0, 9),
                Node::list_box("list", ["a", "b"], Some(0)),
                Node::date_picker("date", date),
                Node::column("drawn", []).with_accessibility(text),
                Node::button("button", "B"),
                Node::checkbox("check", "C", false),
                Node::label("label", "L"),
                Node::text_input("off", "x").disabled(true),
            ],
        );
        let snapshot = TreeSnapshot::from_node(&tree).expect("a tree");
        let stops = |everything| -> Vec<String> {
            let nodes = snapshot.nodes().filter(|node| is_tab_stop(node, everything));
            nodes.filter_map(|node| node.id.local_key()).collect()
        };
        let mut always = stops(false);
        always.sort();
        assert_eq!(always, ["date", "drawn", "field", "list", "number", "text"]);
        let mut all = stops(true);
        all.sort();
        assert_eq!(all, ["button", "check", "date", "drawn", "field", "list", "number", "text"]);
    }
}
