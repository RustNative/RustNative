//! The application in another program: a host places it among its own views,
//! it works under the host's loop, and its end leaves the host as it was.

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationWillTerminateNotification, NSAutoresizingMaskOptions,
    NSBackingStoreType, NSButton, NSMenu, NSTextField, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSNotificationCenter, NSPoint, NSRect, NSSize, ns_string};
use rustnative_apple::runtime::current;
use rustnative_core::{
    Application, Component, ComponentContext, Event, InputInterest, KeyCode, KeyModifiers,
    Lifecycle, MenuBar, MenuItem, Node, NodeId, PanicPolicy, Platform as _, ServiceError, Services,
    Size, StateChange, StateStore, Window, WindowId,
};

use super::testing::{on_main, pump_for};
use super::window::RnWindow;
use super::{AppKit, focus, person};
use crate::{EmbeddedRoot, MacosPlatform};

/// What a component heard, in few words.
type Heard = Rc<RefCell<Vec<String>>>;

/// A field, a button that counts, and another field.
#[derive(Default)]
struct Form {
    count: u32,
    heard: Heard,
}

impl Component for Form {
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
        Node::column(
            "root",
            [
                Node::text_input("first", ""),
                Node::button("more", "More").with_input(InputInterest::new().pointer()),
                Node::label("count", format!("count: {}", self.count)),
                Node::text_input("last", ""),
            ],
        )
    }
    fn update(&mut self, event: Event) {
        let named = |target: NodeId| target.local_key().unwrap_or_default();
        let said = match event {
            Event::Click { target } => {
                self.count += 1;
                format!("click {}", named(target))
            }
            Event::FocusGained { target } => format!("in {}", named(target)),
            Event::FocusLost { target } => format!("out {}", named(target)),
            Event::KeyDown { key: KeyCode::Character(key), .. } => format!("key {key}"),
            Event::TextChanged { value, .. } => format!("text {value}"),
            Event::PointerDown { .. } => "Down".to_owned(),
            Event::PointerUp { .. } => "Up".to_owned(),
            Event::Lifecycle(Lifecycle::Terminating) => "end".to_owned(),
            _ => return,
        };
        self.heard.borrow_mut().push(said);
    }
}

fn form(title: &str) -> (Application, Heard) {
    let form = Form::default();
    let heard = Rc::clone(&form.heard);
    (Application::new(form, Window::new(title, Size::new(300, 200))), heard)
}

define_class!(
    // SAFETY: `NSWindow` asks nothing of a subclass that this one does not
    // do, and it has no `Drop`.
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[name = "HostWindow"]
    /// A host's window that is the one with the keyboard by its own word: no
    /// test takes that from the person at the computer.
    struct HostWindow;

    impl HostWindow {
        #[unsafe(method(isKeyWindow))]
        fn is_key(&self) -> bool {
            true
        }
    }
);

/// A host's window with a field of its own above and below where the
/// application goes, on no screen.
struct Host {
    window: Retained<NSWindow>,
    fields: [Retained<NSTextField>; 2],
}

impl Host {
    fn new(main: MainThreadMarker) -> Self {
        let rect =
            |y: f64, height: f64| NSRect::new(NSPoint::new(0.0, y), NSSize::new(320.0, height));
        // SAFETY: the class's own initializer, and the window is this
        // function's to keep.
        let window = unsafe {
            let window: Retained<HostWindow> = msg_send![
                HostWindow::alloc(main),
                initWithContentRect: rect(0.0, 300.0),
                styleMask: NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable,
                backing: NSBackingStoreType::Buffered,
                defer: false,
            ];
            let window = Retained::into_super(window);
            window.setReleasedWhenClosed(false);
            window
        };
        window.setAutorecalculatesKeyViewLoop(true);
        window.setFrameOrigin(NSPoint::new(-30_000.0, -30_000.0));
        let content = window.contentView().expect("its content");
        let fields = [270.0, 0.0].map(|y| {
            let field = NSTextField::new(main);
            field.setFrame(rect(y, 24.0));
            content.addSubview(&field);
            field
        });
        window.orderFrontRegardless();
        Self { window, fields }
    }

