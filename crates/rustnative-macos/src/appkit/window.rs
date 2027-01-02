//! `RnWindow`: a window of the application, and what it is told of itself.
//!
//! It hears every event before a view does, which is where the framework's
//! pointers, keys, and shortcuts come in ([`super::events`]).

use std::cell::Cell;

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message as _, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSEvent, NSEventType, NSResponder, NSScreen, NSView,
    NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{NSNotification, NSPoint, NSRect, NSSize, NSString};
use rustnative_apple::runtime::WindowSpec;
use rustnative_core::{WindowId, WindowPresentation};

use super::parts::box_of;
use super::view::{RnView, Tells};
use super::{Presence, Work, guarded, post};

#[derive(Debug)]
pub(crate) struct Ivars {
    id: WindowId,
    presence: Presence,
    /// Whether it says that it has the keyboard, in a test whose window
    /// never does.
    key: Cell<bool>,
    /// Whether the keyboard is being given to someone.
    moving: Cell<bool>,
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
            if !guarded("an event", Some(self.ivars().id), || false, || super::events::heard(self, event)) {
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
                    super::events::heard(self, &last)
                });
            }
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            guarded("a shortcut", Some(self.ivars().id), || false, || {
                super::events::shortcut(self, event)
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
                for (view, focused) in [(&before, false), (&after, true)] {
                    if let Some(around) = view.as_ref().and_then(|view| box_of(view)) {
                        around.set_focused(focused);
                    }
                }
                // What the keyboard came to is seen. (What the mouse is at is.)
                let clicked = NSApplication::sharedApplication(self.mtm())
                    .currentEvent()
                    .is_some_and(|event| event.r#type() == NSEventType::LeftMouseDown);
                if let Some(view) = after.filter(|_| !clicked) {
                    reveal(&view);
                }
                post(Work::FocusChanged(self.ivars().id));
            }
            made
        }

        #[unsafe(method(isKeyWindow))]
        fn is_key_window(&self) -> bool {
            // SAFETY: the superclass's own method.
            self.ivars().key.get() || unsafe { msg_send![super(self), isKeyWindow] }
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
        let root = RnView::new(id, Tells::Window, mtm);
        root.setFrame(NSRect::new(NSPoint::ZERO, size));
        window.setContentView(Some(&root));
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

        #[unsafe(method(windowDidEnterFullScreen:))]
        fn did_enter_full_screen(&self, _: &NSNotification) {
            self.presented();
        }

        #[unsafe(method(windowDidExitFullScreen:))]
        fn did_exit_full_screen(&self, _: &NSNotification) {
            self.presented();
        }

        #[unsafe(method(windowDidResize:))]
        fn did_resize(&self, _: &NSNotification) {
            self.presented();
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
