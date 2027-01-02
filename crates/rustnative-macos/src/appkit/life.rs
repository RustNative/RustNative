//! The application's life as the system tells of it, and its windows over one
//! another.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{ClassType as _, msg_send};
use objc2_app_kit::{
    NSAccessibility as _, NSAppearance, NSAppearanceCustomization as _, NSAppearanceNameAqua,
    NSAppearanceNameDarkAqua, NSApplication, NSApplicationDelegate, NSApplicationTerminateReply,
    NSButton, NSEventType, NSSystemColorsDidChangeNotification, NSTextField, NSTextView,
    NSWindowButton, NSWindowDelegate as _, NSWorkspace,
    NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification, NSWorkspaceDidWakeNotification,
    NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{
    NSArray, NSCurrentLocaleDidChangeNotification, NSNotification, NSNotificationCenter, NSPoint,
    NSRect, NSSize, NSString, NSURL, ns_string,
};
use rustnative_apple::runtime::current;
use rustnative_core::{
    Application, ColorScheme, Component, ComponentContext, Event, KeyCode, KeyModifiers, Lifecycle,
    MemoryStateStore, Node, Persisted, Services, Size, StateStore as _, Window, WindowId,
    WindowRequests, keys,
};

use super::delegate::{Delegate, WHY, asked_to_quit, memory_is_short, says_why};
use super::testing::{Harness, on_main};

/// What a draft heard, and whether it keeps its window open.
#[derive(Default)]
struct Told {
    lifecycle: RefCell<Vec<Lifecycle>>,
    links: RefCell<Vec<String>>,
    moves: Cell<usize>,
    clicks: Cell<usize>,
    stays: Cell<bool>,
}

impl PartialEq for Told {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

/// Counts in its state each time that it hears it may not come back.
struct Draft {
    told: Rc<Told>,
    value: Option<Persisted<u32>>,
    windows: Option<WindowRequests>,
}

impl Draft {
    fn of(told: &Rc<Told>) -> Self {
        Self::new(Rc::clone(told))
    }
}

impl Component for Draft {
    type Props = Rc<Told>;
    type Message = ();
    fn new(told: Rc<Told>) -> Self {
        Self { told, value: None, windows: None }
    }
    fn props(&self) -> &Rc<Told> {
        &self.told
    }
    fn set_props(&mut self, told: Rc<Told>) {
        self.told = told;
    }
    fn view(&self) -> Node {
        Node::label("draft", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let value = context.persisted("value", 0_u32);
        self.windows = Some(context.windows());
        let node = Node::column(
            "root",
            [Node::label("draft", value.get().to_string()), Node::button("press", "Press")],
        );
        self.value = Some(value);
        node
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::DeepLink { url } => self.told.links.borrow_mut().push(url),
            Event::WindowMoved { .. } => self.told.moves.set(self.told.moves.get() + 1),
            Event::Click { .. } => self.told.clicks.set(self.told.clicks.get() + 1),
            Event::WindowCloseRequested { window } if self.told.stays.get() => {
                self.windows.as_ref().expect("rendered before").keep_open(window);
            }
            Event::Lifecycle(lifecycle) => {
                self.told.lifecycle.borrow_mut().push(lifecycle);
                if let Some(value) = &self.value {
                    value.update(|value| *value += 1);
                }
            }
            _ => {}
        }
    }
}

fn draft(told: &Rc<Told>, store: &MemoryStateStore) -> Application {
    Application::with_services(
        Draft::of(told),
        Window::new("Draft", Size::new(200, 120)),
        Services::default().with_state_store(Arc::new(store.clone())),
    )
}

fn saved(store: &MemoryStateStore) -> Option<String> {
    let bytes = store.load("main#value").expect("a memory store reads")?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[test]
fn sleep_flushes_and_reports_suspending() {
    on_main(|main| {
        let (first, second) = (Rc::new(Told::default()), Rc::new(Told::default()));
        let store = MemoryStateStore::new();
        let mut application = draft(&first, &store);
        let window = Window::new("Second", Size::new(200, 120));
        application.open_window(Draft::of(&second), window, None);
        // SAFETY: the application is declared before the harness.
        let _harness = unsafe { Harness::attach(&mut application, main) };
        let workspace = NSWorkspace::sharedWorkspace();
        let sender: &AnyObject = workspace.as_ref();
        // SAFETY: the framework's constants, sent by who sends them.
        let (sleeps, wakes) =
            unsafe { (NSWorkspaceWillSleepNotification, NSWorkspaceDidWakeNotification) };
        // SAFETY: as above.
        unsafe { workspace.notificationCenter().postNotificationName_object(sleeps, Some(sender)) };
        // The system sleeps once everyone has answered: all of it is done.
        assert_eq!(*first.lifecycle.borrow(), [Lifecycle::Suspending]);
        assert_eq!(*second.lifecycle.borrow(), [Lifecycle::Suspending], "every window hears it");
        assert_eq!(saved(&store).as_deref(), Some("1"), "what it answered with is saved too");
        // SAFETY: as above.
        unsafe { workspace.notificationCenter().postNotificationName_object(wakes, Some(sender)) };
        assert_eq!(*first.lifecycle.borrow(), [Lifecycle::Suspending, Lifecycle::Resuming]);
    });
}

#[test]
fn memory_pressure_reports_low_memory() {
    on_main(|main| {
        let (told, store) = (Rc::new(Told::default()), MemoryStateStore::new());
        let mut application = draft(&told, &store);
        // SAFETY: as above.
        let _harness = unsafe { Harness::attach(&mut application, main) };
        memory_is_short();
        assert_eq!(*told.lifecycle.borrow(), [Lifecycle::LowMemory]);
        assert_eq!(saved(&store).as_deref(), Some("1"));
    });
}

#[test]
fn quitting_asks_the_application_as_closing_its_window_does() {
    on_main(|main| {
        let (told, store) = (Rc::new(Told::default()), MemoryStateStore::new());
        told.stays.set(true);
        let mut application = draft(&told, &store);
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application, main) };
        for session_ends in [false, true] {
            assert_eq!(asked_to_quit(session_ends), NSApplicationTerminateReply::TerminateCancel);
            assert!(!harness.finished(), "it keeps its window, and the person in the session");
        }
        told.stays.set(false);
        assert_eq!(asked_to_quit(false), NSApplicationTerminateReply::TerminateCancel);
        assert!(harness.finished(), "the run ends by returning");
        // The system waits for the end of the process, which it ends itself.
        assert_eq!(asked_to_quit(true), NSApplicationTerminateReply::TerminateNow);
        current::<super::AppKit>().expect("the run").terminating();
        assert_eq!(*told.lifecycle.borrow(), [Lifecycle::Terminating]);
        assert_eq!(saved(&store).as_deref(), Some("1"));
    });
}

#[test]
fn a_link_that_the_system_opens_reaches_the_application() {
    on_main(|main| {
        let (told, store) = (Rc::new(Told::default()), MemoryStateStore::new());
        let mut application = draft(&told, &store);
        // SAFETY: as above.
        let _harness = unsafe { Harness::attach(&mut application, main) };
        let native = NSApplication::sharedApplication(main);
        let delegate = Delegate::of(&native);
        let links = [ns_string!("draft://one?a=b"), ns_string!("file:///tmp/a%20b.txt")];
        let urls = links.map(|link| NSURL::URLWithString(link).expect("a link"));
        delegate.application_openURLs(&native, &NSArray::from_retained_slice(&urls));
        native.setDelegate(None);
        assert_eq!(*told.links.borrow(), ["draft://one?a=b", "file:///tmp/a%20b.txt"]);
    });
}

#[test]
fn the_window_opens_as_it_last_closed() {
    on_main(|main| {
        let (told, store) = (Rc::new(Told::default()), MemoryStateStore::new());
        let size = NSSize::new(333.0, 222.0);
        for expected in [NSSize::new(200.0, 120.0), size] {
            let mut application = draft(&told, &store);
            // SAFETY: as above.
            let harness = unsafe { Harness::attach(&mut application, main) };
            let window = harness.window(WindowId::PRIMARY).expect("a window");
            let content =
                |window: &super::RnWindow| window.contentView().expect("its content").frame().size;
            assert_eq!(content(&window), expected);
            window.setContentSize(size);
            harness.pump();
            drop(harness);
        }
        let kept = store.load("rust-native/window-placement/primary").expect("a store that reads");
        assert!(kept.is_some());
    });
}

#[test]
fn a_window_says_where_it_went() {
    on_main(|main| {
        let (told, store) = (Rc::new(Told::default()), MemoryStateStore::new());
        let mut application = draft(&told, &store);
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application, main) };
        assert_eq!(told.moves.get(), 1, "where it opened");
        let window = harness.window(WindowId::PRIMARY).expect("a window");
        let before = window.position().expect("a place");
        let origin = window.frame().origin;
        window.setFrameOrigin(NSPoint::new(origin.x + 30.0, origin.y - 20.0));
        harness.pump();
        let after = window.position().expect("a place");
        assert_eq!((after.x - before.x, after.y - before.y), (30, 20), "down is more");
        assert_eq!(told.moves.get(), 2);
        drop(harness);
        let state = application.window_state(WindowId::PRIMARY).expect("its state");
        assert_eq!(state.position(), after);
    });
}

