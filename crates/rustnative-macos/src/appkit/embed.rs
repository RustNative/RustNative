//! Running inside another `AppKit` program:
//!
//! - **as a guest** ([`ExternalLoop`]): the application's windows are there
//!   and work, and the run loop is the host's;
//! - **embedded** ([`EmbeddedRoot`]): the same, and the primary window is a
//!   view that the host places among its own ([`EmbeddedRoot::view`]), as
//!   large as the host makes it.
//!
//! Both are lent to a closure that the host runs its loop in. All that is the
//! framework's goes as the closure returns or unwinds: a host never owns the
//! guest, and so cannot forget it and keep views that answer to an
//! application which is gone.
//!
//! A window of a host's tells the framework nothing by itself, as its own
//! windows do ([`super::window`]). [`Attachment`] hears what the host's window
//! does for the part of it that is the application's.
//!
//! What belongs to the process stays the host's: its delegate, and so Quit and
//! links; the answers to notifications; and the menu bar, which shows the menu
//! of a window of the guest's while that is in front, if it declares one.

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::rc::{Rc, Weak};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationWillTerminateNotification, NSEvent, NSEventMask, NSEventType,
    NSSelectionDirection, NSView, NSWindow, NSWindowDidBecomeKeyNotification,
    NSWindowDidResignKeyNotification, NSWindowOrderingMode,
};
use objc2_foundation::{
    NSDefaultRunLoopMode, NSDictionary, NSKeyValueChangeKey, NSKeyValueObservingOptions,
    NSNotificationCenter, NSObjectNSKeyValueObserverRegistration as _, NSProcessInfo, NSString,
    ns_string,
};
use rustnative_apple::run_loop;
use rustnative_apple::runtime::{Guest, current};
use rustnative_core::{Application, ServiceError, WindowId};

use super::events::{self, Memory, Seat};
use super::focus::Focus;
use super::view::{RnView, Tells};
use super::window::{RnWindow, keyboard_went, shield_over};
use super::{AppKit, Place, Presence, Watch, Work, answer, guarded, post};
use crate::Error;

const ID: WindowId = WindowId::PRIMARY;

/// What the host's window does for the tree in it.
#[derive(Debug)]
pub(crate) struct Attachment {
    root: Retained<RnView>,
    memory: Memory,
    /// Whether the press of the mouse that goes on began in the tree.
    pressed: Cell<bool>,
    /// When the mouse last moved: the system may say so twice.
    moved: Cell<f64>,
    /// The view that had the keyboard last, in the tree or beside it.
    keyboard: RefCell<Option<Retained<NSView>>>,
    /// The windows of the application that are modal to it, and what lies
    /// over the tree while there are any.
    over: RefCell<Vec<Retained<RnWindow>>>,
    shield: RefCell<Option<Retained<NSView>>>,
    window: RefCell<Option<Watched>>,
    monitor: RefCell<Option<Retained<AnyObject>>>,
}

/// The host's window that the tree is in.
#[derive(Debug)]
struct Watched {
    window: Retained<NSWindow>,
    observer: Retained<Observer>,
    _key: [Watch; 2],
}

impl Drop for Watched {
    fn drop(&mut self) {
        // SAFETY: it was added for that, in `Attachment::moved`.
        unsafe { self.window.removeObserver_forKeyPath(&self.observer, responder()) };
    }
}

/// The property that says where the keyboard is in a window.
fn responder() -> &'static NSString {
    ns_string!("firstResponder")
}

define_class!(
    // SAFETY: `NSObject` asks nothing of a subclass, and this one has no
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeKeyboardObserver"]
    #[ivars = Weak<Attachment>]
    #[derive(Debug)]
    /// Hears that the keyboard went elsewhere in the host's window.
    struct Observer;

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSObjectProtocol for Observer {}

    impl Observer {
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe(
            &self,
            _path: Option<&NSString>,
            _object: Option<&AnyObject>,
            _change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
            _context: *mut std::ffi::c_void,
        ) {
            if let Some(attachment) = self.ivars().upgrade() {
                guarded("the keyboard", Some(ID), || (), || attachment.keyboard_went());
            }
        }
    }
);

