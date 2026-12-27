//! Fake freedesktop services for tests, served on the test's private
//! session bus (`tools/linux-session.sh` runs every test under
//! `dbus-run-session`).
//!
//! A fake runs on a thread of its own, on a connection of its own: the code
//! under test calls it synchronously from the GTK thread, and a service
//! answering on that same thread's main context would never get to run.
//! Each call it receives is recorded, so a test can assert on exactly what
//! the backend sent over the wire.
#![allow(
    clippy::expect_used,
    reason = "test support: a fake service that cannot start is a failed test, said as such"
)]

use std::cell::RefCell;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use gio::prelude::*;

/// A method handler: `(method, parameters) -> reply`, where the reply is
/// the method's out-arguments as a tuple variant (`()` for none), or the
/// message of a D-Bus error, after its name and `: ` where it is not the
/// general `org.freedesktop.DBus.Error.Failed`.
pub(crate) type Handler =
    Arc<dyn Fn(&str, &glib::Variant) -> Result<glib::Variant, String> + Send + Sync>;

/// One call the fake received.
#[derive(Debug, Clone)]
pub(crate) struct Call {
    /// The object path it was made on.
    pub(crate) path: String,
    /// The method.
    pub(crate) method: String,
    /// Its parameters.
    pub(crate) parameters: glib::Variant,
}

/// An object the fake serves: its path, its interface's introspection XML
/// (`<node><interface name="…">…</interface></node>`), and its handler.
pub(crate) struct Object {
    pub(crate) path: String,
    pub(crate) xml: String,
    pub(crate) handler: Handler,
}

thread_local! {
    /// Of a fake's thread: ends once its [`FakeService`] is released.
    static HELD: RefCell<Option<mpsc::Receiver<()>>> = const { RefCell::new(None) };
}

/// Holds a handler's answer back until its fake is released
/// ([`FakeService::release`]), which the fake's own end does too: a test
/// that fails meanwhile ends, where one that held the handler itself would
/// wait for the fake's thread, and that thread for the test.
pub(crate) fn hold() {
    HELD.with_borrow(|held| {
        let held = held.as_ref().expect("a fake's handler, on the fake's thread");
        // Nothing is ever sent: it ends when the other half is dropped.
        assert!(held.recv().is_err());
    });
}

enum Command {
    Emit { path: String, interface: String, signal: String, parameters: glib::Variant },
    Stop,
}

/// What a fake recorded, shared with its thread.
#[derive(Clone, Default)]
struct Recorded {
    calls: Arc<Mutex<Vec<Call>>>,
    /// Our end of each inhibitor lock given out (`Inhibit`): it reads the
    /// end of the stream once the holder closed its own.
    locks: Arc<Mutex<Vec<UnixStream>>>,
}

/// A running fake service.
pub(crate) struct FakeService {
    recorded: Recorded,
    commands: mpsc::Sender<Command>,
    /// What [`hold`] waits for the end of.
    held: Option<mpsc::Sender<()>>,
    wake: glib::MainContext,
    thread: Option<std::thread::JoinHandle<()>>,
    /// The bus connection of the code under test, kept open as a running
    /// application keeps it: GLib closes it with its last user, and what was
    /// still to be sent is lost.
    _bus: gio::DBusConnection,
}