#[test]
fn a_window_under_a_modal_one_answers_nobody_until_that_closes() {
    on_main(|main| {
        let (told, over) = (Rc::new(Told::default()), Rc::new(Told::default()));
        let mut application = draft(&told, &MemoryStateStore::new());
        let dialog = application.open_window(
            Draft::of(&over),
            Window::new("Dialog", Size::new(150, 90)),
            Some(WindowId::PRIMARY),
        );
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application, main) };
        let window = harness.window(WindowId::PRIMARY).expect("a window");
        let above = harness.window(dialog).expect("a window");
        let close = window.standardWindowButton(NSWindowButton::CloseButton).expect("a button");
        let press = || {
            let button = harness.native::<NSButton>("press");
            let at = super::person::point_in(&button, [0.5, 0.5]);
            for kind in [NSEventType::LeftMouseDown, NSEventType::LeftMouseUp] {
                let event = super::person::mouse(&window, kind, at);
                // (A control that hears the press follows the mouse in a loop
                // of its own, which waits for the release.)
                if window.is_under() {
                    window.sendEvent(&event);
                }
            }
            if !window.is_under() {
                super::person::click(&button, [0.5, 0.5]);
            }
            harness.pump();
        };
        assert!(window.is_under() && !window.canBecomeKeyWindow() && !close.isEnabled());
        assert!(above.isAccessibilityModal(), "a screen reader stays in it");
        assert_eq!(above.parentWindow().as_deref().map(std::ptr::from_ref), {
            let window: &objc2_app_kit::NSWindow = &window;
            Some(std::ptr::from_ref(window))
        });
        press();
        let tab = super::person::key_event(&window, KeyCode::Tab, KeyModifiers::default());
        window.sendEvent(&tab);
        // Assistive technology goes past the window's events.
        harness.native::<NSButton>("press").accessibilityPerformPress();
        harness.pump();
        assert_eq!(told.clicks.get(), 0, "it does not answer");
        // Nor does it end: the person answers the dialog first.
        for session_ends in [false, true] {
            assert_eq!(asked_to_quit(session_ends), NSApplicationTerminateReply::TerminateCancel);
            harness.pump();
            assert!(!harness.finished() && harness.window(dialog).is_some());
        }

        above.performClose(None);
        harness.pump();
        assert!(harness.window(dialog).is_none(), "its own button closes it");
        assert!(!window.is_under() && window.canBecomeKeyWindow() && close.isEnabled());
        assert!(window.isKeyWindow(), "the person is in it again");
        press();
        assert_eq!(told.clicks.get(), 1);
        harness.native::<NSButton>("press").accessibilityPerformPress();
        harness.pump();
        assert_eq!(told.clicks.get(), 2);
        asked_to_quit(false);
        assert!(harness.finished());
    });
}

