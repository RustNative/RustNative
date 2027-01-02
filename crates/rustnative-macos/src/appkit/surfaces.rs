//! What the application has beyond its windows
//! (`rustnative_core::surfaces`).
//!
//! | Asked for | macOS |
//! |---|---|
//! | the tray | an item in the menu bar, with the image `TrayIconTemplate` of the application's bundle, or else its icon; it opens its menu, and only without one is a click [`ACTIVATE`] |
//! | the jump list | the top of the Dock's menu for the application, while it runs; a task whose arguments are a link arrives as `Event::DeepLink`, another as an action with the arguments |
//! | progress | a bar on the icon in the Dock |
//! | notifications | the system's notification center ([`notifications`]), with their buttons |
//!
//! Widgets, tiles, and ongoing activities are not realized, and not among the
//! capabilities.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility as _, NSApplication, NSEventModifierFlags, NSImage, NSImageScaling,
    NSImageView, NSMenu, NSProgressIndicator, NSStatusBar, NSStatusItem,
    NSVariableStatusItemLength, NSView,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, ns_string};
use rustnative_apple::runtime::{Registry, best_effort};
use rustnative_apple::services::notifications::{self, Notice};
use rustnative_core::surfaces::{ACTIVATE, JumpTask, SurfaceCommand, TrayMenuItem};
use rustnative_core::{Event, SurfaceKind, WindowId};

use super::menu::titled_item;
use super::{AppKit, Presence, Work, answer, guarded, post};

/// The first argument that is a link, as a link's handler gives one to an
/// application it starts. One that is not Unicode is none.
pub(crate) fn launch_url(
    arguments: impl IntoIterator<Item = std::ffi::OsString>,
) -> Option<String> {
    let mut arguments = arguments.into_iter().skip(1).filter_map(|it| it.into_string().ok());
    arguments.find(|argument| is_link(argument))
}

