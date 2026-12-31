//! One running instance per application, and deep links handed from a
//! second launch to the first, over the session bus.
//!
//! The first instance owns the application id as a well-known name and
//! serves the freedesktop `org.freedesktop.Application` interface at the
//! id's object path — the interface a `DBusActivatable` desktop entry and
//! GApplication use, so the desktop can hand the running instance a URL
//! directly. A later launch finds the name owned, calls `Open` (with its
//! URL) or `Activate` (without one) on it, passing the launch's activation
//! token so the compositor lets the first instance's window come forward,
//! and exits. When the running instance does not answer, the launch fails and
//! the person is told (`launch`).
//!
//! The session bus is per login session, so two people signed in to one
//! machine each get their own instance. A bus whose policy lets another
//! user in changes nothing: a call from another user is refused, and a name
//! another user holds is not our running instance.
//!
//! Another program of the *same* user can take the name first, and is then
//! sent this application's links. Nothing here prevents that: programs of one
//! user trust each other on their session bus, where any of them could also
//! read the messages. `docs/linux.md` says what an application does about it.

use std::collections::HashMap;

use gio::prelude::*;

use super::held::Held;

/// How long a launch waits for the running instance's answer, as on Windows.
const PATIENCE_MS: i32 = 10_000;

const INTERFACE: &str = "org.freedesktop.Application";
const XML: &str = r#"<node><interface name="org.freedesktop.Application">
  <method name="Activate"><arg type="a{sv}" name="platform_data" direction="in"/></method>
  <method name="Open"><arg type="as" name="uris" direction="in"/><arg type="a{sv}" name="platform_data" direction="in"/></method>
  <method name="ActivateAction"><arg type="s" name="action_name" direction="in"/><arg type="av" name="parameter" direction="in"/><arg type="a{sv}" name="platform_data" direction="in"/></method>
</interface></node>"#;

/// What a second launch asked for. Its `Debug` prints whether there is a URL, not
/// which: a sign-in comes back in one.
#[derive(Clone, PartialEq, Eq)]
pub struct Activation {
    /// The URL it was launched with, if any.
    pub url: Option<String>,
    /// The launch's activation token (`XDG_ACTIVATION_TOKEN` on Wayland,
    /// `DESKTOP_STARTUP_ID` on X11), for bringing the window forward.
    pub token: Option<String>,
}

impl std::fmt::Debug for Activation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Activation")
            .field("url", &self.url.as_ref().map(|_| "[redacted]"))
            .field("token", &self.token)
            .finish()
    }
}

/// The claim on being the one instance.
#[derive(Debug)]
#[non_exhaustive]
pub enum Claim {
    /// This is the first instance; dropping it gives the name up.
    First(Instance),
    /// Another instance runs.
    AlreadyRunning,
    /// There is no session bus, the id is not a bus name, or another user
    /// holds it: every launch runs on its own.
    Unavailable,
}

/// The first instance's registration. The name goes first, so that a launch
/// never finds it owned with nothing served behind it.
#[derive(Debug)]
pub struct Instance {
    _name: Held,
    _object: Held,
}

/// The object path for `app_id` (`com.example.Notes` → `/com/example/Notes`).
#[must_use]
pub fn object_path(app_id: &str) -> String {
    format!("/{}", app_id.replace('.', "/").replace('-', "_"))
}

/// Whether `app_id` is usable as a well-known bus name.
#[must_use]
pub fn is_bus_name(app_id: &str) -> bool {
    gio::dbus_is_name(app_id) && !gio::dbus_is_unique_name(app_id)
}

fn platform_data(token: Option<&str>) -> HashMap<String, glib::Variant> {
    let mut data = HashMap::new();
    if let Some(token) = token {
        data.insert("activation-token".to_owned(), token.to_variant());
        data.insert("desktop-startup-id".to_owned(), token.to_variant());
    }
    data
}

fn token_of(data: &HashMap<String, glib::Variant>) -> Option<String> {
    ["activation-token", "desktop-startup-id"]
        .iter()
        .find_map(|key| data.get(*key).and_then(glib::Variant::get::<String>))
}

