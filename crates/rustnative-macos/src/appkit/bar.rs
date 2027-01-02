//! The menu bar, read and used through the system's own menu objects. No menu
//! opens: an item is chosen as the system does it once a menu has closed.

use objc2::rc::Retained;
use objc2::{MainThreadMarker, sel};
use objc2_app_kit::{
    NSApplication, NSControlStateValueOn, NSEventModifierFlags, NSMenu, NSMenuItem, NSTextField,
};
use rustnative_core::{
    Application, Command, CommandId, Component, ComponentContext, Event, KeyCode, KeyModifiers,
    MenuBar, MenuItem, MenuRole, Node, NodeId, Shortcut, Size, Window, WindowId,
};

use super::menu::application_name;
use super::testing::{Harness, on_main};

const REFRESH: CommandId = CommandId::new("test.refresh");
const SETTINGS: CommandId = CommandId::new("test.settings");

/// One command that is bound to F5 and to a menu item and is enabled once the
/// button was clicked; and a count of what reached it.
#[derive(Default)]
struct Refresher {
    armed: bool,
    refreshes: u32,
    chosen: Vec<&'static str>,
}

const ITEMS: [&str; 4] = ["open", "about", "settings", "quit"];

impl Component for Refresher {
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
        Node::column("root", [])
    }
    fn update(&mut self, event: Event) {
        match event {
            Event::Command { id } if id == REFRESH => self.refreshes += 1,
            Event::Command { id } if id == SETTINGS => self.chosen.push("settings"),
            Event::MenuAction { item, .. } => {
                self.chosen.extend(ITEMS.iter().find(|key| NodeId::from_key(key) == item));
            }
            Event::Click { .. } => self.armed = true,
            _ => {}
        }
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        context.command(
            Command::new(REFRESH, "Refresh")
                .shortcut(Shortcut::new(KeyCode::Function(5), KeyModifiers::default()))
                .checked(self.armed)
                .enabled(self.armed),
        );
        context.command(Command::new(SETTINGS, "Settings"));
        Node::column(
            "root",
            [
                Node::button("arm", "Arm"),
                Node::label("heard", format!("{} {}", self.refreshes, self.chosen.join(" "))),
                Node::text_input("name", "some words"),
            ],
        )
    }
}

fn file() -> MenuItem {
    MenuItem::submenu(
        "file",
        "File",
        [
            MenuItem::action("open", "Open"),
            MenuItem::action("never", "Never").enabled(false),
            MenuItem::command("refresh", "Refresh", REFRESH),
            MenuItem::command("refresh-off", "Refresh", REFRESH).enabled(false),
        ],
    )
}

fn application(menu: Option<MenuBar>) -> Application {
    let window = Window::new("Menus", Size::new(320, 240));
    let window = match menu {
        Some(menu) => window.with_menu(menu),
        None => window,
    };
    Application::new(Refresher::default(), window)
}

fn bar(main: MainThreadMarker) -> Retained<NSMenu> {
    NSApplication::sharedApplication(main).mainMenu().expect("a menu bar")
}

fn titles(menu: &NSMenu) -> Vec<String> {
    menu.itemArray()
        .iter()
        .map(|item| if item.isSeparatorItem() { "-".to_owned() } else { item.title().to_string() })
        .collect()
}

/// The item at `path`, by titles from the bar on. The application's own menu
/// is named `""`.
fn item(main: MainThreadMarker, path: &[&str]) -> Retained<NSMenuItem> {
    let mut menu = bar(main);
    for (depth, title) in path.iter().enumerate() {
        let found = if title.is_empty() {
            menu.itemAtIndex(0)
        } else {
            menu.itemArray().iter().find(|item| item.title().to_string() == *title)
        };
        let found = found.unwrap_or_else(|| panic!("no {title:?} in {:?}", titles(&menu)));
        if depth + 1 == path.len() {
            return found;
        }
        menu = found.submenu().unwrap_or_else(|| panic!("{title:?} is no menu"));
    }
    unreachable!("a path has an end")
}

