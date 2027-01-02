//! The menu bar at the top of the screen: the application's own menu, as the
//! system's conventions have it, the portable menu bar of the window in
//! front, and the menus that every application has.
//!
//! | Menu | What is in it |
//! |---|---|
//! | the application's | About, Settings, Services, Hide, Quit, in the system's words; an item of the application's with a [`MenuRole`] is here rather than where it was declared |
//! | the window's own | what its [`MenuBar`] says; a window without one leaves the primary window's |
//! | Edit | undoing, and the clipboard, unless the application has an Edit menu |
//! | Window | closing, and the windows, unless the application has a Window menu |
//!
//! What an item does goes to the component that declared it. Its shortcut is
//! only shown here: the window hears the key first, by the portable rules
//! ([`super::events`]), and a menu that answered it too would do everything
//! twice, or take a key from what is being typed.

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, Sel};
use objc2::{
    ClassType as _, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSApplication, NSControlStateValueOff, NSControlStateValueOn, NSEvent, NSEventModifierFlags,
    NSMenu, NSMenuItem, NSRunningApplication, NSWindow,
};
use objc2_foundation::{NSBundle, NSString, ns_string};
use rustnative_apple::runtime::Registry;
use rustnative_core::{
    CommandId, Event, KeyCode, KeyModifiers, MenuBar, MenuItem, MenuRole, NodeId, Shortcut,
    WindowId,
};

use super::window::RnWindow;
use super::{AppKit, Work, guarded, post};

/// The system's own word for `english`, a word of every application's menus,
/// in the person's language; `english` where the system has none.
///
/// A program of the system's own toolkit gets these words from the system
/// with its menus. This one reads them where they are kept.
fn word(english: &str) -> Retained<NSString> {
    let english = NSString::from_str(english);
    NSBundle::bundleWithPath(ns_string!("/System/Library/Frameworks/SwiftUI.framework"))
        .map_or_else(
            || english.clone(),
            |bundle| {
                bundle.localizedStringForKey_value_table(
                    &english,
                    Some(&english),
                    Some(ns_string!("MainMenu")),
                )
            },
        )
}

/// The application's name, as the person knows it.
pub(crate) fn application_name() -> String {
    NSRunningApplication::currentApplication()
        .localizedName()
        .map_or_else(|| "Rust Native".to_owned(), |name| name.to_string())
}

/// Whether `label` is the title `english` of a menu that every application
/// has, in English or in the person's language.
fn is_titled(label: &str, english: &str) -> bool {
    label.eq_ignore_ascii_case(english) || word(english).to_string() == label
}

/// What a menu calls `key`.
fn equivalent(key: KeyCode) -> Option<String> {
    let character = match key {
        KeyCode::Character(character) => return Some(character.to_lowercase().collect()),
        KeyCode::Enter => '\r',
        KeyCode::Tab => '\t',
        KeyCode::Space => ' ',
        KeyCode::Backspace => '\u{8}',
        KeyCode::Escape => '\u{1b}',
        KeyCode::ArrowUp => '\u{f700}',
        KeyCode::ArrowDown => '\u{f701}',
        KeyCode::ArrowLeft => '\u{f702}',
        KeyCode::ArrowRight => '\u{f703}',
        KeyCode::Function(number @ 1..=35) => {
            char::from_u32(0xf703 + u32::from(number)).unwrap_or('\u{f704}')
        }
        KeyCode::Insert => '\u{f727}',
        KeyCode::Delete => '\u{f728}',
        KeyCode::Home => '\u{f729}',
        KeyCode::End => '\u{f72b}',
        KeyCode::PageUp => '\u{f72c}',
        KeyCode::PageDown => '\u{f72d}',
        _ => return None,
    };
    Some(character.to_string())
}

/// `modifiers` as the system has them.
fn flags(modifiers: KeyModifiers) -> NSEventModifierFlags {
    [
        (modifiers.shift, NSEventModifierFlags::Shift),
        (modifiers.ctrl, NSEventModifierFlags::Control),
        (modifiers.alt, NSEventModifierFlags::Option),
        (modifiers.meta, NSEventModifierFlags::Command),
    ]
    .into_iter()
    .filter(|(held, _)| *held)
    .fold(NSEventModifierFlags::empty(), |flags, (_, flag)| flags | flag)
}