impl Attachment {
    /// A tree that is in no window yet.
    fn new(main: MainThreadMarker) -> Rc<Self> {
        let this = Rc::new(Self {
            root: RnView::new(ID, Tells::Host, main),
            memory: Memory::default(),
            pressed: Cell::new(false),
            moved: Cell::new(0.0),
            keyboard: RefCell::default(),
            over: RefCell::default(),
            shield: RefCell::default(),
            window: RefCell::default(),
            monitor: RefCell::default(),
        });
        this.root.take_drops();
        let heard = Rc::downgrade(&this);
        let monitor = RcBlock::new(move |event: NonNull<NSEvent>| {
            // SAFETY: the system gives an event, which lives as long as this.
            let given = unsafe { event.as_ref() };
            let used = heard.upgrade().is_some_and(|attachment| {
                guarded("an event", Some(ID), || false, || attachment.heard(given))
            });
            if used { std::ptr::null_mut() } else { event.as_ptr() }
        });
        let wanted = NSEventMask::LeftMouseDown
            | NSEventMask::LeftMouseUp
            | NSEventMask::LeftMouseDragged
            | NSEventMask::RightMouseDown
            | NSEventMask::RightMouseUp
            | NSEventMask::RightMouseDragged
            | NSEventMask::OtherMouseDown
            | NSEventMask::OtherMouseUp
            | NSEventMask::OtherMouseDragged
            | NSEventMask::ScrollWheel
            | NSEventMask::Magnify
            | NSEventMask::KeyDown
            | NSEventMask::KeyUp;
        // SAFETY: the block returns the event that it was given, or nothing.
        let monitor =
            unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(wanted, &monitor) };
        this.monitor.replace(monitor);
        this
    }

    pub(crate) fn root(&self) -> &Retained<RnView> {
        &self.root
    }

    /// The host's window, while the tree is in one.
    pub(crate) fn window(&self) -> Option<Retained<NSWindow>> {
        self.root.window()
    }

    /// Whether a window that is modal to the tree is open.
    pub(crate) fn is_under(&self) -> bool {
        !self.over.borrow().is_empty()
    }

    /// The tree is in another window than before, or in none.
    pub(crate) fn moved(self: &Rc<Self>) {
        let window = self.window();
        let same = match (&*self.window.borrow(), &window) {
            (Some(before), Some(now)) => before.window == *now,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        let Some(window) = window else {
            self.window.take();
            self.keyboard_went();
            return;
        };
        let observer = Observer::alloc(self.root.mtm()).set_ivars(Rc::downgrade(self));
        // SAFETY: the superclass's own initializer.
        let observer: Retained<Observer> = unsafe { msg_send![super(observer), init] };
        // SAFETY: the property is the window's own, and the observer is taken
        // out before either goes (`Watched`).
        unsafe {
            window.addObserver_forKeyPath_options_context(
                &observer,
                responder(),
                NSKeyValueObservingOptions::empty(),
                std::ptr::null_mut(),
            );
        }
        // SAFETY: the framework's constants.
        let names = unsafe { [NSWindowDidBecomeKeyNotification, NSWindowDidResignKeyNotification] };
        let key = names.map(|name| {
            Watch::of(&NSNotificationCenter::defaultCenter(), name, Some(&window), || {
                post(Work::FocusChanged(ID));
            })
        });
        self.window.replace(Some(Watched { window, observer, _key: key }));
        self.keyboard_went();
    }

    /// The view with the keyboard, in the tree or beside it.
    fn focused(&self) -> Option<Retained<NSView>> {
        Focus::of(&*self.window()?).map(|focus| focus.view)
    }

    /// Whether the keyboard is in the tree.
    fn has_keyboard(&self) -> bool {
        self.focused().is_some_and(|view| view.isDescendantOf(&self.root))
    }

    fn keyboard_went(&self) {
        let now = self.focused();
        let before = self.keyboard.replace(now.clone());
        if before == now {
            return;
        }
        let of_tree = |view: &Option<Retained<NSView>>| {
            view.as_deref()
                .filter(|view| view.isDescendantOf(&self.root))
                .map(objc2::Message::retain)
        };
        let (before, after) = (of_tree(&before), of_tree(&now));
        let root: &NSView = &self.root;
        if after.as_deref() == Some(root) {
            // Tab came to the tree as a whole: from here the framework knows
            // where to. The system is not done with this step yet.
            run_loop::defer(self.root.mtm(), enter);
            return;
        }
        if before.is_some() || after.is_some() {
            keyboard_went(ID, before.as_deref(), after.as_deref(), self.root.mtm());
        }
    }

    fn seat<'a>(&'a self, window: &'a NSWindow) -> Seat<'a> {
        Seat { id: ID, window, root: &self.root, memory: &self.memory }
    }

    /// Hears `event` before the host's window does. Whether it is used up.
    pub(crate) fn heard(self: &Rc<Self>, event: &NSEvent) -> bool {
        let Some(window) = self.window() else { return false };
        let its = event.window(self.root.mtm()).is_some_and(|its| its == window);
        if !its {
            return false;
        }
        let kind = event.r#type();
        let seat = self.seat(&window);
        if matches!(kind, NSEventType::KeyDown | NSEventType::KeyUp) {
            if !self.has_keyboard() {
                return false;
            }
            if self.is_under() {
                self.show_what_is_over();
                return true;
            }
            return events::shortcut(seat, event) || events::heard(seat, event);
        }
        let pressed = matches!(
            kind,
            NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown
        );
        let goes_on = matches!(
            kind,
            NSEventType::LeftMouseUp
                | NSEventType::RightMouseUp
                | NSEventType::OtherMouseUp
                | NSEventType::LeftMouseDragged
                | NSEventType::RightMouseDragged
                | NSEventType::OtherMouseDragged
        );
        let here = if goes_on { self.pressed.get() } else { self.is_at(&window, event) };
        if pressed {
            self.pressed.set(here);
        }
        if !here {
            return false;
        }
        if self.is_under() {
            if pressed {
                self.show_what_is_over();
            }
            return true;
        }
        if kind == NSEventType::LeftMouseDown {
            self.hear_the_end_of(event);
        }
        events::heard(seat, event)
    }

    /// Whether `event` of the mouse is at the tree, and nothing of the host's
    /// is in front of it there.
    fn is_at(&self, window: &NSWindow, event: &NSEvent) -> bool {
        let content = window.contentView();
        let at = content.and_then(|content| events::view_at(&content, event));
        at.is_some_and(|view| view.isDescendantOf(&self.root))
    }

    /// The mouse moved over the tree, and no button is pressed.
    pub(crate) fn mouse_moved(&self, event: &NSEvent) {
        let now = event.timestamp();
        let Some(window) = self.window().filter(|_| !self.is_under()) else { return };
        if self.moved.replace(now).to_bits() != now.to_bits() && self.is_at(&window, event) {
            events::heard(self.seat(&window), event);
        }
    }

    /// A control follows the mouse in a loop of its own until the button is
    /// let go, and nobody else hears of that: looks for it after `press`.
    fn hear_the_end_of(self: &Rc<Self>, press: &NSEvent) {
        let (main, began) = (self.root.mtm(), press.timestamp());
        let this = Rc::downgrade(self);
        run_loop::defer_to_outermost(main, move || {
            let Some(this) = this.upgrade().filter(|this| this.pressed.get()) else { return };
            let application = NSApplication::sharedApplication(main);
            let last = application.currentEvent().filter(|last| {
                last.r#type() == NSEventType::LeftMouseUp && last.timestamp() >= began
            });
            let Some(last) = last.or_else(|| this.end_that_nobody_told(&application)) else {
                return;
            };
            this.pressed.set(false);
            guarded("an event", Some(ID), || false, || this.heard_late(&last));
        });
    }

    /// That the button was let go, where neither the application's last event
    /// says it nor one that is still to come.
    fn end_that_nobody_told(&self, application: &NSApplication) -> Option<Retained<NSEvent>> {
        // SAFETY: the mode is the framework's constant.
        let mode = unsafe { NSDefaultRunLoopMode };
        let comes = application.nextEventMatchingMask_untilDate_inMode_dequeue(
            NSEventMask::LeftMouseUp,
            None,
            mode,
            false,
        );
        if comes.is_some() || NSEvent::pressedMouseButtons() & 1 != 0 {
            return None;
        }
        let window = self.window()?;
        NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            NSEventType::LeftMouseUp,
            window.mouseLocationOutsideOfEventStream(),
            NSEvent::modifierFlags_class(),
            NSProcessInfo::processInfo().systemUptime(),
            window.windowNumber(),
            None,
            0,
            1,
            0.0,
        )
    }

    fn heard_late(&self, event: &NSEvent) -> bool {
        self.window().is_some_and(|window| events::heard(self.seat(&window), event))
    }

    fn show_what_is_over(&self) {
        let Some(over) = self.over.borrow().last().cloned() else { return };
        if !over.show_what_is_over() {
            over.demand();
        }
    }

    /// Has `over`, which is modal to the tree, be in front of the host's
    /// window, and the tree answer nobody until [`Self::uncover`].
    pub(crate) fn cover(&self, over: &Retained<RnWindow>) {
        self.over.borrow_mut().push(over.clone());
        self.memory.set_pressed(Vec::new());
        if self.shield.borrow().is_none() {
            self.shield.replace(Some(shield_over(&self.root)));
        }
        if let Some(window) = self.window() {
            over.stand_over(&window);
            // SAFETY: both are windows of this process, and neither is in the
            // other yet.
            unsafe { window.addChildWindow_ordered(over, NSWindowOrderingMode::Above) };
        }
    }

    /// Ends [`Self::cover`] as `over` closes.
    pub(crate) fn uncover(&self, over: &RnWindow) {
        self.over.borrow_mut().retain(|other| !std::ptr::eq(&raw const **other, over));
        let window = self.window();
        if let Some(window) = &window {
            window.removeChildWindow(over);
        }
        if self.is_under() {
            return;
        }
        if let Some(shield) = self.shield.take() {
            shield.removeFromSuperview();
        }
        if let Some(window) = window.filter(|_| over.is_seen() && over.isKeyWindow()) {
            window.makeKeyAndOrderFront(None);
        }
    }

    /// Gives the keyboard to the view of the host's that comes after the tree,
    /// or before it. Whether there is one.
    pub(crate) fn leave(&self, backwards: bool) -> bool {
        /// More views than a window has in its order.
        const MOST: usize = 10_000;
        let Some(window) = self.window() else { return false };
        let beside = |view: &NSView| {
            // SAFETY: read on the main thread, where the host changes them.
            unsafe { if backwards { view.previousValidKeyView() } else { view.nextValidKeyView() } }
        };
        let root: &NSView = &self.root;
        let from = self.focused();
        [from.as_deref(), Some(root)].into_iter().flatten().any(|from| {
            let all = std::iter::successors(beside(from), |view| beside(view));
            let host = all.take(MOST).find(|view| !view.isDescendantOf(root));
            host.is_some_and(|view| window.makeFirstResponder(Some(&view)))
        })
    }

    /// Takes the tree out of the host's window, and everything of this with
    /// it.
    fn detach(&self) {
        if let Some(monitor) = self.monitor.take() {
            // SAFETY: it is the monitor that was added.
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
        self.root.retire();
        self.window.take();
        self.keyboard.take();
        self.over.take();
        self.root.removeFromSuperview();
    }
}