/// Chooses `item` as a menu does that the person lets go over it.
fn choose(item: &NSMenuItem) {
    // SAFETY: read on the main thread.
    let menu = unsafe { item.menu() }.expect("an item of a menu");
    menu.performActionForItemAtIndex(menu.indexOfItem(item));
}

fn heard(harness: &Harness) -> String {
    harness.pump();
    harness.native::<NSTextField>("heard").stringValue().to_string()
}

// The system went on filling the first bar's, and the services were empty in
// every later one.
#[test]
fn the_services_are_in_the_menu_bar_that_is_shown() {
    on_main(|main| {
        let native = NSApplication::sharedApplication(main);
        for run in 0..4 {
            let mut application = application(None);
            // SAFETY: the application is declared before the harness.
            let _harness = unsafe { Harness::attach(&mut application, main) };
            let menu = item(main, &[""]).submenu().expect("the application's menu");
            let list = menu.itemArray().objectAtIndex(2).submenu();
            assert!(list.is_some() && native.servicesMenu() == list, "run {run}");
            assert_eq!(native.windowsMenu(), item(main, &["Window"]).submenu(), "run {run}");
            // The system looks at it once the loop runs.
            super::testing::pump_for(std::time::Duration::from_millis(50));
        }
    });
}

#[test]
fn the_application_menu_follows_the_hosts_conventions() {
    on_main(|main| {
        let mut application = application(Some(MenuBar::new([file()])));
        // SAFETY: the application is declared before the harness.
        let harness = unsafe { Harness::attach(&mut application, main) };
        let name = application_name();
        let menu = item(main, &[""]).submenu().expect("the application's menu");
        assert_eq!(
            titles(&menu),
            [
                &format!("About {name}"),
                "-",
                "Services",
                "-",
                &format!("Hide {name}"),
                "Hide Others",
                "Show All",
                "-",
                &format!("Quit {name}"),
            ]
        );
        let items = menu.itemArray();
        for (index, action, key) in [
            (0, sel!(orderFrontStandardAboutPanel:), ""),
            (4, sel!(hide:), "h"),
            (5, sel!(hideOtherApplications:), "h"),
            (6, sel!(unhideAllApplications:), ""),
            (8, sel!(terminate:), "q"),
        ] {
            let item = items.objectAtIndex(index);
            assert_eq!(item.action(), Some(action), "{}", item.title());
            assert_eq!(item.keyEquivalent().to_string(), key, "{}", item.title());
            assert!(item.isEnabled(), "{}", item.title());
        }
        let native = NSApplication::sharedApplication(main);
        assert_eq!(native.servicesMenu(), items.objectAtIndex(2).submenu());
        // The application's menus stand between those that every one has.
        assert_eq!(titles(&bar(main))[1..], ["File", "Edit", "Window"]);
        assert_eq!(native.windowsMenu(), item(main, &["Window"]).submenu());
        drop(harness);
        assert!(native.mainMenu().is_none(), "the menus go with the application");
    });
}

#[test]
fn an_item_with_a_role_is_in_the_applications_own_menu() {
    on_main(|main| {
        let menu = MenuBar::new([
            MenuItem::submenu(
                "file",
                "File",
                [
                    MenuItem::action("open", "Open"),
                    MenuItem::separator(),
                    MenuItem::command("settings", "Preferences", SETTINGS).role(MenuRole::Settings),
                    MenuItem::separator(),
                    MenuItem::action("quit", "Exit").role(MenuRole::Quit),
                ],
            ),
            MenuItem::submenu(
                "help",
                "Help",
                [
                    MenuItem::action("about", "About this").role(MenuRole::About).enabled(false),
                    MenuItem::action("open", "Guide"),
                ],
            ),
            // All that is in it is in the application's own menu.
            MenuItem::submenu(
                "tools",
                "Tools",
                [MenuItem::command("options", "Options", SETTINGS).role(MenuRole::Settings)],
            ),
        ]);
        let mut application = application(Some(menu));
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application, main) };
        let name = application_name();
        assert_eq!(
            titles(&item(main, &["File"]).submenu().expect("a menu")),
            ["Open"],
            "no line is left of what went"
        );
        // The help is last, as the system has it.
        assert_eq!(titles(&bar(main))[1..], ["File", "Edit", "Window", "Help"]);
        let settings = item(main, &["", "Settings…"]);
        assert_eq!(settings.keyEquivalent().to_string(), ",");
        choose(&settings);
        assert_eq!(heard(&harness), "0 settings");
        let quit = item(main, &["", &format!("Quit {name}")]);
        assert_eq!(quit.keyEquivalent().to_string(), "q");
        choose(&quit);
        assert_eq!(heard(&harness), "0 settings quit");
        assert!(!harness.finished(), "what the application does about it is its own");
        assert!(!item(main, &["", &format!("About {name}")]).isEnabled());
    });
}

