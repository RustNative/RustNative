//! `RnWindow`: a window of the application, and what it is told of itself.
//!
//! It hears every event before a view does, which is where the framework's
//! pointers, keys, and shortcuts come in ([`super::events`]).

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, Message as _, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSAccessibility as _, NSApplication, NSAutoresizingMaskOptions, NSBackingStoreType, NSEvent,
    NSEventType, NSResponder, NSScreen, NSView, NSWindow, NSWindowButton,
    NSWindowCollectionBehavior, NSWindowDelegate, NSWindowOrderingMode, NSWindowStyleMask,
    NSWindowTabbingMode,
};
use objc2_foundation::{NSArray, NSNotification, NSPoint, NSRect, NSSize, NSString};
use rustnative_apple::runtime::WindowSpec;
use rustnative_core::{Event, Point, WindowId, WindowPresentation};

use super::events::{Memory, Seat};
use super::view::{RnView, Tells};
use super::{Presence, Work, face_of, guarded, post};

#[derive(Debug)]
pub(crate) struct Ivars {
    id: WindowId,
    presence: Presence,
    /// Whether it says that it has the keyboard, in a test whose window
    /// never does.
    key: Cell<bool>,
    /// Whether the keyboard is being given to someone.
    moving: Cell<bool>,
    /// What its events leave behind for the next ones.
    memory: Memory,
    /// The windows that are modal to it, the last one opened last. It answers
    /// nobody while there are any.
    over: RefCell<Vec<Retained<RnWindow>>>,
    /// What lies over its content while there are any.
    shield: RefCell<Option<Retained<NSView>>>,
    /// Its frame before it took the whole screen.
    usual: Cell<Option<NSRect>>,
}

define_class!(
    // SAFETY: `NSWindow` asks nothing of a subclass that this one does not
    // do, and it has no `Drop`.
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeWindow"]
    #[ivars = Ivars]
    #[derive(Debug)]
    pub(crate) struct RnWindow;

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSObjectProtocol for RnWindow {}

    impl RnWindow {
        #[unsafe(method(sendEvent:))]
        fn send_event(&self, event: &NSEvent) {
            if guarded("an event", Some(self.ivars().id), || false, || self.holds_back(event)) {
                return;
            }
            if !guarded("an event", Some(self.ivars().id), || false, || self.seated(|seat| super::events::heard(seat, event))) {
                // SAFETY: the superclass's own method, given its own argument.
                unsafe { msg_send![super(self), sendEvent: event] }
            }
            // A control follows the mouse in a loop of its own until the
            // button is let go, and the window hears nothing of that.
            if event.r#type() == NSEventType::LeftMouseDown
                && let Some(last) = NSApplication::sharedApplication(self.mtm()).currentEvent()
                && last.r#type() == NSEventType::LeftMouseUp
                && last.timestamp() >= event.timestamp()
            {
                guarded("an event", Some(self.ivars().id), || false, || {
                    self.seated(|seat| super::events::heard(seat, &last))
                });
            }
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            guarded("a shortcut", Some(self.ivars().id), || false, || {
                self.seated(|seat| super::events::shortcut(seat, event))
            })
            // SAFETY: the superclass's own method, given its own argument.
            || unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }

        #[unsafe(method(makeFirstResponder:))]
        fn make_first_responder(&self, responder: Option<&NSResponder>) -> bool {
            // A field gives it on to the window's editor: only where it is in
            // the end is told.
            if self.ivars().moving.replace(true) {
                // SAFETY: the superclass's own method, given its own argument.
                return unsafe { msg_send![super(self), makeFirstResponder: responder] };
            }
            let before = super::focus::Focus::of(self).map(|focus| focus.view);
            // SAFETY: the superclass's own method, given its own argument.
            let made: bool = unsafe { msg_send![super(self), makeFirstResponder: responder] };
            self.ivars().moving.set(false);
            let after = super::focus::Focus::of(self).map(|focus| focus.view);
            if before != after {
                keyboard_went(self.ivars().id, before.as_deref(), after.as_deref(), self.mtm());
            }
            made
        }

        /// A page or a text of the application's own is at its end, and the
        /// keyboard goes on as Tab has it do.
        #[unsafe(method(selectKeyViewFollowingView:))]
        fn select_following(&self, _view: &NSView) {
            super::answer(self.ivars().id, |registry| Ok(registry.tab(self.ivars().id, false)));
        }

        #[unsafe(method(selectKeyViewPrecedingView:))]
        fn select_preceding(&self, _view: &NSView) {
            super::answer(self.ivars().id, |registry| Ok(registry.tab(self.ivars().id, true)));
        }

        #[unsafe(method(isKeyWindow))]
        fn is_key_window(&self) -> bool {
            // SAFETY: the superclass's own method.
            self.ivars().key.get() || unsafe { msg_send![super(self), isKeyWindow] }
        }

        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            !self.is_under()
        }

        #[unsafe(method(noResponderFor:))]
        fn no_responder(&self, selector: Sel) {
            // The application has heard the key, and the system would beep at
            // it as at a mistake.
            if selector != sel!(keyDown:) {
                // SAFETY: the superclass's own method, given its own argument.
                unsafe { msg_send![super(self), noResponderFor: selector] }
            }
        }

        #[unsafe(method(constrainFrameRect:toScreen:))]
        fn constrain_frame(&self, frame: NSRect, screen: Option<&NSScreen>) -> NSRect {
            if self.ivars().presence == Presence::Unseen {
                return frame;
            }
            // SAFETY: the superclass's own method, given its own arguments.
            unsafe { msg_send![super(self), constrainFrameRect: frame, toScreen: screen] }
        }
    }
);