    /// Places the application between the two fields.
    fn place(&self, root: &EmbeddedRoot<'_>) {
        let view = root.view();
        view.setFrame(NSRect::new(NSPoint::new(10.0, 30.0), NSSize::new(300.0, 230.0)));
        view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        self.window.contentView().expect("its content").addSubview(view);
        self.window.recalculateKeyViewLoop();
        pump();
    }

    /// The view with the keyboard.
    fn focused(&self) -> Option<Retained<NSView>> {
        focus::Focus::of(&self.window).map(|focus| focus.view)
    }

    fn press(&self, key: KeyCode, shift: bool) {
        let modifiers = KeyModifiers { shift, ..KeyModifiers::default() };
        assert!(person::press(&self.window, key, modifiers, 0));
        pump();
    }

    fn close(self) {
        self.window.close();
    }
}

fn pump() {
    pump_for(Duration::from_millis(20));
}

/// What realizes `key` in the application that runs.
fn view(key: &str) -> Retained<NSView> {
    let node = NodeId::from_key(key);
    super::view_of(WindowId::PRIMARY, node).unwrap_or_else(|| panic!("nothing realizes {key:?}"))
}

fn words(key: &str) -> String {
    view(key).downcast::<NSTextField>().expect("a label").stringValue().to_string()
}

fn took(heard: &Heard) -> Vec<String> {
    heard.take()
}

#[test]
fn a_host_places_the_application_as_a_view_and_gets_its_tree_back() {
    on_main(|main| {
        let host = Host::new(main);
        let (mut application, heard) = form("Embedded");
        MacosPlatform::new()
            .embed(&mut application, |root| {
                assert_eq!(root.view().frame().size, NSSize::new(300.0, 200.0), "its own");
                host.place(root);
                let width = || view("root").frame().size.width;
                assert!((width() - 300.0).abs() < 1.0, "{}", width());
                host.window.setContentSize(NSSize::new(420.0, 300.0));
                pump();
                assert!((width() - 400.0).abs() < 1.0, "the host's size: {}", width());

                person::click(&view("more"), [0.5, 0.5]);
                pump();
                assert_eq!(words("count"), "count: 1", "under the host's loop");
                let said = took(&heard);
                assert!(said.contains(&"click more".to_owned()), "{said:?}");
                // The button followed the mouse in a loop of its own.
                let ends = said.iter().filter(|it| *it == "Down" || *it == "Up").cloned();
                assert_eq!(ends.collect::<Vec<_>>(), ["Down", "Up"], "{said:?}");
                // What is the host's is no business of the application's.
                person::click(&host.fields[0], [0.5, 0.5]);
                pump();
                assert_eq!(took(&heard), [""; 0]);
                assert!(!root.finished());
            })
            .expect("embedded");
        assert_eq!(took(&heard), ["end"]);
        let left = host.window.contentView().expect("its content").subviews();
        assert_eq!(left.len(), 2, "only the host's own fields are left");
        host.close();
    });
}