/// Has `item` show `shortcut`, and no other.
fn show_shortcut(item: &NSMenuItem, shortcut: Option<Shortcut>) {
    let (key, held) = shortcut
        .and_then(|shortcut| Some((equivalent(shortcut.key)?, flags(shortcut.modifiers))))
        .unwrap_or_else(|| (String::new(), NSEventModifierFlags::empty()));
    item.setKeyEquivalentModifierMask(held);
    item.setKeyEquivalent(&NSString::from_str(&key));
}

/// What an item of the application's is for.
#[derive(Debug)]
struct Entry {
    id: NodeId,
    item: Retained<NSMenuItem>,
    /// Whether it, and every menu that it is in, was declared enabled.
    enabled: bool,
    command: Option<CommandId>,
    /// Whether its shortcut is the system's, whatever its command's is.
    conventional: bool,
}

#[derive(Debug)]
pub(crate) struct Ivars {
    window: Cell<WindowId>,
    entries: RefCell<Vec<Entry>>,
}

define_class!(
    // SAFETY: `NSObject` asks nothing of a subclass, and this one has no
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeMenuTarget"]
    #[ivars = Ivars]
    #[derive(Debug)]
    /// Hears what is chosen in the application's menus.
    struct Target;

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSObjectProtocol for Target {}

    impl Target {
        #[unsafe(method(choose:))]
        fn choose(&self, item: &NSMenuItem) {
            guarded("a menu", Some(self.ivars().window.get()), || (), || self.chosen(item));
        }
    }
);

define_class!(
    // SAFETY: `NSMenu` asks nothing of a subclass that this one does not do,
    // and it has no `Drop`.
    #[unsafe(super(NSMenu))]
    #[thread_kind = MainThreadOnly]
    #[name = "RustNativeMenuBar"]
    #[ivars = Retained<Target>]
    #[derive(Debug)]
    /// The menu bar itself, which hears every shortcut for its menus.
    struct Bar;

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSObjectProtocol for Bar {}

    impl Bar {
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            let done = guarded("a shortcut", None, || false, || {
                // A window of the application's heard it, and did what there
                // was to do.
                let window = event.window(self.mtm());
                let heard = window.is_some_and(|it| it.isKindOfClass(RnWindow::class()));
                heard && self.ivars().shows(event)
            });
            // SAFETY: the superclass's own method, given its own argument.
            !done && unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }
    }
);

impl Bar {
    fn new(target: &Retained<Target>) -> Retained<Self> {
        let this = Self::alloc(target.mtm()).set_ivars(target.clone());
        // SAFETY: the superclass's own initializer.
        unsafe { msg_send![super(this), initWithTitle: ns_string!("")] }
    }
}

impl Target {
    /// Whether an item of the application's shows `event` as its shortcut.
    fn shows(&self, event: &NSEvent) -> bool {
        let held = flags(super::events::modifiers(event.modifierFlags()));
        let Some(key) = equivalent(super::keys::key_of(event)) else { return false };
        self.ivars().entries.borrow().iter().any(|entry| {
            !entry.conventional
                && entry.item.keyEquivalentModifierMask() == held
                && entry.item.keyEquivalent().to_string() == key
        })
    }

    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm)
            .set_ivars(Ivars { window: Cell::new(WindowId::PRIMARY), entries: RefCell::default() });
        // SAFETY: the superclass's own initializer.
        unsafe { msg_send![super(this), init] }
    }

    fn chosen(&self, item: &NSMenuItem) {
        let chosen = self.ivars().entries.borrow().iter().find_map(|entry| {
            (Retained::as_ptr(&entry.item) == std::ptr::from_ref(item)).then_some(entry.id)
        });
        let window = self.ivars().window.get();
        if let Some(item) = chosen {
            post(Work::Event(window, Event::MenuAction { window, item }));
        }
    }
}

