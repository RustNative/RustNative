//! Service contract suites (`L3.9`, plan task 3.10): what every
//! implementation of a service in `rustnative_core::services` must do, written
//! once over a [`ServiceHost`] and run against the core's fakes here
//! (`tests/services_fake.rs`) and, in wave 6, against each backend's real
//! services.
//!
//! A suite either finds the service absent and answers
//! [`Outcome::Unsupported`], or exercises it and panics on the first
//! broken promise: the same inputs give the same observable result on
//! every host.

use std::future::Future;
use std::sync::Arc;

use rustnative_core::services::{
    DocumentService, ServiceError, ShareRequest, WorkConstraints, WorkScheduler,
};
use rustnative_core::{
    HttpRequest, HttpResponse, HttpService, NodeId, Redirects, Services, StateChange, StateStore,
    WindowId,
};

/// What a host offers the suites.
pub trait ServiceHost {
    /// The services under test.
    fn services(&self) -> Services;

    /// Runs `future` to completion — the host's own executor, or
    /// [`block_on`] for services that answer at once.
    fn block_on<F: Future>(&self, future: F) -> F::Output {
        block_on(future)
    }

    /// A document location the host may write and read back, if it has a
    /// document service.
    fn document_location(&self) -> Option<String> {
        None
    }

    /// The origin (`scheme://host:port`) of a server the host's HTTP
    /// service reaches that answers [`http`]'s fixture: `GET
    /// /conformance/echo` with `200`, the header `x-conformance: yes` and
    /// the body `hello`, and `GET /conformance/moved` with `302` to
    /// `/conformance/echo`. `None`: the host has no such server.
    fn http_origin(&self) -> Option<String> {
        None
    }

    /// Why the host's HTTP service cannot hand back a redirect it was told
    /// not to follow (a browser's `fetch` answers one with an opaque
    /// response that names no `Location`), if it cannot: a declared gap,
    /// as `crate::gaps` declares a driver's (U37 fix round 2, R4). The
    /// [`http`] suite then requires [`Redirects::Stop`] to fail with an
    /// error, never to hand back an empty success, and fails if the
    /// redirect comes back after all, so the declaration cannot outlive
    /// the gap. `None` (the default): the redirect must come back as sent.
    fn http_redirects_hidden(&self) -> Option<&'static str> {
        None
    }

    /// The notifications the host shows, oldest first (title, body), if it
    /// can tell; if not, [`Self::notifications_unseen`] says why.
    fn notifications_shown(&self) -> Option<Vec<(String, String)>> {
        None
    }

    /// Why the host cannot tell which notifications it shows, if it cannot: a
    /// declared gap, as [`Self::http_redirects_hidden`] is. Without it the
    /// [`notifications`] suite fails on a host that does not tell, rather
    /// than pass without having looked.
    fn notifications_unseen(&self) -> Option<&'static str> {
        None
    }

    /// The share requests the host showed, oldest first, if it can tell; if
    /// not, [`Self::shares_unseen`] says why.
    fn shares_shown(&self) -> Option<Vec<ShareRequest>> {
        None
    }

    /// Why the host cannot tell what it showed to share, if it cannot, as
    /// [`Self::notifications_unseen`].
    fn shares_unseen(&self) -> Option<&'static str> {
        None
    }
}

/// What a suite found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Outcome {
    /// Every promise held.
    Passed,
    /// The host does not offer the service.
    Unsupported,
}

/// Wakes the thread that waits in [`block_on`].
struct Waiting(std::thread::Thread);

