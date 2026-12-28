//! Menu bars (`rustnative_core::MenuBar`) as GTK menus.
//!
//! A window's menu bar is a `GMenu` model shown by a `GtkPopoverMenuBar`
//! above the window's content — the menu bar every GTK 4 application
//! shows. Each selectable item is an action in the window's `rn` action
//! group: activating it (by pointer, keyboard, or assistive technology)
//! delivers `Event::MenuAction`, and a checkable item's action carries its
//! check state, so GTK draws it as a check item.
//!
//! A command-bound item follows its command's live declaration after every
//! change: its action is enabled while both the command and the item are, its
//! check state follows, and its shortcut is shown through the item's `accel`
//! attribute — which GTK only displays; the shortcut itself is handled with
//! the window's other command shortcuts (`gtk::input`).
//!
//! A disabled submenu still opens here; each item in it is disabled, so
//! nothing in it can be chosen.
//!
//! The menu bar is in the window: GTK 4 exports only an application-wide
//! menu to a global menu bar, and a Rust Native menu belongs to a window,
//! so `Capability::GlobalMenuBar` is not advertised.

use gtk::prelude::*;
use gtk::{gio, glib};
use rustnative_core::command::{CommandId, Shortcut};
use rustnative_core::{Event, KeyCode, MenuBar, MenuItem, NodeId, WindowId};

use super::backend::{Work, post};

/// The action group's prefix.
const GROUP: &str = "rn";

/// One selectable item.
struct Entry {
    #[cfg_attr(not(test), allow(dead_code, reason = "how tests find an item's action"))]
    item: NodeId,
    label: String,
    action: gio::SimpleAction,
    /// Whether the item itself and every submenu it is in are enabled: its
    /// command alone does not say.
    enabled: bool,
    command: Option<CommandId>,
    /// The menu the item is in, and its position there, so a changed
    /// shortcut can replace it.
    parent: gio::Menu,
    position: i32,
    /// The accelerator it shows.
    accel: Option<String>,
}

/// A window's realized menu bar.
pub(crate) struct WindowMenu {
    bar: gtk::PopoverMenuBar,
    entries: Vec<Entry>,
}

impl std::fmt::Debug for WindowMenu {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowMenu").field("items", &self.entries.len()).finish_non_exhaustive()
    }
}

/// `shortcut` as a GTK accelerator (`<Control>s`).
pub(crate) fn accelerator(shortcut: Shortcut) -> Option<String> {
    let key = match shortcut.key {
        KeyCode::Enter => "Return".to_owned(),
        KeyCode::Space => "space".to_owned(),
        KeyCode::Tab => "Tab".to_owned(),
        KeyCode::Escape => "Escape".to_owned(),
        KeyCode::Backspace => "BackSpace".to_owned(),
        KeyCode::ArrowLeft => "Left".to_owned(),
        KeyCode::ArrowRight => "Right".to_owned(),
        KeyCode::ArrowUp => "Up".to_owned(),
        KeyCode::ArrowDown => "Down".to_owned(),
        KeyCode::Delete => "Delete".to_owned(),
        KeyCode::Insert => "Insert".to_owned(),
        KeyCode::Home => "Home".to_owned(),
        KeyCode::End => "End".to_owned(),
        KeyCode::PageUp => "Page_Up".to_owned(),
        KeyCode::PageDown => "Page_Down".to_owned(),
        KeyCode::Function(number) => format!("F{number}"),
        KeyCode::Character(character) => {
            use glib::translate::FromGlib as _;
            let lower = character.to_lowercase().next().unwrap_or(character);
            let keyval = gtk::gdk::unicode_to_keyval(u32::from(lower));
            // SAFETY: a keyval is a plain number; any value is a valid `Key`
            // (an unknown one has no name, answered below).
            unsafe { gtk::gdk::Key::from_glib(keyval) }.name()?.to_string()
        }
        _ => return None,
    };
    let modifiers = shortcut.modifiers;
    let mut accel = String::new();
    for (held, name) in [
        (modifiers.ctrl, "<Control>"),
        (modifiers.shift, "<Shift>"),
        (modifiers.alt, "<Alt>"),
        (modifiers.meta, "<Super>"),
    ] {
        if held {
            accel.push_str(name);
        }
    }
    accel.push_str(&key);
    gtk::accelerator_parse(&accel).is_some().then_some(accel)
}