#[test]
fn the_keyboard_goes_from_the_host_through_the_application_and_back() {
    on_main(|main| {
        let host = Host::new(main);
        let (mut application, heard) = form("Embedded");
        MacosPlatform::new()
            .embed(&mut application, |root| {
                host.place(root);
                let [above, below] = &host.fields;
                let is = |expected: &NSView, what: &str| {
                    let now = host.focused();
                    assert_eq!(now.as_deref(), Some(expected), "{what}");
                };
                host.window.makeFirstResponder(Some(above));
                host.press(KeyCode::Character('x'), false);
                assert!(took(&heard).is_empty(), "the host's own");

                host.press(KeyCode::Tab, false);
                is(&view("first"), "into the application");
                assert_eq!(took(&heard), ["in first"]);
                host.press(KeyCode::Character('q'), false);
                assert_eq!(took(&heard), ["key q", "text q"]);
                let mut rounds = 0;
                while host.focused().as_deref() != Some(&*view("last")) {
                    host.press(KeyCode::Tab, false);
                    rounds += 1;
                    assert!(rounds < 4, "the last one is never reached");
                }
                drop(took(&heard));
                host.press(KeyCode::Tab, false);
                is(below, "and out of it");
                assert_eq!(took(&heard), ["out last"]);

                host.press(KeyCode::Tab, true);
                is(&view("last"), "back in from behind");
                host.window.makeFirstResponder(Some(&view("first")));
                host.press(KeyCode::Tab, true);
                is(above, "and out in front");

                // The host's own order may have the application as one view.
                host.window.setAutorecalculatesKeyViewLoop(false);
                // SAFETY: each is in the window, and lasts as long as it here.
                unsafe {
                    above.setNextKeyView(Some(root.view()));
                    root.view().setNextKeyView(Some(below));
                    below.setNextKeyView(Some(above));
                }
                host.press(KeyCode::Tab, false);
                is(&view("first"), "into it as a whole");
                host.window.makeFirstResponder(Some(&view("last")));
                host.press(KeyCode::Tab, false);
                is(below, "and on");
            })
            .expect("embedded");
        host.close();
    });
}

#[test]
fn a_dialog_over_an_embedded_tree_is_answered_first() {
    on_main(|main| {
        let host = Host::new(main);
        let (mut application, heard) = form("Embedded");
        let dialog = application.open_window(
            Form::default(),
            Window::new("Dialog", Size::new(150, 90)),
            Some(WindowId::PRIMARY),
        );
        MacosPlatform::new()
            .embed(&mut application, |root| {
                host.place(root);
                let over = super::window_of(dialog).expect("it is open");
                let click = || {
                    let more = view("more");
                    let at = person::point_in(&more, [0.5, 0.5]);
                    let content = host.window.contentView().expect("its content");
                    let hit = content.hitTest(at).expect("something is there");
                    if hit.isDescendantOf(&more) {
                        person::click(&more, [0.5, 0.5]);
                    } else {
                        // (Nothing follows the mouse there.)
                        person::drag(&host.window, &[at]);
                    }
                    pump();
                };
                click();
                view("more")
                    .downcast::<NSButton>()
                    .map(|more| {
                        // SAFETY: nobody reads the sender.
                        unsafe { more.performClick(None) };
                    })
                    .expect("a button");
                pump();
                assert!(took(&heard).is_empty(), "it does not answer");
                // The host's own views do.
                assert!(host.window.makeFirstResponder(Some(&host.fields[0])));
                over.performClose(None);
                pump();
                assert!(super::window_of(dialog).is_none());
                click();
                assert!(took(&heard).contains(&"click more".to_owned()));
            })
            .expect("embedded");
        host.close();
    });
}

#[test]
fn the_menu_bar_is_the_hosts_but_for_a_window_with_menus_of_its_own() {
    on_main(|main| {
        let native = NSApplication::sharedApplication(main);
        let before = native.mainMenu();
        let hosts = NSMenu::initWithTitle(NSMenu::alloc(main), ns_string!("the host's"));
        native.setMainMenu(Some(&hosts));
        let shown = || native.mainMenu().expect("a menu bar");
        let (mut application, _) = form("Plain");
        let window = Window::new("Menus", Size::new(150, 90))
            .with_menu(MenuBar::new([MenuItem::submenu("file", "File", [])]));
        let menus = application.open_window(Form::default(), window, None);
        MacosPlatform::new()
            .with_external(&mut application, |_| {
                // (Every window of a test has the keyboard, by its own word.)
                let primary = super::window_of(WindowId::PRIMARY).expect("it is open");
                primary.downcast::<RnWindow>().expect("the framework's").lose_key();
                super::post(super::Work::Own(super::Own::InFront));
                assert_ne!(shown(), hosts, "its own, while it is in front");
                assert!(shown().itemArray().iter().any(|item| item.title().to_string() == "File"));
                super::window_of(menus).expect("it is open").performClose(None);
                pump();
                assert_eq!(shown(), hosts);
            })
            .expect("external");
        assert_eq!(shown(), hosts);

        let window = Window::new("Menus", Size::new(150, 90))
            .with_menu(MenuBar::new([MenuItem::submenu("file", "File", [])]));
        let mut application = Application::new(Form::default(), window);
        MacosPlatform::new()
            .with_external(&mut application, |_| assert_ne!(shown(), hosts))
            .expect("external");
        assert_eq!(shown(), hosts, "the guest's went with it");
        native.setMainMenu(before.as_deref());
    });
}