#[test]
fn nothing_of_the_applications_is_chosen_under_a_dialog() {
    on_main(|main| {
        let mut application = application(Some(MenuBar::new([file()])));
        let dialog = Window::new("Dialog", Size::new(150, 90));
        let dialog = application.open_window(Refresher::default(), dialog, Some(WindowId::PRIMARY));
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application, main) };
        // Quit can be, and shows the person the dialog (`life`).
        let quit = format!("Quit {}", application_name());
        let enabled = || {
            harness.pump();
            [&["File", "Open"][..], &["", &quit]].map(|path| item(main, path).isEnabled())
        };
        assert_eq!(enabled(), [false, true]);
        harness.window(dialog).expect("it is open").performClose(None);
        assert_eq!(enabled(), [true, true]);
    });
}

#[test]
fn a_command_bound_item_follows_its_command() {
    on_main(|main| {
        let mut application = application(Some(MenuBar::new([file()])));
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application, main) };
        let refresh = item(main, &["File", "Refresh"]);
        assert!(!refresh.isEnabled(), "until it is armed");
        assert_ne!(refresh.state(), NSControlStateValueOn);
        assert_eq!(refresh.keyEquivalent().to_string(), "\u{f708}", "F5 is shown");
        assert_eq!(refresh.keyEquivalentModifierMask(), NSEventModifierFlags::empty());
        assert!(item(main, &["File", "Open"]).isEnabled());
        assert!(!item(main, &["File", "Never"]).isEnabled());

        // SAFETY: nobody reads the sender.
        unsafe { harness.native::<objc2_app_kit::NSButton>("arm").performClick(None) };
        harness.pump();
        assert!(refresh.isEnabled() && refresh.state() == NSControlStateValueOn);
        // SAFETY: read on the main thread.
        let menu = unsafe { refresh.menu() }.expect("its menu");
        assert!(!menu.itemAtIndex(3).expect("the other one").isEnabled(), "it stays off");
        choose(&refresh);
        choose(&item(main, &["File", "Open"]));
        assert_eq!(heard(&harness), "1 open");

        // The key does it once: the window hears it, and the menu does not.
        let window = harness.window(WindowId::PRIMARY).expect("a window");
        let key = super::person::key_event(&window, KeyCode::Function(5), KeyModifiers::default());
        assert!(!bar(main).performKeyEquivalent(&key), "the menu leaves it to the window");
        window.sendEvent(&key);
        assert_eq!(heard(&harness), "2 open");
    });
}