/// Where a test's windows are: far from every screen.
const AWAY: NSPoint = NSPoint::new(-30_000.0, -30_000.0);

impl RnWindow {
    /// A window for `spec`, not shown yet, and its content.
    pub(crate) fn open(
        id: WindowId,
        spec: &WindowSpec,
        presence: Presence,
        mtm: MainThreadMarker,
    ) -> (Retained<Self>, Retained<RnView>) {
        let size = NSSize::new(f64::from(spec.size.width), f64::from(spec.size.height));
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        let this = Self::alloc(mtm).set_ivars(Ivars {
            id,
            presence,
            key: Cell::new(false),
            moving: Cell::new(false),
            memory: Memory::default(),
            shield: RefCell::default(),
            over: RefCell::default(),
            usual: Cell::new(None),
        });
        // SAFETY: the superclass's own initializer.
        let window: Retained<Self> = unsafe {
            msg_send![
                super(this),
                initWithContentRect: NSRect::new(NSPoint::ZERO, size),
                styleMask: style,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ]
        };
        // SAFETY: the registry holds it, and lets go of it after its close.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(&spec.title));
        window.setAcceptsMouseMovedEvents(true);
        window.setAnimationBehavior(objc2_app_kit::NSWindowAnimationBehavior::Default);
        if spec.modal_parent.is_some() {
            window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenAuxiliary);
            window.setTabbingMode(NSWindowTabbingMode::Disallowed);
        } else {
            window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenPrimary);
        }
        let root = RnView::new(id, Tells::Window, mtm);
        root.setFrame(NSRect::new(NSPoint::ZERO, size));
        root.take_drops();
        window.setContentView(Some(&root));
        root.updateTrackingAreas();
        // The system would give the first field the keyboard as it shows the
        // window; the framework says who has it.
        window.setAutorecalculatesKeyViewLoop(false);
        window.setInitialFirstResponder(Some(&root));
        if presence == Presence::Unseen {
            window.setFrameOrigin(AWAY);
        } else {
            window.center();
        }
        (window, root)
    }

    /// The window's id.
    pub(crate) fn id(&self) -> WindowId {
        self.ivars().id
    }

    /// Runs `f` for its events, with its content.
    pub(crate) fn seated(&self, f: impl FnOnce(Seat<'_>) -> bool) -> bool {
        let Some(root) = self.contentView() else { return false };
        f(Seat { id: self.id(), window: self, root: &root, memory: &self.ivars().memory })
    }

    /// Takes the keyboard from it, as another window does that comes forward.
    pub(crate) fn lose_key(&self) {
        self.ivars().key.set(false);
    }

    /// Shows it, with the keyboard.
    pub(crate) fn appear(&self) {
        match self.ivars().presence {
            Presence::Seen => self.makeKeyAndOrderFront(None),
            Presence::Unseen => {
                self.ivars().key.set(true);
                self.orderFrontRegardless();
            }
        }
    }

    /// Whether it is the one that the menu bar is for.
    pub(crate) fn is_in_front(&self) -> bool {
        self.ivars().key.get() || self.isMainWindow()
    }

    /// Whether a window that is modal to it is open.
    pub(crate) fn is_under(&self) -> bool {
        !self.ivars().over.borrow().is_empty()
    }

    /// Whether it does not answer to `event`, which the person meant for it
    /// while a window that is modal to it is open. A press shows them that one.
    fn holds_back(&self, event: &NSEvent) -> bool {
        if !self.is_under() {
            return false;
        }
        let kind = event.r#type();
        let pressed = matches!(
            kind,
            NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown
        );
        let at = event.locationInWindow();
        // Its title bar is the system's, and moves it still.
        let in_title = !matches!(kind, NSEventType::KeyDown | NSEventType::KeyUp)
            && at.y > self.contentLayoutRect().size.height;
        if in_title
            || !(pressed
                || matches!(
                    kind,
                    NSEventType::KeyDown
                        | NSEventType::KeyUp
                        | NSEventType::LeftMouseUp
                        | NSEventType::RightMouseUp
                        | NSEventType::OtherMouseUp
                        | NSEventType::LeftMouseDragged
                        | NSEventType::RightMouseDragged
                        | NSEventType::OtherMouseDragged
                        | NSEventType::MouseMoved
                        | NSEventType::ScrollWheel
                        | NSEventType::Magnify
                ))
        {
            return false;
        }
        if pressed {
            self.show_what_is_over();
        }
        true
    }

    /// Shows the person the window that they have to answer first, if one is
    /// modal to this one. Whether there is one.
    pub(crate) fn show_what_is_over(&self) -> bool {
        let over = |window: &Self| window.ivars().over.borrow().last().cloned();
        let Some(mut last) = over(self) else { return false };
        while let Some(next) = over(&last) {
            last = next;
        }
        last.demand();
        true
    }

    /// Comes forward, for a person who wants something that is under it.
    pub(crate) fn demand(&self) {
        if self.is_seen() {
            self.appear();
            objc2_app_kit::NSBeep();
        }
    }

    /// Whether the person sees it.
    pub(crate) fn is_seen(&self) -> bool {
        self.ivars().presence == Presence::Seen
    }

    /// Goes over the middle of `under`, a little higher.
    pub(crate) fn stand_over(&self, under: &NSWindow) {
        self.setAccessibilityModal(true);
        if self.is_seen() {
            let (under, size) = (under.frame(), self.frame().size);
            self.setFrameOrigin(NSPoint::new(
                under.origin.x + (under.size.width - size.width) / 2.0,
                under.origin.y + (under.size.height - size.height) * 2.0 / 3.0,
            ));
        }
    }

    fn set_shielded(&self, shielded: bool) {
        if let Some(shield) = self.ivars().shield.take() {
            shield.removeFromSuperview();
        }
        let root = self.contentView().filter(|_| shielded);
        self.ivars().shield.replace(root.map(|root| shield_over(&root)));
    }

    /// Has `over`, which is modal to it, be in front of it and move with it,
    /// and it answer nobody until [`Self::uncover`].
    pub(crate) fn cover(&self, over: &Retained<Self>) {
        self.ivars().over.borrow_mut().push(over.clone());
        self.lose_key();
        self.ivars().memory.set_pressed(Vec::new());
        self.set_buttons(false);
        self.set_shielded(true);
        over.stand_over(self);
        // SAFETY: both are windows of this application, and neither is in the
        // other yet.
        unsafe { self.addChildWindow_ordered(over, NSWindowOrderingMode::Above) };
    }

    /// Ends [`Self::cover`] as `over` closes: the person is in it again, if
    /// nothing else is modal to it.
    pub(crate) fn uncover(&self, over: &Self) {
        self.removeChildWindow(over);
        self.ivars().over.borrow_mut().retain(|other| !std::ptr::eq(&raw const **other, over));
        if !self.is_under() {
            self.set_buttons(true);
            self.set_shielded(false);
            if over.isKeyWindow() {
                over.lose_key();
                self.appear();
            }
        }
    }

    /// Whether its title bar's buttons can be used.
    fn set_buttons(&self, enabled: bool) {
        for button in [
            NSWindowButton::CloseButton,
            NSWindowButton::MiniaturizeButton,
            NSWindowButton::ZoomButton,
        ] {
            if let Some(button) = self.standardWindowButton(button) {
                button.setEnabled(enabled);
            }
        }
    }

    /// Where its content is, from the upper left of the screen with the menu
    /// bar, as the other systems count.
    pub(crate) fn position(&self) -> Option<Point> {
        let content = self.contentRectForFrameRect(self.frame());
        let screen = NSScreen::screens(self.mtm()).firstObject()?.frame();
        let top = screen.size.height - (content.origin.y + content.size.height);
        #[allow(clippy::cast_possible_truncation, reason = "a screen is not so large")]
        let whole = |part: f64| part.round() as i32;
        Some(Point::new(whole(content.origin.x), whole(top)))
    }

    /// Its frame, also while it has the whole screen: the one before that.
    pub(crate) fn usual_frame(&self) -> NSRect {
        self.ivars().usual.get().unwrap_or_else(|| self.frame())
    }

    /// How it is presented.
    pub(crate) fn presentation(&self) -> WindowPresentation {
        if self.isMiniaturized() {
            WindowPresentation::Minimized
        } else if self.styleMask().contains(NSWindowStyleMask::FullScreen) {
            WindowPresentation::Fullscreen
        } else if self.isZoomed() {
            WindowPresentation::Maximized
        } else {
            WindowPresentation::Normal
        }
    }
}

