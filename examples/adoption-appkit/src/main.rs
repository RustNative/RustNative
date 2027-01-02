//! The adoption ladder on macOS (`PLAN.md` Milestone 40): an existing `AppKit`
//! application (its own window, views, and run loop) adopts Rust Native
//! without being rewritten:
//!
//! 1. it **embeds** a Rust Native subtree as a view among its own
//!    (`MacosPlatform::embed`), running under the host's loop;
//! 2. that subtree **adopts** one of the host's own views, its calendar, as a
//!    leaf of the declarative tree (`register_foreign`). The host keeps it,
//!    and has it back when the subtree lets go.
//!
//! Run with `--self-test` to drive it and exit (what `tests/host.rs` does).
//! Its window is then on no screen, and the program never comes to the front.

#[cfg(target_os = "macos")]
mod screens;

#[cfg(target_os = "macos")]
mod appkit_host {
    use std::ptr::NonNull;
    use std::time::{Duration, Instant};

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::{DowncastTarget, MainThreadMarker, MainThreadOnly as _, Message};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSAutoresizingMaskOptions,
        NSBackingStoreType, NSButton, NSDatePicker, NSDatePickerStyle, NSTextField, NSView,
        NSWindow, NSWindowStyleMask, NSWindowWillCloseNotification,
    };
    use objc2_foundation::{
        NSDate, NSNotification, NSNotificationCenter, NSPoint, NSRect, NSRunLoop, NSSize, ns_string,
    };
    use rustnative_core::{Application, Component as _, Size, Window};
    use rustnative_macos::{MacosPlatform, register_foreign};

    use crate::screens::Planner;

    const WIDTH: f64 = 420.0;
    const HEIGHT: f64 = 480.0;
    /// What the host's heading takes at the top.
    const HEADING: f64 = 36.0;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
    }

    /// The host as it was before Rust Native: a window with a heading.
    fn window(main: MainThreadMarker) -> Retained<NSWindow> {
        let style =
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Resizable;
        // SAFETY: the class's own initializer, and the window is the host's to
        // keep.
        let window = unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(main),
                rect(0.0, 0.0, WIDTH, HEIGHT),
                style,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window
        };
        window.setTitle(ns_string!("Planner (an AppKit host)"));
        // Tab goes from the host's views into the subtree and on.
        window.setAutorecalculatesKeyViewLoop(true);
        let heading = NSTextField::labelWithString(ns_string!("The host's own heading"), main);
        heading.setFrame(rect(12.0, HEIGHT - 28.0, WIDTH - 24.0, 20.0));
        heading.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMinYMargin,
        );
        place(&window, &heading);
        window
    }

    /// Adds `view` to what the host's window shows.
    fn place(window: &NSWindow, view: &NSView) {
        if let Some(content) = window.contentView() {
            content.addSubview(view);
        }
    }

    /// The host's own loop, until its window closes.
    fn run(native: &NSApplication, window: &NSWindow) {
        let stops = native.retain();
        let closed = RcBlock::new(move |_: NonNull<NSNotification>| stops.stop(None));
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: the name is the framework's constant, and the block is
        // called on this thread, where windows close.
        let observer = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(NSWindowWillCloseNotification),
                Some(window),
                None,
                &closed,
            )
        };
        native.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        window.center();
        window.makeKeyAndOrderFront(None);
        native.activate();
        native.run();
        // SAFETY: it is the observer that was added.
        unsafe { center.removeObserver(observer.as_ref()) };
    }

    /// The first view in `view` that is a `T` and satisfies `matches`.
    fn find<T>(view: &NSView, matches: &dyn Fn(&T) -> bool) -> Option<Retained<T>>
    where
        T: DowncastTarget,
    {
        view.subviews().iter().find_map(|child| {
            let found = child.downcast_ref::<T>().filter(|found| matches(found));
            found.map(Message::retain).or_else(|| find(&child, matches))
        })
    }

    fn turn_until(what: &str, done: impl Fn() -> bool) -> Result<(), String> {
        let until = Instant::now() + Duration::from_secs(20);
        while !done() {
            if Instant::now() > until {
                return Err(format!("timed out waiting for {what}"));
            }
            NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.01));
        }
        Ok(())
    }

    /// What `--self-test` does in the place of a person.
    fn drive(window: &NSWindow, root: &NSView, calendar: &NSView) -> Result<(), String> {
        window.setFrameOrigin(NSPoint::new(-30_000.0, -30_000.0));
        window.orderFrontRegardless();
        turn_until("the subtree to be laid out", || calendar.frame().size.width > 300.0)?;
        if !calendar.isDescendantOf(root) {
            return Err("the host's calendar is adopted into the subtree".to_owned());
        }
        let button = find::<NSButton>(root, &|it| it.title().to_string() == "Plan this day")
            .ok_or("the subtree's button is realized")?;
        // SAFETY: nobody reads the sender.
        unsafe { button.performClick(None) };
        turn_until("the subtree to answer the click", || {
            let answers = |it: &NSTextField| it.stringValue().to_string() == "Days planned: 1";
            find::<NSTextField>(root, &answers).is_some()
        })
    }

    pub fn main() -> Result<(), String> {
        let main = MainThreadMarker::new().ok_or("not the main thread")?;
        let self_test = std::env::args().any(|argument| argument == "--self-test");
        let native = NSApplication::sharedApplication(main);
        if self_test {
            native.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
        }
        let window = window(main);
        let calendar = NSDatePicker::new(main);
        calendar.setDatePickerStyle(NSDatePickerStyle::ClockAndCalendar);
        calendar.setDateValue(&NSDate::now());

        let mut application =
            Application::new(Planner::new(()), Window::new("Planner", Size::new(420, 440)));
        // Rung 2: the subtree may adopt the host's calendar, which the host
        // keeps.
        let lent = calendar.clone();
        let ui = application.ui_thread();
        register_foreign(ui, "host-calendar", Size::new(300, 220), move |_| {
            Some(Retained::into_super(Retained::into_super(lent.clone())))
        });
        // Rung 1: the subtree, among the host's views.
        let outcome = MacosPlatform::new().embed(&mut application, |root| {
            let view = root.view();
            view.setFrame(rect(0.0, 0.0, WIDTH, HEIGHT - HEADING));
            view.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewWidthSizable
                    | NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            place(&window, view);
            if self_test {
                return drive(&window, view, &calendar);
            }
            run(&native, &window);
            Ok(())
        });
        outcome.map_err(|error| error.to_string())??;
        // SAFETY: read on the main thread, where the host changes it.
        if unsafe { calendar.superview() }.is_some() {
            return Err("letting go of the subtree hands the calendar back".to_owned());
        }
        window.close();
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn main() {
    match appkit_host::main() {
        Ok(()) => println!("ok"),
        Err(problem) => {
            eprintln!("{problem}");
            std::process::exit(1);
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("adoption-appkit is an AppKit host; on Linux, run adoption-gtk");
}