#[test]
fn nothing_ends_past_a_dialog_over_another_window() {
    on_main(|main| {
        let told = Rc::new(Told::default());
        let mut application = draft(&told, &MemoryStateStore::new());
        let size = Size::new(150, 90);
        let second = Window::new("Second", size);
        let second = application.open_window(Draft::of(&Rc::default()), second, None);
        let dialog = Window::new("Dialog", size);
        let dialog = application.open_window(Draft::of(&Rc::default()), dialog, Some(second));
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application, main) };
        for session_ends in [false, true] {
            assert_eq!(asked_to_quit(session_ends), NSApplicationTerminateReply::TerminateCancel);
            assert!(!harness.finished());
        }
        harness.window(dialog).expect("it is open").performClose(None);
        harness.pump();
        assert_eq!(asked_to_quit(true), NSApplicationTerminateReply::TerminateNow);
    });
}

/// Two texts, and how often either was told to have changed.
#[derive(Default)]
struct Texts(Rc<RefCell<Vec<String>>>);

impl Component for Texts {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self::default()
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::column("root", [Node::text_input("line", "a"), Node::multiline_text("lines", "a")])
    }
    fn update(&mut self, event: Event) {
        if let Event::TextChanged { value, .. } = event {
            self.0.borrow_mut().push(value);
        }
    }
}