/// Whether `text` is a link, by the rule of every desktop: a scheme, `://`,
/// and no more than Windows hands on.
fn is_link(text: &str) -> bool {
    const LONGEST: usize = 32_767;
    text.split_once("://").is_some_and(|(scheme, _)| {
        scheme.starts_with(|first: char| first.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    }) && !text.contains(char::is_control)
        && text.encode_utf16().count() <= LONGEST
}

fn act(surface: SurfaceKind, action: String) {
    let window = WindowId::PRIMARY;
    post(Work::Event(window, Event::SurfaceAction { window, surface, action }));
}

/// Has what the person chooses of the application's notifications told to the
/// one that runs. Before the system's own start, or the choice that started
/// the application is lost.
pub(crate) fn listen() {
    notifications::listen(|choice| {
        dispatch2::DispatchQueue::main().exec_async(move || {
            guarded("a notification", None, || (), || act(SurfaceKind::TrayExtra, choice));
        });
    });
}

/// What an item of a menu does.
#[derive(Debug, Clone, PartialEq)]
enum Choice {
    Tray(String),
    Jump(String),
}

impl Choice {
    fn made(&self) {
        match self {
            Self::Tray(id) => act(SurfaceKind::TrayExtra, id.clone()),
            Self::Jump(link) if is_link(link) => {
                post(Work::Event(WindowId::PRIMARY, Event::DeepLink { url: link.clone() }));
            }
            Self::Jump(arguments) => act(SurfaceKind::JumpList, arguments.clone()),
        }
    }
}

define_class!(
    // SAFETY: `NSObject` asks nothing of a subclass, and this one has no
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeSurfaceTarget"]
    #[ivars = Choice]
    #[derive(Debug)]
    /// Hears that one item is chosen.
    struct Target;

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSObjectProtocol for Target {}

    impl Target {
        #[unsafe(method(choose:))]
        fn choose(&self, _sender: Option<&AnyObject>) {
            guarded("a surface", None, || (), || self.ivars().made());
        }
    }
);

impl Target {
    fn of(choice: Choice, main: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(main).set_ivars(choice);
        // SAFETY: the superclass's own initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// A menu with an item for each of `items`.
fn menu(
    items: impl IntoIterator<Item = (String, Choice)>,
    main: MainThreadMarker,
) -> Retained<NSMenu> {
    let menu = NSMenu::new(main);
    for (label, choice) in items {
        let item = titled_item(
            &NSString::from_str(&label),
            Some(sel!(choose:)),
            "",
            NSEventModifierFlags::empty(),
            main,
        );
        let target = Target::of(choice, main);
        // SAFETY: the target answers the action, and the item, which keeps no
        // reference to its target, keeps the same object as what it stands
        // for.
        unsafe {
            item.setTarget(Some(&target));
            item.setRepresentedObject(Some(&target));
        }
        menu.addItem(&item);
    }
    menu
}

/// The item in the menu bar.
#[derive(Debug)]
struct Tray {
    /// None in a test, which would put it in the person's menu bar.
    item: Option<Retained<NSStatusItem>>,
    menu: Retained<NSMenu>,
    /// What a click is told to while there is no menu.
    clicked: Retained<Target>,
}

impl Tray {
    fn new(presence: Presence, main: MainThreadMarker) -> Self {
        let item = (presence == Presence::Seen).then(|| {
            NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength)
        });
        let clicked = Target::of(Choice::Tray(ACTIVATE.to_owned()), main);
        if let Some(button) = item.as_ref().and_then(|item| item.button(main)) {
            button.setImage(Some(&tray_image(main)));
        }
        Self { item, menu: NSMenu::new(main), clicked }
    }

    fn update(&mut self, tooltip: &str, items: Vec<TrayMenuItem>, main: MainThreadMarker) {
        let items = items.into_iter().map(|item| (item.label, Choice::Tray(item.id)));
        self.menu = menu(items, main);
        let Some(item) = &self.item else { return };
        // (With a menu the button opens it, and does nothing of its own.)
        item.setMenu((self.menu.numberOfItems() > 0).then_some(&*self.menu));
        if let Some(button) = item.button(main) {
            let tooltip = NSString::from_str(tooltip);
            button.setToolTip(Some(&tooltip));
            button.setAccessibilityLabel(Some(&tooltip));
            // SAFETY: the target answers the action, and is kept beside the
            // item.
            unsafe {
                button.setTarget(Some(&self.clicked));
                button.setAction(Some(sel!(choose:)));
            }
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        if let Some(item) = &self.item {
            NSStatusBar::systemStatusBar().removeStatusItem(item);
        }
    }
}

/// The image in the menu bar.
fn tray_image(main: MainThreadMarker) -> Retained<NSImage> {
    /// What the system's own have room for, in points.
    const SIDE: f64 = 18.0;
    // A name that ends so has the system draw the image in the bar's colour.
    if let Some(image) = NSImage::imageNamed(ns_string!("TrayIconTemplate")) {
        return image;
    }
    let image = application_icon(main);
    image.setSize(NSSize::new(SIDE, SIDE));
    image
}

/// The application's icon, in a copy of its own.
fn application_icon(main: MainThreadMarker) -> Retained<NSImage> {
    use objc2_foundation::NSCopying as _;
    let icon = NSApplication::sharedApplication(main).applicationIconImage();
    icon.map_or_else(NSImage::new, |icon| icon.copy())
}

/// The icon in the Dock with a bar on it.
#[derive(Debug)]
struct Progress {
    tile: Retained<NSView>,
    bar: Retained<NSProgressIndicator>,
}

impl Progress {
    fn new(size: NSSize, main: MainThreadMarker) -> Self {
        let whole = NSRect::new(NSPoint::ZERO, size);
        let tile = NSView::initWithFrame(NSView::alloc(main), whole);
        let icon = NSImageView::initWithFrame(NSImageView::alloc(main), whole);
        icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        icon.setImage(Some(&application_icon(main)));
        tile.addSubview(&icon);
        let inset = size.width / 10.0;
        let place = NSRect::new(
            NSPoint::new(inset, inset),
            NSSize::new(size.width - 2.0 * inset, 2.0 * inset),
        );
        let bar = NSProgressIndicator::initWithFrame(NSProgressIndicator::alloc(main), place);
        bar.setIndeterminate(false);
        bar.setMinValue(0.0);
        bar.setMaxValue(1.0);
        tile.addSubview(&bar);
        Self { tile, bar }
    }
}

/// What the Dock's menu has of the application that runs.
pub(crate) fn dock_menu() -> Option<Retained<NSMenu>> {
    rustnative_apple::runtime::current::<AppKit>()?;
    answer(WindowId::PRIMARY, |registry| Ok(registry.toolkit().surfaces.tasks.borrow().clone()))?
}

/// The surfaces of one run.
#[derive(Debug, Default)]
pub(crate) struct Surfaces {
    tray: RefCell<Option<Tray>>,
    /// The application's part of the Dock's menu.
    tasks: RefCell<Option<Retained<NSMenu>>>,
    progress: RefCell<Option<Progress>>,
}

impl Surfaces {
    /// Does what the application asked for since the last time.
    pub(crate) fn follow(&self, registry: &Registry<AppKit>) {
        let commands =
            registry.with_application(|application| application.services().surfaces().take());
        let (presence, main) = (registry.toolkit().presence, registry.toolkit().main);
        for command in commands {
            match command {
                SurfaceCommand::ShowTray { tooltip, menu } => {
                    let mut tray = self.tray.borrow_mut();
                    tray.get_or_insert_with(|| Tray::new(presence, main))
                        .update(&tooltip, menu, main);
                }
                SurfaceCommand::HideTray => drop(self.tray.take()),
                SurfaceCommand::JumpList(tasks) => self.set_tasks(tasks, main),
                SurfaceCommand::Progress(progress) => self.set_progress(progress, main),
                SurfaceCommand::Notify { title, body } => {
                    show(Notice { title, body, answers: true, ..Notice::default() });
                }
                SurfaceCommand::NotifyWithActions { title, body, actions, category } => {
                    show(Notice { title, body, actions, category, answers: true });
                }
                _ => {}
            }
        }
    }

    fn set_tasks(&self, tasks: Vec<JumpTask>, main: MainThreadMarker) {
        let tasks = tasks.into_iter().map(|task| (task.label, Choice::Jump(task.arguments)));
        self.tasks.replace(Some(menu(tasks, main)));
    }

    fn set_progress(&self, progress: Option<f32>, main: MainThreadMarker) {
        let tile = NSApplication::sharedApplication(main).dockTile();
        let mut shown = self.progress.borrow_mut();
        if let Some(value) = progress {
            let shown = shown.get_or_insert_with(|| {
                let new = Progress::new(tile.size(), main);
                tile.setContentView(Some(&new.tile));
                new
            });
            shown.bar.setDoubleValue(f64::from(value));
        } else {
            if shown.take().is_none() {
                return;
            }
            tile.setContentView(None);
        }
        tile.display();
    }

    /// Takes everything down.
    pub(crate) fn release(&self, main: MainThreadMarker) {
        self.tray.take();
        self.tasks.take();
        self.set_progress(None, main);
    }
}

fn show(notice: Notice) {
    rustnative_apple::services::detach(async move {
        best_effort(
            notifications::post(notice).await,
            "showing a notification",
            "the person does not see it",
        );
    });
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::ffi::OsString;
    use std::rc::Rc;

    use objc2_app_kit::NSApplicationDelegate as _;
    use rustnative_core::{Application, Component, Node, Services, Size, Window};

    use super::super::delegate::Delegate;
    use super::super::testing::{Harness, on_main};
    use super::*;

    type Heard = Rc<RefCell<Vec<(Option<SurfaceKind>, String)>>>;

    struct App(Heard);

    impl Component for App {
        type Props = ();
        type Message = ();
        fn new((): ()) -> Self {
            Self(Heard::default())
        }
        fn props(&self) -> &() {
            &()
        }
        fn set_props(&mut self, (): ()) {}
        fn view(&self) -> Node {
            Node::label("app", "")
        }
        fn update(&mut self, event: Event) {
            match event {
                Event::SurfaceAction { surface, action, .. } => {
                    self.0.borrow_mut().push((Some(surface), action));
                }
                Event::DeepLink { url } => self.0.borrow_mut().push((None, url)),
                _ => {}
            }
        }
    }

    /// The label of each item of `menu`.
    fn labels(menu: &NSMenu) -> Vec<String> {
        menu.itemArray().iter().map(|item| item.title().to_string()).collect()
    }

    /// Runs `body` over an application that has asked for what `ask` asks.
    fn with(
        ask: impl FnOnce(&rustnative_core::surfaces::Surfaces) + Send + 'static,
        body: impl FnOnce(&Harness, &rustnative_core::surfaces::Surfaces, &Heard) + Send + 'static,
    ) {
        on_main(move |main| {
            let heard = Heard::default();
            let services = Services::default();
            let surfaces = services.surfaces().clone();
            ask(&surfaces);
            let window = Window::new("App", Size::new(200, 100));
            let mut application =
                Application::with_services(App(Rc::clone(&heard)), window, services);
            // SAFETY: the application outlives the harness, declared after.
            let harness = unsafe { Harness::attach(&mut application, main) };
            body(&harness, &surfaces, &heard);
        });
    }

    fn sync(harness: &Harness) {
        harness.with_registry(Registry::sync).expect("synced");
        harness.pump();
    }

    #[test]
    fn a_choice_in_the_trays_menu_reaches_the_application_by_its_id() {
        with(
            |surfaces| {
                let items = vec![TrayMenuItem::new("new", "New note"), TrayMenuItem::new("q", "Q")];
                surfaces.show_tray("Notes", items);
            },
            |harness, surfaces, heard| {
                let menu = || {
                    harness.with_registry(|registry| {
                        let tray = registry.toolkit().surfaces.tray.borrow();
                        tray.as_ref().map(|tray| tray.menu.clone())
                    })
                };
                let first = menu().expect("a tray");
                assert_eq!(labels(&first), ["New note", "Q"]);
                first.performActionForItemAtIndex(1);
                harness.pump();
                let tray = Some(SurfaceKind::TrayExtra);
                assert_eq!(*heard.borrow(), [(tray, "q".to_owned())]);

                surfaces.show_tray("Notes", vec![TrayMenuItem::new("only", "Only")]);
                sync(harness);
                assert_eq!(labels(&menu().expect("a tray")), ["Only"]);
                surfaces.hide_tray();
                sync(harness);
                assert!(menu().is_none());
            },
        );
    }

    #[test]
    fn a_click_on_a_tray_without_a_menu_activates_the_application() {
        with(
            |surfaces| surfaces.show_tray("Notes", Vec::new()),
            |harness, _, heard| {
                let clicked = harness.with_registry(|registry| {
                    let tray = registry.toolkit().surfaces.tray.borrow();
                    tray.as_ref().expect("a tray").clicked.clone()
                });
                // SAFETY: the action, and no sender.
                let () = unsafe { msg_send![&clicked, choose: None::<&AnyObject>] };
                harness.pump();
                let tray = Some(SurfaceKind::TrayExtra);
                assert_eq!(*heard.borrow(), [(tray, ACTIVATE.to_owned())]);
            },
        );
    }

    #[test]
    fn the_docks_menu_has_the_tasks_of_the_jump_list() {
        let task = |label: &str, arguments: &str| JumpTask {
            label: label.to_owned(),
            arguments: arguments.to_owned(),
        };
        with(
            move |surfaces| {
                surfaces.set_jump_list(vec![task("New", "notes://new"), task("Sync", "--sync")]);
            },
            |harness, _, heard| {
                let native = NSApplication::sharedApplication(
                    MainThreadMarker::new().expect("the main thread"),
                );
                let delegate = Delegate::of(&native);
                let menu = delegate.applicationDockMenu(&native).expect("a menu");
                assert_eq!(labels(&menu), ["New", "Sync"]);
                menu.performActionForItemAtIndex(0);
                menu.performActionForItemAtIndex(1);
                harness.pump();
                let jump = Some(SurfaceKind::JumpList);
                let wanted = [(None, "notes://new".to_owned()), (jump, "--sync".to_owned())];
                assert_eq!(*heard.borrow(), wanted);
            },
        );
    }

    // The tests have no icon in the Dock, whose tile is there all the same.
    #[test]
    fn progress_is_a_bar_on_the_docks_icon_until_it_is_taken_away() {
        with(
            |surfaces| surfaces.set_progress(Some(0.25)),
            |harness, surfaces, _| {
                let main = MainThreadMarker::new().expect("the main thread");
                let tile = NSApplication::sharedApplication(main).dockTile();
                let value = || {
                    let bar = tile.contentView(main)?.subviews().lastObject()?;
                    Some(bar.downcast::<NSProgressIndicator>().ok()?.doubleValue())
                };
                assert_eq!(value(), Some(0.25));
                surfaces.set_progress(Some(0.5));
                sync(harness);
                assert_eq!(value(), Some(0.5));
                surfaces.set_progress(None);
                sync(harness);
                assert!(tile.contentView(main).is_none());
            },
        );
    }

    #[test]
    fn the_launch_url_is_the_first_argument_that_is_a_link() {
        let url = |arguments: &[&str]| launch_url(arguments.iter().map(OsString::from));
        let link = Some("notes://open/42".to_owned());
        assert_eq!(url(&["app", "--flag", "notes://open/42", "b://c"]), link);
        assert_eq!(url(&["notes://not-an-argument"]), None);
        assert_eq!(url(&["app", "file.txt", "://x", "--to=http://x", "a://b\nc"]), None);
    }
}