/// An item of the system's, which does `action` to whoever it is for.
fn system_item(
    title: &str,
    action: Option<Sel>,
    key: &str,
    held: NSEventModifierFlags,
    mtm: MainThreadMarker,
) -> Retained<NSMenuItem> {
    titled_item(&word(title), action, key, held, mtm)
}

pub(super) fn titled_item(
    title: &NSString,
    action: Option<Sel>,
    key: &str,
    held: NSEventModifierFlags,
    mtm: MainThreadMarker,
) -> Retained<NSMenuItem> {
    // SAFETY: each action is one of the framework's, or `choose:`, and takes
    // its sender.
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            title,
            action,
            &NSString::from_str(key),
        )
    };
    item.setKeyEquivalentModifierMask(held);
    item
}

/// A menu with `title`, in an item for the menu bar.
fn menu_with(title: &NSString, mtm: MainThreadMarker) -> (Retained<NSMenuItem>, Retained<NSMenu>) {
    let item = titled_item(title, None, "", NSEventModifierFlags::empty(), mtm);
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), title);
    item.setSubmenu(Some(&menu));
    (item, menu)
}

const COMMAND: NSEventModifierFlags = NSEventModifierFlags::Command;

/// The Edit menu that every application has, for whatever has the keyboard.
fn edit_menu(mtm: MainThreadMarker) -> Retained<NSMenuItem> {
    let (item, menu) = menu_with(&word("Edit"), mtm);
    let shift = COMMAND | NSEventModifierFlags::Shift;
    for (title, action, key, held) in [
        ("Undo", sel!(undo:), "z", COMMAND),
        ("Redo", sel!(redo:), "z", shift),
        ("", sel!(undo:), "", COMMAND),
        ("Cut", sel!(cut:), "x", COMMAND),
        ("Copy", sel!(copy:), "c", COMMAND),
        ("Paste", sel!(paste:), "v", COMMAND),
        ("Delete", sel!(delete:), "", COMMAND),
        ("Select All", sel!(selectAll:), "a", COMMAND),
    ] {
        if title.is_empty() {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
        } else {
            menu.addItem(&system_item(title, Some(action), key, held, mtm));
        }
    }
    item
}

/// The Window menu that every application has. The system adds the windows.
fn window_menu(mtm: MainThreadMarker) -> (Retained<NSMenuItem>, Retained<NSMenu>) {
    let (item, menu) = menu_with(&word("Window"), mtm);
    let control = COMMAND | NSEventModifierFlags::Control;
    for (title, action, key, held) in [
        ("Close", sel!(performClose:), "w", COMMAND),
        ("Minimize", sel!(performMiniaturize:), "m", COMMAND),
        ("Zoom", sel!(performZoom:), "", COMMAND),
        ("Enter Full Screen", sel!(toggleFullScreen:), "f", control),
        ("", sel!(performClose:), "", COMMAND),
        ("Bring All to Front", sel!(arrangeInFront:), "", COMMAND),
    ] {
        if title.is_empty() {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
        } else {
            menu.addItem(&system_item(title, Some(action), key, held, mtm));
        }
    }
    (item, menu)
}

/// Which bar is shown, and for whom.
#[derive(Debug, PartialEq)]
struct Shown {
    window: WindowId,
    bar: Option<MenuBar>,
}

/// The menu bar of one run.
#[derive(Debug, Default)]
pub(crate) struct Menus {
    shown: RefCell<Option<Shown>>,
    target: RefCell<Option<Retained<Target>>>,
    /// What was there before, of a program that the application is in.
    before: RefCell<Option<Before>>,
}

/// The menus of a program, and which of them the system adds to.
#[derive(Debug)]
struct Before {
    bar: Option<Retained<NSMenu>>,
    windows: Option<Retained<NSMenu>>,
    help: Option<Retained<NSMenu>>,
}