/// The tree that is embedded in a host's window, while there is one.
pub(crate) fn attached() -> Option<Rc<Attachment>> {
    current::<AppKit>()?.toolkit().attachment().cloned()
}

/// Gives the keyboard, which came to the tree, to a node in it, or on to the
/// host where there is none.
fn enter() {
    let Some(attachment) = attached() else { return };
    let Some(window) = attachment.window() else { return };
    let backwards = window.keyViewSelectionDirection() == NSSelectionDirection::SelectingPrevious;
    let entered = answer(ID, |registry| Ok(registry.tab_into(ID, backwards)));
    if entered != Some(true) {
        attachment.leave(backwards);
    }
}

/// The application running under the host's loop. Lent to the closure given to
/// [`MacosPlatform::with_external`](crate::MacosPlatform::with_external) for
/// as long as it runs.
pub struct ExternalLoop<'a> {
    guest: Guest<'a, AppKit>,
    /// The process may end in the host's loop, by itself.
    _end: Watch,
}

impl std::fmt::Debug for ExternalLoop<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalLoop").field("finished", &self.finished()).finish_non_exhaustive()
    }
}

impl<'a> ExternalLoop<'a> {
    /// Brings `application`'s windows up, lends them to `run`, and closes them
    /// when `run` returns or unwinds.
    pub(crate) fn run<R>(
        application: &'a mut Application,
        run: impl FnOnce(&mut Self) -> R,
    ) -> Result<R, Error> {
        let mut guest = Self::start(application, Place::Beside)?;
        let answer = run(&mut guest);
        guest.guest.finish()?;
        Ok(answer)
    }

