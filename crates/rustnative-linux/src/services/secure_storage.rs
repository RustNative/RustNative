//! Secure storage on Linux (`PLAN.md` Milestone 57): secrets in the
//! desktop's keyring through the freedesktop Secret Service
//! (`org.freedesktop.secrets` — GNOME Keyring, KWallet, KeePassXC), the
//! store `libsecret` and every desktop's password manager use.
//!
//! Each secret is an item in the default collection (the "login" keyring),
//! found by the attributes `application` (the app id) and `name`. A locked
//! collection or item is unlocked through the service, which prompts the
//! person if it must. A secret in the default collection is read before one
//! of the same name in another, such as a default of before; `delete` removes
//! both.
//!
//! # What cannot be seen
//!
//! `get` answers `None`, and `delete` that it is done, only when no keyring is
//! left that may hold the secret unseen. GNOME Keyring and KWallet find an item
//! in a locked keyring too, as the specification has it. KeePassXC looks only
//! into databases that are unlocked, and shows no item of the others. So where
//! nothing is found, or something was deleted, each locked collection that
//! shows no items at all is unlocked, the default one or not, and looked into.
//! If the person declines, or one stays locked, the answer is an error. It is
//! one too, after the five seconds below, when a service asks the person before
//! it answers the search, as KeePassXC does with every database locked: once
//! they have unlocked it, the next call finds the secret. A service without any
//! collection has no keyring: `Unavailable`. A secret that is found is taken
//! without asking what a locked keyring may hold.
//!
//! Traits, stated: `hardware_backed` is false — the keyring is encrypted
//! with the person's login password, not a TPM; `biometric_gating` is
//! false — no Secret Service gates a read on a fingerprint;
//! `isolated_per_app` is false — the `application` attribute keeps two
//! applications' secrets apart, not away from each other: any program on
//! the person's session bus may ask for any of them (L6-F9).
//!
//! # Where to call it
//!
//! A call returns within five seconds when there is no keyring, or one that
//! does not answer, however many calls to the service it needs; the error's
//! kind is `Unavailable` then, and `Other` for a keyring that answered and
//! failed after. A locked keyring asks the person, who may take minutes, and a
//! call on the GTK thread would hold every window still until then. There it
//! returns an error instead of asking (L6-F51): read secrets from a task
//! (`TaskSpawner::spawn_blocking`), where it waits for the person.
//!
//! The secret crosses the session bus in the `plain` algorithm: the session
//! bus is the person's own, and the transfer encryption the specification
//! offers protects only against a process already on it.
//!
//! KWallet has not been tried (OWED.md, L6-F51).
// ponytail: `plain` transfer, `dh-ietf1024-sha256-aes128-cbc-pkcs7` when a
// threat model counts other processes on the person's own session bus.

use std::cell::Cell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use gio::prelude::*;
use rustnative_core::product::{SecureStorage, SecureStorageTraits};
use rustnative_core::{ServiceError, ServiceErrorKind};

use crate::desktop::held::{Held, Method};

const SERVICE: &str = "org.freedesktop.secrets";
const SERVICE_PATH: &str = "/org/freedesktop/secrets";
const SERVICE_INTERFACE: &str = "org.freedesktop.Secret.Service";
const COLLECTION_INTERFACE: &str = "org.freedesktop.Secret.Collection";
const ITEM_INTERFACE: &str = "org.freedesktop.Secret.Item";
const PROMPT_INTERFACE: &str = "org.freedesktop.Secret.Prompt";
const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";
/// The service's own answer that something is locked.
const IS_LOCKED: &str = "org.freedesktop.Secret.Error.IsLocked";
/// How long the first call may take: a keyring that has not opened a session
/// by then is taken to be absent.
const OPEN_LIMIT: Duration = Duration::from_secs(4);
/// How long all of an operation's calls may take together, the first
/// included: windows stand still for no longer when it is made on the GTK
/// thread. It starts again once the person answered a prompt, which is never
/// waited for there.
const OPERATION_LIMIT: Duration = Duration::from_secs(5);
/// How long a session or a prompt is given back for when the service makes
/// it after its operation ended.
// ponytail: a thread waits for it; a service that hangs for good costs one
// per operation for this long.
const LATE_LIMIT_MS: i32 = 120_000;
/// How long a prompt may wait for the person.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(300);

type Secret = (glib::variant::ObjectPath, Vec<u8>, Vec<u8>, String);

/// Secrets for application `app` in the desktop's keyring.
#[derive(Debug, Clone)]
pub struct LinuxSecureStorage {
    app: String,
    /// The service's bus name: [`SERVICE`], or a test's own.
    service: &'static str,
}

impl LinuxSecureStorage {
    /// The store for application `app` (its id). It is taken as it is: give
    /// one that [`rustnative_core::app_id::check`] accepts, as everything else
    /// that is given the id asks for.
    #[must_use]
    pub fn new(app: &str) -> Self {
        Self { app: app.to_owned(), service: SERVICE }
    }

    fn attributes(&self, name: &str) -> HashMap<String, String> {
        HashMap::from([
            ("application".to_owned(), self.app.clone()),
            ("name".to_owned(), name.to_owned()),
        ])
    }
}

fn error(what: &str, detail: impl std::fmt::Display) -> ServiceError {
    ServiceError::new(format!("the Secret Service could not {what}: {detail}"))
}

/// There is no keyring in this session, or it never answered.
fn absent(what: &str, detail: impl std::fmt::Display) -> ServiceError {
    ServiceError::unavailable(error(what, detail).to_string())
}

fn path(text: &str) -> Result<glib::variant::ObjectPath, ServiceError> {
    glib::variant::ObjectPath::try_from(text.to_owned())
        .map_err(|_| error("answer", format!("`{text}` is not an object path")))
}

/// A call that failed.
struct Failure {
    error: ServiceError,
    /// Whether the service said that what was asked for is locked.
    locked: bool,
}

impl From<Failure> for ServiceError {
    fn from(failure: Failure) -> Self {
        failure.error
    }
}

impl Failure {
    fn new(what: &str, error: &glib::Error) -> Self {
        let locked = gio::DBusError::remote_error(error).is_some_and(|name| name == IS_LOCKED);
        Self { error: self::error(what, error).with_source(error.clone()), locked }
    }

    fn too_slow(what: &str) -> Self {
        Self { error: error(what, "it did not answer in time"), locked: false }
    }
}

/// An object the service makes for the caller, and how it is given back.
#[derive(Clone, Copy)]
struct Given {
    /// Where its path is in the answer.
    at: usize,
    interface: &'static str,
    give_back: &'static str,
}

const SESSION: Given =
    Given { at: 1, interface: "org.freedesktop.Secret.Session", give_back: "Close" };

const fn prompt_at(at: usize) -> Given {
    Given { at, interface: PROMPT_INTERFACE, give_back: "Dismiss" }
}

