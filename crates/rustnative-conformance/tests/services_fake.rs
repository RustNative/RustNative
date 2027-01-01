//! The service contract suites ([`rustnative_conformance::services`])
//! against the core's fakes: every promise holds, and the suites notice a
//! fake that breaks one.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation is the test failing"
)]

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use rustnative_conformance::services::{self, FakeServices, Outcome, SUITES, ServiceHost};
use rustnative_core::services::FileStateStore;
use rustnative_core::{ServiceError, Services, StateChange, StateStore, StorageService};

fn scratch(name: &str) -> std::path::PathBuf {
    let directory = std::env::temp_dir()
        .join(format!("rustnative-services-fake-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

#[test]
fn the_core_fakes_keep_every_contract_they_offer() {
    let host = FakeServices::new(scratch("all"));
    for (name, suite) in SUITES {
        assert_eq!(suite(&host), Outcome::Passed, "{name}");
    }
}

// A million polls were the limit: a third of a second, in which a busy disk
// had not written the document of the suite. The thread that writes here waits
// for no time: it gives a suite that does not sleep its turns to ask again. Few
// enough of them that a machine with sixty-four tests at once gets through.
#[test]
fn a_suite_sleeps_until_what_it_waits_for_wakes_it() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::task::Poll;
    // A thread may also wake for no reason, now and then.
    const MANY: usize = 10;
    let (written, polls) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
    services::block_on(std::future::poll_fn(|context| {
        if polls.fetch_add(1, Ordering::AcqRel) == 0 {
            let (written, polls) = (Arc::clone(&written), Arc::clone(&polls));
            let waker = context.waker().clone();
            std::thread::spawn(move || {
                for _ in 0..1_000 {
                    if polls.load(Ordering::Acquire) >= MANY {
                        break;
                    }
                    std::thread::yield_now();
                }
                written.store(true, Ordering::Release);
                waker.wake();
            });
        }
        if written.load(Ordering::Acquire) { Poll::Ready(()) } else { Poll::Pending }
    }));
    let polls = polls.load(Ordering::Acquire);
    assert!(polls < MANY, "asked {polls} times");
}

// Task 3.10 step 2: what a backend runs, and what it may leave out.
#[test]
fn every_suite_runs_or_is_left_out_by_name() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let every = SUITES.map(|(name, _)| (name, "a test of this test"));
    let host = FakeServices::new(scratch("left-out"));
    services::all(&host, &[]);
    services::all(&host, &every);
    let refused = |host: &dyn Fn()| {
        let refused = catch_unwind(AssertUnwindSafe(host)).expect_err("it must fail");
        refused.downcast_ref::<String>().cloned().unwrap_or_default()
    };
    let bare = Without(Services::default());
    let all_but_http: Vec<_> = every.into_iter().filter(|(name, _)| *name != "http").collect();
    let said = refused(&|| services::all(&bare, &all_but_http));
    assert!(said.contains("`http`: the host offers no such service"), "{said}");
    let said = refused(&|| services::all(&host, &[("https", "no such suite")]));
    assert!(said.contains("no suite is called `https`"), "{said}");
    let said = refused(&|| services::all(&host, &[("http", "")]));
    assert!(said.contains("left out for no reason"), "{said}");
}

/// A host of the given services and nothing else.
struct Without(Services);

impl ServiceHost for Without {
    fn services(&self) -> Services {
        self.0.clone()
    }
}

#[test]
fn a_host_without_a_service_is_unsupported_not_failed() {
    struct Bare;
    impl ServiceHost for Bare {
        fn services(&self) -> Services {
            Services::default()
        }
    }
    assert_eq!(services::storage(&Bare), Outcome::Unsupported);
    assert_eq!(services::clipboard(&Bare), Outcome::Unsupported);
    assert_eq!(services::secure_storage(&Bare), Outcome::Unsupported);
    assert_eq!(services::state_store(&Bare), Outcome::Unsupported);
    assert_eq!(services::documents(&Bare), Outcome::Unsupported);
    assert_eq!(services::work(&Bare), Outcome::Unsupported);
    assert_eq!(services::http(&Bare), Outcome::Unsupported);
    assert_eq!(services::notifications(&Bare), Outcome::Unsupported);
    assert_eq!(services::share(&Bare), Outcome::Unsupported);
}

/// Storage that forgets a removal: the suite must catch it.
struct Forgetful(rustnative_core::MemoryStorage);

#[async_trait::async_trait]
impl StorageService for Forgetful {
    async fn get(&self, key: String) -> Result<Option<Vec<u8>>, ServiceError> {
        self.0.get(key).await
    }
    async fn set(&self, key: String, value: Vec<u8>) -> Result<(), ServiceError> {
        self.0.set(key, value).await
    }
    async fn remove(&self, _key: String) -> Result<(), ServiceError> {
        Ok(())
    }
}

#[test]
fn the_storage_suite_catches_storage_that_forgets_a_removal() {
    struct Broken;
    impl ServiceHost for Broken {
        fn services(&self) -> Services {
            Services::default()
                .with_storage(Arc::new(Forgetful(rustnative_core::MemoryStorage::default())))
        }
    }
    let caught = std::panic::catch_unwind(|| services::storage(&Broken));
    assert!(caught.is_err(), "the suite passed storage that never removes");
}

// U37 fix round 1 (review M5): every suite catches a host that breaks
// one of its promises.

/// A host of the fakes with one service replaced by a broken one.
struct Broken(Services, FakeServices);

impl ServiceHost for Broken {
    fn services(&self) -> Services {
        self.0.clone()
    }
    fn document_location(&self) -> Option<String> {
        self.1.document_location()
    }
    fn http_origin(&self) -> Option<String> {
        self.1.http_origin()
    }
    fn notifications_shown(&self) -> Option<Vec<(String, String)>> {
        self.1.notifications_shown()
    }
    fn shares_shown(&self) -> Option<Vec<rustnative_core::services::ShareRequest>> {
        self.1.shares_shown()
    }
}

fn broken(name: &str, with: impl FnOnce(Services) -> Services) -> Broken {
    let fakes = FakeServices::new(scratch(name));
    Broken(with(fakes.services()), fakes)
}

fn catches(suite: fn(&Broken) -> Outcome, host: &Broken, what: &str) {
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| suite(host)));
    assert!(caught.is_err(), "the suite passed {what}");
}

