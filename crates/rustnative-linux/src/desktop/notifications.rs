//! Desktop notifications over D-Bus.
//!
//! The notification server (`org.freedesktop.Notifications`, which every
//! desktop runs — GNOME Shell, Plasma, xfce4-notifyd, dunst, mako) is used
//! where one owns the name; inside a sandbox, where it is not reachable,
//! the Notification portal is. A click on the notification is reported
//! through `on_click` (`ActionInvoked` for the default action, on either).
//!
//! One subscription per signal serves every notification, for the life of
//! the process: a click may come long after the notification was shown. What
//! a click runs is kept until the notification closes, and of those no
//! server says closed, the last `CLICKS_KEPT` (L6-F32).

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use gio::prelude::*;

use super::held::{Held, Method, ask};

const SERVER: &str = "org.freedesktop.Notifications";
const SERVER_PATH: &str = "/org/freedesktop/Notifications";
const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_INTERFACE: &str = "org.freedesktop.portal.Notification";
/// The action a click on the notification itself invokes.
const DEFAULT_ACTION: &str = "default";
/// How many notifications' clicks are waited for at once.
const CLICKS_KEPT: usize = 256;
/// How long the server or the portal may take. A notification it shows after
/// that is closed again: its caller was told that it was not shown.
const LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Where a notification was delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivered {
    /// The notification server, which gave it this id.
    Server(u32),
    /// The Notification portal, under this id.
    Portal(String),
}

/// What each shown notification's click runs, oldest first.
#[derive(Default)]
struct Clicks {
    /// Never dropped while the thread lives: a dropped one unsubscribes.
    subscriptions: Vec<gio::SignalSubscription>,
    waiting: VecDeque<(Delivered, Rc<dyn Fn()>)>,
}

thread_local! {
    static CLICKS: RefCell<Clicks> = RefCell::default();
}

impl Clicks {
    fn keep(&mut self, id: Delivered, on_click: Rc<dyn Fn()>) {
        // A server that restarted counts its ids from the start again.
        self.waiting.retain(|(waiting, _)| *waiting != id);
        if self.waiting.len() == CLICKS_KEPT {
            self.waiting.pop_front();
        }
        self.waiting.push_back((id, on_click));
    }

    fn take(&mut self, id: &Delivered) -> Option<Rc<dyn Fn()>> {
        let at = self.waiting.iter().position(|(waiting, _)| waiting == id)?;
        self.waiting.remove(at).map(|(_, on_click)| on_click)
    }