#[test]
fn assistive_technology_writes_nothing_under_a_dialog() {
    on_main(|main| {
        let told = Rc::new(RefCell::default());
        let mut application =
            Application::new(Texts(Rc::clone(&told)), Window::new("Texts", Size::new(200, 200)));
        let dialog = application.open_window(
            Draft::of(&Rc::default()),
            Window::new("Dialog", Size::new(150, 90)),
            Some(WindowId::PRIMARY),
        );
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application, main) };
        let (line, lines) =
            (harness.native::<NSTextField>("line"), harness.native::<NSTextView>("lines"));
        let write = |words: &str| {
            let words = NSString::from_str(words);
            // SAFETY: a string, as the value of a text.
            unsafe {
                lines.setAccessibilityValue(Some(&words));
                let cell = line.cell().expect("its cell");
                let () = msg_send![
                    &cell,
                    accessibilitySetValue: &*words,
                    forAttribute: ns_string!("AXValue")
                ];
            }
            harness.pump();
        };
        write("under");
        assert_eq!(
            (line.stringValue().to_string(), lines.string().to_string()),
            ("a".into(), "a".into())
        );
        assert!(told.borrow().is_empty());
        harness.window(dialog).expect("it is open").performClose(None);
        harness.pump();
        write("after");
        assert_eq!(*told.borrow(), ["after", "after"]);
    });
}

#[test]
fn the_end_of_the_session_is_told_from_quit() {
    use objc2_foundation::NSAppleEventDescriptor;
    let word = |word: &[u8; 4]| u32::from_be_bytes(*word);
    // SAFETY: an event of this class and with this name, for nobody, with the
    // number that the framework picks (-1) and in no transaction.
    let event: Retained<NSAppleEventDescriptor> = unsafe {
        msg_send![
            NSAppleEventDescriptor::class(),
            appleEventWithEventClass: word(b"aevt"),
            eventID: word(b"quit"),
            targetDescriptor: None::<&NSAppleEventDescriptor>,
            returnID: -1_i16,
            transactionID: 0_i32
        ]
    };
    assert!(!says_why(&event), "the person chose Quit");
    let logs_out = NSAppleEventDescriptor::descriptorWithEnumCode(word(b"logo"));
    // SAFETY: an event, which takes an attribute by its keyword.
    let () = unsafe { msg_send![&event, setAttributeDescriptor: &*logs_out, forKeyword: WHY] };
    assert!(says_why(&event));
}