/// A clipboard that keeps only ASCII.
struct AsciiClipboard(rustnative_core::MemoryClipboard);

#[async_trait::async_trait]
impl rustnative_core::services::ClipboardService for AsciiClipboard {
    async fn read_text(&self) -> Result<Option<String>, ServiceError> {
        self.0.read_text().await
    }
    async fn write_text(&self, value: String) -> Result<(), ServiceError> {
        self.0.write_text(value.chars().filter(char::is_ascii).collect()).await
    }
}

#[test]
fn the_clipboard_suite_catches_a_clipboard_that_loses_text() {
    let host = broken("clipboard", |services| {
        services
            .with_clipboard(Arc::new(AsciiClipboard(rustnative_core::MemoryClipboard::default())))
    });
    catches(services::clipboard, &host, "a clipboard that drops what is not ASCII");
}

/// Secure storage that never deletes.
struct Undeletable(rustnative_core::product::MemorySecureStorage);

impl rustnative_core::product::SecureStorage for Undeletable {
    fn traits(&self) -> rustnative_core::product::SecureStorageTraits {
        self.0.traits()
    }
    fn put(&self, name: &str, secret: &[u8]) -> Result<(), ServiceError> {
        self.0.put(name, secret)
    }
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.0.get(name)
    }
    fn delete(&self, _name: &str) -> Result<(), ServiceError> {
        Ok(())
    }
}