    /// Listens for the clicks on `connection`, once.
    fn listen(&mut self, connection: &gio::DBusConnection) {
        if !self.subscriptions.is_empty() {
            return;
        }
        self.subscriptions.push(connection.subscribe_to_signal(
            Some(SERVER),
            Some(SERVER),
            None,
            Some(SERVER_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            crate::gtk::callbacks::callback!(
                @unbound "notification signal",
                None,
                || (),
                move |signal| match signal.signal_name {
                    "ActionInvoked" => {
                        if let Some((id, action)) = signal.parameters.get::<(u32, String)>() {
                            clicked(&Delivered::Server(id), &action);
                        }
                    }
                    "NotificationClosed" => {
                        if let Some((id, _)) = signal.parameters.get::<(u32, u32)>() {
                            let closed = Delivered::Server(id);
                            drop(CLICKS.with_borrow_mut(|clicks| clicks.take(&closed)));
                        }
                    }
                    _ => {}
                }
            ),
        ));
        self.subscriptions.push(connection.subscribe_to_signal(
            Some(PORTAL),
            Some(PORTAL_INTERFACE),
            Some("ActionInvoked"),
            Some(PORTAL_PATH),
            None,
            gio::DBusSignalFlags::NONE,
            crate::gtk::callbacks::callback!(
                @unbound "notification portal signal",
                None,
                || (),
                move |signal| {
                    let id = signal.parameters.child_value(0).get::<String>();
                    let action = signal.parameters.child_value(1).get::<String>();
                    if let (Some(id), Some(action)) = (id, action) {
                        clicked(&Delivered::Portal(id), &action);
                    }
                }
            ),
        ));
    }
}

/// The person invoked `action` of notification `id`.
fn clicked(id: &Delivered, action: &str) {
    if action != DEFAULT_ACTION {
        return;
    }
    // Taken first: what a click runs may show another notification.
    if let Some(on_click) = CLICKS.with_borrow_mut(|clicks| clicks.take(id)) {
        on_click();
    }
}

/// `body` as `server` shows it as written: escaped where it renders markup,
/// or does not say.
async fn literal_body(connection: &gio::DBusConnection, body: &str) -> String {
    let capabilities = connection
        .call_future(
            Some(SERVER),
            SERVER_PATH,
            SERVER,
            "GetCapabilities",
            None,
            None,
            gio::DBusCallFlags::NONE,
            1_000,
        )
        .await
        .ok()
        .and_then(|reply| reply.child_value(0).get::<Vec<String>>());
    if capabilities.is_some_and(|all| !all.iter().any(|one| one == "body-markup")) {
        body.to_owned()
    } else {
        glib::markup_escape_text(body).to_string()
    }
}

async fn has_owner(connection: &gio::DBusConnection, name: &str) -> bool {
    connection
        .call_future(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameHasOwner",
            Some(&(name,).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            1_000,
        )
        .await
        .ok()
        .and_then(|reply| reply.child_value(0).get::<bool>())
        .unwrap_or(false)
}

/// Shows a notification as `application`, calling `on_click` when the
/// person activates it.
///
/// # Errors
///
/// There is no session bus, or neither a notification server nor the
/// portal accepted it.
pub async fn notify(
    application: &str,
    title: &str,
    body: &str,
    on_click: Option<Box<dyn Fn()>>,
) -> Result<Delivered, String> {
    let connection =
        gio::bus_get_future(gio::BusType::Session).await.map_err(|error| error.to_string())?;
    let on_click: Option<Rc<dyn Fn()>> = on_click.map(Rc::from);
    if on_click.is_some() {
        CLICKS.with_borrow_mut(|clicks| clicks.listen(&connection));
    }
    let kept = |id: &Delivered| {
        if let Some(on_click) = &on_click {
            CLICKS.with_borrow_mut(|clicks| clicks.keep(id.clone(), Rc::clone(on_click)));
        }
    };
    if has_owner(&connection, SERVER).await {
        let actions: Vec<String> = if on_click.is_some() {
            vec![DEFAULT_ACTION.into(), "Open".into()]
        } else {
            Vec::new()
        };
        let body = literal_body(&connection, body).await;
        let hints: HashMap<String, glib::Variant> = HashMap::new();
        let arguments = (application, 0_u32, "", title, body, actions, hints, -1_i32).to_variant();
        let bus = connection.clone();
        let (id, shown) = ask(
            &connection,
            Method { service: SERVER, path: SERVER_PATH, interface: SERVER, name: "Notify" },
            &arguments,
            LIMIT,
            move |reply| {
                let id = reply.child_value(0).get::<u32>()?;
                let close = Method {
                    service: SERVER,
                    path: SERVER_PATH,
                    interface: SERVER,
                    name: "CloseNotification",
                };
                Some((id, Held::by_call(&bus, close, Some(&(id,).to_variant()))))
            },
        )
        .await?;
        shown.keep();
        let id = Delivered::Server(id);
        kept(&id);
        return Ok(id);
    }
    let id = format!("rustnative-{}", glib::monotonic_time());
    let mut notification: HashMap<String, glib::Variant> = HashMap::new();
    notification.insert("title".into(), title.to_variant());
    notification.insert("body".into(), body.to_variant());
    if on_click.is_some() {
        notification.insert("default-action".into(), DEFAULT_ACTION.to_variant());
    }
    let method =
        |name| Method { service: PORTAL, path: PORTAL_PATH, interface: PORTAL_INTERFACE, name };
    let (bus, name) = (connection.clone(), id.clone());
    let remove = method("RemoveNotification");
    let shown = ask(
        &connection,
        method("AddNotification"),
        &(id.as_str(), notification).to_variant(),
        LIMIT,
        move |_| Some(Held::by_call(&bus, remove, Some(&(name,).to_variant()))),
    )
    .await
    .map_err(|error| format!("no notification server, and the portal refused: {error}"))?;
    shown.keep();
    let id = Delivered::Portal(id);
    kept(&id);
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    // L6-F32
    #[test]
    fn clicks_are_kept_until_closed_and_no_more_than_the_cap() {
        let mut clicks = Clicks::default();
        let alive = Rc::new(());
        let on_click = || {
            let alive = Rc::clone(&alive);
            Rc::new(move || drop(Rc::clone(&alive))) as Rc<dyn Fn()>
        };
        for id in 0..1_000 {
            clicks.keep(Delivered::Server(id), on_click());
        }
        assert_eq!(clicks.waiting.len(), CLICKS_KEPT);
        assert_eq!(Rc::strong_count(&alive), CLICKS_KEPT + 1, "the rest are freed");
        assert!(clicks.take(&Delivered::Server(0)).is_none(), "the oldest went");
        assert!(clicks.take(&Delivered::Server(999)).is_some());
        clicks.keep(Delivered::Server(998), on_click());
        assert_eq!(clicks.waiting.len(), CLICKS_KEPT - 1, "an id used again replaces its own");
    }
}