/// A store that takes nothing, as a full disk does, and whose window placement
/// cannot even be asked for if it is `broken`.
struct Full {
    broken: bool,
}

impl StateStore for Full {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        assert!(!(self.broken && key.contains("window-placement")), "panicked on purpose");
        Ok(None)
    }
    fn save(&self, _key: &str, _value: &[u8]) -> Result<(), ServiceError> {
        Err(ServiceError::new("the disk is full"))
    }
    fn remove(&self, _key: &str) -> Result<(), ServiceError> {
        Ok(())
    }
    fn update(
        &self,
        _key: &str,
        _change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        Err(ServiceError::new("the disk is full"))
    }
}

/// Has a persisted value, which it changes as it renders for the first time,
/// and panics as it hears of the end if it is told to.
struct Keeper {
    panics: bool,
}

impl Component for Keeper {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self { panics: false }
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        Node::label("kept", "")
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let value = context.persisted("value", 0_u32);
        if value.get() == 0 {
            value.set(&1);
        }
        self.view()
    }
    fn update(&mut self, event: Event) {
        let ends = matches!(event, Event::Lifecycle(Lifecycle::Terminating));
        assert!(!(ends && self.panics), "the end on purpose");
    }
}

fn keeper(broken: bool, panics: bool) -> Application {
    Application::with_services(
        Keeper { panics },
        Window::new("Keeper", Size::new(200, 100)),
        Services::default().with_state_store(Arc::new(Full { broken })),
    )
}

#[test]
fn a_host_learns_how_its_guest_ended() {
    on_main(|_| {
        let mut application = keeper(false, false);
        MacosPlatform::new()
            .embed(&mut application, |root| {
                let refused = root.close().expect_err("the store refuses");
                assert!(refused.to_string().contains("the disk is full"), "{refused}");
                assert!(root.finished());
                assert!(root.close().is_ok(), "closed once");
            })
            .expect("embedded");

        // One that panics as it hears of the end.
        let mut application = keeper(false, true);
        application.set_panic_policy(PanicPolicy::ReportAndContinue);
        let ended = catch_unwind(AssertUnwindSafe(|| {
            MacosPlatform::new().with_external(&mut application, |_| ())
        }));
        assert!(!matches!(ended, Ok(Ok(()))), "it is told: {ended:?}");
        assert!(current::<AppKit>().is_none(), "nothing runs on the thread");
    });
}

// Whoever starts an application, a panic while it starts leaves the thread
// free for the next.
#[test]
fn a_panic_while_starting_lets_the_next_application_run() {
    on_main(|_| {
        for embeds in [false, true] {
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                if embeds {
                    let mut application =
                        Application::new(Stillborn, Window::new("S", Size::new(90, 90)));
                    drop(MacosPlatform::new().embed(&mut application, |_| ()));
                } else {
                    drop(MacosPlatform::new().with_external(&mut keeper(true, false), |_| ()));
                }
            }));
            assert!(outcome.is_err(), "the panic reaches the host");
            assert!(current::<AppKit>().is_none(), "nothing runs on the thread");
            let (mut next, _) = form("Next");
            MacosPlatform::new()
                .with_external(&mut next, |guest| assert!(!guest.finished()))
                .expect("the next application starts");
        }
    });
}

/// Panics as it is first asked for its view.
struct Stillborn;