#[test]
fn the_secure_storage_suite_catches_secrets_that_are_never_deleted() {
    let host = broken("secure", |services| {
        services.with_secure_storage(Arc::new(Undeletable(
            rustnative_core::product::MemorySecureStorage::default(),
        )))
    });
    catches(services::secure_storage, &host, "secure storage that never deletes");
}

/// A state store that keeps the first value saved under a key.
struct FirstOnly(rustnative_core::MemoryStateStore);

impl rustnative_core::StateStore for FirstOnly {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.0.load(key)
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        if self.0.load(key)?.is_none() { self.0.save(key, value) } else { Ok(()) }
    }
    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        self.0.remove(key)
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        self.0.update(key, change)
    }
}

#[test]
fn the_state_store_suite_catches_a_store_that_ignores_a_replacement() {
    let host = broken("state", |services| {
        services.with_state_store(Arc::new(FirstOnly(rustnative_core::MemoryStateStore::new())))
    });
    catches(services::state_store, &host, "a state store that keeps the first value");
}

/// A state store whose `update` loads and then saves.
struct TwoSteps(rustnative_core::MemoryStateStore);

impl rustnative_core::StateStore for TwoSteps {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.0.load(key)
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        self.0.save(key, value)
    }
    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        self.0.remove(key)
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        match change(self.0.load(key)?.as_deref()) {
            StateChange::Save(value) => self.0.save(key, &value),
            StateChange::Remove => self.0.remove(key),
            _ => Ok(()),
        }
    }
}

#[test]
fn the_state_store_suite_catches_an_update_that_is_two_steps() {
    // U46 (H2)
    let host = broken("two-steps", |services| {
        services.with_state_store(Arc::new(TwoSteps(rustnative_core::MemoryStateStore::new())))
    });
    catches(services::state_store, &host, "a state store whose update loads and then saves");
}

/// A state store in files that does `once` before the first update that comes
/// from another thread than the one that made it: from the suite's writers.
struct BesideWriters {
    files: FileStateStore,
    suite: std::thread::ThreadId,
    once: Mutex<Option<Once>>,
    refused: Sender<ServiceError>,
}

type Once = Box<dyn FnOnce() -> Result<(), ServiceError> + Send>;

impl BesideWriters {
    /// The store, and what it refused.
    fn new(files: FileStateStore, once: Once) -> (Self, Receiver<ServiceError>) {
        let (refused, refusals) = channel();
        let once = Mutex::new(Some(once));
        (Self { files, suite: std::thread::current().id(), once, refused }, refusals)
    }
}

impl StateStore for BesideWriters {
    fn load(&self, key: &str) -> Result<Option<Vec<u8>>, ServiceError> {
        self.files.load(key)
    }
    fn save(&self, key: &str, value: &[u8]) -> Result<(), ServiceError> {
        self.files.save(key, value)
    }
    fn remove(&self, key: &str) -> Result<(), ServiceError> {
        self.files.remove(key)
    }
    fn update(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&[u8]>) -> StateChange,
    ) -> Result<(), ServiceError> {
        if std::thread::current().id() != self.suite {
            let once = self.once.lock().unwrap().take();
            once.map_or(Ok(()), |once| once())?;
        }
        self.files.update(key, change).inspect_err(|error| {
            // Nobody listens for a second one.
            self.refused.send(error.clone()).ok();
        })
    }
}