// The system tells of each step; no window takes this screen.
#[test]
fn the_frame_before_the_whole_screen_is_kept_for_the_next_run() {
    on_main(|main| {
        let (told, store) = (Rc::new(Told::default()), MemoryStateStore::new());
        let mut application = draft(&told, &store);
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application, main) };
        let window = harness.window(WindowId::PRIMARY).expect("a window");
        let delegate = window.delegate().expect("its delegate");
        // SAFETY: the framework's constant.
        let name = unsafe { objc2_app_kit::NSWindowWillEnterFullScreenNotification };
        // SAFETY: of the window, as the system's is.
        let news = unsafe { NSNotification::notificationWithName_object(name, Some(&window)) };
        let usual = window.frame();
        let wide = NSRect::new(usual.origin, NSSize::new(900.0, 700.0));
        for fails in [false, true] {
            window.setFrame_display(usual, false);
            delegate.windowWillEnterFullScreen(&news);
            window.setFrame_display(wide, false);
            assert_eq!(window.usual_frame(), usual);
            if fails {
                delegate.windowDidFailToEnterFullScreen(&window);
            } else {
                delegate.windowDidExitFullScreen(&news);
            }
            assert_eq!(window.usual_frame(), wide, "it is its own again: {fails}");
        }
    });
}

#[test]
fn a_setting_of_the_systems_arrives_while_the_application_runs() {
    on_main(|main| {
        let (told, store) = (Rc::new(Told::default()), MemoryStateStore::new());
        let mut application = draft(&told, &store);
        let native = NSApplication::sharedApplication(main);
        // SAFETY: the framework's constants.
        let (light, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
        let wears = |name| NSAppearance::appearanceNamed(name);
        native.setAppearance(wears(light).as_deref());
        {
            // SAFETY: as above.
            let harness = unsafe { Harness::attach(&mut application, main) };
            let scheme = || {
                harness.pump();
                harness.with_registry(|registry| {
                    registry.with_application(|application| {
                        application.environment_for(WindowId::PRIMARY, &keys::COLOR_SCHEME)
                    })
                })
            };
            assert_eq!(scheme(), ColorScheme::Light);
            native.setAppearance(wears(dark).as_deref());
            assert_eq!(scheme(), ColorScheme::Dark, "the window's look changed");

            // Of the other settings the system sends its news, on which all of
            // them are read again. The window keeps one look and says nothing.
            let window = harness.window(WindowId::PRIMARY).expect("a window");
            window.setAppearance(wears(light).as_deref());
            let (workspace, usual) =
                (NSWorkspace::sharedWorkspace(), NSNotificationCenter::defaultCenter());
            // SAFETY: as above.
            let news = unsafe {
                [
                    (
                        workspace.notificationCenter(),
                        NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
                    ),
                    (usual.clone(), NSSystemColorsDidChangeNotification),
                    (usual, NSCurrentLocaleDidChangeNotification),
                ]
            };
            for (center, name) in news {
                for (look, expected) in [(light, ColorScheme::Light), (dark, ColorScheme::Dark)] {
                    let before = scheme();
                    native.setAppearance(wears(look).as_deref());
                    assert_eq!(scheme(), before, "the window says nothing");
                    // SAFETY: as above, from nobody in particular.
                    unsafe { center.postNotificationName_object(name, None) };
                    assert_eq!(scheme(), expected, "{name}");
                }
            }
        }
        native.setAppearance(None);
    });
}
