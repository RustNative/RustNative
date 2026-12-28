//! The tray icon: a StatusNotifierItem (the freedesktop successor to the
//! XEmbed system tray, shown by Plasma, GNOME with the AppIndicator
//! extension Ubuntu ships, xfce4-panel, waybar, and others) with its menu
//! exported over `com.canonical.dbusmenu`.
//!
//! The item is registered with the `StatusNotifierWatcher`; a desktop with
//! no watcher shows no tray, and the capability is not advertised there.
//! A click on the icon arrives as the `Activate` method, a menu choice as
//! the menu's `Event` method with `clicked`, or in an `EventGroup`, by which
//! a host may send several events at once (dbusmenu version 3).
//!
//! # Migration note (2026-12, `U20c`)
//!
//! [`Tray::show`] takes a last argument, `refused`, and no longer waits for
//! the tray host. That no host took the icon was the error it returned; now
//! `refused` hears it, after `show` has returned `Ok`. Move what handled that
//! error there, or pass `|_| {}` to go without. What it still returns as an
//! error is a missing session bus, or objects that cannot be served on it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use gio::prelude::*;

use super::DesktopError;
use super::held::Held;

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM_INTERFACE: &str = "org.kde.StatusNotifierItem";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_INTERFACE: &str = "com.canonical.dbusmenu";
const MENU_PATH: &str = "/StatusNotifierItem/Menu";

const ITEM_XML: &str = r#"<node><interface name="org.kde.StatusNotifierItem">
  <property name="Category" type="s" access="read"/>
  <property name="Id" type="s" access="read"/>
  <property name="Title" type="s" access="read"/>
  <property name="Status" type="s" access="read"/>
  <property name="IconName" type="s" access="read"/>
  <property name="ToolTip" type="(sa(iiay)ss)" access="read"/>
  <property name="ItemIsMenu" type="b" access="read"/>
  <property name="Menu" type="o" access="read"/>
  <method name="Activate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
  <method name="SecondaryActivate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
  <method name="ContextMenu"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
  <method name="Scroll"><arg type="i" direction="in"/><arg type="s" direction="in"/></method>
  <signal name="NewTitle"/>
  <signal name="NewToolTip"/>
  <signal name="NewStatus"><arg type="s"/></signal>
</interface></node>"#;

const MENU_XML: &str = r#"<node><interface name="com.canonical.dbusmenu">
  <property name="Version" type="u" access="read"/>
  <property name="TextDirection" type="s" access="read"/>
  <property name="Status" type="s" access="read"/>
  <property name="IconThemePath" type="as" access="read"/>
  <method name="GetLayout"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="as" direction="in"/>
    <arg type="u" direction="out"/><arg type="(ia{sv}av)" direction="out"/></method>
  <method name="GetGroupProperties"><arg type="ai" direction="in"/><arg type="as" direction="in"/><arg type="a(ia{sv})" direction="out"/></method>
  <method name="GetProperty"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
  <method name="Event"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="in"/><arg type="u" direction="in"/></method>
  <method name="EventGroup"><arg type="a(isvu)" direction="in"/><arg type="ai" direction="out"/></method>
  <method name="AboutToShow"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
  <method name="AboutToShowGroup"><arg type="ai" direction="in"/><arg type="ai" direction="out"/><arg type="ai" direction="out"/></method>
  <signal name="LayoutUpdated"><arg type="u"/><arg type="i"/></signal>
  <signal name="ItemsPropertiesUpdated"><arg type="a(ia{sv})"/><arg type="a(ias)"/></signal>
</interface></node>"#;

/// Whether a tray host (a `StatusNotifierWatcher`) runs on the session bus.
/// The bus itself answers, not the host: this is asked before a run shows its
/// first window, and waits a second at most.
#[must_use]
pub fn available() -> bool {
    let Ok(connection) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return false;
    };
    connection
        .call_sync(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameHasOwner",
            Some(&(WATCHER,).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            1_000,
            gio::Cancellable::NONE,
        )
        .ok()
        .and_then(|reply| reply.child_value(0).get::<bool>())
        .unwrap_or(false)
}

/// What the icon shows.
#[derive(Debug, Default)]
struct State {
    id: String,
    tooltip: String,
    icon: String,
    /// The menu: (id, label) per entry; dbusmenu ids are index + 1.
    menu: Vec<(String, String)>,
    revision: u32,
}