// Its items looked enabled, and a choice of one was refused without a word.
#[test]
fn nothing_in_a_disabled_submenu_can_be_chosen() {
    on_main(|main| {
        let inner = |key: &str| {
            let open = MenuItem::action(format!("{key}-open"), "Open");
            MenuItem::submenu(key, key, [open, MenuItem::command("r", "Refresh", REFRESH)])
        };
        let menu = MenuBar::new([
            inner("top").enabled(false),
            MenuItem::submenu("outer", "outer", [inner("below")]).enabled(false),
            MenuItem::submenu("on", "on", [inner("off").enabled(false), inner("in-use")]),
            MenuItem::action("open", "Alone"),
        ]);
        let mut application = application(Some(menu));
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application, main) };
        // SAFETY: nobody reads the sender.
        unsafe { harness.native::<objc2_app_kit::NSButton>("arm").performClick(None) };
        harness.pump();
        for (path, enabled) in [
            (&["top"][..], false),
            (&["outer", "below"], false),
            (&["on", "off"], false),
            (&["on", "in-use"], true),
        ] {
            for leaf in ["Open", "Refresh"] {
                let path: Vec<&str> = path.iter().copied().chain([leaf]).collect();
                assert_eq!(item(main, &path).isEnabled(), enabled, "{path:?}");
            }
        }
        // The bar only opens menus: an item in it is in one of its own.
        choose(&item(main, &["Alone", "Alone"]));
        assert_eq!(heard(&harness), "0 open");
    });
}

#[test]
fn the_edit_menu_and_its_keys_reach_the_field_that_is_typed_in() {
    on_main(|main| {
        let own = MenuItem::submenu("edit", "Edit", [MenuItem::action("open", "Find")]);
        for menu in [None, Some(MenuBar::new([own]))] {
            let has_own = menu.is_some();
            let mut application = application(menu);
            // SAFETY: as above.
            let harness = unsafe { Harness::attach(&mut application, main) };
            // (The system adds to either one.)
            let edit = titles(&item(main, &["Edit"]).submenu().expect("a menu"));
            let has = |title: &str| edit.iter().any(|it| it == title);
            for title in ["Undo", "Redo", "Cut", "Copy", "Paste", "Delete", "Select All"] {
                assert_eq!(has(title), !has_own, "{title} in {edit:?}");
            }
            assert_eq!(has("Find"), has_own);
            assert_eq!(titles(&bar(main)).iter().filter(|title| *title == "Edit").count(), 1);

            let window = harness.window(WindowId::PRIMARY).expect("a window");
            window.makeFirstResponder(Some(&harness.native::<NSTextField>("name")));
            harness.pump();
            let text = super::person::editor(&window).expect("the field's text");
            super::person::to_the_end(&text);
            assert_eq!(text.selectedRange().length, 0);
            let command = KeyModifiers { meta: true, ..KeyModifiers::default() };
            window.sendEvent(&super::person::key_event(&window, KeyCode::Character('a'), command));
            assert_eq!(text.selectedRange().length, 10, "with its own Edit menu: {has_own}");
        }
    });
}

#[test]
fn the_menu_bar_is_the_front_windows_or_the_first_ones() {
    on_main(|main| {
        let mut application = application(Some(MenuBar::new([file()])));
        let other = MenuItem::submenu("other", "Other", [MenuItem::action("open", "Open")]);
        let second = application.open_window(
            Refresher::default(),
            Window::new("Second", Size::new(200, 100)).with_menu(MenuBar::new([other])),
            None,
        );
        // SAFETY: as above.
        let harness = unsafe { Harness::attach(&mut application, main) };
        let front = |id, others: WindowId| {
            harness.window(others).expect("a window").lose_key();
            harness.window(id).expect("a window").appear();
            super::post(super::Work::FocusChanged(id));
            super::post(super::Work::Own(super::Own::InFront));
            harness.pump();
            titles(&bar(main))[1].clone()
        };
        assert_eq!(front(WindowId::PRIMARY, second), "File");
        assert_eq!(front(second, WindowId::PRIMARY), "Edit");
        assert_eq!(titles(&bar(main))[1..], ["Edit", "Other", "Window"]);
        choose(&item(main, &["Other", "Open"]));
        harness.pump();
        let words = harness.object(second, "heard", |object| object.part.speaker());
        let words = words.expect("its label").downcast::<NSTextField>().expect("a label");
        assert_eq!(words.stringValue().to_string(), "0 open", "its own component hears");
        assert_eq!(heard(&harness), "0 ", "and the first window's does not");
    });
}