impl Component for Stillborn {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn view(&self) -> Node {
        panic!("stillborn on purpose")
    }
    fn update(&mut self, _event: Event) {}
}

// What a host may do in safe code with what it is lent leaves nothing that
// reaches an application that is gone. A view is the host's to keep, so its
// callbacks must find nothing to call.
#[test]
#[allow(
    forgetting_references,
    reason = "the point: a reference is all the host is lent, so forgetting it holds nothing"
)]
fn what_a_host_forgets_or_keeps_reaches_no_application_that_is_gone() {
    on_main(|main| {
        let platform = MacosPlatform::new();
        let (mut application, _) = form("Forgotten");
        platform
            .with_external(&mut application, |guest| std::mem::forget(guest))
            .expect("external");
        assert!(current::<AppKit>().is_none(), "the thread names no application");
        drop(application);

        let host = Host::new(main);
        let (mut application, heard) = form("Kept");
        let (kept, button) = platform
            .embed(&mut application, |root| {
                host.place(root);
                let kept = objc2::Message::retain(root.view());
                std::mem::forget(root);
                (kept, view("more").downcast::<NSButton>().expect("a button"))
            })
            .expect("embedded");
        assert!(current::<AppKit>().is_none(), "the thread names no application");
        assert!(kept.window().is_none(), "the host has its window back");
        drop(application);
        drop(took(&heard));

        // Nor does it reach the application that runs next.
        let (mut next, heard) = form("Next");
        platform
            .with_external(&mut next, |guest| {
                // SAFETY: nobody reads the sender.
                unsafe { button.performClick(None) };
                host.window.contentView().expect("its content").addSubview(&kept);
                kept.setFrameSize(NSSize::new(77.0, 66.0));
                person::drag(&host.window, &[person::point_in(&kept, [0.5, 0.5])]);
                pump();
                assert!(!guest.finished());
                assert_eq!(words("count"), "count: 0");
                let size = super::window_of(WindowId::PRIMARY).expect("its window").frame().size;
                assert!(size.width > 200.0 && view("root").frame().size.width > 200.0);
                assert_eq!(took(&heard), [""; 0]);
            })
            .expect("external");
        host.close();
    });
}

// One application runs on a thread at a time. A second would silence the
// first, whose callbacks find the running one by thread.
#[test]
fn a_second_application_on_the_thread_is_refused() {
    on_main(|_| {
        let ((mut outer, _), (mut inner, _)) = (form("Outer"), form("Inner"));
        MacosPlatform::new()
            .with_external(&mut outer, |guest| {
                let refused = MacosPlatform::new().embed(&mut inner, |_| ());
                let refused = refused.expect_err("one at a time").to_string();
                assert!(refused.contains("already running"), "{refused}");
                let refused = rustnative_conformance::refusal::a_refused_start_leaves_it_unstarted(
                    |application| MacosPlatform::new().run(application),
                );
                assert!(refused.to_string().contains("already running"), "{refused}");
                assert!(!guest.finished(), "the first runs on");
            })
            .expect("external");
    });
}

#[test]
fn a_guest_hears_that_its_hosts_process_ends() {
    on_main(|main| {
        let native = NSApplication::sharedApplication(main);
        let sender: &AnyObject = native.as_ref();
        let (mut application, heard) = form("Guest");
        MacosPlatform::new()
            .with_external(&mut application, |_| {
                // SAFETY: the framework's constant, sent by who sends it.
                unsafe {
                    NSNotificationCenter::defaultCenter().postNotificationName_object(
                        NSApplicationWillTerminateNotification,
                        Some(sender),
                    );
                }
                assert_eq!(took(&heard), ["end"]);
            })
            .expect("external");
    });
}

/// Each case fails to compile with the error that its `.stderr` records, and
/// with no other. (Among the crate's own tests: one in `tests` would start at
/// a function that only these have, see `build.rs`.)
#[test]
fn what_a_host_is_lent_cannot_leave_its_closure() {
    trybuild::TestCases::new().compile_fail("tests/ui/*.rs");
}
