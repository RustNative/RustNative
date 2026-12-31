//! The XDG desktop portals' request protocol: a portal method that needs
//! the person's answer returns a `Request` object, and the answer arrives
//! later as that object's `Response` signal.
//!
//! The request's path is predictable from the caller's unique name and a
//! `handle_token` it chooses, so the signal is subscribed to before the
//! call — the answer can never arrive unheard. A portal that answers with
//! another path is listened to there too.
//!
//! The person may take as long as they like, so there is no deadline; what
//! ends a request besides an answer is the portal leaving the bus, which is
//! an error, and the caller dropping it, which closes the portal's dialog
//! (L6-F52).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use gio::prelude::*;

use super::DesktopError;
use super::held::{Held, Method, ask};

/// The portal service.
pub const PORTAL: &str = "org.freedesktop.portal.Desktop";
/// Its object.
pub const PATH: &str = "/org/freedesktop/portal/desktop";

/// How the person answered a request.
#[derive(Debug, Clone, PartialEq)]
pub enum Response {
    /// Granted, with the portal's results.
    Granted(HashMap<String, glib::Variant>),
    /// The person refused.
    Denied,
    /// The request ended some other way (closed, failed).
    Ended,
}

/// Whether this process runs inside a sandbox the portals mediate
/// (Flatpak, Snap).
#[must_use]
pub fn sandboxed() -> bool {
    std::path::Path::new("/.flatpak-info").exists() || std::env::var_os("SNAP").is_some()
}