impl std::task::Wake for Waiting {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Runs `future` to completion on this thread, which sleeps until the future
/// is woken: by the thread that writes a file, say.
///
/// # Panics
///
/// Nothing finished the future within half a minute, or something did and
/// did not wake it.
pub fn block_on<F: Future>(future: F) -> F::Output {
    const LONG: std::time::Duration = std::time::Duration::from_secs(30);
    use std::task::{Context, Poll, Waker};
    let mut future = std::pin::pin!(future);
    let waker = Waker::from(Arc::new(Waiting(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    let start = std::time::Instant::now();
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
        std::thread::park_timeout(LONG.saturating_sub(start.elapsed()));
        let late = start.elapsed() >= LONG;
        assert!(!late, "the service's future never finished, or never woke its suite");
    }
}

fn ok<T>(result: Result<T, ServiceError>, what: &str) -> T {
    result.unwrap_or_else(|error| panic!("{what} failed: {error}"))
}

/// Key-value storage: a value written is read back; a value replaced reads
/// as the new one; a removed key reads as absent, and removing it again is
/// not an error; keys are distinct; an empty value is a value.
///
/// # Panics
///
/// A promise is broken.
pub fn storage<H: ServiceHost>(host: &H) -> Outcome {
    let services = host.services();
    let Some(storage) = services.storage() else { return Outcome::Unsupported };
    let key = |name: &str| format!("rustnative.conformance.{name}");
    assert_eq!(ok(host.block_on(storage.get(key("absent"))), "get"), None, "never written");
    ok(host.block_on(storage.set(key("a"), b"one".to_vec())), "set");
    ok(host.block_on(storage.set(key("b"), Vec::new())), "set");
    assert_eq!(ok(host.block_on(storage.get(key("a"))), "get"), Some(b"one".to_vec()));
    assert_eq!(
        ok(host.block_on(storage.get(key("b"))), "get"),
        Some(Vec::new()),
        "empty is a value"
    );
    ok(host.block_on(storage.set(key("a"), b"two".to_vec())), "set");
    assert_eq!(ok(host.block_on(storage.get(key("a"))), "get"), Some(b"two".to_vec()), "replaced");
    ok(host.block_on(storage.remove(key("a"))), "remove");
    ok(host.block_on(storage.remove(key("a"))), "removing an absent key");
    assert_eq!(ok(host.block_on(storage.get(key("a"))), "get"), None, "removed");
    assert_eq!(ok(host.block_on(storage.get(key("b"))), "get"), Some(Vec::new()), "untouched");
    ok(host.block_on(storage.remove(key("b"))), "remove");
    Outcome::Passed
}

/// The clipboard: text written is read back exactly, including text that
/// is not ASCII and text with line breaks.
///
/// # Panics
///
/// A promise is broken.
pub fn clipboard<H: ServiceHost>(host: &H) -> Outcome {
    let services = host.services();
    let Some(clipboard) = services.clipboard() else { return Outcome::Unsupported };
    for text in ["plain", "ünïcødé — ✓", "two\nlines"] {
        ok(host.block_on(clipboard.write_text(text.to_owned())), "write_text");
        let read = ok(host.block_on(clipboard.read_text()), "read_text");
        // Not `assert_eq!`: it prints what was read, which is the user's own
        // text if another program wrote the clipboard in between.
        assert!(read.as_deref() == Some(text), "another text than {text:?} was read back");
    }
    Outcome::Passed
}

/// Secure storage: a secret put is got back; a replaced secret reads as
/// the new one; a deleted or never-stored name is absent; deleting it again
/// is not an error.
///
/// # Panics
///
/// A promise is broken.
pub fn secure_storage<H: ServiceHost>(host: &H) -> Outcome {
    let services = host.services();
    let Some(secrets) = services.secure_storage() else { return Outcome::Unsupported };
    let name = "rustnative.conformance.token";
    assert_eq!(ok(secrets.get("rustnative.conformance.absent"), "get"), None);
    ok(secrets.put(name, b"first"), "put");
    assert_eq!(ok(secrets.get(name), "get"), Some(b"first".to_vec()));
    ok(secrets.put(name, &[0, 255, 1]), "put");
    assert_eq!(ok(secrets.get(name), "get"), Some(vec![0, 255, 1]), "replaced, bytes kept");
    ok(secrets.delete(name), "delete");
    ok(secrets.delete(name), "deleting an absent secret");
    assert_eq!(ok(secrets.get(name), "get"), None, "deleted");
    Outcome::Passed
}

/// Persisted state: as storage, through [`StateStore`]. An
/// [`StateStore::update`] is one step: it is shown what is stored and does
/// what it is told, updates made at once from several threads lose nothing,
/// and a change that writes to the store itself gets an error, not a
/// deadlock.
///
/// One of those updates that is refused in the words of the core's own stores,
/// "another writer kept the state store locked for 2 s; nothing was written",
/// is made again, for half a minute. Any other error is a broken promise.
///
/// # Panics
///
/// A promise is broken.
pub fn state_store<H: ServiceHost>(host: &H) -> Outcome {
    let services = host.services();
    let Some(store) = services.state_store() else { return Outcome::Unsupported };
    state_store_round_trip(store.as_ref());
    state_store_updates(store);
    Outcome::Passed
}

/// What a store of the core's says when it gave up waiting for its turn.
const HELD: &str = "another writer kept the state store locked for 2 s; nothing was written";

/// An update beside other writers. On a busy machine one of them can hold the
/// store for longer than it lets the next one wait. That refusal is a promise
/// kept, not broken, so the update is made again, as an application would, for
/// half a minute. It wrote nothing, or the count of the updates is too high.
fn update_in_turn(
    store: &dyn StateStore,
    key: &str,
    change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
) -> Result<(), ServiceError> {
    let began = std::time::Instant::now();
    loop {
        match store.update(key, change) {
            Err(error)
                if error.to_string() == HELD
                    && began.elapsed() < std::time::Duration::from_secs(30) => {}
            outcome => return outcome,
        }
    }
}

fn state_store_updates(store: &Arc<dyn StateStore>) {
    let key = "rustnative.conformance.update";
    ok(store.remove(key), "remove");
    // Each step: what is found, and what is done with it.
    let steps = [
        (None, StateChange::Save(b"1".to_vec())),
        (Some(&b"1"[..]), StateChange::Keep),
        (Some(&b"1"[..]), StateChange::Remove),
        (None, StateChange::Keep),
        (None, StateChange::Save(b"0".to_vec())),
    ];
    for (expected, change) in steps {
        let mut calls = 0;
        let outcome = store.update(key, &mut |stored| {
            calls += 1;
            assert_eq!(stored, expected, "an update is shown what is stored");
            change.clone()
        });
        ok(outcome, "update");
        assert_eq!(calls, 1, "the change is asked for once");
    }

    // Two threads that load and save lose one of two counts now and then;
    // giving way between the two makes it certain.
    let writers = [(); 4].map(|()| {
        let store = Arc::clone(store);
        std::thread::spawn(move || {
            for _ in 0..25 {
                let outcome = update_in_turn(store.as_ref(), key, &mut |stored| {
                    let text = stored.map(String::from_utf8_lossy).unwrap_or_default();
                    let count = text.parse::<u32>().unwrap_or_default();
                    std::thread::yield_now();
                    StateChange::Save((count + 1).to_string().into_bytes())
                });
                ok(outcome, "update");
            }
        })
    });
    for writer in writers {
        assert!(writer.join().is_ok(), "a writer failed");
    }
    assert_eq!(ok(store.load(key), "load"), Some(b"100".to_vec()), "no update is lost");

    // On a thread of its own: a store that waits for itself never returns.
    let (done, answer) = std::sync::mpsc::channel();
    let inside = Arc::clone(store);
    std::thread::spawn(move || {
        let mut inner = Ok(());
        let outer = inside.update(key, &mut |_| {
            inner = inside.save(key, b"from inside");
            StateChange::Keep
        });
        // Nobody listens any more once the wait below has failed.
        done.send((inner.is_err(), outer.is_ok())).ok();
    });
    let answer = answer.recv_timeout(std::time::Duration::from_secs(30));
    assert_eq!(answer, Ok((true, true)), "a write from inside a change is an error");
    assert_eq!(ok(store.load(key), "load"), Some(b"100".to_vec()), "and writes nothing");
    ok(store.remove(key), "remove");
}

fn state_store_round_trip(store: &dyn StateStore) {
    let key = "rustnative.conformance.state";
    assert_eq!(ok(store.load("rustnative.conformance.absent"), "load"), None);
    ok(store.save(key, b"{\"count\":1}"), "save");
    assert_eq!(ok(store.load(key), "load"), Some(b"{\"count\":1}".to_vec()));
    ok(store.save(key, b"{\"count\":2}"), "save");
    assert_eq!(ok(store.load(key), "load"), Some(b"{\"count\":2}".to_vec()), "replaced");
    ok(store.remove(key), "remove");
    ok(store.remove(key), "removing an absent key");
    assert_eq!(ok(store.load(key), "load"), None, "removed");
}

/// Documents: bytes written to a location are read back; a rewrite
/// replaces them.
///
/// # Panics
///
/// A promise is broken.
pub fn documents<H: ServiceHost>(host: &H) -> Outcome {
    let services = host.services();
    let (Some(documents), Some(location)) = (services.documents(), host.document_location()) else {
        return Outcome::Unsupported;
    };
    let documents: &Arc<dyn DocumentService> = documents;
    ok(host.block_on(documents.write(location.clone(), b"draft".to_vec())), "write");
    assert_eq!(ok(host.block_on(documents.read(location.clone())), "read"), b"draft");
    ok(host.block_on(documents.write(location.clone(), b"final".to_vec())), "write");
    assert_eq!(ok(host.block_on(documents.read(location)), "read"), b"final", "replaced");
    Outcome::Passed
}

/// Background work: scheduled work is pending until cancelled; cancelling
/// work that is not pending is not an error.
///
/// # Panics
///
/// A promise is broken.
pub fn work<H: ServiceHost>(host: &H) -> Outcome {
    let services = host.services();
    let Some(work) = services.work() else { return Outcome::Unsupported };
    let name = "rustnative.conformance.sync";
    ok(work.schedule(name, WorkConstraints::default()), "schedule");
    assert!(ok(work.is_pending(name), "is_pending"), "scheduled work is pending");
    ok(work.cancel(name), "cancel");
    assert!(!ok(work.is_pending(name), "is_pending"), "cancelled work is not");
    ok(work.cancel(name), "cancelling work that is not pending");
    Outcome::Passed
}

/// HTTP (U37 fix round 1): against the host's fixture server
/// ([`ServiceHost::http_origin`]), a response arrives with its status,
/// headers, and body as the server sent them; a redirect is followed by
/// default and handed back as it is under [`Redirects::Stop`], or refused
/// with an error by a host that declares it cannot see one
/// ([`ServiceHost::http_redirects_hidden`]); and a response that breaks off
/// is an error, not the part of it that came. An error names the host at
/// most: a path, a query, a fragment or a login of the address may be
/// somebody's secret, and an error ends up in a log. The server answers as
/// [`http_answer`] says.
///
/// # Panics
///
/// A promise is broken.
pub fn http<H: ServiceHost>(host: &H) -> Outcome {
    let services = host.services();
    let (Some(http), Some(origin)) = (services.http(), host.http_origin()) else {
        return Outcome::Unsupported;
    };
    let echo = format!("{origin}/conformance/echo");
    let answer = ok(host.block_on(http.execute(HttpRequest::get(echo.clone()))), "GET echo");
    assert_eq!(answer.status(), 200, "the status as sent");
    assert!(
        answer
            .headers()
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("x-conformance") && value == "yes"),
        "the headers as sent: {:?}",
        answer.headers()
    );
    assert_eq!(answer.body_bytes(), b"hello", "the body as sent");
    let moved = format!("{origin}/conformance/moved");
    let followed = ok(host.block_on(http.execute(HttpRequest::get(moved.clone()))), "GET moved");
    assert_eq!((followed.status(), followed.body_bytes()), (200, &b"hello"[..]), "followed");
    let stopped = host.block_on(http.execute(HttpRequest::get(moved).redirects(Redirects::Stop)));
    match (host.http_redirects_hidden(), stopped) {
        (None, stopped) => {
            let stopped = ok(stopped, "GET moved, not following");
            assert_eq!(stopped.status(), 302, "a redirect not followed is handed back");
        }
        (Some(reason), Err(_)) => eprintln!("http: a redirect not followed is refused: {reason}"),
        (Some(reason), Ok(stopped)) => panic!(
            "the host declares it cannot see redirects ({reason}), but handed back status {}: \
             a redirect it sees must be a 302, and a declared gap that closed must go",
            stopped.status()
        ),
    }
    // Not following redirects changes nothing where there is none, on every
    // host, one that cannot see redirects included (U37 fix round 3, I2);
    // and a request may ask for no time limit (L3-F36).
    let request =
        HttpRequest::get(echo).redirects(Redirects::Stop).timeout(std::time::Duration::MAX);
    let plain = ok(host.block_on(http.execute(request)), "GET echo, not following, no limit");
    assert_eq!((plain.status(), plain.body_bytes()), (200, &b"hello"[..]), "no redirect to stop");
    // Both ways a body says where it ends (L3-F28).
    for (path, what) in
        [("short", "fewer bytes than its `Content-Length`"), ("cut", "chunks without the last one")]
    {
        let request = HttpRequest::get(format!("{origin}/conformance/{path}?token=zq-1"));
        let broken = host.block_on(http.execute(request));
        assert!(broken.is_err(), "{what} passed for a whole response: {broken:?}");
        names_no_address(broken);
    }
    // Nobody listens at the first (a browser does not even ask), and the
    // others are no URLs.
    for server in ["127.0.0.1:1", "127.0.0.1:port", "a b"] {
        let address = format!("http://me:zq-2@{server}/zq-3?token=zq-1#zq-4");
        let nobody = host.block_on(http.execute(HttpRequest::get(address)));
        assert!(nobody.is_err(), "an answer from `{server}`: {nobody:?}");
        names_no_address(nobody);
    }
    Outcome::Passed
}

/// Whether the error in `answer` leaves out what [`http`] put into the
/// addresses it asked for, to a person and to a developer.
fn names_no_address(answer: Result<HttpResponse, ServiceError>) {
    let said = answer.err().map(|error| format!("{error} {error:?}")).unwrap_or_default();
    assert!(!said.contains("zq-"), "an error quotes the address asked for: {said}");
}

/// What the fixture server of [`http`] sends back for a `GET` of `path`, byte
/// for byte, whatever its query; it closes the connection after it. The suite
/// asks for the paths in [`HTTP_REQUESTS`].
#[must_use]
pub fn http_answer(path: &str) -> &'static [u8] {
    match path.split('?').next().unwrap_or_default() {
        "/conformance/echo" => {
            b"HTTP/1.1 200 OK\r\nX-Conformance: yes\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello"
        }
        "/conformance/moved" => {
            b"HTTP/1.1 302 Found\r\nLocation: /conformance/echo\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        }
        // The two that break off.
        "/conformance/short" => {
            b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nhello"
        }
        "/conformance/cut" => {
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n"
        }
        _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    }
}

/// The paths [`http`] has the server asked for, in order: a redirect that is
/// followed is two.
pub const HTTP_REQUESTS: [&str; 7] = [
    "/conformance/echo",
    "/conformance/moved",
    "/conformance/echo",
    "/conformance/moved",
    "/conformance/echo",
    "/conformance/short?token=zq-1",
    "/conformance/cut?token=zq-1",
];

/// What a host showed can be looked at, or it says why not.
fn seen_or_declared(what: &str, seen: bool, unseen: Option<&str>) {
    match unseen {
        None => assert!(seen, "{what}: the host does not tell what it showed, nor why not"),
        Some(reason) => {
            assert!(
                !seen,
                "{what}: the host tells what it showed, and declares it cannot: {reason}"
            );
            eprintln!("{what}: what is shown is not looked at: {reason}");
        }
    }
}

/// Notifications (U37 fix round 1): posting one succeeds, text that is not
/// ASCII included, and a host that can tell shows exactly what was posted,
/// in order.
///
/// # Panics
///
/// A promise is broken.
pub fn notifications<H: ServiceHost>(host: &H) -> Outcome {
    let services = host.services();
    let Some(system) = services.system() else { return Outcome::Unsupported };
    let posted = [("Saved", "Your note is saved."), ("Reminder — ✓", "two\nlines")];
    let before = host.notifications_shown();
    seen_or_declared("notifications", before.is_some(), host.notifications_unseen());
    let before = before.map_or(0, |shown| shown.len());
    for (title, body) in posted {
        ok(host.block_on(system.notify(title.to_owned(), body.to_owned())), "notify");
    }
    if let Some(shown) = host.notifications_shown() {
        let shown: Vec<(&str, &str)> = shown
            .iter()
            .skip(before)
            .map(|(title, body)| (title.as_str(), body.as_str()))
            .collect();
        assert_eq!(shown, posted, "shown as posted, in order");
    }
    Outcome::Passed
}

/// Sharing (U37 fix round 1): a request naming its text, subject, URL, and
/// source node is shown, and a host that can tell shows it unchanged.
///
/// # Panics
///
/// A promise is broken.
pub fn share<H: ServiceHost>(host: &H) -> Outcome {
    let services = host.services();
    let Some(sharing) = services.share() else { return Outcome::Unsupported };
    let request = ShareRequest::text("Look at this — ✓")
        .subject("A note")
        .url("https://example.com/notes/7")
        .from_node(WindowId::PRIMARY, NodeId::from_key("rustnative.conformance.share"));
    let before = host.shares_shown();
    seen_or_declared("share", before.is_some(), host.shares_unseen());
    let before = before.map_or(0, |shown| shown.len());
    ok(host.block_on(sharing.share(request.clone())), "share");
    if let Some(shown) = host.shares_shown() {
        assert_eq!(shown.get(before..), Some(&[request][..]), "shown as asked");
    }
    Outcome::Passed
}

/// Runs every suite against `host`, but those `left_out` names, each with
/// the reason: where else it runs, why no test may run it, or that the backend
/// implements no such service. A service that is neither offered nor left out
/// is a fault, so a new suite is a decision each backend has to make.
///
/// # Panics
///
/// A promise is broken; a suite found its service missing; or `left_out`
/// names no suite, or gives no reason.
pub fn all<H: ServiceHost>(host: &H, left_out: &[(&str, &str)]) {
    type Check<H> = (&'static str, fn(&H) -> Outcome);
    let suites: [Check<H>; SUITES.len()] = [
        ("storage", storage),
        ("clipboard", clipboard),
        ("secure_storage", secure_storage),
        ("state_store", state_store),
        ("documents", documents),
        ("work", work),
        ("http", http),
        ("notifications", notifications),
        ("share", share),
    ];
    for (name, reason) in left_out {
        assert!(suites.iter().any(|(suite, _)| suite == name), "no suite is called `{name}`");
        assert!(!reason.is_empty(), "`{name}` is left out for no reason");
    }
    for (name, suite) in suites {
        if let Some((_, reason)) = left_out.iter().find(|(left, _)| *left == name) {
            eprintln!("{name}: left out: {reason}");
            continue;
        }
        assert_eq!(
            suite(host),
            Outcome::Passed,
            "`{name}`: the host offers no such service, and it is not left out by name"
        );
    }
}

/// A suite run against the core's fakes.
pub type Suite = fn(&FakeServices) -> Outcome;

/// Every suite, by name.
pub const SUITES: [(&str, Suite); 9] = [
    ("storage", storage::<FakeServices>),
    ("clipboard", clipboard::<FakeServices>),
    ("secure_storage", secure_storage::<FakeServices>),
    ("state_store", state_store::<FakeServices>),
    ("documents", documents::<FakeServices>),
    ("work", work::<FakeServices>),
    ("http", http::<FakeServices>),
    ("notifications", notifications::<FakeServices>),
    ("share", share::<FakeServices>),
];

/// The core's in-memory fakes as a host: storage, clipboard, secure
/// storage, persisted state, documents in a scratch directory, background
/// work ([`MemoryWork`]), HTTP against an in-process fixture
/// ([`FixtureHttp`]), and the headless backend's notifications and share
/// sheet.
#[derive(Debug, Clone)]
pub struct FakeServices {
    services: Services,
    directory: std::path::PathBuf,
    system: rustnative_headless::RecordingSystem,
    share: rustnative_headless::AnchoredShare,
}

impl FakeServices {
    /// The fakes, with documents under `directory`.
    #[must_use]
    pub fn new(directory: std::path::PathBuf) -> Self {
        let system = rustnative_headless::RecordingSystem::new();
        let share = rustnative_headless::AnchoredShare::new();
        let services = Services::default()
            .with_storage(Arc::new(rustnative_core::MemoryStorage::default()))
            .with_clipboard(Arc::new(rustnative_core::MemoryClipboard::default()))
            .with_secure_storage(Arc::new(rustnative_core::product::MemorySecureStorage::default()))
            .with_state_store(Arc::new(rustnative_core::MemoryStateStore::new()))
            .with_documents(Arc::new(rustnative_core::services::FileDocuments))
            .with_work(Arc::new(MemoryWork::default()))
            .with_http(Arc::new(FixtureHttp))
            .with_system(Arc::new(system.clone()))
            .with_share(Arc::new(share.clone()));
        Self { services, directory, system, share }
    }
}

impl ServiceHost for FakeServices {
    fn services(&self) -> Services {
        self.services.clone()
    }

    fn document_location(&self) -> Option<String> {
        Some(self.directory.join("conformance.txt").display().to_string())
    }

    fn http_origin(&self) -> Option<String> {
        Some(FixtureHttp::ORIGIN.to_owned())
    }

    fn notifications_shown(&self) -> Option<Vec<(String, String)>> {
        Some(self.system.notifications())
    }

    fn shares_shown(&self) -> Option<Vec<ShareRequest>> {
        Some(self.share.shown())
    }
}

/// Background work held in memory: what [`work`] runs against where no
/// backend schedules work.
#[derive(Debug, Default)]
pub struct MemoryWork {
    pending: std::sync::Mutex<std::collections::BTreeSet<String>>,
}

impl WorkScheduler for MemoryWork {
    fn schedule(&self, name: &str, _constraints: WorkConstraints) -> Result<(), ServiceError> {
        self.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(name.into());
        Ok(())
    }

    fn cancel(&self, name: &str) -> Result<(), ServiceError> {
        self.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(name);
        Ok(())
    }

    fn is_pending(&self, name: &str) -> Result<bool, ServiceError> {
        Ok(self.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains(name))
    }
}

/// An HTTP service that answers [`http`]'s fixture in process, following
/// redirects by [`Redirects::Follow`]'s rules as a backend does.
#[derive(Debug, Clone, Copy)]
pub struct FixtureHttp;

impl FixtureHttp {
    /// The origin it answers for.
    pub const ORIGIN: &'static str = "http://conformance.invalid";

    fn answer(url: &str) -> Result<HttpResponse, ServiceError> {
        let Some(path) = url.strip_prefix(Self::ORIGIN) else {
            return Err(ServiceError::new("no such host"));
        };
        Ok(match path.split('?').next().unwrap_or_default() {
            "/conformance/echo" => HttpResponse::new(
                200,
                vec![("x-conformance".into(), "yes".into())],
                b"hello".to_vec(),
            ),
            "/conformance/moved" => HttpResponse::new(
                302,
                vec![("Location".into(), "/conformance/echo".into())],
                Vec::new(),
            ),
            "/conformance/short" | "/conformance/cut" => {
                return Err(ServiceError::new("the response stopped"));
            }
            _ => HttpResponse::new(404, Vec::new(), Vec::new()),
        })
    }
}

#[async_trait::async_trait]
impl HttpService for FixtureHttp {
    async fn execute(&self, mut request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        for _ in 0..=HttpRequest::MAX_REDIRECTS {
            let response = Self::answer(request.url())?;
            let next = match request.redirect_policy() {
                Redirects::Stop => None,
                _ => request.redirected(&response),
            };
            match next {
                Some(next) => request = next?,
                None => return Ok(response),
            }
        }
        Err(ServiceError::new("too many redirects"))
    }
}