impl Menus {
    /// Has the menu bar show what the window in front declares, and every
    /// item that is bound to a command follow that.
    pub(crate) fn follow(&self, registry: &Registry<AppKit>) {
        if !registry.windows.contains_key(&WindowId::PRIMARY) {
            return;
        }
        let front = registry.windows.values().find_map(|runtime| {
            let window = runtime.window.as_ref()?;
            window.window.is_in_front().then_some(runtime.id)
        });
        let bar_of = |id| {
            registry.with_application(|application| {
                application.window_for(id).and_then(|window| window.menu().cloned())
            })
        };
        let own = front.and_then(|id| Some((id, bar_of(id)?)));
        let guest = registry.toolkit().is_guest();
        let (window, bar) = match own {
            Some((id, bar)) => (id, Some(bar)),
            // The program that it is in has menus of its own.
            None if guest => return self.release(registry.toolkit().main),
            None => (WindowId::PRIMARY, bar_of(WindowId::PRIMARY)),
        };
        let next = Shown { window, bar };
        if self.shown.borrow().as_ref() != Some(&next) {
            self.show(&next, guest, registry.toolkit().main);
            self.shown.replace(Some(next));
        }
        self.refresh(registry, window);
    }

    /// Takes the application's menus down.
    pub(crate) fn release(&self, mtm: MainThreadMarker) {
        self.target.take();
        if self.shown.take().is_none() {
            return;
        }
        let native = NSApplication::sharedApplication(mtm);
        let before = self.before.take();
        // (Whoever put up another since then has theirs.)
        if native.mainMenu().is_some_and(|bar| bar.isKindOfClass(Bar::class())) {
            let Before { bar, windows, help } =
                before.unwrap_or(Before { bar: None, windows: None, help: None });
            native.setMainMenu(bar.as_deref());
            native.setWindowsMenu(windows.as_deref());
            native.setHelpMenu(help.as_deref());
        }
    }

    fn show(&self, shown: &Shown, guest: bool, mtm: MainThreadMarker) {
        let native = NSApplication::sharedApplication(mtm);
        if guest && self.before.borrow().is_none() {
            let (windows, help) = (native.windowsMenu(), native.helpMenu());
            self.before.replace(Some(Before { bar: native.mainMenu(), windows, help }));
        }
        let target = Target::new(mtm);
        target.ivars().window.set(shown.window);
        let items = shown.bar.as_ref().map_or(&[][..], MenuBar::items);

        let main = Bar::new(&target);
        main.addItem(&application_menu(items, &target, &native, guest));
        let has = |english| items.iter().any(|item| is_titled(item.label(), english));
        let (has_edit, has_window) = (has("Edit"), has("Window"));
        let (mut usual, mut windows) =
            if has_window { (None, None) } else { Some(window_menu(mtm)).unzip() };
        let mut help = None;
        for item in items.iter().filter(|item| item.declared_role().is_none()) {
            // (The system has the help last, and the windows before it.)
            let is_help = is_titled(item.label(), "Help");
            if let Some(usual) = usual.take_if(|_| is_help) {
                main.addItem(&usual);
            }
            if item.is_separator() {
                continue;
            }
            let Some(native) = target.in_bar(item, mtm) else { continue };
            main.addItem(&native);
            let submenu = native.submenu();
            if is_titled(item.label(), "Window") {
                windows = submenu;
            } else if is_help {
                help = submenu;
            }
        }
        if !has_edit {
            // After the File menu, where there is one.
            let file = items.first().is_some_and(|item| is_titled(item.label(), "File"));
            main.insertItem_atIndex(&edit_menu(mtm), if file { 2 } else { 1 });
        }
        if let Some(usual) = usual {
            main.addItem(&usual);
        }
        native.setMainMenu(Some(&main));
        native.setWindowsMenu(windows.as_deref());
        native.setHelpMenu(help.as_deref());
        self.target.replace(Some(target));
    }