    /// What is returned stays in the frame of the caller, which drops it.
    fn start(application: &'a mut Application, place: Place) -> Result<Self, Error> {
        let main = super::app::prepare()?;
        // (A host that has not made it yet finds it made.)
        let native = NSApplication::sharedApplication(main);
        let embedded = place.attachment().map(|it| Retained::into_super(it.root.clone()));
        let toolkit = Rc::new(AppKit::in_place(main, Presence::of_guests(), place));
        // SAFETY: the value is private to `run`, here and in `EmbeddedRoot`,
        // which holds it in its own frame and lends it out.
        let guest = unsafe { Guest::start(application, toolkit, embedded) }?;
        // SAFETY: the framework's constant.
        let name = unsafe { NSApplicationWillTerminateNotification };
        let center = NSNotificationCenter::defaultCenter();
        let end = Watch::of(&center, name, Some(&native), || {
            if let Some(backend) = current::<AppKit>() {
                backend.terminating();
            }
        });
        Ok(Self { guest, _end: end })
    }

    /// Whether the application has ended (its primary window closed, or
    /// something failed): the host should return from its closure.
    #[must_use]
    pub fn finished(&self) -> bool {
        self.guest.is_finished()
    }

    /// The failure that ended the application, if one did.
    pub fn take_error(&mut self) -> Option<Error> {
        self.guest.take_error()
    }