fn menu_item(label: &str, action: &str, accel: Option<&str>) -> gio::MenuItem {
    let label = crate::desktop::literal_label(label);
    let item = gio::MenuItem::new(Some(&label), Some(&format!("{GROUP}.{action}")));
    if let Some(accel) = accel {
        item.set_attribute_value("accel", Some(&accel.to_variant()));
    }
    item
}

fn append_submenu(menu: &gio::Menu, label: &str, submenu: &gio::Menu) {
    menu.append_submenu(Some(&crate::desktop::literal_label(label)), submenu);
}

/// Builds `items` into `menu`, adding each selectable item's action to
/// `group`. None is enabled unless the menu itself is `offered`.
fn fill(
    menu: &gio::Menu,
    items: &[MenuItem],
    offered: bool,
    window: WindowId,
    group: &gio::SimpleActionGroup,
    entries: &mut Vec<Entry>,
) {
    // A separator starts a new section: GTK draws a line between sections.
    let mut section = gio::Menu::new();
    let flush = |section: &mut gio::Menu| {
        if section.n_items() > 0 {
            menu.append_section(None, section);
            *section = gio::Menu::new();
        }
    };
    for item in items {
        if item.is_separator() {
            flush(&mut section);
            continue;
        }
        if item.is_submenu() {
            let submenu = gio::Menu::new();
            let offered = offered && item.is_enabled();
            fill(&submenu, item.children(), offered, window, group, entries);
            append_submenu(&section, item.label(), &submenu);
            continue;
        }
        let name = format!("item{}", entries.len());
        let action = match item.is_checked() {
            Some(checked) => gio::SimpleAction::new_stateful(&name, None, &checked.to_variant()),
            None => gio::SimpleAction::new(&name, None),
        };
        let enabled = offered && item.is_enabled();
        action.set_enabled(enabled);
        let id = item.id();
        action.connect_activate(crate::gtk::callbacks::callback!(
            "connect_activate",
            None,
            || (),
            move |_, _| {
                post(Work::Event(window, Event::MenuAction { window, item: id }));
            }
        ));
        // A checkable item's state changes only as the application says.
        action.connect_change_state(crate::gtk::callbacks::callback!(
            "connect_change_state",
            None,
            || (),
            move |_, _| {}
        ));
        group.add_action(&action);
        let position = section.n_items();
        section.append_item(&menu_item(item.label(), &name, None));
        entries.push(Entry {
            item: id,
            label: item.label().to_owned(),
            action,
            enabled,
            command: item.bound_command(),
            parent: section.clone(),
            position,
            accel: None,
        });
    }
    flush(&mut section);
}

impl WindowMenu {
    /// Builds `bar` for `window`, its actions installed on `host`.
    pub(crate) fn build(bar: &MenuBar, window: WindowId, host: &impl IsA<gtk::Widget>) -> Self {
        let model = gio::Menu::new();
        let group = gio::SimpleActionGroup::new();
        let mut entries = Vec::new();
        // Top-level items are the bar's own entries, not a section.
        for item in bar.items() {
            if item.is_submenu() {
                let submenu = gio::Menu::new();
                let offered = item.is_enabled();
                fill(&submenu, item.children(), offered, window, &group, &mut entries);
                append_submenu(&model, item.label(), &submenu);
            } else if !item.is_separator() {
                // A menu bar shows only menus: an action at the top level
                // opens a menu holding just itself.
                let submenu = gio::Menu::new();
                let alone = std::slice::from_ref(item);
                fill(&submenu, alone, true, window, &group, &mut entries);
                append_submenu(&model, item.label(), &submenu);
            }
        }
        host.insert_action_group(GROUP, Some(&group));
        Self { bar: gtk::PopoverMenuBar::from_model(Some(&model)), entries }
    }

    /// The menu bar widget.
    pub(crate) fn widget(&self) -> &gtk::PopoverMenuBar {
        &self.bar
    }