impl FakeService {
    /// Serves `objects` under the well-known `name` on the session bus, and
    /// returns once the name is owned.
    ///
    /// # Panics
    ///
    /// When there is no session bus (the test is not running under
    /// `dbus-run-session`) or the name cannot be owned.
    pub(crate) fn start(name: &str, objects: Vec<Object>) -> Self {
        let recorded = Recorded::default();
        let (commands, receive) = mpsc::channel::<Command>();
        let (ready, started) = mpsc::channel::<glib::MainContext>();
        let (held, release) = mpsc::channel::<()>();
        let name = name.to_owned();
        let shared = recorded.clone();
        let thread = std::thread::spawn(move || {
            HELD.set(Some(release));
            let context = glib::MainContext::new();
            context
                .with_thread_default(|| {
                    let address = gio::dbus_address_get_for_bus_sync(
                        gio::BusType::Session,
                        gio::Cancellable::NONE,
                    )
                    .expect("a session bus: run under dbus-run-session");
                    let connection = gio::DBusConnection::for_address_sync(
                        &address,
                        gio::DBusConnectionFlags::AUTHENTICATION_CLIENT
                            | gio::DBusConnectionFlags::MESSAGE_BUS_CONNECTION,
                        None,
                        gio::Cancellable::NONE,
                    )
                    .expect("connecting to the session bus");
                    let mut registrations = Vec::new();
                    for object in objects {
                        registrations.push(register(&connection, object, &shared));
                    }
                    let reply = connection
                        .call_sync(
                            Some("org.freedesktop.DBus"),
                            "/org/freedesktop/DBus",
                            "org.freedesktop.DBus",
                            "RequestName",
                            Some(&(name.as_str(), 4_u32).to_variant()),
                            None,
                            gio::DBusCallFlags::NONE,
                            2_000,
                            gio::Cancellable::NONE,
                        )
                        .expect("RequestName");
                    assert_eq!(reply.child_value(0).get::<u32>(), Some(1), "owning {name}");
                    ready.send(context.clone()).expect("the test waits for the fake");
                    loop {
                        // Every command there is: two sent together wake the
                        // context once.
                        let command = receive.try_recv();
                        if matches!(command, Err(mpsc::TryRecvError::Empty)) {
                            context.iteration(true);
                            continue;
                        }
                        match command {
                            Ok(Command::Emit { path, interface, signal, parameters }) => {
                                #[expect(
                                    clippy::let_underscore_must_use,
                                    reason = "a test bus: a signal no one receives is simply dropped"
                                )]
                                let _ = connection.emit_signal(
                                    None,
                                    &path,
                                    &interface,
                                    &signal,
                                    Some(&parameters),
                                );
                                #[expect(
                                    clippy::let_underscore_must_use,
                                    reason = "a test bus: a failed flush shows up as the signal not arriving"
                                )]
                                let _ = connection.flush_sync(gio::Cancellable::NONE);
                            }
                            Ok(Command::Stop) | Err(_) => break,
                        }
                    }
                    for registration in registrations {
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "best effort while tearing down: the bus connection may already be closed"
                        )]
                        let _ = connection.unregister_object(registration);
                    }
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "best effort while tearing down: the bus connection may already be closed"
                    )]
                    let _ = connection.close_sync(gio::Cancellable::NONE);
                })
                .expect("the fake's context is free");
        });
        let wake = started.recv().expect("the fake service starts");
        let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
            .expect("the session bus the fake is on");
        Self { recorded, commands, held: Some(held), wake, thread: Some(thread), _bus: bus }
    }

    /// Every call received so far.
    pub(crate) fn calls(&self) -> Vec<Call> {
        self.recorded.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// How many of the inhibitor locks given out are still held.
    pub(crate) fn locks_held(&self) -> usize {
        use std::io::Read as _;
        let mut locks =
            self.recorded.locks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // Nothing is ever written: a read either would block (held) or
        // finds the end of the stream (let go).
        locks.retain_mut(|lock| !lock.read(&mut [0]).is_ok_and(|read| read == 0));
        locks.len()
    }

    /// The calls of `method` received so far.
    pub(crate) fn calls_to(&self, method: &str) -> Vec<Call> {
        self.calls().into_iter().filter(|call| call.method == method).collect()
    }

    /// Lets the handlers that [`hold`] go on, now and from now on.
    pub(crate) fn release(&mut self) {
        self.held = None;
    }

    /// Emits `signal` from `path`.
    pub(crate) fn emit(
        &self,
        path: &str,
        interface: &str,
        signal: &str,
        parameters: glib::Variant,
    ) {
        self.send(Command::Emit {
            path: path.to_owned(),
            interface: interface.to_owned(),
            signal: signal.to_owned(),
            parameters,
        });
    }

    fn send(&self, command: Command) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the bus thread may already have stopped"
        )]
        let _ = self.commands.send(command);
        self.wake.wakeup();
    }
}

impl Drop for FakeService {
    fn drop(&mut self) {
        self.release();
        self.send(Command::Stop);
        if let Some(thread) = self.thread.take() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the worker's panic, if any, was already reported by the panic hook"
            )]
            let _ = thread.join();
        }
    }
}

fn register(
    connection: &gio::DBusConnection,
    object: Object,
    recorded: &Recorded,
) -> gio::RegistrationId {
    let node = gio::DBusNodeInfo::for_xml(&object.xml).expect("valid introspection XML");
    let interface = node.interfaces().first().cloned().expect("one interface");
    let handler = object.handler;
    let recorded = recorded.clone();
    connection
        .register_object(&object.path, &interface)
        .method_call(move |_, _, path, _, method, parameters, invocation| {
            recorded.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(Call {
                path: path.to_owned(),
                method: method.to_owned(),
                parameters: parameters.clone(),
            });
            // logind's lock is a descriptor, which a plain reply cannot carry.
            if method == "Inhibit" {
                let (ours, theirs) = UnixStream::pair().expect("a socket pair");
                ours.set_nonblocking(true).expect("a nonblocking read");
                recorded.locks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(ours);
                invocation.return_value_with_unix_fd_list(
                    Some(&(glib::variant::Handle(0),).to_variant()),
                    Some(&gio::UnixFDList::from_array([theirs])),
                );
                return;
            }
            match handler(method, &parameters) {
                Ok(reply) => invocation.return_value(Some(&reply)),
                Err(message) => {
                    let (name, message) = message
                        .split_once(": ")
                        .filter(|(name, _)| name.starts_with("org."))
                        .unwrap_or(("org.freedesktop.DBus.Error.Failed", &message));
                    invocation.return_dbus_error(name, message);
                }
            }
        })
        .build()
        .expect("registering the fake object")
}