/// What an `Open` of `uris` asks for: one activation per link, or only to
/// come forward when none is one. The token brings the window forward once.
fn opened(uris: Vec<String>, mut token: Option<String>) -> Vec<Activation> {
    let links: Vec<String> = uris.into_iter().filter(|uri| super::is_link(uri)).collect();
    if links.is_empty() {
        return vec![Activation { url: None, token }];
    }
    links.into_iter().map(|url| Activation { url: Some(url), token: token.take() }).collect()
}

/// Claims the single instance of `app_id`; `activated` hears every later
/// launch. Runs on the thread whose main context delivers `activated`.
pub fn claim(app_id: &str, activated: impl Fn(Activation) + 'static) -> Claim {
    match gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
        Ok(connection) => claim_on(&connection, app_id, activated),
        Err(_) => Claim::Unavailable,
    }
}

fn claim_on(
    connection: &gio::DBusConnection,
    app_id: &str,
    activated: impl Fn(Activation) + 'static,
) -> Claim {
    if !is_bus_name(app_id) {
        return Claim::Unavailable;
    }
    // The object is served before the name is owned, so a launch that
    // sees the name always finds the interface.
    let Ok(info) = gio::DBusNodeInfo::for_xml(XML) else { return Claim::Unavailable };
    let Some(interface) = info.lookup_interface(INTERFACE) else { return Claim::Unavailable };
    let Ok(registration) = connection
        .register_object(&object_path(app_id), &interface)
        .method_call(crate::gtk::callbacks::dbus_method!(
            "single-instance method",
            move |method, parameters, invocation| {
                let activations = match method {
                    "Open" => parameters
                        .get::<(Vec<String>, HashMap<String, glib::Variant>)>()
                        .map(|(uris, data)| opened(uris, token_of(&data))),
                    "Activate" => parameters
                        .get::<(HashMap<String, glib::Variant>,)>()
                        .map(|(data,)| opened(Vec::new(), token_of(&data))),
                    "ActivateAction" => parameters
                        .get::<(String, Vec<glib::Variant>, HashMap<String, glib::Variant>)>()
                        .map(|(_, _, data)| opened(Vec::new(), token_of(&data))),
                    _ => None,
                };
                activations.unwrap_or_default().into_iter().for_each(&activated);
                invocation.return_value(None);
            }
        ))
        .build()
    else {
        return Claim::Unavailable;
    };
    // Withdrawn again on every way out but the first instance's.
    let object = Held::object(connection, registration);
    // Twice: an owner the bus cannot say anything about may just have gone,
    // and then the name is free (review A12).
    for _ in 0..2 {
        let reply = connection.call_sync(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "RequestName",
            // DBUS_NAME_FLAG_DO_NOT_QUEUE
            Some(&(app_id, 4_u32).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            2_000,
            gio::Cancellable::NONE,
        );
        match reply.ok().and_then(|reply| reply.child_value(0).get::<u32>()) {
            // DBUS_REQUEST_NAME_REPLY_PRIMARY_OWNER, or already ours.
            Some(1 | 4) => {
                return Claim::First(Instance {
                    _name: Held::name(connection, app_id),
                    _object: object,
                });
            }
            Some(_) => match super::same_user(connection, Some(app_id)) {
                Some(true) => return Claim::AlreadyRunning,
                Some(false) => return Claim::Unavailable,
                None => {}
            },
            // The bus may have granted it all the same, and a name with
            // nothing behind it would swallow every later launch.
            None => {
                drop(Held::name(connection, app_id));
                return Claim::Unavailable;
            }
        }
    }
    Claim::Unavailable
}

/// How a launch of a single-instance application goes on.
#[derive(Debug)]
pub(crate) enum Launch {
    /// This process runs the application: as its one instance, or on its own
    /// where there is no telling ([`Claim::Unavailable`]).
    Run(Option<Instance>),
    /// The running instance has the link; this process is done.
    HandedOver,
}

/// Becomes the instance of `app_id`, or hands `url` (or just "come forward")
/// to the one that is running. `activated` hears every later launch.
///
/// # Errors
///
/// The running instance does not answer within ten seconds. Starting beside it
/// would give two processes one state store, so the launch fails, as on
/// Windows. The link stays queued at that instance, which opens it if it
/// recovers.
pub(crate) fn launch(
    app_id: &str,
    url: Option<&str>,
    token: Option<&str>,
    activated: impl Fn(Activation) + 'static,
) -> Result<Launch, crate::Error> {
    let activated = std::rc::Rc::new(activated);
    let claimed = || {
        let activated = std::rc::Rc::clone(&activated);
        claim(app_id, move |activation| activated(activation))
    };
    match claimed() {
        Claim::First(instance) => return Ok(Launch::Run(Some(instance))),
        Claim::Unavailable => return Ok(Launch::Run(None)),
        Claim::AlreadyRunning => {}
    }
    if forward(app_id, url, token) {
        return Ok(Launch::HandedOver);
    }
    // It may have been ending, and then the name is free now. Nothing less
    // will do: an instance did run, and where there is no telling, it may still.
    match claimed() {
        Claim::First(instance) => Ok(Launch::Run(Some(instance))),
        Claim::AlreadyRunning | Claim::Unavailable => {
            Err(crate::Error::InstanceNotAnswering { app_id: app_id.to_owned() })
        }
    }
}

/// This launch's activation token, from the environment the launcher set.
#[must_use]
pub fn launch_token() -> Option<String> {
    ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
}

/// Hands `url` (or just "come forward") to the running instance of
/// `app_id`. Returns whether it answered.
#[must_use]
pub fn forward(app_id: &str, url: Option<&str>, token: Option<&str>) -> bool {
    gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
        .is_ok_and(|connection| forward_on(&connection, app_id, url, token))
}

fn forward_on(
    connection: &gio::DBusConnection,
    app_id: &str,
    url: Option<&str>,
    token: Option<&str>,
) -> bool {
    let (method, arguments) = match url {
        Some(url) => ("Open", (vec![url.to_owned()], platform_data(token)).to_variant()),
        None => ("Activate", (platform_data(token),).to_variant()),
    };
    // A link may carry a secret (a sign-in's code): never to another user. So
    // the connection asked about is the one called, whoever owns the name by
    // then (review A11).
    let owner = connection.call_sync(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "GetNameOwner",
        Some(&(app_id,).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        2_000,
        gio::Cancellable::NONE,
    );
    let Some(owner) = owner.ok().and_then(|reply| reply.child_value(0).get::<String>()) else {
        return false;
    };
    super::same_user(connection, Some(&owner)) == Some(true)
        && connection
            .call_sync(
                Some(&owner),
                &object_path(app_id),
                INTERFACE,
                method,
                Some(&arguments),
                None,
                gio::DBusCallFlags::NO_AUTO_START,
                PATIENCE_MS,
                gio::Cancellable::NONE,
            )
            .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_activation_does_not_print_its_url() {
        let url = Some("app://signed-in?code=zq-marker".to_owned());
        let printed = format!("{:?}", Activation { url, token: None });
        assert!(!printed.contains("zq-marker") && printed.contains("url: Some"), "{printed}");
    }

    #[test]
    fn ids_map_to_paths_and_bus_names() {
        assert_eq!(object_path("com.example.Notes"), "/com/example/Notes");
        assert_eq!(object_path("dev.rust-native.App"), "/dev/rust_native/App");
        assert!(is_bus_name("com.example.Notes"));
        assert!(!is_bus_name("Notes"), "a bus name needs two elements");
        assert!(!is_bus_name(":1.42"));
    }

    // L6-F32
    #[test]
    fn every_link_of_an_open_is_delivered_and_what_is_no_link_is_not() {
        let uris = ["notes://a", "notes://b\r\n", "/etc/passwd", "notes://c"].map(str::to_owned);
        let link = |url: &str, token: Option<&str>| Activation {
            url: Some(url.to_owned()),
            token: token.map(str::to_owned),
        };
        assert_eq!(
            opened(uris.to_vec(), Some("t".to_owned())),
            [link("notes://a", Some("t")), link("notes://c", None)]
        );
        assert_eq!(
            opened(vec!["nothing".to_owned()], Some("t".to_owned())),
            [Activation { url: None, token: Some("t".to_owned()) }]
        );
    }

    #[test]
    fn a_second_launch_hands_its_url_to_the_first() {
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            crate::skip::skip("no session bus (run under tools/linux-session.sh)");
            return;
        }
        let context = glib::MainContext::new();
        context
            .with_thread_default(|| {
                let app_id = format!("dev.rustnative.Test{}", std::process::id());
                let heard = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                let log = std::rc::Rc::clone(&heard);
                let Claim::First(instance) =
                    claim(&app_id, move |activation| log.borrow_mut().push(activation))
                else {
                    panic!("the first claim wins");
                };
                // The second launch runs elsewhere; here, on another thread
                // while this one serves.
                let id = app_id.clone();
                let second = std::thread::spawn(move || {
                    let context = glib::MainContext::new();
                    context
                        .with_thread_default(|| {
                            // A connection of its own, as another process has.
                            let address = gio::dbus_address_get_for_bus_sync(
                                gio::BusType::Session,
                                gio::Cancellable::NONE,
                            )
                            .expect("the session bus address");
                            let connection = gio::DBusConnection::for_address_sync(
                                &address,
                                gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
                                    | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
                                None,
                                gio::Cancellable::NONE,
                            )
                            .expect("a second connection");
                            // Review A11: a name can change hands between the
                            // check and the call, a connection cannot.
                            let addressed =
                                std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
                            let log = std::sync::Arc::clone(&addressed);
                            connection.add_filter(crate::gtk::callbacks::callback!(
                                @unbound "test message filter",
                                None,
                                || None,
                                move |_, message, incoming| {
                                    let ours = !incoming
                                        && message.interface().is_some_and(|on| on == INTERFACE);
                                    if let (true, Some(to)) = (ours, message.destination()) {
                                        log.lock().expect("the log").push(to.to_string());
                                    }
                                    Some(message.clone())
                                }
                            ));
                            let claimed =
                                matches!(claim_on(&connection, &id, |_| {}), Claim::AlreadyRunning);
                            let opened = forward_on(
                                &connection,
                                &id,
                                Some("notes://open/7"),
                                Some("token-1"),
                            );
                            let activated = forward_on(&connection, &id, None, None);
                            let addressed = addressed.lock().expect("the log").clone();
                            assert_eq!(addressed.len(), 2, "{addressed:?}");
                            assert!(
                                addressed.iter().all(|to| to.starts_with(':')),
                                "{addressed:?}"
                            );
                            (claimed, opened, activated)
                        })
                        .expect("a free context")
                });
                let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while heard.borrow().len() < 2 {
                    assert!(std::time::Instant::now() < until, "the launches were not heard");
                    if !context.iteration(false) {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                }
                assert_eq!(second.join().expect("the second launch"), (true, true, true));
                assert_eq!(
                    *heard.borrow(),
                    [
                        Activation {
                            url: Some("notes://open/7".into()),
                            token: Some("token-1".into())
                        },
                        Activation { url: None, token: None },
                    ]
                );
                drop(instance);
                assert!(!forward(&app_id, None, None), "released with the instance");
                assert!(matches!(claim("NotABusName", |_| {}), Claim::Unavailable));
            })
            .expect("a free context");
    }

    /// A connection of its own to the session bus, as another process has.
    fn own_connection() -> gio::DBusConnection {
        let address =
            gio::dbus_address_get_for_bus_sync(gio::BusType::Session, gio::Cancellable::NONE)
                .expect("the session bus address");
        gio::DBusConnection::for_address_sync(
            &address,
            gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
                | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
            None,
            gio::Cancellable::NONE,
        )
        .expect("a connection")
    }

    /// Launches `app_id` beside an instance that leaves the bus when it is
    /// called. With `untold`, the launch cannot claim the name after that:
    /// something else is served at the application's object path.
    fn launched_as_the_instance_ends(app_id: &str, untold: bool) -> Result<Launch, crate::Error> {
        let id = app_id.to_owned();
        let (say, holds) = std::sync::mpsc::channel();
        let (called, ended) = std::sync::mpsc::channel();
        let ending = std::thread::spawn(move || {
            let context = glib::MainContext::new();
            context
                .with_thread_default(|| {
                    let connection = own_connection();
                    let closing = connection.clone();
                    let served = std::rc::Rc::new(std::cell::RefCell::new(None));
                    let (serve, path) = (std::rc::Rc::clone(&served), object_path(&id));
                    let claimed = claim_on(&connection, &id, move |_| {
                        if untold {
                            // The connection that the launch uses.
                            let shared =
                                gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
                                    .expect("the session bus");
                            let info = gio::DBusNodeInfo::for_xml(XML).expect("the interface");
                            let interface = info.lookup_interface(INTERFACE).expect("in it");
                            let object = shared.register_object(&path, &interface).build();
                            let object = object.expect("the launch withdrew its own");
                            serve.replace(Some(Held::object(&shared, object)));
                        }
                        // Gone from the bus before it answers.
                        let closed = closing.close_sync(gio::Cancellable::NONE);
                        called.send(closed.is_ok()).expect("the test waits");
                    });
                    assert!(matches!(claimed, Claim::First(_)), "{claimed:?}");
                    say.send(()).expect("the test waits");
                    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
                    let gone = loop {
                        if let Ok(gone) = ended.try_recv() {
                            break gone;
                        }
                        assert!(std::time::Instant::now() < until, "no launch came");
                        if !context.iteration(false) {
                            std::thread::sleep(std::time::Duration::from_millis(5));
                        }
                    };
                    assert!(gone, "it left the bus");
                    served.take()
                })
                .expect("a free context")
        });
        holds.recv().expect("the name is held");
        let launched = glib::MainContext::new()
            .with_thread_default(|| launch(app_id, None, None, |_| {}))
            .expect("a free context");
        drop(ending.join().expect("the instance that ended"));
        launched
    }

    // L6-F56: the launch found an instance that was ending. It used to end
    // too, and then nothing ran.
    #[test]
    fn an_instance_that_ends_while_it_is_called_is_replaced() {
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            crate::skip::skip("no session bus (run under tools/linux-session.sh)");
            return;
        }
        let app_id = format!("dev.rustnative.Ending{}", std::process::id());
        let launched = launched_as_the_instance_ends(&app_id, false);
        assert!(matches!(launched, Ok(Launch::Run(Some(_)))), "{launched:?}");
    }

    // Review: where there was no telling any more whether the instance ran,
    // the launch ran beside it, on the same state store.
    #[test]
    fn a_launch_that_was_not_answered_never_runs_without_the_name() {
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            crate::skip::skip("no session bus (run under tools/linux-session.sh)");
            return;
        }
        let app_id = format!("dev.rustnative.Untold{}", std::process::id());
        let launched = launched_as_the_instance_ends(&app_id, true);
        assert!(
            matches!(&launched, Err(crate::Error::InstanceNotAnswering { app_id: of }) if *of == app_id),
            "{launched:?}"
        );
    }

    /// What a process of another user is to do to the session bus:
    /// `open <id>` or `hold <id>`.
    const OTHER_USER_DOES: &str = "RUSTNATIVE_OTHER_USER_DOES";

    /// Runs as the other user, started by
    /// [`another_user_can_neither_open_a_link_here_nor_pass_for_this_application`].
    #[test]
    #[ignore = "the other user's half of a test, run by it"]
    fn child_another_user_does() {
        let what = std::env::var(OTHER_USER_DOES).expect("what to do");
        let (what, app_id) = what.split_once(' ').expect("two words");
        let connection = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
            .expect("the bus lets another user in");
        if what == "hold" {
            let held = claim(app_id, |_| {});
            assert!(matches!(held, Claim::First(_)), "{held:?}");
            println!("held");
            // Until the parent closes its end.
            let read = std::io::Read::read_to_end(&mut std::io::stdin(), &mut Vec::new());
            assert!(read.is_ok());
            return;
        }
        let refused = connection
            .call_sync(
                Some(app_id),
                &object_path(app_id),
                INTERFACE,
                "Open",
                Some(&(vec!["notes://theirs".to_owned()], platform_data(None)).to_variant()),
                None,
                gio::DBusCallFlags::NO_AUTO_START,
                5_000,
                gio::Cancellable::NONE,
            )
            .expect_err("a call from another user");
        // Ours, not the bus daemon's own policy.
        assert!(refused.message().contains("only the person running"), "{refused}");
    }

    // Task 6.5: run by the CI job `linux-other-user`, whose runner lets it
    // start a process as `nobody`; `RUSTNATIVE_OTHER_USER` names the user.
    #[test]
    #[ignore = "needs a second user and a sudo that asks nothing"]
    fn another_user_can_neither_open_a_link_here_nor_pass_for_this_application() {
        use std::os::unix::fs::PermissionsExt as _;
        let user = std::env::var("RUSTNATIVE_OTHER_USER").expect("the second user's name");
        // The build directory may be closed to the other user.
        let directory =
            std::env::temp_dir().join(format!("rustnative-other-user-{}", std::process::id()));
        std::fs::create_dir(&directory).expect("a directory");
        let program = directory.join("tests");
        std::fs::copy(std::env::current_exe().expect("this binary"), &program).expect("a copy");
        for path in [&directory, &program] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
                .expect("readable by all");
        }
        let bus = std::env::var("DBUS_SESSION_BUS_ADDRESS").expect("a session bus");
        let run = |what: &str, app_id: &str| {
            std::process::Command::new("sudo")
                .args(["-n", "-u", &user, "env"])
                .arg(format!("DBUS_SESSION_BUS_ADDRESS={bus}"))
                .arg(format!("{OTHER_USER_DOES}={what} {app_id}"))
                .arg(&program)
                .args(["desktop::single_instance::tests::child_another_user_does", "--exact"])
                .args(["--ignored", "--nocapture"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .expect("sudo starts it")
        };
        let context = glib::MainContext::new();
        context
            .with_thread_default(|| {
                let ours = format!("dev.rustnative.Ours{}", std::process::id());
                let heard = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                let log = std::rc::Rc::clone(&heard);
                let claimed = claim(&ours, move |activation| log.borrow_mut().push(activation));
                assert!(matches!(claimed, Claim::First(_)));
                let mut opening = run("open", &ours);
                let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
                let status = loop {
                    assert!(std::time::Instant::now() < until, "the other user's call hangs");
                    if let Some(status) = opening.try_wait().expect("a child") {
                        break status;
                    }
                    if !context.iteration(false) {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                };
                assert!(status.success(), "it was not refused as it should be");
                assert_eq!(*heard.borrow(), [], "nothing of it was delivered");

                let theirs = format!("dev.rustnative.Theirs{}", std::process::id());
                let mut holding = run("hold", &theirs);
                let mut said = std::io::BufReader::new(holding.stdout.take().expect("piped"));
                let mut line = String::new();
                while !line.contains("held") {
                    line.clear();
                    let read = std::io::BufRead::read_line(&mut said, &mut line);
                    assert!(read.is_ok_and(|read| read > 0), "the other user holds no name");
                }
                let claimed = claim(&theirs, |_| {});
                assert!(matches!(claimed, Claim::Unavailable), "{claimed:?}");
                assert!(!forward(&theirs, Some("notes://secret"), None), "a link was sent to them");
                drop(holding.stdin.take());
                assert!(holding.wait().is_ok_and(|status| status.success()));
            })
            .expect("a free context");
        std::fs::remove_dir_all(&directory).expect("cleaned up");
    }
}