/// Lays a view over all that is in `root`. What is dragged over a field of
/// the system's is then over that, which takes nothing.
pub(crate) fn shield_over(root: &NSView) -> Retained<NSView> {
    let shield = NSView::initWithFrame(root.mtm().alloc(), root.bounds());
    shield.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
    let mut types = Vec::new();
    dragged_types(root, &mut types);
    shield.registerForDraggedTypes(&NSArray::from_retained_slice(&types));
    root.addSubview(&shield);
    shield
}

/// The keyboard went from `before` to `after` in the window `id`.
pub(crate) fn keyboard_went(
    id: WindowId,
    before: Option<&NSView>,
    after: Option<&NSView>,
    main: MainThreadMarker,
) {
    for (view, focused) in [(before, false), (after, true)] {
        if let Some(face) = view.and_then(face_of) {
            face.set_focused(focused);
        }
    }
    // What the keyboard came to is seen. (What the mouse is at is.)
    let clicked = NSApplication::sharedApplication(main)
        .currentEvent()
        .is_some_and(|event| event.r#type() == NSEventType::LeftMouseDown);
    if let Some(view) = after.filter(|_| !clicked) {
        reveal(view);
    }
    post(Work::FocusChanged(id));
}

/// Adds the kinds of what can be dropped on `view`, or on what is in it.
fn dragged_types(view: &NSView, types: &mut Vec<Retained<NSString>>) {
    for kind in view.registeredDraggedTypes() {
        if !types.contains(&kind) {
            types.push(kind);
        }
    }
    for child in view.subviews() {
        dragged_types(&child, types);
    }
}

/// Scrolls everything that `view` is in until it is seen.
fn reveal(view: &NSView) {
    let (mut at, mut part) = (view.retain(), view.bounds());
    loop {
        at.scrollRectToVisible(part);
        let Some(scroll) = at.enclosingScrollView() else { return };
        let (shown, size) = (scroll.convertRect_fromView(part, Some(&at)), scroll.bounds().size);
        // No more of it than the container shows by itself.
        part = NSRect::new(
            shown.origin,
            NSSize::new(shown.size.width.min(size.width), shown.size.height.min(size.height)),
        );
        at = Retained::into_super(scroll);
    }
}

/// The window that `notification` is from.
fn window_of(notification: &NSNotification) -> Option<Retained<RnWindow>> {
    notification.object()?.downcast().ok()
}

/// What a window tells of itself.
#[derive(Debug)]
pub(crate) struct WindowIvars {
    id: WindowId,
}

define_class!(
    // SAFETY: `NSObject` asks nothing of a subclass, and this one has no
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeWindowDelegate"]
    #[ivars = WindowIvars]
    #[derive(Debug)]
    pub(crate) struct Delegate;

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: each method has the signature that the protocol gives it.
    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowShouldClose:))]
        fn should_close(&self, _window: &NSWindow) -> bool {
            post(Work::CloseRequested(self.ivars().id));
            // The framework closes it, if the application agrees.
            false
        }

        #[unsafe(method(windowDidMiniaturize:))]
        fn did_miniaturize(&self, _: &NSNotification) {
            self.presented();
        }

        #[unsafe(method(windowDidDeminiaturize:))]
        fn did_deminiaturize(&self, _: &NSNotification) {
            self.presented();
        }

        #[unsafe(method(windowWillEnterFullScreen:))]
        fn will_enter_full_screen(&self, notification: &NSNotification) {
            if let Some(window) = window_of(notification) {
                window.ivars().usual.set(Some(window.frame()));
            }
        }

        #[unsafe(method(windowDidFailToEnterFullScreen:))]
        fn did_fail_to_enter_full_screen(&self, window: &NSWindow) {
            if let Some(window) = window.downcast_ref::<RnWindow>() {
                window.ivars().usual.set(None);
            }
        }

        #[unsafe(method(windowDidEnterFullScreen:))]
        fn did_enter_full_screen(&self, _: &NSNotification) {
            self.presented();
        }

        #[unsafe(method(windowDidExitFullScreen:))]
        fn did_exit_full_screen(&self, notification: &NSNotification) {
            if let Some(window) = window_of(notification) {
                window.ivars().usual.set(None);
            }
            self.presented();
        }

        #[unsafe(method(windowDidResize:))]
        fn did_resize(&self, _: &NSNotification) {
            self.presented();
        }

        #[unsafe(method(windowDidMove:))]
        fn did_move(&self, notification: &NSNotification) {
            if let Some(position) = window_of(notification).and_then(|window| window.position()) {
                let window = self.ivars().id;
                post(Work::Event(window, Event::WindowMoved { window, position }));
            }
        }

        #[unsafe(method(windowDidBecomeMain:))]
        fn did_become_main(&self, _: &NSNotification) {
            // The menu bar is its own now.
            post(Work::Own(super::Own::InFront));
        }

        #[unsafe(method(windowDidResignMain:))]
        fn did_resign_main(&self, _: &NSNotification) {
            // A host has its own again.
            post(Work::Own(super::Own::InFront));
        }

        #[unsafe(method(windowDidResignKey:))]
        fn did_resign_key(&self, _: &NSNotification) {
            post(Work::FocusChanged(self.ivars().id));
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn did_become_key(&self, _: &NSNotification) {
            post(Work::FocusChanged(self.ivars().id));
        }
    }
);

impl Delegate {
    /// Has `window` tell what happens to it, for as long as this is held.
    pub(crate) fn of(window: &RnWindow, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(WindowIvars { id: window.id() });
        // SAFETY: the superclass's own initializer.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        window.setDelegate(Some(ProtocolObject::from_ref(&*this)));
        this
    }

    fn presented(&self) {
        post(Work::PresentationChanged(self.ivars().id));
    }
}

/// Brings the application to the front, as one that was just started is.
pub(crate) fn activate(mtm: MainThreadMarker) {
    NSApplication::sharedApplication(mtm).activate();
}