/// A fresh `handle_token` (or `session_handle_token`).
pub(crate) fn token() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!("rustnative{}_{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// The request path a portal will use for `token` from `connection`.
#[must_use]
pub fn request_path(connection: &gio::DBusConnection, token: &str) -> String {
    object_path(connection, "request", token)
}

/// The session path a portal will use for `token` from `connection`.
pub(crate) fn session_path(connection: &gio::DBusConnection, token: &str) -> String {
    object_path(connection, "session", token)
}

fn object_path(connection: &gio::DBusConnection, kind: &str, token: &str) -> String {
    let sender = connection
        .unique_name()
        .map(|name| name.trim_start_matches(':').replace('.', "_"))
        .unwrap_or_default();
    format!("{PATH}/{kind}/{sender}/{token}")
}

const REQUEST_INTERFACE: &str = "org.freedesktop.portal.Request";
const SESSION_INTERFACE: &str = "org.freedesktop.portal.Session";

type Outcome = Result<Response, DesktopError>;
type Answer = std::rc::Rc<std::cell::RefCell<Option<tokio::sync::oneshot::Sender<Outcome>>>>;

/// Gives the request its one outcome; a later one is no news.
fn finish(answer: &Answer, outcome: Outcome) {
    if let Some(answer) = answer.take() {
        // Refused only when the caller has gone, and then nobody is told.
        drop(answer.send(outcome));
    }
}

/// Hears `path`'s `Response` into `answer`.
fn hear(connection: &gio::DBusConnection, path: &str, answer: &Answer) -> gio::SignalSubscription {
    let answer = std::rc::Rc::clone(answer);
    connection.subscribe_to_signal(
        Some(PORTAL),
        Some(REQUEST_INTERFACE),
        Some("Response"),
        Some(path),
        None,
        gio::DBusSignalFlags::NONE,
        crate::gtk::callbacks::callback!(
            @unbound "portal response",
            None,
            || (),
            move |signal| {
                let (code, results) = signal
                    .parameters
                    .get::<(u32, HashMap<String, glib::Variant>)>()
                    .unwrap_or((2, HashMap::new()));
                finish(
                    &answer,
                    Ok(match code {
                        0 => Response::Granted(results),
                        1 => Response::Denied,
                        _ => Response::Ended,
                    }),
                );
            }
        ),
    )
}

/// Hears the portal leave the bus, or another take its place: neither will
/// answer.
fn hear_loss(connection: &gio::DBusConnection, answer: &Answer) -> gio::SignalSubscription {
    let answer = std::rc::Rc::clone(answer);
    connection.subscribe_to_signal(
        Some("org.freedesktop.DBus"),
        Some("org.freedesktop.DBus"),
        Some("NameOwnerChanged"),
        Some("/org/freedesktop/DBus"),
        Some(PORTAL),
        gio::DBusSignalFlags::NONE,
        crate::gtk::callbacks::callback!(
            @unbound "portal owner",
            None,
            || (),
            move |signal| {
                // The call itself may start it: an owner where none was.
                let last = signal.parameters.child_value(1).get::<String>();
                if last.is_some_and(|last| !last.is_empty()) {
                    finish(&answer, Err(DesktopError::PortalStopped));
                }
            }
        ),
    )
}

/// How long the portal may take to say where it shows its dialog, its own
/// start included; the person's answer has no limit.
const OPENING: Duration = Duration::from_secs(10);

/// What the portal answered `reply` with: an object of `interface`, which is
/// closed when it is given back.
fn opened(
    connection: &gio::DBusConnection,
    reply: &glib::Variant,
    interface: &str,
) -> Option<(String, Held)> {
    let path = reply.try_child_get::<glib::variant::ObjectPath>(0).ok()??;
    let close = Method { service: PORTAL, path: path.as_str(), interface, name: "Close" };
    Some((path.as_str().to_owned(), Held::by_call(connection, close, None)))
}

/// The portal's session at `path`, closed when it is given back.
pub(crate) fn session(connection: &gio::DBusConnection, path: &str) -> Held {
    let close = Method { service: PORTAL, path, interface: SESSION_INTERFACE, name: "Close" };
    Held::by_call(connection, close, None)
}

/// Opens a session by `method` of the portal's `interface`, whose `options`
/// carry a `session_handle_token`: its path, and the session, which closes
/// when it is dropped, also while the portal is still opening it.
///
/// # Errors
///
/// The portal refused, or did not answer.
pub(crate) async fn open_session(
    connection: &gio::DBusConnection,
    interface: &str,
    method: &str,
) -> Result<(String, Held), DesktopError> {
    let options: HashMap<String, glib::Variant> =
        HashMap::from([("session_handle_token".to_owned(), token().to_variant())]);
    let bus = connection.clone();
    ask(
        connection,
        Method { service: PORTAL, path: PATH, interface, name: method },
        &(options,).to_variant(),
        OPENING,
        move |reply| opened(&bus, reply, SESSION_INTERFACE),
    )
    .await
    .map_err(|cause| DesktopError::NoSession {
        interface: interface.to_owned(),
        cause: Box::new(cause),
    })
}

/// Calls `interface.method` on the portal with `arguments(token)` (whose
/// options must carry `handle_token`) and awaits the person's answer. Runs
/// on a thread whose thread-default main context is iterating.
///
/// A caller that gives up takes the dialog back: at once when it is shown,
/// and as soon as the portal says where it is when it is still opening.
///
/// # Errors
///
/// No session bus, the portal refused the call or did not answer it, or it
/// stopped before the person answered.
pub async fn request(
    interface: &str,
    method: &str,
    arguments: impl FnOnce(&str) -> glib::Variant,
) -> Result<Response, DesktopError> {
    request_within(OPENING, interface, method, arguments).await
}

async fn request_within(
    opening: Duration,
    interface: &str,
    method: &str,
    arguments: impl FnOnce(&str) -> glib::Variant,
) -> Result<Response, DesktopError> {
    let connection = gio::bus_get_future(gio::BusType::Session).await?;
    let token = token();
    let path = request_path(&connection, &token);
    let (answer, answered) = tokio::sync::oneshot::channel();
    let answer: Answer = std::rc::Rc::new(std::cell::RefCell::new(Some(answer)));
    let _lost = hear_loss(&connection, &answer);
    let _predicted = hear(&connection, &path, &answer);
    let bus = connection.clone();
    let (handle, shown) = ask(
        &connection,
        Method { service: PORTAL, path: PATH, interface, name: method },
        &arguments(&token),
        opening,
        move |reply| opened(&bus, reply, REQUEST_INTERFACE),
    )
    .await
    .map_err(|cause| DesktopError::NoRequest {
        interface: interface.to_owned(),
        method: method.to_owned(),
        cause: Box::new(cause),
    })?;
    let _returned = (handle != path).then(|| hear(&connection, &handle, &answer));
    let outcome = answered.await.map_err(|_| DesktopError::PortalStopped)?;
    // Answered, or gone with its portal: there is no dialog to take back.
    shown.keep();
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::fake_bus::{FakeService, Object};
    use crate::gtk::testing::{give_up, on_gtk, pump_until};
    use std::cell::RefCell;
    use std::rc::Rc;

    const ELSEWHERE: &str = "/org/freedesktop/portal/desktop/request/elsewhere/1";

    /// A portal that shows its dialog at [`ELSEWHERE`], whatever the token.
    fn portal() -> FakeService {
        portal_after(|| {})
    }

    /// The same, answering a call only once `ready` returned.
    fn portal_after(ready: impl Fn() + Send + Sync + 'static) -> FakeService {
        let camera = r#"<node><interface name="org.freedesktop.portal.Camera">
            <method name="AccessCamera"><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
            </interface></node>"#;
        let request = r#"<node><interface name="org.freedesktop.portal.Request">
            <method name="Close"/></interface></node>"#;
        let handle = || -> Result<glib::Variant, String> {
            let path = glib::variant::ObjectPath::try_from(ELSEWHERE).map_err(|_| "a path")?;
            Ok((path,).to_variant())
        };
        FakeService::start(
            PORTAL,
            vec![
                Object {
                    path: PATH.into(),
                    xml: camera.into(),
                    handler: std::sync::Arc::new(move |_, _| {
                        ready();
                        handle()
                    }),
                },
                Object {
                    path: ELSEWHERE.into(),
                    xml: request.into(),
                    handler: std::sync::Arc::new(|_, _| Ok(().to_variant())),
                },
            ],
        )
    }

    /// Asks `portal`, and waits until it was asked.
    fn ask(portal: &FakeService) -> (Rc<RefCell<Option<Outcome>>>, glib::JoinHandle<()>) {
        let outcome = Rc::new(RefCell::new(None));
        let heard = Rc::clone(&outcome);
        let asking = glib::MainContext::default().spawn_local(async move {
            let options: HashMap<String, glib::Variant> = HashMap::new();
            let answer = request("org.freedesktop.portal.Camera", "AccessCamera", |_| {
                (options,).to_variant()
            })
            .await;
            heard.replace(Some(answer));
        });
        pump_until("the portal call", Duration::from_secs(5), || {
            !portal.calls_to("AccessCamera").is_empty()
        });
        // The reply, and the subscription it leads to, reach the bus.
        crate::gtk::testing::pump_for(Duration::from_millis(200));
        (outcome, asking)
    }

    // L6-F52
    #[test]
    fn an_answer_at_the_handle_the_portal_returned_is_heard() {
        on_gtk(|| {
            let portal = portal();
            let (outcome, _asking) = ask(&portal);
            let results: HashMap<String, glib::Variant> = HashMap::new();
            portal.emit(ELSEWHERE, REQUEST_INTERFACE, "Response", (1_u32, results).to_variant());
            pump_until("the answer", Duration::from_secs(5), || outcome.borrow().is_some());
            assert_eq!(outcome.take(), Some(Ok(Response::Denied)));
            assert!(portal.calls_to("Close").is_empty(), "an answered request is not closed");
        });
    }

    // L6-F52
    #[test]
    fn a_portal_that_goes_away_ends_the_request() {
        on_gtk(|| {
            let portal = portal();
            let (outcome, _asking) = ask(&portal);
            assert_eq!(outcome.take(), None);
            drop(portal);
            pump_until("the end", Duration::from_secs(5), || outcome.borrow().is_some());
            assert!(outcome.take().is_some_and(|answer| answer.is_err()));
        });
    }

    // L6-F52
    #[test]
    fn a_request_nobody_waits_for_closes_its_dialog() {
        on_gtk(|| {
            let portal = portal();
            let (_outcome, asking) = ask(&portal);
            give_up(asking);
            pump_until("the close", Duration::from_secs(5), || {
                !portal.calls_to("Close").is_empty()
            });
        });
    }

    // Review A5: the portal took longer than the caller waits, or the caller
    // gave up during the call. The dialog that opens after all is closed.
    #[test]
    fn a_dialog_that_opens_after_its_caller_gave_up_is_closed() {
        on_gtk(|| {
            for gives_up in [true, false] {
                let mut portal = portal_after(crate::desktop::fake_bus::hold);
                let outcome = Rc::new(RefCell::new(None));
                let heard = Rc::clone(&outcome);
                let patience = Duration::from_millis(if gives_up { 60_000 } else { 200 });
                let asking = glib::MainContext::default().spawn_local(async move {
                    let options: HashMap<String, glib::Variant> = HashMap::new();
                    let camera = "org.freedesktop.portal.Camera";
                    let answer = request_within(patience, camera, "AccessCamera", |_| {
                        (options,).to_variant()
                    })
                    .await;
                    heard.replace(Some(answer));
                });
                pump_until("the portal call", Duration::from_secs(5), || {
                    !portal.calls_to("AccessCamera").is_empty()
                });
                if gives_up {
                    give_up(asking);
                } else {
                    pump_until("the time limit", Duration::from_secs(5), || {
                        outcome.borrow().is_some()
                    });
                    assert!(outcome.take().is_some_and(|answer| answer.is_err()));
                }
                crate::gtk::testing::pump_for(Duration::from_millis(100));
                assert!(portal.calls_to("Close").is_empty(), "nothing is open yet");
                portal.release();
                pump_until("the close", Duration::from_secs(5), || {
                    portal.calls_to("Close").iter().any(|call| call.path == ELSEWHERE)
                });
            }
        });
    }

    /// The windows whose title is `title`, as the X server lists them.
    fn windows(title: &str) -> Vec<String> {
        let output = std::process::Command::new("xdotool")
            .args(["search", "--onlyvisible", "--name", title])
            .output()
            .expect("xdotool");
        String::from_utf8_lossy(&output.stdout).lines().map(str::to_owned).collect()
    }

    // Task 6.5: xdg-desktop-portal itself and its GTK dialogs, started by
    // the CI job `linux-portal`.
    #[test]
    #[ignore = "needs xdg-desktop-portal and its GTK dialogs on the bus"]
    fn the_real_portal_answers_and_takes_its_dialog_back() {
        on_gtk(|| {
            let settings = crate::desktop::settings::SettingsPortal::connect();
            let scheme = settings.read("org.freedesktop.appearance", "color-scheme");
            assert!(scheme.is_some_and(|scheme| scheme.get::<u32>().is_some()), "a colour scheme");

            let soon = Duration::from_secs(20);
            let title = format!("RustNative portal {}", std::process::id());
            let choose = |title: String| {
                let outcome = Rc::new(RefCell::new(None));
                let heard = Rc::clone(&outcome);
                let asking = glib::MainContext::default().spawn_local(async move {
                    let answer =
                        request("org.freedesktop.portal.FileChooser", "OpenFile", |token| {
                            let options =
                                HashMap::from([("handle_token".to_owned(), token.to_variant())]);
                            ("", title.as_str(), options).to_variant()
                        })
                        .await;
                    heard.replace(Some(answer));
                });
                (outcome, asking)
            };
            let (outcome, _asking) = choose(title.clone());
            pump_until("the portal's dialog", soon, || !windows(&title).is_empty());
            let dismissed = std::process::Command::new("xdotool")
                .args(["windowfocus", "--sync", &windows(&title)[0], "key", "Escape"])
                .status();
            assert!(dismissed.is_ok_and(|status| status.success()));
            pump_until("the answer", soon, || outcome.borrow().is_some());
            // The GTK portal answers "cancelled" for its Cancel button alone;
            // Escape closes the window, which is "ended in some other way".
            assert_eq!(outcome.take(), Some(Ok(Response::Ended)));

            // L6-F52
            pump_until("the dialog to go", soon, || windows(&title).is_empty());
            let (_outcome, asking) = choose(title.clone());
            pump_until("the portal's dialog", soon, || !windows(&title).is_empty());
            give_up(asking);
            pump_until("the dialog to be taken back", soon, || windows(&title).is_empty());
        });
    }
}