/// A shown tray icon; dropping it removes it.
pub struct Tray {
    connection: gio::DBusConnection,
    state: Rc<RefCell<State>>,
    name: String,
    /// Gone with the icon: what is still being asked for it stops.
    _shown: Rc<()>,
    /// Given up first: it is what tells the host that the item is gone.
    _owned: Held,
    _objects: Vec<Held>,
}

impl std::fmt::Debug for Tray {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tray").field("name", &self.name).finish_non_exhaustive()
    }
}

fn menu_item(
    id: i32,
    properties: HashMap<String, glib::Variant>,
    children: Vec<glib::Variant>,
) -> glib::Variant {
    (id, properties, children).to_variant()
}

fn layout(state: &State) -> glib::Variant {
    let children = state
        .menu
        .iter()
        .enumerate()
        .map(|(index, (_, label))| {
            let properties = HashMap::from([
                ("label".to_owned(), super::literal_label(label).to_variant()),
                ("enabled".to_owned(), true.to_variant()),
            ]);
            glib::Variant::from_variant(&menu_item(
                i32::try_from(index + 1).unwrap_or(i32::MAX),
                properties,
                Vec::new(),
            ))
        })
        .collect();
    let root = HashMap::from([("children-display".to_owned(), "submenu".to_variant())]);
    menu_item(0, root, children)
}

/// The action of the entry of `state`'s menu that `event` of a host chooses:
/// a click on one that is there.
fn choice(state: &State, id: i32, event: &str) -> Option<String> {
    let index = usize::try_from(id).ok()?.checked_sub(1)?;
    let (action, _) = state.menu.get(index)?;
    (event == "clicked").then(|| action.clone())
}

/// How long the bus, and the tray host, may take to answer.
const ANSWER_MILLIS: i32 = 2_000;