    /// Closes the application now: its windows go, it hears
    /// `Lifecycle::Terminating`, and its state is written. Returning from the
    /// closure does the same, but can only log a write that failed; a host
    /// that must know calls this. Closing again does nothing.
    ///
    /// # Errors
    ///
    /// The store refused the application's last state; or a component panicked
    /// as it heard of the end, which [`Self::take_error`] says too unless
    /// something had failed before.
    pub fn close(&mut self) -> Result<(), ServiceError> {
        self.guest.close()
    }
}

/// The application's primary window as a view for the host's own. Lent to the
/// closure given to [`MacosPlatform::embed`](crate::MacosPlatform::embed) for
/// as long as it runs.
#[derive(Debug)]
pub struct EmbeddedRoot<'a> {
    guest: ExternalLoop<'a>,
    attached: Attached,
}

/// Takes the tree out of the host's window when dropped.
#[derive(Debug)]
struct Attached(Rc<Attachment>);

impl Drop for Attached {
    fn drop(&mut self) {
        self.0.detach();
    }
}

impl<'a> EmbeddedRoot<'a> {
    /// Realizes `application`'s primary window as a view, lends it to `run`,
    /// and releases it when `run` returns or unwinds.
    pub(crate) fn run<R>(
        application: &'a mut Application,
        run: impl FnOnce(&mut Self) -> R,
    ) -> Result<R, Error> {
        let main = super::app::prepare()?;
        // Taken out also where the start fails or panics.
        let attached = Attached(Attachment::new(main));
        let size = application.window_for(ID).map(rustnative_core::Window::size);
        if let Some(size) = size {
            let size = objc2_foundation::NSSize::new(size.width.into(), size.height.into());
            attached.0.root.setFrameSize(size);
        }
        let guest = ExternalLoop::start(application, Place::In(Rc::clone(&attached.0)))?;
        let mut root = Self { guest, attached };
        let answer = run(&mut root);
        root.attached.0.detach();
        root.guest.guest.finish()?;
        Ok(answer)
    }

    /// The view that the host places. It is as large as the host makes it, by
    /// a frame, an autoresizing mask, or constraints, and the application's
    /// tree is laid out at that size; until then it has the size that the
    /// application declares for its window.
    ///
    /// Tab goes from the host's controls into the tree and on again where the
    /// window has an order of views: one of its own
    /// (`NSWindow::setAutorecalculatesKeyViewLoop`), or this view in the
    /// host's (`NSView::setNextKeyView`).
    #[must_use]
    pub fn view(&self) -> &NSView {
        &self.attached.0.root
    }

    /// Whether the application has ended.
    #[must_use]
    pub fn finished(&self) -> bool {
        self.guest.finished()
    }

    /// The failure that ended the application, if one did.
    pub fn take_error(&mut self) -> Option<Error> {
        self.guest.take_error()
    }

    /// Takes the view out of the host's window and closes the application, as
    /// [`ExternalLoop::close`] does.
    ///
    /// # Errors
    ///
    /// As there.
    pub fn close(&mut self) -> Result<(), ServiceError> {
        self.attached.0.detach();
        self.guest.close()
    }
}