/// An object given: its path, and what gives it back; no such thing for the
/// path `/`, which is none.
type Object = (glib::variant::ObjectPath, Option<Held>);

/// Items: those that are unlocked, and those that are locked.
type Items = (Vec<glib::variant::ObjectPath>, Vec<glib::variant::ObjectPath>);

/// Whether `item` is one of `collection`'s.
fn is_in(item: &glib::variant::ObjectPath, collection: &glib::variant::ObjectPath) -> bool {
    item.as_str().strip_prefix(collection.as_str()).is_some_and(|rest| rest.starts_with('/'))
}

/// A connection with a session open on it: the session is the connection's.
struct Session {
    connection: gio::DBusConnection,
    service: &'static str,
    /// When the operation's time is up.
    until: Cell<Instant>,
    /// Closed with the operation.
    opened: Object,
}

impl Session {
    fn open(service: &'static str) -> Result<Self, ServiceError> {
        let started = Instant::now();
        let connection = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
            .map_err(|e| absent("be reached", &e).with_source(e))?;
        let mut this = Self {
            connection,
            service,
            until: Cell::new(started + OPEN_LIMIT),
            opened: (path("/")?, None),
        };
        (_, this.opened) = this
            .ask_for(
                SESSION,
                SERVICE_PATH,
                SERVICE_INTERFACE,
                "OpenSession",
                &("plain", "".to_variant()).to_variant(),
                "open a session",
            )
            .map_err(|Failure { error, .. }| {
                ServiceError::unavailable(error.to_string()).with_source(error)
            })?;
        this.until.set(started + OPERATION_LIMIT);
        Ok(this)
    }

    /// How much of the operation's time is left.
    fn left(&self, what: &str) -> Result<Duration, Failure> {
        let left = self.until.get().saturating_duration_since(Instant::now());
        if left.is_zero() { Err(Failure::too_slow(what)) } else { Ok(left) }
    }

    fn call(
        &self,
        object: &str,
        interface: &str,
        method: &str,
        arguments: &glib::Variant,
        what: &str,
    ) -> Result<glib::Variant, Failure> {
        let left = i32::try_from(self.left(what)?.as_millis()).unwrap_or(i32::MAX).max(1);
        self.connection
            .call_sync(
                Some(self.service),
                object,
                interface,
                method,
                Some(arguments),
                None,
                gio::DBusCallFlags::NONE,
                left,
                gio::Cancellable::NONE,
            )
            .map_err(|e| Failure::new(what, &e))
    }

    /// Makes a call that answers with an object to give back: the answer, and
    /// that object. One that comes after the operation's time is given back at
    /// once: the answer is heard on a thread that waits for it longer than the
    /// caller does.
    fn ask_for(
        &self,
        given: Given,
        object: &str,
        interface: &'static str,
        method: &'static str,
        arguments: &glib::Variant,
        what: &str,
    ) -> Result<(glib::Variant, Object), Failure> {
        let left = self.left(what)?;
        let (tell, told) = std::sync::mpsc::channel();
        let (connection, service) = (self.connection.clone(), self.service);
        let (object, arguments) = (object.to_owned(), arguments.clone());
        std::thread::Builder::new()
            .name("rustnative-keyring".to_owned())
            .spawn(move || {
                let reply = connection.call_sync(
                    Some(service),
                    &object,
                    interface,
                    method,
                    Some(&arguments),
                    None,
                    gio::DBusCallFlags::NONE,
                    LATE_LIMIT_MS,
                    gio::Cancellable::NONE,
                );
                // Dropped, and so given back, when nobody waits any more.
                drop(tell.send(reply.map(|reply| {
                    let object = given.object(&connection, service, &reply);
                    (reply, object)
                })));
            })
            .map_err(|e| Failure { error: error(what, e), locked: false })?;
        let (reply, object) = told
            .recv_timeout(left)
            .map_err(|_| Failure::too_slow(what))?
            .map_err(|e| Failure::new(what, &e))?;
        let object = object
            .ok_or_else(|| Failure { error: error(what, "no object path"), locked: false })?;
        Ok((reply, object))
    }