    /// Brings every item up to date with its command, and with whether the
    /// window answers at all.
    fn refresh(&self, registry: &Registry<AppKit>, window: WindowId) {
        let Some(target) = self.target.borrow().clone() else { return };
        let Some(runtime) = registry.windows.get(&window) else { return };
        let answers = runtime.window.as_ref().is_some_and(|window| !window.window.is_under());
        let focused = runtime.input.focused;
        for entry in target.ivars().entries.borrow().iter() {
            let mut enabled = entry.enabled && answers;
            if let Some(command) = entry.command {
                let state = registry.with_application(|application| {
                    application.command_state(window, command, focused)
                });
                enabled &= state.as_ref().is_some_and(rustnative_core::Command::is_enabled);
                check(&entry.item, state.as_ref().and_then(rustnative_core::Command::is_checked));
                if !entry.conventional {
                    show_shortcut(
                        &entry.item,
                        state.as_ref().and_then(rustnative_core::Command::shortcut_key),
                    );
                }
            }
            entry.item.setEnabled(enabled);
        }
    }
}

fn check(item: &NSMenuItem, checked: Option<bool>) {
    item.setState(if checked == Some(true) {
        NSControlStateValueOn
    } else {
        NSControlStateValueOff
    });
}

impl Target {
    /// Has `item` do what the application's `of` does.
    fn stand_for(&self, item: &Retained<NSMenuItem>, of: &MenuItem, enabled: bool) {
        // SAFETY: the action takes its sender, a menu item, and the target
        // outlives the menu: `Menus` holds both.
        unsafe {
            item.setTarget(Some(self));
            item.setAction(Some(sel!(choose:)));
        }
        item.setEnabled(enabled);
        check(item, of.is_checked());
        self.ivars().entries.borrow_mut().push(Entry {
            id: of.id(),
            item: item.clone(),
            enabled,
            command: of.bound_command(),
            conventional: of.declared_role().is_some(),
        });
    }

    /// The system's item for `item` of the bar itself. One that is no menu is
    /// in one that holds just it: the bar opens menus and nothing else.
    fn in_bar(&self, item: &MenuItem, mtm: MainThreadMarker) -> Option<Retained<NSMenuItem>> {
        if item.is_submenu() {
            return self.realize(item, true, mtm);
        }
        let inner = self.realize(item, true, mtm)?;
        let (native, menu) = menu_with(&NSString::from_str(item.label()), mtm);
        menu.setAutoenablesItems(false);
        menu.addItem(&inner);
        Some(native)
    }

    /// The system's item for `item`; `None` for one with a role, which is in
    /// the application's own menu, and for a menu of nothing but those.
    /// `within` is whether the menu it is in can be used.
    fn realize(
        &self,
        item: &MenuItem,
        within: bool,
        mtm: MainThreadMarker,
    ) -> Option<Retained<NSMenuItem>> {
        if item.is_separator() {
            return Some(NSMenuItem::separatorItem(mtm));
        }
        if item.declared_role().is_some() {
            return None;
        }
        let enabled = item.is_enabled() && within;
        let title = NSString::from_str(item.label());
        if item.is_submenu() {
            let (native, menu) = menu_with(&title, mtm);
            menu.setAutoenablesItems(false);
            native.setEnabled(enabled);
            self.fill(&menu, item.children(), enabled, mtm);
            let went = menu.numberOfItems() == 0 && !item.children().is_empty();
            return (!went).then_some(native);
        }
        let native = titled_item(&title, None, "", NSEventModifierFlags::empty(), mtm);
        native.setAllowsAutomaticKeyEquivalentLocalization(false);
        Some(native).inspect(|native| self.stand_for(native, item, enabled))
    }

    /// Puts `items` into `menu`, with no line that an item which is elsewhere
    /// leaves over: none first or last, and no two together.
    fn fill(&self, menu: &NSMenu, items: &[MenuItem], within: bool, mtm: MainThreadMarker) {
        let mut line = None;
        for item in items {
            let Some(native) = self.realize(item, within, mtm) else { continue };
            if item.is_separator() {
                line = (menu.numberOfItems() > 0).then_some(native);
                continue;
            }
            if let Some(line) = line.take() {
                menu.addItem(&line);
            }
            menu.addItem(&native);
        }
    }
}

/// The item of `items`, or of what is in them, with `role`, and whether it
/// can be chosen.
fn with_role(items: &[MenuItem], role: MenuRole) -> Option<(&MenuItem, bool)> {
    items.iter().find_map(|item| {
        if item.declared_role() == Some(role) {
            return Some((item, item.is_enabled()));
        }
        let (found, enabled) = with_role(item.children(), role)?;
        Some((found, enabled && item.is_enabled()))
    })
}