// Under load on Windows a writer of the suite was refused, as the store
// promises after two seconds, and the suite took it for a broken promise.
#[test]
fn the_state_store_suite_waits_for_a_writer_that_holds_the_store_for_long() {
    let folder = scratch("held");
    let files = FileStateStore::in_directory(&folder).unwrap();
    // A store of its own, as of another process.
    let fifth = FileStateStore::in_directory(&folder).unwrap();
    let (tell, told) = channel::<Receiver<ServiceError>>();
    let (has_it, begun) = channel();
    let hold = move || {
        std::thread::spawn(move || {
            let refusals = told.recv().unwrap();
            // Until one of the others has waited in vain.
            let mut hold = |_: Option<&[u8]>| {
                has_it.send(()).unwrap();
                refusals.recv().unwrap();
                StateChange::Keep
            };
            // Until it has its turn between the others.
            let waited = |error: ServiceError| error.to_string().contains("locked for 2 s");
            while fifth.update("the fifth writer's", &mut hold).is_err_and(waited) {}
        });
        begun.recv().unwrap();
        Ok(())
    };
    let (store, refusals) = BesideWriters::new(files, Box::new(hold));
    tell.send(refusals).unwrap();
    let host = broken("held-host", |services| services.with_state_store(Arc::new(store)));
    assert_eq!(services::state_store(&host), Outcome::Passed);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn the_state_store_suite_catches_an_update_that_fails_once() {
    let files = FileStateStore::in_directory(scratch("fails-once")).unwrap();
    let full = || Err(ServiceError::new("the disk is full; nothing was written"));
    let (store, _) = BesideWriters::new(files, Box::new(full));
    let host = broken("fails-once-host", |services| services.with_state_store(Arc::new(store)));
    catches(services::state_store, &host, "a state store whose update fails once");
}

/// Documents that are written once.
struct WriteOnce;

#[async_trait::async_trait]
impl rustnative_core::services::DocumentService for WriteOnce {
    async fn read(&self, location: String) -> Result<Vec<u8>, ServiceError> {
        std::fs::read(location).map_err(|error| ServiceError::new(error.to_string()))
    }
    async fn write(&self, location: String, bytes: Vec<u8>) -> Result<(), ServiceError> {
        if !std::path::Path::new(&location).exists() {
            std::fs::write(location, bytes)
                .map_err(|error| ServiceError::new(error.to_string()))?;
        }
        Ok(())
    }
}

#[test]
fn the_documents_suite_catches_documents_that_ignore_a_rewrite() {
    let host = broken("documents", |services| services.with_documents(Arc::new(WriteOnce)));
    #[expect(clippy::let_underscore_must_use, reason = "left by an earlier run, or not")]
    let _ = std::fs::remove_file(host.document_location().unwrap());
    catches(services::documents, &host, "documents written once");
}

/// Work that is never pending.
struct Forgotten;

impl rustnative_core::services::WorkScheduler for Forgotten {
    fn schedule(
        &self,
        _name: &str,
        _constraints: rustnative_core::services::WorkConstraints,
    ) -> Result<(), ServiceError> {
        Ok(())
    }
    fn cancel(&self, _name: &str) -> Result<(), ServiceError> {
        Ok(())
    }
    fn is_pending(&self, _name: &str) -> Result<bool, ServiceError> {
        Ok(false)
    }
}

#[test]
fn the_work_suite_catches_work_that_is_never_scheduled() {
    let host = broken("work", |services| services.with_work(Arc::new(Forgotten)));
    catches(services::work, &host, "work that is never pending");
}

/// HTTP that drops the response's headers.
struct Headerless;

#[async_trait::async_trait]
impl rustnative_core::HttpService for Headerless {
    async fn execute(
        &self,
        request: rustnative_core::HttpRequest,
    ) -> Result<rustnative_core::HttpResponse, ServiceError> {
        let response = services::FixtureHttp.execute(request).await?;
        Ok(rustnative_core::HttpResponse::new(
            response.status(),
            Vec::new(),
            response.body_bytes().to_vec(),
        ))
    }
}

#[test]
fn the_http_suite_catches_http_that_drops_headers() {
    let host = broken("http", |services| services.with_http(Arc::new(Headerless)));
    catches(services::http, &host, "HTTP that drops headers");
}

/// HTTP that refuses a redirect it was told not to follow, as the browser
/// bridge does.
struct RedirectBlind;

#[async_trait::async_trait]
impl rustnative_core::HttpService for RedirectBlind {
    async fn execute(
        &self,
        request: rustnative_core::HttpRequest,
    ) -> Result<rustnative_core::HttpResponse, ServiceError> {
        let stop = request.redirect_policy() == rustnative_core::Redirects::Stop;
        let response = services::FixtureHttp.execute(request).await?;
        if stop && response.status() == 302 {
            return Err(ServiceError::new("the server redirected"));
        }
        Ok(response)
    }
}

/// HTTP that fails every request not following redirects, redirect or not.
struct StopRefused;

#[async_trait::async_trait]
impl rustnative_core::HttpService for StopRefused {
    async fn execute(
        &self,
        request: rustnative_core::HttpRequest,
    ) -> Result<rustnative_core::HttpResponse, ServiceError> {
        if request.redirect_policy() == rustnative_core::Redirects::Stop {
            return Err(ServiceError::new("not following is refused"));
        }
        services::FixtureHttp.execute(request).await
    }
}

/// A host that declares, or not, that it cannot see redirects.
struct Declares(Broken, Option<&'static str>);

impl ServiceHost for Declares {
    fn services(&self) -> Services {
        self.0.services()
    }
    fn http_origin(&self) -> Option<String> {
        self.0.http_origin()
    }
    fn http_redirects_hidden(&self) -> Option<&'static str> {
        self.1
    }
}

// U37 fix round 2 (R4): a host that cannot see redirects says so, and the
// suite holds it to that, both ways.
#[test]
fn the_http_suite_holds_a_host_to_its_redirect_declaration() {
    let blind = || broken("http-blind", |services| services.with_http(Arc::new(RedirectBlind)));
    let declared = Declares(blind(), Some("a browser hides where a redirect goes"));
    assert_eq!(services::http(&declared), Outcome::Passed);
    let undeclared = Declares(blind(), None);
    let caught =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| services::http(&undeclared)));
    assert!(caught.is_err(), "the suite passed an undeclared redirect gap");
    let closed = Declares(broken("http-sees", |services| services), Some("no longer true"));
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| services::http(&closed)));
    assert!(caught.is_err(), "the suite passed a declared redirect gap that has closed");
    // U37 fix round 3 (I2): the declaration covers redirects only.
    let refuses = Declares(
        broken("http-refuses", |services| services.with_http(Arc::new(StopRefused))),
        Some("a browser hides where a redirect goes"),
    );
    let caught =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| services::http(&refuses)));
    assert!(caught.is_err(), "the suite passed a host that refuses every request not following");
}