    /// Brings every command-bound item up to its command's declaration:
    /// `state(command)` is the command's enabled, checked, and shortcut
    /// (`None`: not declared, so disabled).
    pub(crate) fn refresh(
        &mut self,
        state: impl Fn(CommandId) -> Option<(bool, Option<bool>, Option<Shortcut>)>,
    ) {
        for entry in &mut self.entries {
            let Some(command) = entry.command else { continue };
            let (enabled, checked, shortcut) = state(command).unwrap_or((false, None, None));
            let enabled = enabled && entry.enabled;
            if entry.action.is_enabled() != enabled {
                entry.action.set_enabled(enabled);
            }
            if let Some(checked) = checked {
                if entry.action.state().and_then(|state| state.get::<bool>()) != Some(checked) {
                    entry.action.set_state(&checked.to_variant());
                }
            }
            let accel = shortcut.and_then(accelerator);
            if accel != entry.accel {
                // A model item cannot change; the shortcut's label is a new
                // item in the same place.
                let name = entry.action.name();
                entry.parent.remove(entry.position);
                entry
                    .parent
                    .insert_item(entry.position, &menu_item(&entry.label, &name, accel.as_deref()));
                entry.accel = accel;
            }
        }
    }

    /// The action for `item`, for tests.
    #[cfg(test)]
    pub(crate) fn action_of(&self, item: NodeId) -> Option<gio::SimpleAction> {
        self.entries.iter().find(|entry| entry.item == item).map(|entry| entry.action.clone())
    }

    /// The accelerator `item` shows, for tests.
    #[cfg(test)]
    pub(crate) fn accel_of(&self, item: NodeId) -> Option<String> {
        let entry = self.entries.iter().find(|entry| entry.item == item)?;
        entry
            .parent
            .item_attribute_value(entry.position, "accel", Some(glib::VariantTy::STRING))
            .and_then(|value| value.get::<String>())
    }
}

#[cfg(test)]
mod tests {
    use rustnative_core::KeyModifiers;

    use super::*;

    /// Every label in `menu`, its sections and submenus included.
    fn labels(menu: &gio::MenuModel) -> Vec<String> {
        (0..menu.n_items())
            .flat_map(|index| {
                let label = menu
                    .item_attribute_value(index, "label", Some(glib::VariantTy::STRING))
                    .and_then(|label| label.get::<String>());
                let below = ["section", "submenu"]
                    .into_iter()
                    .filter_map(|link| menu.item_link(index, link))
                    .flat_map(|menu| labels(&menu))
                    .collect::<Vec<_>>();
                label.into_iter().chain(below)
            })
            .collect()
    }

    // L6-F75
    #[test]
    fn an_underscore_in_a_label_is_shown_not_read_as_an_access_key() {
        super::super::testing::on_gtk(|| {
            const COMMAND: CommandId = CommandId::new("test.underscore");
            let bar = MenuBar::new([
                MenuItem::submenu(
                    "top",
                    "my_menu",
                    [
                        MenuItem::action("open", "snake_case.rs"),
                        MenuItem::submenu("more", "more_menu", [MenuItem::action("a", "a__b")]),
                        MenuItem::command("run", "run_it", COMMAND),
                    ],
                ),
                MenuItem::action("alone", "on_its_own"),
            ]);
            let host = gtk::Label::new(None);
            let mut menu = WindowMenu::build(&bar, WindowId::PRIMARY, &host);
            // A changed shortcut writes the item, and its label, again.
            let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
            menu.refresh(|_| {
                Some((true, None, Some(Shortcut::new(KeyCode::Character('R'), ctrl))))
            });
            let mut shown = labels(&menu.widget().menu_model().expect("a model"));
            shown.sort();
            assert_eq!(
                shown,
                [
                    "a____b",
                    "more__menu",
                    "my__menu",
                    "on__its__own",
                    "on__its__own",
                    "run__it",
                    "snake__case.rs",
                ]
            );
        });
    }

    #[test]
    fn shortcuts_become_gtk_accelerators() {
        super::super::testing::on_gtk(|| {
            let ctrl = KeyModifiers { ctrl: true, ..KeyModifiers::default() };
            let shift_ctrl = KeyModifiers { ctrl: true, shift: true, ..KeyModifiers::default() };
            assert_eq!(
                accelerator(Shortcut { key: KeyCode::Character('S'), modifiers: ctrl }).as_deref(),
                Some("<Control>s")
            );
            assert_eq!(
                accelerator(Shortcut {
                    key: KeyCode::Function(5),
                    modifiers: KeyModifiers::default()
                })
                .as_deref(),
                Some("F5")
            );
            assert_eq!(
                accelerator(Shortcut { key: KeyCode::Character('Z'), modifiers: shift_ctrl })
                    .as_deref(),
                Some("<Control><Shift>z")
            );
            assert_eq!(accelerator(Shortcut { key: KeyCode::Unknown(0), modifiers: ctrl }), None);
        });
    }
}