/// Takes the item's `name` on the bus and tells the tray host of it, for as
/// long as the icon is `shown`.
async fn register(
    connection: &gio::DBusConnection,
    name: &str,
    shown: &Weak<()>,
) -> Result<(), DesktopError> {
    // Dropped before it was asked for: the name was given back already.
    if shown.strong_count() == 0 {
        return Ok(());
    }
    let request = connection
        .call_future(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "RequestName",
            Some(&(name, 4_u32).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            ANSWER_MILLIS,
        )
        .await
        .ok()
        .and_then(|reply| reply.child_value(0).get::<u32>());
    if !matches!(request, Some(1 | 4)) {
        return Err(DesktopError::TrayNameTaken);
    }
    if shown.strong_count() == 0 {
        return Ok(());
    }
    connection
        .call_future(
            Some(WATCHER),
            WATCHER_PATH,
            WATCHER,
            "RegisterStatusNotifierItem",
            Some(&(name,).to_variant()),
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            ANSWER_MILLIS,
        )
        .await
        .map(drop)
        .map_err(DesktopError::NoTrayHost)
}

impl Tray {
    /// Shows a tray icon for application `id` (icon `icon`, a theme icon
    /// name) with `tooltip` and `menu`; `action` hears `"activate"` for a
    /// click on the icon and an item's id for a menu choice. Runs on the
    /// thread whose context delivers `action`.
    ///
    /// It does not wait for the tray host, which is another process: the
    /// icon is there once the host has taken it, and `refused` hears why if
    /// none did. It is not called for an icon that was dropped by then.
    ///
    /// # Errors
    ///
    /// No session bus, or the icon's objects cannot be served on it.
    pub fn show(
        id: &str,
        icon: &str,
        tooltip: &str,
        menu: Vec<(String, String)>,
        action: impl Fn(String) + 'static,
        refused: impl FnOnce(DesktopError) + 'static,
    ) -> Result<Self, DesktopError> {
        // The process's one connection, which the run made as it started
        // (`SettingsPortal::connect`): nothing is waited for here.
        let connection = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
        let state = Rc::new(RefCell::new(State {
            id: id.to_owned(),
            tooltip: tooltip.to_owned(),
            icon: icon.to_owned(),
            menu,
            revision: 1,
        }));
        let action: Rc<dyn Fn(String)> = Rc::new(action);
        let mut objects = Vec::new();

        let item = gio::DBusNodeInfo::for_xml(ITEM_XML)?;
        let item = item.lookup_interface(ITEM_INTERFACE).ok_or(DesktopError::UnexpectedAnswer)?;
        let (properties, activate) = (Rc::clone(&state), Rc::clone(&action));
        objects.push(Held::object(
            &connection,
            connection
                .register_object(ITEM_PATH, &item)
                .method_call(crate::gtk::callbacks::dbus_method!(
                    "tray item method",
                    move |method, _, invocation| {
                        if method == "Activate" || method == "SecondaryActivate" {
                            activate(rustnative_core::surfaces::ACTIVATE.to_owned());
                        }
                        invocation.return_value(None);
                    }
                ))
                .property(crate::gtk::callbacks::callback!(
                    "tray item property",
                    None,
                    || ().to_variant(),
                    move |_, _, _, _, property| {
                        let state = properties.borrow();
                        match property {
                            "Category" => "ApplicationStatus".to_variant(),
                            "Id" => state.id.to_variant(),
                            "Title" => state.tooltip.to_variant(),
                            "Status" => "Active".to_variant(),
                            "IconName" => state.icon.to_variant(),
                            "ToolTip" => (
                                String::new(),
                                Vec::<(i32, i32, Vec<u8>)>::new(),
                                state.tooltip.clone(),
                                String::new(),
                            )
                                .to_variant(),
                            "ItemIsMenu" => false.to_variant(),
                            "Menu" => glib::variant::ObjectPath::try_from(MENU_PATH)
                                .map_or_else(|_| "/".to_variant(), |path| path.to_variant()),
                            _ => ().to_variant(),
                        }
                    }
                ))
                .build()?,
        ));

        let menu = gio::DBusNodeInfo::for_xml(MENU_XML)?;
        let menu = menu.lookup_interface(MENU_INTERFACE).ok_or(DesktopError::UnexpectedAnswer)?;
        let (calls, chosen) = (Rc::clone(&state), Rc::clone(&action));
        objects.push(Held::object(
            &connection,
            connection
                .register_object(MENU_PATH, &menu)
                .method_call(crate::gtk::callbacks::dbus_method!(
                    "tray menu method",
                    move |method, parameters, invocation| {
                        let mut picked = Vec::new();
                        let state = calls.borrow();
                        let reply = match method {
                            "GetLayout" => Some(glib::Variant::tuple_from_iter([
                                state.revision.to_variant(),
                                layout(&state),
                            ])),
                            "GetGroupProperties" => {
                                let ids =
                                    parameters.child_value(0).get::<Vec<i32>>().unwrap_or_default();
                                let groups: Vec<(i32, HashMap<String, glib::Variant>)> = ids
                                    .into_iter()
                                    .filter_map(|id| {
                                        let (_, label) = state
                                            .menu
                                            .get(usize::try_from(id).ok()?.checked_sub(1)?)?;
                                        Some((
                                            id,
                                            HashMap::from([(
                                                "label".to_owned(),
                                                super::literal_label(label).to_variant(),
                                            )]),
                                        ))
                                    })
                                    .collect();
                                Some((groups,).to_variant())
                            }
                            "GetProperty" => {
                                Some((glib::Variant::from_variant(&"".to_variant()),).to_variant())
                            }
                            "Event" => {
                                let (id, event) = (
                                    parameters.child_value(0).get::<i32>(),
                                    parameters.child_value(1).get::<String>(),
                                );
                                if let (Some(id), Some(event)) = (id, event) {
                                    picked.extend(choice(&state, id, &event));
                                }
                                None
                            }
                            // Answered with the entries there are none of.
                            "EventGroup" => {
                                let events = parameters
                                    .child_value(0)
                                    .get::<Vec<(i32, String, glib::Variant, u32)>>()
                                    .unwrap_or_default();
                                let mut unknown = Vec::new();
                                for (id, event, _, _) in &events {
                                    let known = usize::try_from(*id)
                                        .is_ok_and(|index| index <= state.menu.len());
                                    if !known {
                                        unknown.push(*id);
                                    }
                                    picked.extend(choice(&state, *id, event));
                                }
                                Some((unknown,).to_variant())
                            }
                            "AboutToShow" => Some((false,).to_variant()),
                            "AboutToShowGroup" => {
                                Some((Vec::<i32>::new(), Vec::<i32>::new()).to_variant())
                            }
                            _ => None,
                        };
                        // The choice runs at once, and may change this menu:
                        // with the call answered and the menu not borrowed.
                        drop(state);
                        invocation.return_value(reply.as_ref());
                        for item in picked {
                            let chosen = Rc::clone(&chosen);
                            glib::MainContext::ref_thread_default().invoke_local(
                                crate::gtk::callbacks::callback!(
                                    "tray menu choice",
                                    None,
                                    || (),
                                    move || chosen(item)
                                ),
                            );
                        }
                    }
                ))
                .property(crate::gtk::callbacks::callback!(
                    "tray menu property",
                    None,
                    || Vec::<String>::new().to_variant(),
                    move |_, _, _, _, property| match property {
                        "Version" => 3_u32.to_variant(),
                        "TextDirection" => "ltr".to_variant(),
                        "Status" => "normal".to_variant(),
                        _ => Vec::<String>::new().to_variant(),
                    }
                ))
                .build()?,
        ));

        let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        // Owned from here on: the bus grants the name while nobody waits.
        let owned = Held::name(&connection, &name);
        let shown = Rc::new(());
        let (bus, item, still) = (connection.clone(), name.clone(), Rc::downgrade(&shown));
        glib::MainContext::ref_thread_default().spawn_local(async move {
            if let Err(reason) = register(&bus, &item, &still).await {
                if still.strong_count() > 0 {
                    refused(reason);
                }
            }
        });
        Ok(Self { connection, state, name, _shown: shown, _owned: owned, _objects: objects })
    }

    /// Updates the tooltip and menu.
    pub fn update(&self, tooltip: &str, menu: Vec<(String, String)>) {
        let revision = {
            let mut state = self.state.borrow_mut();
            tooltip.clone_into(&mut state.tooltip);
            state.menu = menu;
            state.revision += 1;
            state.revision
        };
        for (path, interface, signal, parameters) in [
            (ITEM_PATH, ITEM_INTERFACE, "NewToolTip", None),
            (ITEM_PATH, ITEM_INTERFACE, "NewTitle", None),
            (MENU_PATH, MENU_INTERFACE, "LayoutUpdated", Some((revision, 0_i32).to_variant())),
        ] {
            crate::gtk::best_effort(
                self.connection.emit_signal(None, path, interface, signal, parameters.as_ref()),
                "telling the tray host of a change",
                "it shows the icon as it was",
            );
        }
    }
}

/// Progress on the application's launcher icon, through the Unity
/// `LauncherEntry` API, which Plasma's task manager, Ubuntu's dock, and
/// Dash to Dock show; `None` hides it. `app_id` names the application's
/// desktop entry (`<app_id>.desktop`).
pub fn set_progress(app_id: &str, progress: Option<f32>) {
    let Ok(connection) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return;
    };
    let mut properties: HashMap<String, glib::Variant> = HashMap::new();
    properties.insert("progress".into(), f64::from(progress.unwrap_or(0.0)).to_variant());
    properties.insert("progress-visible".into(), progress.is_some().to_variant());
    let uri = format!("application://{app_id}.desktop");
    let path = format!(
        "/com/canonical/unity/launcherentry/{}",
        glib::compute_checksum_for_string(glib::ChecksumType::Md5, &uri).unwrap_or_default()
    );
    crate::gtk::best_effort(
        connection.emit_signal(
            None,
            &path,
            "com.canonical.Unity.LauncherEntry",
            "Update",
            Some(&(uri, properties).to_variant()),
        ),
        "showing progress on the launcher icon",
        "it shows the last one",
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::fake_bus::{FakeService, Object};

    /// Held by each test that shows an icon: a process has one, by its id.
    static ONE_ICON: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Waits until `watcher`, the tray host, was told of the icon.
    fn told(watcher: &FakeService) {
        crate::gtk::testing::pump_until(
            "the tray host to be told",
            std::time::Duration::from_secs(5),
            || !watcher.calls_to("RegisterStatusNotifierItem").is_empty(),
        );
    }

    #[test]
    fn the_icon_registers_and_its_menu_and_clicks_come_back() {
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            crate::skip::skip("no session bus (run under tools/linux-session.sh)");
            return;
        }
        let _one = ONE_ICON.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let context = glib::MainContext::new();
        context
            .with_thread_default(|| {
                let xml = r#"<node><interface name="org.kde.StatusNotifierWatcher">
                    <method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method>
                    </interface></node>"#;
                let watcher = FakeService::start(
                    WATCHER,
                    vec![Object { path: WATCHER_PATH.into(), xml: xml.into(), handler: std::sync::Arc::new(|_, _| Ok(().to_variant())) }],
                );
                assert!(available());
                let heard = Rc::new(RefCell::new(Vec::new()));
                let log = Rc::clone(&heard);
                let tray = Tray::show(
                    "notes",
                    "accessories-text-editor",
                    "Notes",
                    vec![("new".into(), "New note_1".into()), ("quit".into(), "Quit".into())],
                    move |action| log.borrow_mut().push(action),
                    |reason| panic!("{reason}"),
                )
                .expect("shown");
                let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while watcher.calls_to("RegisterStatusNotifierItem").is_empty() {
                    assert!(std::time::Instant::now() < until, "the host was not told");
                    if !context.iteration(false) {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                }
                let registered = watcher.calls_to("RegisterStatusNotifierItem");
                assert_eq!(registered[0].parameters.get::<(String,)>().map(|(name,)| name), Some(tray.name.clone()));

                // The host's side, from a connection of its own.
                let address = gio::dbus_address_get_for_bus_sync(gio::BusType::Session, gio::Cancellable::NONE).expect("an address");
                let host = gio::DBusConnection::for_address_sync(
                    &address,
                    gio::DBusConnectionFlags::AUTHENTICATION_CLIENT | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
                    None,
                    gio::Cancellable::NONE,
                )
                .expect("a host connection");
                let name = tray.name.clone();
                let ask = move |path: &str, interface: &str, method: &str, arguments: glib::Variant| {
                    let (host, name, path, interface, method) =
                        (host.clone(), name.clone(), path.to_owned(), interface.to_owned(), method.to_owned());
                    // Called from another thread so this one can serve it.
                    std::thread::spawn(move || {
                        host.call_sync(Some(&name), &path, &interface, &method, Some(&arguments), None, gio::DBusCallFlags::NONE, 5_000, gio::Cancellable::NONE)
                            .map_err(|error| error.to_string())
                    })
                };
                let wait = |call: std::thread::JoinHandle<Result<glib::Variant, String>>| {
                    while !call.is_finished() {
                        context.iteration(false);
                    }
                    call.join().expect("the call").expect("answered")
                };
                let tooltip = wait(ask(ITEM_PATH, "org.freedesktop.DBus.Properties", "Get", (ITEM_INTERFACE, "ToolTip").to_variant()));
                assert!(format!("{tooltip:?}").contains("Notes"), "{tooltip:?}");
                let menu_layout = wait(ask(MENU_PATH, MENU_INTERFACE, "GetLayout", (0_i32, -1_i32, Vec::<String>::new()).to_variant()));
                // L6-F75: `_` is an access key to the host, `__` an underscore.
                assert!(format!("{menu_layout:?}").contains("New note__1"), "{menu_layout:?}");
                let group = wait(ask(MENU_PATH, MENU_INTERFACE, "GetGroupProperties", (vec![1_i32], Vec::<String>::new()).to_variant()));
                assert!(format!("{group:?}").contains("New note__1"), "{group:?}");
                wait(ask(ITEM_PATH, ITEM_INTERFACE, "Activate", (0_i32, 0_i32).to_variant()));
                wait(ask(MENU_PATH, MENU_INTERFACE, "Event", (2_i32, "clicked", glib::Variant::from_variant(&0_i32.to_variant()), 0_u32).to_variant()));
                let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while heard.borrow().len() < 2 {
                    assert!(std::time::Instant::now() < until, "the actions were not heard");
                    if !context.iteration(false) {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                }
                assert_eq!(*heard.borrow(), ["activate", "quit"]);
                tray.update("Notes (2)", vec![("new".into(), "New note".into())]);
                let updated = wait(ask(MENU_PATH, MENU_INTERFACE, "GetLayout", (0_i32, -1_i32, Vec::<String>::new()).to_variant()));
                assert!(!format!("{updated:?}").contains("Quit"), "{updated:?}");
            })
            .expect("a free context");
    }

    // Review A7: "Pause" turns into "Resume" as it is chosen.
    #[test]
    fn a_menu_choice_may_change_the_menu_it_was_chosen_from() {
        let _one = ONE_ICON.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::gtk::testing::on_gtk(|| {
            let xml = r#"<node><interface name="org.kde.StatusNotifierWatcher">
                <method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method>
                </interface></node>"#;
            let watcher = FakeService::start(
                WATCHER,
                vec![Object {
                    path: WATCHER_PATH.into(),
                    xml: xml.into(),
                    handler: std::sync::Arc::new(|_, _| Ok(().to_variant())),
                }],
            );
            let shown: Rc<RefCell<Option<Tray>>> = Rc::default();
            let chosen = Rc::new(RefCell::new(Vec::new()));
            let (tray, log) = (Rc::clone(&shown), Rc::clone(&chosen));
            let menu = |label: &str| vec![("pause".to_owned(), label.to_owned())];
            let updated = menu("Resume");
            let action = move |action| {
                if let Some(tray) = &*tray.borrow() {
                    tray.update("Paused", updated.clone());
                }
                log.borrow_mut().push(action);
            };
            let made = Tray::show("player", "media", "Player", menu("Pause"), action, |reason| {
                panic!("{reason}")
            })
            .expect("shown");
            told(&watcher);
            let state = Rc::clone(&made.state);
            let name = made.name.clone();
            shown.replace(Some(made));

            // The host's side, on a thread, so that this one can serve it.
            let host = std::thread::spawn(move || {
                let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
                    .expect("a session bus");
                let nothing = glib::Variant::from_variant(&0_i32.to_variant());
                bus.call_sync(
                    Some(&name),
                    MENU_PATH,
                    MENU_INTERFACE,
                    "Event",
                    Some(&(1_i32, "clicked", nothing, 0_u32).to_variant()),
                    None,
                    gio::DBusCallFlags::NONE,
                    5_000,
                    gio::Cancellable::NONE,
                )
                .map(|_| ())
                .map_err(|error| error.to_string())
            });
            crate::gtk::testing::pump_until(
                "the host's call",
                std::time::Duration::from_secs(10),
                || host.is_finished(),
            );
            assert_eq!(host.join().expect("the host"), Ok(()));
            assert_eq!(*chosen.borrow(), ["pause"], "the choice ran to its end");
            assert_eq!(state.borrow().menu, menu("Resume"));
            drop(shown.take());
        });
    }

    // The window's thread waited two seconds for a tray host that hangs, and
    // as long again for the bus.
    #[test]
    fn a_tray_host_that_hangs_or_refuses_holds_up_nothing() {
        let _one = ONE_ICON.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::gtk::testing::on_gtk(|| {
            let xml = r#"<node><interface name="org.kde.StatusNotifierWatcher">
                <method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method>
                </interface></node>"#;
            let mut watcher = FakeService::start(
                WATCHER,
                vec![Object {
                    path: WATCHER_PATH.into(),
                    xml: xml.into(),
                    handler: std::sync::Arc::new(|_, _| {
                        crate::desktop::fake_bus::hold();
                        Err("no room".to_owned())
                    }),
                }],
            );
            let refusals = Rc::new(RefCell::new(Vec::new()));
            let show = |label: &str| {
                let refusals = Rc::clone(&refusals);
                Tray::show(
                    "notes",
                    "notes",
                    label,
                    Vec::new(),
                    |_| (),
                    move |reason| {
                        refusals.borrow_mut().push(reason);
                    },
                )
                .expect("on the bus")
            };
            // Never asked for: taken back in the same turn of the loop.
            let started = std::time::Instant::now();
            drop(show("Gone at once"));
            let tray = show("Notes");
            let took = started.elapsed();
            assert!(took < std::time::Duration::from_millis(500), "{took:?}");
            // Its menu changes while the host still thinks.
            tray.update("Notes (2)", Vec::new());
            crate::gtk::testing::pump_for(std::time::Duration::from_millis(200));
            assert!(refusals.borrow().is_empty(), "{refusals:?}");
            watcher.release();
            crate::gtk::testing::pump_until(
                "the refusal",
                std::time::Duration::from_secs(5),
                || !refusals.borrow().is_empty(),
            );
            assert!(refusals.borrow()[0].to_string().contains("no room"), "{refusals:?}");
            assert_eq!(watcher.calls_to("RegisterStatusNotifierItem").len(), 1);
            let bus = tray.connection.clone();
            let name = tray.name.clone();
            drop(tray);
            // One taken back before its name was asked for leaves none behind.
            drop(show("Gone at once"));
            crate::gtk::testing::pump_for(std::time::Duration::from_millis(200));
            let owned = bus.call_sync(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "NameHasOwner",
                Some(&(name,).to_variant()),
                None,
                gio::DBusCallFlags::NONE,
                1_000,
                gio::Cancellable::NONE,
            );
            let owned = owned.expect("the bus answers").child_value(0).get::<bool>();
            assert_eq!(owned, Some(false));
        });
    }

    // Several events at once: they were answered as taken, and dropped.
    #[test]
    fn a_menu_choice_sent_in_a_group_of_events_is_heard() {
        let _one = ONE_ICON.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::gtk::testing::on_gtk(|| {
            let xml = r#"<node><interface name="org.kde.StatusNotifierWatcher">
                <method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method>
                </interface></node>"#;
            let watcher = FakeService::start(
                WATCHER,
                vec![Object {
                    path: WATCHER_PATH.into(),
                    xml: xml.into(),
                    handler: std::sync::Arc::new(|_, _| Ok(().to_variant())),
                }],
            );
            let chosen = Rc::new(RefCell::new(Vec::new()));
            let log = Rc::clone(&chosen);
            let menu = ["new", "quit"].map(|item| (item.to_owned(), item.to_owned())).to_vec();
            let action = move |action| log.borrow_mut().push(action);
            let tray =
                Tray::show("notes", "notes", "Notes", menu, action, |reason| panic!("{reason}"))
                    .expect("shown");
            told(&watcher);
            let name = tray.name.clone();
            // The host's side, on a thread, so that this one can serve it.
            let host = std::thread::spawn(move || {
                let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
                    .expect("a session bus");
                let event = |id: i32, event: &'static str| {
                    (id, event, glib::Variant::from_variant(&0_i32.to_variant()), 0_u32)
                };
                // The menu itself (0) closes, one entry is only pointed at,
                // one is chosen, and one is gone by now.
                let events = vec![
                    event(1, "hovered"),
                    event(2, "clicked"),
                    event(0, "closed"),
                    event(7, "clicked"),
                ];
                bus.call_sync(
                    Some(&name),
                    MENU_PATH,
                    MENU_INTERFACE,
                    "EventGroup",
                    Some(&(events,).to_variant()),
                    None,
                    gio::DBusCallFlags::NONE,
                    5_000,
                    gio::Cancellable::NONE,
                )
                .map(|reply| reply.child_value(0).get::<Vec<i32>>())
                .map_err(|error| error.to_string())
            });
            crate::gtk::testing::pump_until(
                "the host's call",
                std::time::Duration::from_secs(10),
                || host.is_finished(),
            );
            assert_eq!(host.join().expect("the host"), Ok(Some(vec![7])), "none of them is 7");
            crate::gtk::testing::pump_for(std::time::Duration::from_millis(50));
            assert_eq!(*chosen.borrow(), ["quit"], "the one choice among them");
            drop(tray);
        });
    }

    #[test]
    fn progress_reaches_the_launcher_entry() {
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            crate::skip::skip("no session bus (run under tools/linux-session.sh)");
            return;
        }
        let context = glib::MainContext::new();
        context
            .with_thread_default(|| {
                let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
                    .expect("a session bus");
                let heard = Rc::new(RefCell::new(Vec::new()));
                let log = Rc::clone(&heard);
                let _listening = bus.subscribe_to_signal(
                    None,
                    Some("com.canonical.Unity.LauncherEntry"),
                    Some("Update"),
                    None,
                    None,
                    gio::DBusSignalFlags::NONE,
                    crate::gtk::callbacks::callback!(
                        @unbound "launcher entry",
                        None,
                        || (),
                        move |signal| log.borrow_mut().push(signal.parameters.print(false).to_string())
                    ),
                );
                set_progress("dev.rustnative.Progress", Some(0.5));
                set_progress("dev.rustnative.Progress", None);
                let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while heard.borrow().len() < 2 {
                    assert!(std::time::Instant::now() < until, "no Update: {heard:?}");
                    if !context.iteration(false) {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                }
                let heard = heard.borrow();
                assert!(heard[0].contains("application://dev.rustnative.Progress.desktop"), "{heard:?}");
                assert!(heard[0].contains("0.5") && heard[0].contains("true"), "{heard:?}");
                assert!(heard[1].contains("false"), "hidden again: {heard:?}");
            })
            .expect("a free context");
    }
}