/// A client that takes what came of a response for all of it, when that is
/// how the response at this path breaks off.
struct Short(&'static str);

#[async_trait::async_trait]
impl rustnative_core::HttpService for Short {
    async fn execute(
        &self,
        request: rustnative_core::HttpRequest,
    ) -> Result<rustnative_core::HttpResponse, ServiceError> {
        if request.url().contains(self.0) {
            return Ok(rustnative_core::HttpResponse::new(200, Vec::new(), b"hello".to_vec()));
        }
        services::FixtureHttp.execute(request).await
    }
}

#[test]
fn the_http_suite_catches_a_response_that_broke_off() {
    for path in ["/short", "/cut"] {
        let host = broken("http-short", |services| services.with_http(Arc::new(Short(path))));
        catches(services::http, &host, "a response that broke off taken for a whole one");
    }
}

/// A client whose errors quote the address asked for: all of it, or only to
/// a developer, in what is behind the error.
struct Quotes(bool);

#[async_trait::async_trait]
impl rustnative_core::HttpService for Quotes {
    async fn execute(
        &self,
        request: rustnative_core::HttpRequest,
    ) -> Result<rustnative_core::HttpResponse, ServiceError> {
        let url = request.url().to_owned();
        services::FixtureHttp.execute(request).await.map_err(|error| {
            let quoted = format!("the request to {url} failed: {error}");
            if self.0 {
                ServiceError::new(quoted)
            } else {
                error.with_source(std::io::Error::other(quoted))
            }
        })
    }
}

#[test]
fn the_http_suite_catches_an_error_that_quotes_the_address() {
    for said in [true, false] {
        let host = broken("http-quotes", |services| services.with_http(Arc::new(Quotes(said))));
        catches(services::http, &host, "an error that quotes the address asked for");
    }
}

/// A system service that reports a notification posted and shows nothing.
struct Silent;

#[async_trait::async_trait]
impl rustnative_core::SystemService for Silent {
    async fn open_url(&self, _url: String) -> Result<(), ServiceError> {
        Ok(())
    }
    async fn notify(&self, _title: String, _body: String) -> Result<(), ServiceError> {
        Ok(())
    }
}

#[test]
fn the_notifications_suite_catches_notifications_that_are_never_shown() {
    let host = broken("notifications", |services| services.with_system(Arc::new(Silent)));
    catches(services::notifications, &host, "notifications that are never shown");
}

/// A share sheet that drops the subject.
struct Subjectless(rustnative_headless::AnchoredShare);

#[async_trait::async_trait]
impl rustnative_core::services::ShareService for Subjectless {
    async fn share(
        &self,
        mut request: rustnative_core::services::ShareRequest,
    ) -> Result<(), ServiceError> {
        request.subject = None;
        self.0.share(request).await
    }
}

#[test]
fn the_share_suite_catches_a_share_sheet_that_changes_the_request() {
    struct Host(Services, rustnative_headless::AnchoredShare);
    impl ServiceHost for Host {
        fn services(&self) -> Services {
            self.0.clone()
        }
        fn shares_shown(&self) -> Option<Vec<rustnative_core::services::ShareRequest>> {
            Some(self.1.shown())
        }
    }
    let fakes = FakeServices::new(scratch("share"));
    let shown = rustnative_headless::AnchoredShare::new();
    let host = Host(fakes.services().with_share(Arc::new(Subjectless(shown.clone()))), shown);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| services::share(&host)));
    assert!(caught.is_err(), "the suite passed a share sheet that drops the subject");
}