    /// Completes the prompt and returns whether the person did not dismiss
    /// it; true for none. It is taken away however else this ends. Refuses on
    /// the GTK thread, whose windows would stand still for as long as the
    /// person takes.
    fn prompt(&self, (prompt, held): Object) -> Result<bool, ServiceError> {
        let Some(held) = held else { return Ok(true) };
        if glib::MainContext::default().is_owner() {
            return Err(error(
                "ask the person to unlock the keyring",
                "this is the GTK thread, whose windows would freeze; ask from a task",
            ));
        }
        // The Completed signal is delivered to a context of our own.
        let context = glib::MainContext::new();
        context
            .with_thread_default(|| {
                let outcome = std::rc::Rc::new(std::cell::Cell::new(None));
                let seen = std::rc::Rc::clone(&outcome);
                let _subscription = self.connection.subscribe_to_signal(
                    Some(self.service),
                    Some(PROMPT_INTERFACE),
                    Some("Completed"),
                    Some(prompt.as_str()),
                    None,
                    gio::DBusSignalFlags::NONE,
                    crate::gtk::callbacks::callback!(
                        @unbound "keyring prompt completed",
                        None,
                        || (),
                        move |signal| seen.set(Some(
                            signal.parameters.child_value(0).get::<bool>() != Some(true),
                        ))
                    ),
                );
                self.call(
                    prompt.as_str(),
                    PROMPT_INTERFACE,
                    "Prompt",
                    &("",).to_variant(),
                    "prompt",
                )?;
                let until = Instant::now() + PROMPT_TIMEOUT;
                while outcome.get().is_none() {
                    if Instant::now() > until {
                        return Err(error("prompt", "the person did not answer"));
                    }
                    // Polled, so the deadline holds even if the service
                    // never answers.
                    if !context.iteration(false) {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                // Answered: there is no prompt any more, and the service has
                // its time again.
                held.keep();
                self.until.set(Instant::now() + OPERATION_LIMIT);
                Ok(outcome.get().unwrap_or(false))
            })
            .map_err(|e| error("prompt", &e).with_source(e))?
    }

    /// Unlocks `objects`, prompting if the service must.
    fn unlock(&self, objects: Vec<glib::variant::ObjectPath>) -> Result<(), ServiceError> {
        let (_, prompt) = self.ask_for(
            prompt_at(1),
            SERVICE_PATH,
            SERVICE_INTERFACE,
            "Unlock",
            &(objects,).to_variant(),
            "unlock",
        )?;
        if self.prompt(prompt)? { Ok(()) } else { Err(error("unlock", "the person declined")) }
    }

    /// The default collection.
    fn collection(&self) -> Result<glib::variant::ObjectPath, ServiceError> {
        let reply = self.call(
            SERVICE_PATH,
            SERVICE_INTERFACE,
            "ReadAlias",
            &("default",).to_variant(),
            "find the default keyring",
        )?;
        let collection: glib::variant::ObjectPath = reply
            .child_value(0)
            .get()
            .ok_or_else(|| error("find the default keyring", "no path"))?;
        if collection.as_str() == "/" {
            return Err(absent(
                "find the default keyring",
                "there is none (create one in the desktop's password manager)",
            ));
        }
        Ok(collection)
    }

    /// The items matching `attributes`, but for those in a keyring that is
    /// [`Self::unseen`].
    fn search(&self, attributes: &HashMap<String, String>) -> Result<Items, ServiceError> {
        let reply = self.call(
            SERVICE_PATH,
            SERVICE_INTERFACE,
            "SearchItems",
            &(attributes,).to_variant(),
            "search",
        )?;
        let items = |at| {
            let items = reply.try_child_get(at).ok().flatten();
            items.ok_or_else(|| error("search", "an unexpected answer"))
        };
        Ok((items(0)?, items(1)?))
    }

    /// The property `name` of `object`.
    fn property<T: glib::variant::FromVariant>(
        &self,
        object: &str,
        interface: &str,
        name: &str,
    ) -> Result<T, ServiceError> {
        let what = "say which keyrings are locked";
        let arguments = (interface, name).to_variant();
        let reply = self.call(object, PROPERTIES_INTERFACE, "Get", &arguments, what)?;
        let value = reply.try_child_get::<glib::Variant>(0).ok().flatten();
        value
            .and_then(|value| value.get())
            .ok_or_else(|| error(what, format!("an unexpected answer for `{name}`")))
    }

    /// The keyrings that may hold an item the service does not find: they are
    /// locked, and show none. One that shows its items while it is locked has
    /// them searched too.
    fn unseen(&self) -> Result<Vec<glib::variant::ObjectPath>, ServiceError> {
        let collections: Vec<glib::variant::ObjectPath> =
            self.property(SERVICE_PATH, SERVICE_INTERFACE, "Collections")?;
        if collections.is_empty() {
            return Err(absent("search", "it has no keyring"));
        }
        let mut unseen = Vec::new();
        for collection in collections {
            if self.is_unseen(collection.as_str())? {
                unseen.push(collection);
            }
        }
        Ok(unseen)
    }

    fn is_unseen(&self, collection: &str) -> Result<bool, ServiceError> {
        if !self.property(collection, COLLECTION_INTERFACE, "Locked")? {
            return Ok(false);
        }
        let items: Vec<glib::variant::ObjectPath> =
            self.property(collection, COLLECTION_INTERFACE, "Items")?;
        Ok(items.is_empty())
    }

    /// Unlocks what is [`Self::unseen`]: whether there was any, and so may be
    /// more to find now.
    fn reveal(&self) -> Result<bool, ServiceError> {
        let unseen = self.unseen()?;
        if unseen.is_empty() {
            return Ok(false);
        }
        self.unlock(unseen)?;
        if self.unseen()?.is_empty() {
            Ok(true)
        } else {
            Err(error("search", "a keyring stays locked, and may hold the secret"))
        }
    }

    /// Whether an item matching `attributes` is in `collection`.
    fn has_in(
        &self,
        collection: &glib::variant::ObjectPath,
        attributes: &HashMap<String, String>,
    ) -> Result<bool, ServiceError> {
        let (unlocked, locked) = self.search(attributes)?;
        Ok(unlocked.iter().chain(&locked).any(|item| is_in(item, collection)))
    }

    /// All of `items`, once the locked ones are not any more.
    fn unlocked(
        &self,
        (mut unlocked, locked): Items,
    ) -> Result<Vec<glib::variant::ObjectPath>, ServiceError> {
        if !locked.is_empty() {
            self.unlock(locked.clone())?;
            unlocked.extend(locked);
        }
        Ok(unlocked)
    }

    /// Which of `items` to read, unlocked: one in the default collection,
    /// where `put` stores, before any other, which may be older.
    fn newest(&self, items: Items) -> Result<Option<glib::variant::ObjectPath>, ServiceError> {
        let (unlocked, locked) = &items;
        if unlocked.len() + locked.len() > 1 {
            match self.collection() {
                Ok(default) => {
                    if let Some(item) = unlocked.iter().find(|item| is_in(item, &default)) {
                        return Ok(Some(item.clone()));
                    }
                    if let Some(item) = locked.iter().find(|item| is_in(item, &default)) {
                        self.unlock(vec![item.clone()])?;
                        return Ok(Some(item.clone()));
                    }
                }
                // There is no default collection.
                Err(error) if error.kind() == ServiceErrorKind::Unavailable => {}
                Err(error) => return Err(error),
            }
        }
        Ok(self.unlocked(items)?.into_iter().next())
    }

    fn secret(&self, value: &[u8]) -> Secret {
        (self.opened.0.clone(), Vec::new(), value.to_vec(), "application/octet-stream".to_owned())
    }
}

impl Given {
    fn object(
        self,
        connection: &gio::DBusConnection,
        service: &str,
        reply: &glib::Variant,
    ) -> Option<Object> {
        let path = reply.try_child_get::<glib::variant::ObjectPath>(self.at).ok()??;
        let held = (path.as_str() != "/").then(|| {
            let method = Method {
                service,
                path: path.as_str(),
                interface: self.interface,
                name: self.give_back,
            };
            Held::by_call(connection, method, None)
        });
        Some((path, held))
    }
}

impl SecureStorage for LinuxSecureStorage {
    fn traits(&self) -> SecureStorageTraits {
        // The Secret Service answers any program on the session bus, and
        // states no limit on a secret's length.
        SecureStorageTraits { isolated_per_app: false, ..SecureStorageTraits::default() }
    }

    fn put(&self, name: &str, secret: &[u8]) -> Result<(), ServiceError> {
        let session = Session::open(self.service)?;
        let collection = session.collection()?;
        let properties: HashMap<String, glib::Variant> = HashMap::from([
            (format!("{ITEM_INTERFACE}.Label"), format!("{} — {name}", self.app).to_variant()),
            (format!("{ITEM_INTERFACE}.Attributes"), self.attributes(name).to_variant()),
        ]);
        let arguments = (properties, session.secret(secret), true).to_variant();
        let create = || {
            session.ask_for(
                prompt_at(1),
                collection.as_str(),
                COLLECTION_INTERFACE,
                "CreateItem",
                &arguments,
                "store the secret",
            )
        };
        // Only what the service says is locked is unlocked: any other failure
        // may have stored the secret, or would come again (review A4).
        let (made, prompt) = match create() {
            Err(failure) if failure.locked => {
                session.unlock(vec![collection.clone()])?;
                create()?
            }
            other => other?,
        };
        let prompted = prompt.1.is_some();
        if !session.prompt(prompt)? {
            return Err(error("store the secret", "the person declined"));
        }
        let made = made.try_child_get::<glib::variant::ObjectPath>(0).ok().flatten();
        // After a prompt not every keyring may say which item it made.
        if made.is_some_and(|item| item.as_str() != "/")
            || (prompted && session.has_in(&collection, &self.attributes(name))?)
        {
            Ok(())
        } else {
            Err(error("store the secret", "it names no item, and has none"))
        }
    }

    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        let session = Session::open(self.service)?;
        let attributes = self.attributes(name);
        let mut items = session.search(&attributes)?;
        if items.0.is_empty() && items.1.is_empty() && session.reveal()? {
            items = session.search(&attributes)?;
        }
        let Some(item) = session.newest(items)? else {
            return Ok(None);
        };
        let reply = session.call(
            item.as_str(),
            ITEM_INTERFACE,
            "GetSecret",
            &(session.opened.0.clone(),).to_variant(),
            "read the secret",
        )?;
        let (_, _, value, _) = reply
            .child_value(0)
            .get::<Secret>()
            .ok_or_else(|| error("read the secret", "an unexpected answer"))?;
        Ok(Some(value))
    }

    fn delete(&self, name: &str) -> Result<(), ServiceError> {
        let session = Session::open(self.service)?;
        // What is found goes first, whatever the person says to the hidden ones.
        loop {
            for item in session.unlocked(session.search(&self.attributes(name))?)? {
                let (_, prompt) = session.ask_for(
                    prompt_at(0),
                    item.as_str(),
                    ITEM_INTERFACE,
                    "Delete",
                    &().to_variant(),
                    "delete the secret",
                )?;
                if !session.prompt(prompt)? {
                    return Err(error("delete the secret", "the person declined"));
                }
            }
            if !session.reveal()? {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A keyring's daemon in a folder of its own. However the test ends, the
    /// daemon is ended first, and then the folder goes.
    struct Daemon {
        home: std::path::PathBuf,
        child: Option<std::process::Child>,
    }

    impl Drop for Daemon {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the daemon may have exited and the folder be gone; the test looks for it"
        )]
        fn drop(&mut self) {
            if let Some(child) = &mut self.child {
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }

    /// The folder of the keyring that is to answer as `service`.
    fn home_of(service: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("rustnative-keyring-{}-{service}", std::process::id()))
    }

    /// A real GNOME Keyring on the test's private bus, its login keyring
    /// created and unlocked with a throwaway password in a scratch home.
    fn keyring() -> Result<Option<Daemon>, String> {
        let mut program = std::process::Command::new("gnome-keyring-daemon");
        program.args(["--foreground", "--unlock", "--components=secrets"]);
        start(program, SERVICE, Duration::from_secs(60))
    }

    /// Starts `program` and waits until its default keyring answers as
    /// `service`. `None` if there is no such program, which is all that a test
    /// may skip for; the error says what else went wrong.
    fn start(
        mut program: std::process::Command,
        service: &'static str,
        limit: Duration,
    ) -> Result<Option<Daemon>, String> {
        use std::io::Write as _;
        // The person's own, say: the test would write to it.
        if Session::open(service).is_ok() {
            return Err("a keyring answers already; run under tools/linux-session.sh".to_owned());
        }
        let home = home_of(service);
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best-effort cleanup: the path may already be gone"
        )]
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).map_err(|e| format!("the keyring has no folder: {e}"))?;
        let mut daemon = Daemon { home: home.clone(), child: None };
        let said = home.join("stderr");
        let stderr =
            std::fs::File::create(&said).map_err(|e| format!("the keyring has no stderr: {e}"))?;
        let child = program
            .env("HOME", &home)
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_RUNTIME_DIR", &home)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(stderr)
            .spawn();
        let child = match child {
            Ok(child) => daemon.child.insert(child),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("the keyring cannot be started: {error}")),
        };
        // One that has ended takes none, and is found below.
        let password = child.stdin.take().map(|mut stdin| stdin.write_all(b"test-only-password"));
        let until = Instant::now() + limit;
        let why = loop {
            if Session::open(service).and_then(|session| session.collection()).is_ok() {
                return Ok(Some(daemon));
            }
            match child.try_wait() {
                Ok(None) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Ok(None) => break format!("the keyring runs, but did not answer in {limit:?}"),
                Ok(Some(status)) => {
                    break format!("the keyring ended before it answered, {status}");
                }
                Err(error) => break format!("whether the keyring runs is not known: {error}"),
            }
        };
        let said = std::fs::read_to_string(&said).unwrap_or_else(|error| error.to_string());
        Err(format!("{why}; it was given its password: {password:?}; it said: {said}"))
    }

    // All were skipped as "not installed"; only the first one is.
    #[test]
    fn a_keyring_that_is_there_and_does_not_answer_is_no_reason_to_skip() {
        use std::process::Command;
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            crate::skip::skip("no session bus (run under tools/linux-session.sh)");
            return;
        }
        let shell = |script: &str| {
            let mut shell = Command::new("sh");
            shell.args(["-c", script]);
            shell
        };
        let (long, short) = (Duration::from_secs(60), Duration::from_millis(300));
        let folder = Command::new(std::env::temp_dir());
        let cases: [(_, _, _, &[&str]); 4] = [
            ("dev.rustnative.KeyringMissing", Command::new("rustnative-no-keyring"), long, &[]),
            ("dev.rustnative.KeyringNoProgram", folder, long, &["cannot be started"]),
            (
                "dev.rustnative.KeyringEnds",
                shell("echo made up >&2; exit 3"),
                long,
                &["ended before it answered, exit status: 3", "it said: made up"],
            ),
            ("dev.rustnative.KeyringSilent", shell("exec sleep 60"), short, &["did not answer"]),
        ];
        for (service, program, limit, why) in cases {
            let missing = start(program, service, limit).map(|daemon| daemon.is_none());
            if why.is_empty() {
                assert_eq!(missing, Ok(true), "{service}");
            } else {
                let said = missing.expect_err(service);
                assert!(why.iter().all(|why| said.contains(why)), "{service}: {said}");
            }
            assert!(!home_of(service).exists(), "{service}: its folder is left");
        }
    }

    // Task 6.5
    #[test]
    fn without_a_keyring_the_store_says_so_within_seconds() {
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            crate::skip::skip("no session bus (run under tools/linux-session.sh)");
            return;
        }
        // A name nobody owns and no service file starts.
        let absent = LinuxSecureStorage {
            app: "com.example.Tests".to_owned(),
            service: "dev.rustnative.NoSecrets",
        };
        // One that is there and never answers.
        let hangs = LinuxSecureStorage { service: "dev.rustnative.HungSecrets", ..absent.clone() };
        let mut hung = secret_service(
            hangs.service,
            std::sync::Arc::new(|method, _| {
                // Until the test is done with it.
                crate::desktop::fake_bus::hold();
                Ok(match method {
                    "OpenSession" => ("".to_variant(), path_of("/session")).to_variant(),
                    _ => ().to_variant(),
                })
            }),
        );
        for store in [absent, hangs] {
            let started = Instant::now();
            let refused = store.get("token").expect_err(store.service);
            let took = started.elapsed();
            assert_eq!(refused.kind(), ServiceErrorKind::Unavailable, "{refused}");
            assert!(took < Duration::from_secs(5), "{} took {took:?}", store.service);
        }
        // Review A5's shape: the session it opens after all is closed.
        hung.release();
        let until = Instant::now() + Duration::from_secs(5);
        while hung.calls_to("Close").is_empty() {
            assert!(Instant::now() < until, "the late session stays open");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// An item of the default collection, and one of another, whose name only
    /// begins like that one's.
    const NEW: &str = "/collection/1";
    const OLD: &str = "/collection_old/1";

    /// A Secret Service whose methods all answer through `handler`.
    fn secret_service(
        name: &str,
        handler: crate::desktop::fake_bus::Handler,
    ) -> crate::desktop::fake_bus::FakeService {
        secret_service_by_path(
            name,
            &std::sync::Arc::new(move |_: &str, method: &str, given: &glib::Variant| {
                handler(method, given)
            }),
        )
    }

    fn secret_service_by_path(
        name: &str,
        answers: &std::sync::Arc<
            impl Fn(&str, &str, &glib::Variant) -> Result<glib::Variant, String> + Send + Sync + 'static,
        >,
    ) -> crate::desktop::fake_bus::FakeService {
        let service = r#"<node><interface name="org.freedesktop.Secret.Service">
            <method name="OpenSession"><arg type="s" direction="in"/><arg type="v" direction="in"/>
              <arg type="v" direction="out"/><arg type="o" direction="out"/></method>
            <method name="SearchItems"><arg type="a{ss}" direction="in"/>
              <arg type="ao" direction="out"/><arg type="ao" direction="out"/></method>
            <method name="ReadAlias"><arg type="s" direction="in"/>
              <arg type="o" direction="out"/></method>
            <method name="Unlock"><arg type="ao" direction="in"/>
              <arg type="ao" direction="out"/><arg type="o" direction="out"/></method>
            </interface></node>"#;
        let session = r#"<node><interface name="org.freedesktop.Secret.Session">
            <method name="Close"/></interface></node>"#;
        let prompt = r#"<node><interface name="org.freedesktop.Secret.Prompt">
            <method name="Prompt"><arg type="s" direction="in"/></method>
            <method name="Dismiss"/></interface></node>"#;
        let collection = r#"<node><interface name="org.freedesktop.Secret.Collection">
            <method name="CreateItem"><arg type="a{sv}" direction="in"/>
              <arg type="(oayays)" direction="in"/><arg type="b" direction="in"/>
              <arg type="o" direction="out"/><arg type="o" direction="out"/></method>
            </interface></node>"#;
        let item = r#"<node><interface name="org.freedesktop.Secret.Item">
            <method name="GetSecret"><arg type="o" direction="in"/>
              <arg type="(oayays)" direction="out"/></method>
            <method name="Delete"><arg type="o" direction="out"/></method>
            </interface></node>"#;
        let properties = r#"<node><interface name="org.freedesktop.DBus.Properties">
            <method name="Get"><arg type="s" direction="in"/><arg type="s" direction="in"/>
              <arg type="v" direction="out"/></method>
            </interface></node>"#;
        let objects = [
            (SERVICE_PATH, service),
            ("/session", session),
            ("/prompt", prompt),
            ("/collection", collection),
            (NEW, item),
            (OLD, item),
            (SERVICE_PATH, properties),
            ("/collection", properties),
            ("/collection_old", properties),
        ];
        crate::desktop::fake_bus::FakeService::start(
            name,
            objects
                .into_iter()
                .map(|(path, xml)| {
                    let answers = std::sync::Arc::clone(answers);
                    crate::desktop::fake_bus::Object {
                        path: path.to_owned(),
                        xml: xml.to_owned(),
                        handler: std::sync::Arc::new(move |method, given| {
                            answers(path, method, given)
                        }),
                    }
                })
                .collect(),
        )
    }

    // L6-F51
    #[test]
    fn a_locked_keyring_does_not_hold_the_gtk_thread_for_the_person() {
        crate::gtk::testing::on_gtk(|| {
            let nothing: Vec<glib::variant::ObjectPath> = Vec::new();
            let locked = vec![path_of("/item")];
            let answers = HashMap::from([
                ("OpenSession", ("".to_variant(), path_of("/session")).to_variant()),
                ("SearchItems", (nothing.clone(), locked).to_variant()),
                ("Unlock", (nothing, path_of("/prompt")).to_variant()),
            ]);
            let service = secret_service(
                "dev.rustnative.LockedSecrets",
                std::sync::Arc::new(move |method, _| {
                    Ok(answers.get(method).cloned().unwrap_or_else(|| ().to_variant()))
                }),
            );
            let store = LinuxSecureStorage {
                app: "com.example.Tests".to_owned(),
                service: "dev.rustnative.LockedSecrets",
            };
            let started = Instant::now();
            let refused = store.get("token").expect_err("the keyring is locked");
            assert!(refused.to_string().contains("from a task"), "{refused}");
            assert_eq!(refused.kind(), ServiceErrorKind::Other, "it is there, and locked");
            assert!(started.elapsed() < Duration::from_secs(5));
            assert!(service.calls_to("Prompt").is_empty(), "nobody was asked");
            // Sent, not waited for.
            crate::gtk::testing::pump_until("the prompt to go", Duration::from_secs(5), || {
                service.calls_to("Dismiss").len() == 1 && service.calls_to("Close").len() == 1
            });
        });
    }

    /// A keyring whose `CreateItem` answers with `create`, in order, and that
    /// has the item `there` after.
    fn storing(
        name: &'static str,
        create: Vec<Result<glib::Variant, String>>,
        there: &str,
    ) -> Storing {
        let left = std::sync::Mutex::new(create.into_iter());
        let nothing: Vec<glib::variant::ObjectPath> = Vec::new();
        let found = (vec![path_of(there)], nothing.clone()).to_variant();
        let service = secret_service(
            name,
            std::sync::Arc::new(move |method, _| match method {
                "OpenSession" => Ok(("".to_variant(), path_of("/session")).to_variant()),
                "ReadAlias" => Ok((path_of("/collection"),).to_variant()),
                "Unlock" => Ok((nothing.clone(), path_of("/")).to_variant()),
                "SearchItems" => Ok(found.clone()),
                "CreateItem" => left
                    .lock()
                    .map_err(|_| "a test that panicked")?
                    .next()
                    .unwrap_or_else(|| Err("asked too often".to_owned())),
                _ => Ok(().to_variant()),
            }),
        );
        let store = LinuxSecureStorage { app: "com.example.Tests".to_owned(), service: name };
        Storing { service, store }
    }

    struct Storing {
        service: crate::desktop::fake_bus::FakeService,
        store: LinuxSecureStorage,
    }

    // Review A4
    #[test]
    fn a_keyring_is_unlocked_only_when_it_says_that_it_is_locked() {
        let stored = || Ok((path_of("/item"), path_of("/")).to_variant());
        let locked = Err(format!("{IS_LOCKED}: unlock it first"));
        let keyring = storing("dev.rustnative.StoresLocked", vec![locked, stored()], OLD);
        keyring.store.put("token", b"secret").expect("stored once unlocked");
        assert_eq!(keyring.service.calls_to("Unlock").len(), 1);

        let refused = Err("the disk is full".to_owned());
        let keyring = storing("dev.rustnative.StoresNothing", vec![refused, stored()], OLD);
        let refused = keyring.store.put("token", b"secret").expect_err("the disk is full");
        assert_eq!(refused.kind(), ServiceErrorKind::Other, "a keyring that answers is there");
        assert!(keyring.service.calls_to("Unlock").is_empty(), "it was not locked");
        assert_eq!(keyring.service.calls_to("CreateItem").len(), 1, "nor is it asked again");
    }

    // Each was taken for "saved".
    #[test]
    fn a_keyring_that_made_no_item_has_not_saved_the_secret() {
        let made_none = || vec![Ok((path_of("/"), path_of("/")).to_variant())];
        let keyring = storing("dev.rustnative.MakesNothing", made_none(), NEW);
        let refused = keyring.store.put("token", b"secret").expect_err("nothing was made");
        assert!(refused.to_string().contains("names no item"), "{refused}");

        // The person agrees, and the keyring does not say what it made.
        for (name, there, saved) in [
            ("dev.rustnative.MadeAfterAsking", NEW, true),
            ("dev.rustnative.NotMadeAfterAsking", OLD, false),
        ] {
            let asks = vec![Ok((path_of("/"), path_of("/prompt")).to_variant())];
            let Storing { service, store } = storing(name, asks, there);
            // Not on this thread, which may be the one that GTK is on.
            let putting = std::thread::spawn(move || store.put("token", b"secret"));
            let until = Instant::now() + Duration::from_secs(5);
            while service.calls_to("Prompt").is_empty() {
                assert!(Instant::now() < until, "{name}: nobody is asked");
                std::thread::sleep(Duration::from_millis(10));
            }
            let agreed = (false, path_of("/").to_variant()).to_variant();
            service.emit("/prompt", PROMPT_INTERFACE, "Completed", agreed);
            let outcome = putting.join().expect("it ends");
            assert_eq!(outcome.is_ok(), saved, "{name}: {outcome:?}");
        }
    }

    type Names = &'static [&'static str];

    /// A person's keyrings that hold the items `unlocked` and `locked`, and
    /// what the service answers for the default one.
    fn holding(
        name: &'static str,
        (unlocked, locked): (Names, Names),
        default: Result<&str, &str>,
    ) -> Storing {
        let paths = |items: &[&str]| items.iter().map(|item| path_of(item)).collect::<Vec<_>>();
        let found = (paths(unlocked), paths(locked)).to_variant();
        let default = default.map(|path| (path_of(path),).to_variant()).map_err(str::to_owned);
        let nothing = (paths(&[]), path_of("/")).to_variant();
        let secret: Secret = (path_of("/session"), Vec::new(), b"secret".to_vec(), String::new());
        let secret = (secret,).to_variant();
        let service = secret_service(
            name,
            std::sync::Arc::new(move |method, _| match method {
                "OpenSession" => Ok(("".to_variant(), path_of("/session")).to_variant()),
                "ReadAlias" => default.clone(),
                "SearchItems" => Ok(found.clone()),
                "Unlock" => Ok(nothing.clone()),
                "GetSecret" => Ok(secret.clone()),
                _ => Ok(().to_variant()),
            }),
        );
        let store = LinuxSecureStorage { app: "com.example.Tests".to_owned(), service: name };
        Storing { service, store }
    }

    // `get` read whichever came first, and so the old secret after the
    // person had made another keyring the default.
    #[test]
    fn a_secret_in_the_default_keyring_is_read_before_one_in_another() {
        let there = Ok("/collection");
        // (name, the items found, the default, the one read, the ones unlocked)
        let cases: [(_, (Names, Names), _, _, Names); 5] = [
            ("dev.rustnative.BothOpen", (&[OLD, NEW], &[]), there, NEW, &[]),
            ("dev.rustnative.NewLocked", (&[OLD], &[NEW]), there, NEW, &[NEW]),
            ("dev.rustnative.OldLocked", (&[NEW], &[OLD]), there, NEW, &[]),
            ("dev.rustnative.OldAlone", (&[], &[OLD]), there, OLD, &[OLD]),
            // `/` is none.
            ("dev.rustnative.NoDefault", (&[OLD, NEW], &[]), Ok("/"), OLD, &[]),
        ];
        for (name, items, default, wanted, unlocked) in cases {
            let keyring = holding(name, items, default);
            assert_eq!(keyring.store.get("token").unwrap().as_deref(), Some(&b"secret"[..]));
            let read = keyring.service.calls_to("GetSecret");
            let read: Vec<&str> = read.iter().map(|call| call.path.as_str()).collect();
            assert_eq!(read, [wanted], "{name}");
            let asked = keyring.service.calls_to("Unlock");
            let asked: Vec<_> = asked.iter().map(|call| call.parameters.clone()).collect();
            let wanted = unlocked.iter().map(|item| (vec![path_of(item)],).to_variant());
            assert_eq!(asked, wanted.collect::<Vec<_>>(), "{name}: unlocks no other");
        }
        // Which is the default is not known: neither is which is the newest.
        let keyring = holding("dev.rustnative.NoAnswer", (&[OLD, NEW], &[]), Err("failed"));
        assert!(keyring.store.get("token").is_err());
        assert!(keyring.service.calls_to("GetSecret").is_empty());
    }

    /// A person's keyring that may hold the secret looked for.
    #[derive(Clone, Copy)]
    struct Shut {
        path: &'static str,
        locked: bool,
        /// Whether it keeps its items to itself while it is locked.
        hides: bool,
        /// The item with the secret.
        holds: Option<&'static str>,
        /// Whether it has an item of another name.
        other: bool,
    }

    impl Shut {
        const DEFAULT: Self =
            Self { path: "/collection", locked: true, hides: true, holds: None, other: true };
        const OTHER: Self = Self { path: "/collection_old", ..Self::DEFAULT };

        const fn holding(self, item: &'static str) -> Self {
            Self { holds: Some(item), ..self }
        }

        const fn unlocked(self) -> Self {
            Self { locked: false, ..self }
        }

        const fn showing(self) -> Self {
            Self { hides: false, ..self }
        }
    }

    /// What `Unlock` does.
    #[derive(Clone, Copy, PartialEq)]
    enum Unlocks {
        AtOnce,
        AsksFirst,
        Nothing,
    }

    /// Keyrings that open and lose items as they are told to.
    struct Shutting {
        keyrings: std::sync::Arc<std::sync::Mutex<Vec<Shut>>>,
        service: crate::desktop::fake_bus::FakeService,
        store: LinuxSecureStorage,
    }

    fn shutting(name: &'static str, keyrings: &[Shut], unlocks: Unlocks) -> Shutting {
        let keyrings = std::sync::Arc::new(std::sync::Mutex::new(keyrings.to_vec()));
        let kept = std::sync::Arc::clone(&keyrings);
        let paths = |items: &mut dyn Iterator<Item = String>| -> Vec<_> {
            items.map(|item| path_of(&item)).collect()
        };
        let answers = move |path: &str, method: &str, given: &glib::Variant| {
            let mut keyrings = kept.lock().map_err(|_| "a test that panicked")?;
            let found = |locked| {
                let searched = |ring: &&Shut| ring.locked == locked && !(ring.locked && ring.hides);
                let found = keyrings.iter().filter(searched).filter_map(|ring| ring.holds);
                paths(&mut found.map(str::to_owned))
            };
            Ok(match method {
                "OpenSession" => ("".to_variant(), path_of("/session")).to_variant(),
                "ReadAlias" => (path_of("/collection"),).to_variant(),
                "SearchItems" => (found(false), found(true)).to_variant(),
                "Unlock" => {
                    let asks = if unlocks == Unlocks::AsksFirst { "/prompt" } else { "/" };
                    if unlocks == Unlocks::AtOnce {
                        open(&mut keyrings);
                    }
                    (paths(&mut std::iter::empty()), path_of(asks)).to_variant()
                }
                "Delete" => {
                    for ring in keyrings.iter_mut().filter(|ring| ring.holds == Some(path)) {
                        ring.holds = None;
                    }
                    (path_of("/"),).to_variant()
                }
                "GetSecret" => {
                    let secret = path.as_bytes().to_vec();
                    let secret: Secret = (path_of("/session"), Vec::new(), secret, String::new());
                    (secret,).to_variant()
                }
                "Get" => {
                    let ring = keyrings.iter().find(|ring| ring.path == path);
                    let value = match (given.child_value(1).str(), ring) {
                        (Some("Collections"), _) => {
                            paths(&mut keyrings.iter().map(|ring| ring.path.to_owned()))
                                .to_variant()
                        }
                        (Some("Locked"), Some(ring)) => ring.locked.to_variant(),
                        (Some("Items"), Some(ring)) if ring.locked && ring.hides => {
                            paths(&mut std::iter::empty()).to_variant()
                        }
                        (Some("Items"), Some(ring)) => {
                            let other = ring.other.then(|| format!("{path}/other"));
                            let all = ring.holds.map(str::to_owned).into_iter().chain(other);
                            paths(&mut { all }).to_variant()
                        }
                        _ => return Err("no such property".to_owned()),
                    };
                    (value,).to_variant()
                }
                _ => ().to_variant(),
            })
        };
        let service = secret_service_by_path(name, &std::sync::Arc::new(answers));
        let store = LinuxSecureStorage { app: "com.example.Tests".to_owned(), service: name };
        Shutting { keyrings, service, store }
    }

    fn open(keyrings: &mut [Shut]) {
        for keyring in keyrings {
            keyring.locked = false;
        }
    }

    impl Shutting {
        fn hold(&self) -> Vec<&'static str> {
            let keyrings = self.keyrings.lock().expect("no test that panicked");
            keyrings.iter().filter_map(|keyring| keyring.holds).collect()
        }

        /// What `ask` answers when the person takes `after` over the keyring's
        /// question, and then unlocks it or `declines`.
        fn answered<T: Send>(
            &self,
            after: Duration,
            declines: bool,
            ask: impl FnOnce(&LinuxSecureStorage) -> T + Send,
        ) -> T {
            // Not on this thread, which may be the one that GTK is on.
            std::thread::scope(|scope| {
                let asking = scope.spawn(|| ask(&self.store));
                let until = Instant::now() + Duration::from_secs(5);
                while self.service.calls_to("Prompt").is_empty() {
                    assert!(Instant::now() < until, "{}: nobody is asked", self.store.service);
                    std::thread::sleep(Duration::from_millis(10));
                }
                std::thread::sleep(after);
                if !declines {
                    open(&mut self.keyrings.lock().expect("no test that panicked"));
                }
                let answer = (declines, path_of("/").to_variant()).to_variant();
                self.service.emit("/prompt", PROMPT_INTERFACE, "Completed", answer);
                asking.join().expect("it ends")
            })
        }
    }

    // KeePassXC finds nothing in a database that is locked: `None` was the
    // answer, and an application stored a new key over the one it had.
    #[test]
    fn a_secret_in_a_locked_keyring_is_not_said_to_be_missing() {
        let (default, other) = (Shut::DEFAULT, Shut::OTHER);
        // (name, the keyrings, the item read, how often one is unlocked)
        let cases: [(_, &[Shut], _, _); 7] = [
            ("dev.rustnative.HidesIt", &[default.holding(NEW)], Some(NEW), 1),
            (
                "dev.rustnative.OtherHidesIt",
                &[default.unlocked(), other.holding(OLD)],
                Some(OLD),
                1,
            ),
            // Nothing is asked for what is there, or is known not to be.
            ("dev.rustnative.OpenHasIt", &[default.unlocked().holding(NEW), other], Some(NEW), 0),
            ("dev.rustnative.OpenHasNone", &[default.unlocked()], None, 0),
            ("dev.rustnative.ShowsNone", &[default.showing(), other.showing()], None, 0),
            ("dev.rustnative.HidesNone", &[default, other], None, 1),
            ("dev.rustnative.ShowsNothing", &[Shut { other: false, ..default.showing() }], None, 1),
        ];
        for (name, keyrings, wanted, unlocked) in cases {
            let keyring = shutting(name, keyrings, Unlocks::AtOnce);
            let read = keyring.store.get("token").expect(name);
            assert_eq!(read.as_deref(), wanted.map(str::as_bytes), "{name}");
            assert_eq!(keyring.service.calls_to("Unlock").len(), unlocked, "{name}");
        }
    }

    #[test]
    fn a_keyring_that_stays_locked_is_an_error_and_never_an_absent_secret() {
        let hidden = [Shut::DEFAULT.holding(NEW)];
        let keyring = shutting("dev.rustnative.StaysLocked", &hidden, Unlocks::Nothing);
        let refused = keyring.store.get("token").expect_err("it is locked");
        assert!(refused.to_string().contains("stays locked"), "{refused}");
        assert_eq!(refused.kind(), ServiceErrorKind::Other, "there is a keyring");
        assert!(keyring.store.delete("token").is_err(), "said to be deleted, and there");
        assert_eq!(keyring.hold(), [NEW]);

        let keyring = shutting("dev.rustnative.Declined", &hidden, Unlocks::AsksFirst);
        let read = keyring.answered(Duration::ZERO, true, |store| store.get("token"));
        assert!(read.expect_err("the person declined").to_string().contains("declined"));

        // Whoever takes longer than all calls may together has their answer
        // waited for.
        let keyring = shutting("dev.rustnative.SlowTyping", &hidden, Unlocks::AsksFirst);
        let slow = OPERATION_LIMIT + Duration::from_millis(500);
        let read = keyring.answered(slow, false, |store| store.get("token"));
        assert_eq!(read.expect("unlocked").as_deref(), Some(NEW.as_bytes()));

        let keyring = shutting("dev.rustnative.NoKeyrings", &[], Unlocks::Nothing);
        for answer in [keyring.store.get("token").map(drop), keyring.store.delete("token")] {
            let refused = answer.expect_err("there is no keyring");
            assert_eq!(refused.kind(), ServiceErrorKind::Unavailable, "{refused}");
        }
    }

    #[test]
    fn a_locked_keyring_that_shows_no_items_does_not_hold_the_gtk_thread() {
        crate::gtk::testing::on_gtk(|| {
            let hidden = [Shut::DEFAULT.holding(NEW)];
            let keyring = shutting("dev.rustnative.HidesFromGtk", &hidden, Unlocks::AsksFirst);
            for answer in [keyring.store.get("token").map(drop), keyring.store.delete("token")] {
                let refused = answer.expect_err("the keyring is locked");
                assert!(refused.to_string().contains("from a task"), "{refused}");
            }
            assert!(keyring.service.calls_to("Prompt").is_empty(), "nobody was asked");
        });
    }

    // One in a locked keyring stayed, and was read again once that was open.
    #[test]
    fn a_deleted_secret_is_gone_from_the_locked_keyrings_too() {
        let both = [Shut::DEFAULT.unlocked().holding(NEW), Shut::OTHER.holding(OLD)];
        let keyring = shutting("dev.rustnative.DeletesBoth", &both, Unlocks::AtOnce);
        keyring.store.delete("token").expect("deleted");
        assert!(keyring.hold().is_empty(), "{:?}", keyring.hold());

        let keyring = shutting("dev.rustnative.DeletesOne", &both, Unlocks::AsksFirst);
        let deleted = keyring.answered(Duration::ZERO, true, |store| store.delete("token"));
        assert!(deleted.is_err(), "one is left");
        assert_eq!(keyring.hold(), [OLD], "the one that could be deleted is");
    }

    // It was taken for "nothing found", and so for "no secret" and "deleted".
    #[test]
    fn a_search_answered_with_something_else_is_an_error() {
        let service = r#"<node><interface name="org.freedesktop.Secret.Service">
            <method name="OpenSession"><arg type="s" direction="in"/><arg type="v" direction="in"/>
              <arg type="v" direction="out"/><arg type="o" direction="out"/></method>
            <method name="SearchItems"><arg type="a{ss}" direction="in"/>
              <arg type="as" direction="out"/><arg type="as" direction="out"/></method>
            </interface></node>"#;
        let name = "dev.rustnative.OddSearch";
        let object = crate::desktop::fake_bus::Object {
            path: SERVICE_PATH.to_owned(),
            xml: service.to_owned(),
            handler: std::sync::Arc::new(|method, _| {
                Ok(match method {
                    "OpenSession" => ("".to_variant(), path_of("/session")).to_variant(),
                    _ => (vec![NEW], vec![OLD]).to_variant(),
                })
            }),
        };
        let _service = crate::desktop::fake_bus::FakeService::start(name, vec![object]);
        let store = LinuxSecureStorage { app: "com.example.Tests".to_owned(), service: name };
        for answer in [store.get("token").map(drop), store.delete("token")] {
            let refused = answer.expect_err("not an answer");
            assert!(refused.to_string().contains("search: an unexpected answer"), "{refused}");
        }
    }

    // Review A4: the calls share one limit, on whichever thread they are made.
    #[test]
    fn a_keyring_that_stops_answering_holds_its_caller_for_one_limit() {
        crate::gtk::testing::on_gtk(|| {
            let service = secret_service(
                "dev.rustnative.StopsAnswering",
                std::sync::Arc::new(|method, _| match method {
                    "OpenSession" => Ok(("".to_variant(), path_of("/session")).to_variant()),
                    "ReadAlias" => {
                        // Most of the limit, and then nothing at all.
                        std::thread::sleep(Duration::from_secs(3));
                        Ok((path_of("/collection"),).to_variant())
                    }
                    _ => {
                        crate::desktop::fake_bus::hold();
                        Err("too late".to_owned())
                    }
                }),
            );
            let store = LinuxSecureStorage {
                app: "com.example.Tests".to_owned(),
                service: "dev.rustnative.StopsAnswering",
            };
            let started = Instant::now();
            assert!(store.put("token", b"secret").is_err());
            let took = started.elapsed();
            assert!(took < OPERATION_LIMIT + Duration::from_secs(1), "{took:?}");
            assert!(service.calls_to("Unlock").is_empty(), "no answer is not a lock");
        });
    }

    struct Keyring(LinuxSecureStorage);

    impl rustnative_conformance::services::ServiceHost for Keyring {
        fn services(&self) -> rustnative_core::Services {
            rustnative_core::Services::default()
                .with_secure_storage(std::sync::Arc::new(self.0.clone()))
        }
    }

    fn path_of(text: &str) -> glib::variant::ObjectPath {
        path(text).expect("an object path")
    }

    #[test]
    fn a_secret_round_trips_through_the_keyring_and_is_deleted() {
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            crate::skip::skip("no session bus (run under tools/linux-session.sh)");
            return;
        }
        let Some(daemon) = keyring().unwrap_or_else(|why| panic!("{why}")) else {
            crate::skip::skip("gnome-keyring-daemon is not installed");
            return;
        };
        let store = LinuxSecureStorage::new("com.example.Tests");
        let other = LinuxSecureStorage::new("com.example.Other");
        assert_eq!(store.get("token").unwrap(), None);
        store.put("token", b"first").unwrap();
        store.put("token", b"second").unwrap();
        other.put("token", b"theirs").unwrap();
        assert_eq!(
            store.get("token").unwrap().as_deref(),
            Some(&b"second"[..]),
            "replaced, and per application"
        );
        store.delete("token").unwrap();
        assert_eq!(store.get("token").unwrap(), None);
        assert_eq!(other.get("token").unwrap().as_deref(), Some(&b"theirs"[..]));
        store.delete("never stored").unwrap();
        // L6-F9: any program of the same person may ask for them.
        assert!(!store.traits().hardware_backed && !store.traits().isolated_per_app);
        assert_eq!(
            rustnative_conformance::services::secure_storage(&Keyring(store)),
            rustnative_conformance::services::Outcome::Passed
        );
        let home = daemon.home.clone();
        assert!(home.exists());
        drop(daemon);
        assert!(!home.exists(), "{} is left", home.display());
    }
}