/// The item with the menu of services, which the system fills. It may keep to
/// the first menu that it was given for that, so every menu bar has the same
/// one in turn.
fn services_item(native: &NSApplication) -> Retained<NSMenuItem> {
    let (item, new) = menu_with(&word("Services"), native.mtm());
    let Some(list) = native.servicesMenu() else {
        native.setServicesMenu(Some(&new));
        return item;
    };
    // A menu is in one item at a time.
    // SAFETY: read on the main thread, and not kept.
    if let Some(around) = unsafe { list.supermenu() }
        && let Some(before) = around.itemAtIndex(around.indexOfItemWithSubmenu(Some(&list)))
    {
        before.setSubmenu(None);
    }
    item.setSubmenu(Some(&list));
    item
}

/// The menu with the application's name, which every application has.
fn application_menu(
    items: &[MenuItem],
    target: &Target,
    native: &NSApplication,
    guest: bool,
) -> Retained<NSMenuItem> {
    let mtm = target.mtm();
    let name = application_name();
    let named =
        |english: &str| NSString::from_str(&word(english).to_string().replacen("%@", &name, 1));
    let (item, menu) = menu_with(&NSString::from_str(&name), mtm);
    menu.setAutoenablesItems(false);
    let none = NSEventModifierFlags::empty();
    let add = |item: &NSMenuItem| menu.addItem(item);
    let line = || menu.addItem(&NSMenuItem::separatorItem(mtm));
    let own = |item: &Retained<NSMenuItem>, role| {
        let found = with_role(items, role);
        if let Some((of, enabled)) = found {
            target.stand_for(item, of, enabled);
        }
        found.is_some()
    };

    let about =
        titled_item(&named("About %@"), Some(sel!(orderFrontStandardAboutPanel:)), "", none, mtm);
    let _has_its_own = own(&about, MenuRole::About);
    add(&about);
    line();
    let settings = system_item("Settings…", None, ",", COMMAND, mtm);
    if own(&settings, MenuRole::Settings) {
        add(&settings);
        line();
    }
    // (There is one menu of services, and it stays with the host.)
    if !guest {
        add(&services_item(native));
        line();
    }
    add(&titled_item(&named("Hide %@"), Some(sel!(hide:)), "h", COMMAND, mtm));
    let others = COMMAND | NSEventModifierFlags::Option;
    add(&system_item("Hide Others", Some(sel!(hideOtherApplications:)), "h", others, mtm));
    add(&system_item("Show All", Some(sel!(unhideAllApplications:)), "", none, mtm));
    line();
    let quit = titled_item(&named("Quit %@"), Some(sel!(terminate:)), "q", COMMAND, mtm);
    // (Under a dialog it can be chosen still, and shows the person that.)
    let _has_its_own = own(&quit, MenuRole::Quit);
    add(&quit);
    item
}

/// Does what the Edit menu's shortcut `event` does, where no menu did: the
/// application has an Edit menu of its own, which says nothing of a field's
/// text. Whether anybody did it.
pub(crate) fn edits(window: &NSWindow, event: &NSEvent) -> bool {
    let held = super::events::modifiers(event.modifierFlags());
    let KeyModifiers { shift, ctrl: false, alt: false, meta: true } = held else { return false };
    let action = match (super::keys::key_of(event), shift) {
        (KeyCode::Character('x' | 'X'), false) => sel!(cut:),
        (KeyCode::Character('c' | 'C'), false) => sel!(copy:),
        (KeyCode::Character('v' | 'V'), false) => sel!(paste:),
        (KeyCode::Character('a' | 'A'), false) => sel!(selectAll:),
        (KeyCode::Character('z' | 'Z'), false) => sel!(undo:),
        (KeyCode::Character('z' | 'Z'), true) => sel!(redo:),
        _ => return false,
    };
    // SAFETY: the action takes its sender, which may be nobody.
    window.firstResponder().is_some_and(|first| unsafe { first.tryToPerform_with(action, None) })
}