// Branch review C1: a host that did not tell what it showed passed both suites.
#[test]
fn a_host_that_does_not_tell_what_it_showed_says_why() {
    struct Mute {
        services: Services,
        why: Option<&'static str>,
        shown: bool,
    }
    impl ServiceHost for Mute {
        fn services(&self) -> Services {
            self.services.clone()
        }
        fn notifications_shown(&self) -> Option<Vec<(String, String)>> {
            self.shown.then(Vec::new)
        }
        fn notifications_unseen(&self) -> Option<&'static str> {
            self.why
        }
        fn shares_shown(&self) -> Option<Vec<rustnative_core::services::ShareRequest>> {
            self.shown.then(Vec::new)
        }
        fn shares_unseen(&self) -> Option<&'static str> {
            self.why
        }
    }
    type Check = fn(&Mute) -> Outcome;
    let checks: [(&str, Check); 2] =
        [("notifications", services::notifications), ("share", services::share)];
    for (name, suite) in checks {
        let run = |why, shown| {
            let services = FakeServices::new(scratch("mute")).services();
            let host = Mute { services, why, shown };
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| suite(&host)))
                .map_err(|panic| panic.downcast_ref::<String>().cloned().unwrap_or_default())
        };
        let gap = Some("the host has no way to ask");
        assert_eq!(run(gap, false), Ok(Outcome::Passed), "{name}: a declared gap");
        let said = run(None, false).expect_err("it looked at nothing");
        assert!(said.contains("does not tell what it showed"), "{name}: {said}");
        let said = run(gap, true).expect_err("the gap has closed");
        assert!(said.contains("declares it cannot"), "{name}: {said}");
    }
}
