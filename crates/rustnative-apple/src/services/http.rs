//! `AppleHttp`: the framework's [`HttpService`] on Apple's systems, over
//! `NSURLSession`, with the system's trust store, its proxy settings, and its
//! HTTP/2 and HTTP/3, and with certificate pinning as declared policy
//! (`PLAN.md` Milestone 47, `C34`).
//!
//! Requests share one session, so that connections are used again. It keeps
//! nothing: no cookie, no cached answer, no password. A request to a host
//! with pins ([`CertificatePins`]) goes out in a session of its own, so on a
//! connection of its own, since HTTP/2 lets one connection serve several
//! hosts. As its TLS handshake completes, the key of the server's certificate
//! is looked for among the pins, before a byte of the request is sent, and
//! the system judges the certificate after that as it does any other. An
//! answer whose connection was never asked for its key is refused too.
//!
//! What the request limits (`L3-F36`) is kept here: one clock for the whole
//! chain of redirects, a body no longer than it allows, and redirects as
//! [`HttpRequest::redirected`] says on every backend (`L3-F35`), which the
//! session hands over instead of following. A caller that drops the request's
//! future cancels it.
//!
//! The system sends no body with a `GET` or a `HEAD`, and such a request is an
//! error here.
//!
//! The system's newer loader, from macOS 15.4 and iOS 18.4 on, tells an answer
//! in chunks that breaks off between two of them from a whole one. Before
//! those, nothing does, and the answer of a server that hangs up with it, before
//! it has read the whole request, may be lost. There, too, a body without a `Content-Type` goes
//! out as `application/octet-stream`, which says as little: the older loader
//! would call it a form.
//!
//! An application in a bundle reaches only `https` by the system's own rule
//! (App Transport Security), unless its `Info.plist` says otherwise.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Instant;

use block2::{DynBlock, RcBlock};
use dispatch2::{
    DispatchObject as _, DispatchQueue, DispatchRetained, DispatchSource, DispatchTime,
    GlobalQueueIdentifier,
};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, ClassType as _, DefinedClass as _, define_class, msg_send, sel};
use objc2_core_foundation::CFRetained;
use objc2_foundation::{
    NSData, NSError, NSHTTPURLResponse, NSMutableURLRequest, NSString, NSURL,
    NSURLAuthenticationChallenge, NSURLAuthenticationMethodServerTrust, NSURLComponents,
    NSURLCredential, NSURLRequest, NSURLRequestCachePolicy, NSURLResponse, NSURLSession,
    NSURLSessionAuthChallengeDisposition, NSURLSessionConfiguration, NSURLSessionDataDelegate,
    NSURLSessionDataTask, NSURLSessionDelegate, NSURLSessionResponseDisposition, NSURLSessionTask,
    NSURLSessionTaskDelegate, NSURLSessionTaskMetrics, ns_string,
};
use objc2_security::{SecCertificate, SecTrust};
use rustnative_core::services::Redirects;
use rustnative_core::{
    CertificatePins, HostPins, HttpRequest, HttpResponse, HttpService, Method, ServiceError,
    subject_public_key_info,
};
use tokio::sync::oneshot;

use super::sha256;

/// The framework's HTTP service over `NSURLSession`.
#[derive(Debug, Clone)]
pub struct AppleHttp {
    pins: Arc<CertificatePins>,
    #[cfg(test)]
    bench: Bench,
}

/// What a test has the client take that the machine does not.
#[cfg(test)]
#[derive(Debug, Clone, Default)]
struct Bench {
    /// Certificates, in DER, that are trusted in place of the system's.
    trusted: Arc<Vec<Vec<u8>>>,
    /// The port of a proxy on this machine for every secure request.
    proxy: Option<u16>,
    /// Whether the system's older loader is used, as before macOS 15.4.
    classic: bool,
    /// The digest of the key that a server showed last.
    shown: Arc<Mutex<Option<[u8; 32]>>>,
}

impl AppleHttp {
    /// A service with no pins.
    #[must_use]
    pub fn new() -> Self {
        Self {
            pins: Arc::new(CertificatePins::new()),
            #[cfg(test)]
            bench: Bench::default(),
        }
    }

    /// The service, refusing a pinned host whose certificate is for none of
    /// its keys.
    #[must_use]
    pub fn with_pins(mut self, pins: CertificatePins) -> Self {
        self.pins = Arc::new(pins);
        self
    }

    /// Sends `request` once, for `flight`.
    fn send(
        &self,
        flight: &Arc<Flight>,
        request: &HttpRequest,
    ) -> Result<(oneshot::Receiver<Heard>, Session), ServiceError> {
        let (url, host) = parse(request.url())?;
        // The session fails such a request at best, and the newer loader ends
        // the process.
        let bare =
            ["GET", "HEAD"].iter().any(|it| it.eq_ignore_ascii_case(request.method().as_str()));
        if bare && !request.body_bytes().is_empty() {
            return Err(ServiceError::new(format!(
                "this system sends no body with a {}; send it with another method, or say it in \
                 the address",
                request.method().as_str()
            )));
        }
        let pins = match self.pins.lookup(&host) {
            HostPins::Pinned(_) if !is_secure(&url) => {
                return Err(ServiceError::new(format!(
                    "{host} is pinned, and cannot be reached over plain HTTP"
                )));
            }
            HostPins::Pinned(digests) => Some(digests),
            HostPins::NotPinned => None,
            HostPins::NotPlain => {
                return Err(ServiceError::new(format!(
                    "{host:?} is not a plain host, and may be a pinned one"
                )));
            }
        };
        let session = self.session(pins.is_some());
        let (reply, answer) = oneshot::channel();
        let hop = Hop::new(Ivars {
            flight: Arc::downgrade(flight),
            request: request.clone(),
            host,
            pins,
            heard: Mutex::new(Hearing { reply: Some(reply), ..Hearing::default() }),
            #[cfg(test)]
            bench: self.bench.clone(),
        });
        let native = self::request(&url, request);
        if has_body(request) && self.calls_bodies_forms() {
            let name = ns_string!("Content-Type");
            if native.valueForHTTPHeaderField(name).is_none() {
                native.setValue_forHTTPHeaderField(
                    Some(ns_string!("application/octet-stream")),
                    name,
                );
            }
        }
        let task: Retained<NSURLSessionTask> = if has_body(request) {
            let body = NSData::with_bytes(request.body_bytes());
            let task = session.native.uploadTaskWithRequest_fromData(&native, &body);
            task.into_super().into_super()
        } else {
            session.native.dataTaskWithRequest(&native).into_super()
        };
        task.setDelegate(Some(ProtocolObject::from_ref(&*hop)));
        flight.carry(task);
        Ok((answer, session))
    }

    /// Whether the loader says of a body without a type that it is a form.
    #[cfg_attr(
        not(test),
        expect(clippy::unused_self, reason = "the tests have sessions of their own")
    )]
    fn calls_bodies_forms(&self) -> bool {
        #[cfg(test)]
        if self.bench.classic {
            return true;
        }
        !has_newer_loader()
    }

    /// The session for a request: the one all share, or, `alone`, one of the
    /// request's own.
    #[cfg_attr(
        not(test),
        expect(clippy::unused_self, reason = "the tests have sessions of their own")
    )]
    fn session(&self, alone: bool) -> Session {
        static SHARED: OnceLock<Retained<NSURLSession>> = OnceLock::new();
        #[cfg(test)]
        if self.bench.proxy.is_some() || self.bench.classic {
            return Session { native: tests::session(&self.bench), alone: true };
        }
        let open = || NSURLSession::sessionWithConfiguration(&configuration(has_newer_loader()));
        let native = if alone { open() } else { SHARED.get_or_init(open).clone() };
        Session { native, alone }
    }
}

impl Default for AppleHttp {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl HttpService for AppleHttp {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let flight = Flight::start(&request);
        let outcome = self.follow(&flight, request).await;
        flight.reason().map_or(outcome, |reason| Err(ServiceError::new(reason)))
    }
}

impl AppleHttp {
    /// Sends `request`, and the requests its answers redirect it to.
    async fn follow(
        &self,
        flight: &Arc<Flight>,
        request: HttpRequest,
    ) -> Result<HttpResponse, ServiceError> {
        // The caller's policy, read once: core marks the request a redirect
        // leads to `Redirects::Stop`.
        let follow = request.redirect_policy() == Redirects::Follow;
        let mut request = request;
        for _ in 0..=HttpRequest::MAX_REDIRECTS {
            let next = if follow { Redirects::Follow } else { Redirects::Stop };
            let sent = request.redirects(next);
            let (answer, _session) = autoreleasepool(|_| self.send(flight, &sent))?;
            match answer.await.map_err(|_| ServiceError::new("the request was dropped"))? {
                Heard::Answer(answer) => return Ok(answer),
                Heard::Onward(next) => request = *next,
                Heard::Failed(error) => return Err(error),
            }
        }
        Err(ServiceError::new(format!("more than {} redirects", HttpRequest::MAX_REDIRECTS)))
    }
}

/// What came of one request.
enum Heard {
    /// The whole answer.
    Answer(HttpResponse),
    /// A redirect to follow: the request that follows it.
    Onward(Box<HttpRequest>),
    Failed(ServiceError),
}

/// A session; one of a request's own ends with the request.
struct Session {
    native: Retained<NSURLSession>,
    alone: bool,
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.alone {
            self.native.invalidateAndCancel();
        }
    }
}

/// A session's settings: nothing is kept from one request to the next, and
/// the request's own clock is the only one. `newer`: with the system's newer
/// loader. The older one takes an answer in chunks that breaks off between two
/// of them for a whole one.
fn configuration(newer: bool) -> Retained<NSURLSessionConfiguration> {
    let configuration = NSURLSessionConfiguration::ephemeralSessionConfiguration();
    configuration.setHTTPCookieStorage(None);
    configuration.setHTTPShouldSetCookies(false);
    configuration.setURLCredentialStorage(None);
    configuration.setURLCache(None);
    configuration.setRequestCachePolicy(NSURLRequestCachePolicy::ReloadIgnoringLocalCacheData);
    configuration.setTimeoutIntervalForRequest(YEAR);
    configuration.setTimeoutIntervalForResource(YEAR);
    if newer {
        // SAFETY: a setter of one truth value, which the system has.
        unsafe { msg_send![&configuration, setUsesClassicLoadingMode: false] }
    }
    configuration
}

/// Whether the system has the newer of its loaders.
fn has_newer_loader() -> bool {
    NSURLSessionConfiguration::class().responds_to(sel!(setUsesClassicLoadingMode:))
}

/// In seconds: longer than any request takes ([`HttpRequest::deadline_from`]).
const YEAR: f64 = 365.0 * 24.0 * 60.0 * 60.0;

/// A request under way, through all its redirects. The first reason given to
/// end it early is its error. Let go of, it stops its clock and whatever is
/// still running for it.
struct Flight {
    clock: Mutex<Option<Clock>>,
    state: Mutex<FlightState>,
}

#[derive(Default)]
struct FlightState {
    refused: Option<String>,
    task: Option<Retained<NSURLSessionTask>>,
}

impl Flight {
    fn start(request: &HttpRequest) -> Arc<Self> {
        let flight = Arc::new(Self { clock: Mutex::default(), state: Mutex::default() });
        let (weak, now) = (Arc::downgrade(&flight), Instant::now());
        let clock = Clock::start(request.deadline_from(now).duration_since(now), move || {
            if let Some(flight) = Weak::upgrade(&weak) {
                flight.refuse("the request timed out".to_owned());
            }
        });
        *locked(&flight.clock) = Some(clock);
        flight
    }

    /// Ends the request, for `reason` unless there was one already.
    fn refuse(&self, reason: String) {
        let task = {
            let mut state = locked(&self.state);
            state.refused.get_or_insert(reason);
            state.task.take()
        };
        if let Some(task) = task {
            task.cancel();
        }
    }

    fn reason(&self) -> Option<String> {
        locked(&self.state).refused.clone()
    }

    /// Has `task` run, unless the request has ended.
    fn carry(&self, task: Retained<NSURLSessionTask>) {
        let mut state = locked(&self.state);
        // One that is cancelled first still tells its delegate that it ended.
        if state.refused.is_some() {
            task.cancel();
        }
        task.resume();
        state.task = Some(task);
    }
}

impl Drop for Flight {
    fn drop(&mut self) {
        if let Some(task) = locked(&self.state).task.take() {
            task.cancel();
        }
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Calls once after a while, on a queue of the system's, unless it is dropped
/// before.
struct Clock(DispatchRetained<DispatchSource>);

impl Clock {
    fn start(after: std::time::Duration, ring: impl Fn() + Send + Sync + 'static) -> Self {
        let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
            dispatch2::DispatchQoS::Utility,
        ));
        // SAFETY: the kind of source is the framework's constant, which takes
        // no handle and no flag.
        let source = unsafe {
            DispatchSource::new(
                (&raw const dispatch2::_dispatch_source_type_timer).cast_mut(),
                0,
                0,
                Some(&queue),
            )
        };
        let start = DispatchTime::try_from(after).unwrap_or(DispatchTime::FOREVER);
        source.set_timer(start, DispatchTime::FOREVER.0, 1_000_000);
        let heard = RcBlock::new(ring);
        // SAFETY: the source copies the block, which may run on any thread,
        // and lets go of it once it is cancelled.
        unsafe { source.set_event_handler_with_block(RcBlock::as_ptr(&heard)) };
        source.resume();
        Self(source)
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// `url`, and its host as the session is given it.
fn parse(url: &str) -> Result<(Retained<NSURL>, String), ServiceError> {
    let no_url = || ServiceError::new("the request's address is not an HTTP URL");
    let text = NSString::from_str(url);
    let url = NSURL::URLWithString_encodingInvalidCharacters(&text, false).ok_or_else(no_url)?;
    // The session would read a file, too.
    let scheme = url.scheme().map(|scheme| scheme.to_string().to_ascii_lowercase());
    if !matches!(scheme.as_deref(), Some("http" | "https")) {
        return Err(no_url());
    }
    let parts = NSURLComponents::componentsWithURL_resolvingAgainstBaseURL(&url, true);
    let host = parts.and_then(|parts| parts.encodedHost()).ok_or_else(no_url)?;
    Ok((url, host.to_string()))
}

fn is_secure(url: &NSURL) -> bool {
    url.scheme().is_some_and(|scheme| scheme.to_string().eq_ignore_ascii_case("https"))
}

fn has_body(request: &HttpRequest) -> bool {
    !request.body_bytes().is_empty()
        || matches!(request.method(), Method::Post | Method::Put | Method::Patch)
}

/// `request` as the session takes it, but for its body.
fn request(url: &NSURL, request: &HttpRequest) -> Retained<NSMutableURLRequest> {
    let native = NSMutableURLRequest::requestWithURL(url);
    native.setHTTPMethod(&NSString::from_str(request.method().as_str()));
    native.setTimeoutInterval(YEAR);
    native.setHTTPShouldHandleCookies(false);
    let agent = NSString::from_str("User-Agent");
    native.setValue_forHTTPHeaderField(Some(&NSString::from_str("RustNative")), &agent);
    for (name, value) in request.headers() {
        let value = NSString::from_str(value);
        // The request's own takes the place of the client's.
        if name.eq_ignore_ascii_case("User-Agent") {
            native.setValue_forHTTPHeaderField(Some(&value), &agent);
        } else {
            native.addValue_forHTTPHeaderField(&value, &NSString::from_str(name));
        }
    }
    native
}

struct Ivars {
    /// Weak: a task holds its delegate, and the flight its task.
    flight: Weak<Flight>,
    request: HttpRequest,
    host: String,
    /// The digests one of which the host's key must have.
    pins: Option<Vec<[u8; 32]>>,
    heard: Mutex<Hearing>,
    #[cfg(test)]
    bench: Bench,
}

#[derive(Default)]
struct Hearing {
    reply: Option<oneshot::Sender<Heard>>,
    body: Vec<u8>,
    /// How many bytes the server sent as the body, which the session may have
    /// decompressed.
    sent: u64,
    /// Whether the connection showed a pinned key.
    checked: bool,
}

define_class!(
    // SAFETY: `NSObject` asks nothing of a subclass, and this one has no
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "RustNativeHttpHop"]
    #[ivars = Ivars]
    /// Hears of one request, on the session's queue.
    struct Hop;

    // SAFETY: nothing is asked of an implementation.
    unsafe impl NSObjectProtocol for Hop {}

    // SAFETY: as above.
    unsafe impl NSURLSessionDelegate for Hop {}

    // SAFETY: each method has the signature that the protocol gives it.
    unsafe impl NSURLSessionTaskDelegate for Hop {
        #[unsafe(method(URLSession:task:willPerformHTTPRedirection:newRequest:completionHandler:))]
        fn redirection(
            &self,
            _session: &NSURLSession,
            _task: &NSURLSessionTask,
            _response: &NSHTTPURLResponse,
            _request: &NSURLRequest,
            go_on: &DynBlock<dyn Fn(*mut NSURLRequest)>,
        ) {
            // The redirect is then the answer, and followed by core's rules.
            go_on.call((std::ptr::null_mut(),));
        }

        #[unsafe(method(URLSession:task:didReceiveChallenge:completionHandler:))]
        fn challenge(
            &self,
            _session: &NSURLSession,
            _task: &NSURLSessionTask,
            challenge: &NSURLAuthenticationChallenge,
            answer: &DynBlock<dyn Fn(NSURLSessionAuthChallengeDisposition, *mut NSURLCredential)>,
        ) {
            // A check that failed to run is a refusal too: nothing is sent
            // unchecked.
            let goes_on = self.guarded(|| self.accepts(challenge)).unwrap_or(false);
            #[cfg(test)]
            if let Some(vouched) = self.ivars().bench.vouched(challenge).filter(|_| goes_on) {
                let how = NSURLSessionAuthChallengeDisposition::UseCredential;
                return answer.call((how, Retained::as_ptr(&vouched).cast_mut()));
            }
            let how = if goes_on {
                NSURLSessionAuthChallengeDisposition::PerformDefaultHandling
            } else {
                NSURLSessionAuthChallengeDisposition::CancelAuthenticationChallenge
            };
            answer.call((how, std::ptr::null_mut()));
        }

        #[unsafe(method(URLSession:task:didFinishCollectingMetrics:))]
        fn metrics(
            &self,
            _session: &NSURLSession,
            _task: &NSURLSessionTask,
            metrics: &NSURLSessionTaskMetrics,
        ) {
            self.guarded(|| {
                let sent = metrics.transactionMetrics().lastObject();
                let sent = sent.map_or(0, |last| last.countOfResponseBodyBytesReceived());
                locked(&self.ivars().heard).sent = u64::try_from(sent).unwrap_or(0);
            });
        }

        #[unsafe(method(URLSession:task:didCompleteWithError:))]
        fn completed(
            &self,
            _session: &NSURLSession,
            task: &NSURLSessionTask,
            error: Option<&NSError>,
        ) {
            if let Some(outcome) = self.guarded(|| self.outcome(task, error)) {
                self.reply(outcome);
            }
        }
    }

    // SAFETY: as above.
    unsafe impl NSURLSessionDataDelegate for Hop {
        #[unsafe(method(URLSession:dataTask:didReceiveResponse:completionHandler:))]
        fn response(
            &self,
            _session: &NSURLSession,
            _task: &NSURLSessionDataTask,
            response: &NSURLResponse,
            go_on: &DynBlock<dyn Fn(NSURLSessionResponseDisposition)>,
        ) {
            let ended = self.guarded(|| self.ends_with(response)).flatten();
            let how = if ended.is_some() {
                NSURLSessionResponseDisposition::Cancel
            } else {
                NSURLSessionResponseDisposition::Allow
            };
            if let Some(ended) = ended {
                self.reply(ended);
            }
            go_on.call((how,));
        }

        #[unsafe(method(URLSession:dataTask:didReceiveData:))]
        fn data(&self, _session: &NSURLSession, _task: &NSURLSessionDataTask, data: &NSData) {
            self.guarded(|| self.take(data));
        }
    }
);

impl Hop {
    fn new(ivars: Ivars) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ivars);
        // SAFETY: the superclass's own initializer.
        unsafe { msg_send![super(this), init] }
    }

    /// Runs the body of one of the methods above. A panic in it ends the
    /// request, and does not go on into the session's frames.
    fn guarded<R>(&self, f: impl FnOnce() -> R) -> Option<R> {
        rustnative_core::panic::guarded("an HTTP request", true, f)
            .inspect_err(|panicked| {
                self.refuse(format!("the request failed inside the client: {}", panicked.message));
            })
            .ok()
    }

    fn refuse(&self, reason: String) {
        if let Some(flight) = Weak::upgrade(&self.ivars().flight) {
            flight.refuse(reason);
        }
    }

    /// Answers whoever waits; the first answer counts.
    fn reply(&self, heard: Heard) {
        let reply = locked(&self.ivars().heard).reply.take();
        if let Some(reply) = reply {
            // Refused only when nobody waits any more.
            drop(reply.send(heard));
        }
    }

    /// Whether the request goes on with `challenge` as the system has it.
    fn accepts(&self, challenge: &NSURLAuthenticationChallenge) -> bool {
        let space = challenge.protectionSpace();
        // SAFETY: the name is the framework's constant.
        let trust = unsafe { NSURLAuthenticationMethodServerTrust };
        if !space.authenticationMethod().isEqualToString(trust) {
            return true;
        }
        let ivars = self.ivars();
        // SAFETY: the method takes nothing and answers a trust object that the
        // protection space keeps, or null.
        let trust: *const SecTrust = unsafe { msg_send![&*space, serverTrust] };
        // SAFETY: as above, and the space lives to the end of this method.
        let shown = unsafe { trust.as_ref() }.and_then(presented);
        #[cfg(test)]
        {
            *locked(&ivars.bench.shown) = shown;
        }
        let Some(pins) = &ivars.pins else { return true };
        if !shown.is_some_and(|digest| pins.contains(&digest)) {
            self.refuse(format!("{}'s certificate matches none of its pins", ivars.host));
            return false;
        }
        locked(&ivars.heard).checked = true;
        true
    }

    /// What `response` is the end of the request with, its body unread: a
    /// redirect to follow, or an answer that is not the pinned host's.
    fn ends_with(&self, response: &NSURLResponse) -> Option<Heard> {
        let ivars = self.ivars();
        // Nothing is refused above where no handshake was seen: a proxy that
        // does not let the request through answers it itself (F-42).
        if ivars.pins.is_some() {
            let checked = locked(&ivars.heard).checked;
            return (!checked).then(|| {
                Heard::Failed(ServiceError::new(format!(
                    "an answer for {} came over a connection that showed none of its pinned keys",
                    ivars.host
                )))
            });
        }
        if ivars.request.redirect_policy() == Redirects::Stop {
            return None;
        }
        let head = head(response)?;
        Some(match ivars.request.redirected(&head)? {
            Ok(next) => Heard::Onward(Box::new(next)),
            Err(error) => Heard::Failed(error),
        })
    }

    /// Takes a part of the body.
    fn take(&self, data: &NSData) {
        let ivars = self.ivars();
        let limit = ivars.request.response_limit();
        let fits = {
            let body = &mut locked(&ivars.heard).body;
            let fits = body.len().saturating_add(data.len()) <= limit;
            if fits {
                // SAFETY: nobody writes to data that the session handed over.
                body.extend_from_slice(unsafe { data.as_bytes_unchecked() });
            }
            fits
        };
        if !fits {
            self.refuse(format!(
                "the response is larger than the request's limit of {limit} bytes"
            ));
        }
    }

    /// What came of the request, now that `task` is over.
    fn outcome(&self, task: &NSURLSessionTask, error: Option<&NSError>) -> Heard {
        let ivars = self.ivars();
        if let Some(error) = error {
            return Heard::Failed(failed(&ivars.host, error));
        }
        let Some(head) = task.response().as_deref().and_then(head) else {
            return Heard::Failed(ServiceError::new(format!("{} gave no answer", ivars.host)));
        };
        let (body, sent) = {
            let mut hearing = locked(&ivars.heard);
            (std::mem::take(&mut hearing.body), hearing.sent)
        };
        if let Err(error) = is_whole(ivars.request.method(), &head, body.len(), sent) {
            return Heard::Failed(error);
        }
        Heard::Answer(HttpResponse::new(head.status(), head.headers().to_vec(), body))
    }
}

/// Whether the `read` bytes of the body of `head`, the answer to a request of
/// `method`, are all of it, as far as it says; `sent` is how many the server
/// sent, which the session may have decompressed.
///
/// # Errors
///
/// They are not, or its length is none.
fn is_whole(
    method: &Method,
    head: &HttpResponse,
    read: usize,
    sent: u64,
) -> Result<(), ServiceError> {
    let encoded = values(head, "content-encoding").next().is_some();
    let came = if encoded { sent } else { u64::try_from(read).unwrap_or(u64::MAX) };
    match expected_length(method, head)?.filter(|length| came < *length) {
        None => Ok(()),
        Some(length) => Err(ServiceError::new(format!(
            "the response stopped: {came} of its {length} bytes came"
        ))),
    }
}

/// Why a request to `host` failed, without its address: the system's error
/// has that, and a token may be in it.
fn failed(host: &str, error: &NSError) -> ServiceError {
    // (`NSURLErrorAppTransportSecurityRequiresSecureConnection`.)
    if error.code() == -1022 {
        return ServiceError::new(format!(
            "the system refused {host} over plain HTTP; use https, or allow the host in the \
             application's Info.plist (NSAppTransportSecurity)"
        ));
    }
    // SAFETY: the method takes nothing. The binding has it always answer a
    // text, which an error of the newer loader's does not.
    let words: Option<Retained<NSString>> = unsafe { msg_send![error, localizedDescription] };
    let words = words.map_or_else(|| "the connection failed".to_owned(), |it| it.to_string());
    ServiceError::new(format!(
        "the request to {host} failed: {words} ({} {})",
        error.domain(),
        error.code()
    ))
}

/// The digest of the key that `trust` is about.
fn presented(trust: &SecTrust) -> Option<[u8; 32]> {
    // SAFETY: no requirement beyond the reference.
    let chain = unsafe { trust.certificate_chain() }?;
    // SAFETY: the function answers an array of certificates.
    let chain = unsafe { chain.cast_unchecked::<SecCertificate>() };
    let leaf: CFRetained<SecCertificate> = chain.get(0)?;
    // SAFETY: no requirement beyond the reference.
    key_digest(&unsafe { leaf.data() }.to_vec())
}

/// What a pin names of the certificate whose DER this is (CRY-5).
fn key_digest(certificate: &[u8]) -> Option<[u8; 32]> {
    sha256(subject_public_key_info(certificate).ok()?)
}

/// The status and the headers of `response`.
fn head(response: &NSURLResponse) -> Option<HttpResponse> {
    let response = response.downcast_ref::<NSHTTPURLResponse>()?;
    let mut headers = Vec::new();
    let (names, all) = response.allHeaderFields().to_vecs();
    for (name, value) in names.iter().zip(&all) {
        let (Some(name), Some(value)) =
            (name.downcast_ref::<NSString>(), value.downcast_ref::<NSString>())
        else {
            continue;
        };
        let (name, value) = (name.to_string(), value.to_string());
        if name.eq_ignore_ascii_case("set-cookie") {
            headers.extend(cookies(&value).map(|cookie| (name.clone(), cookie.to_owned())));
        } else {
            headers.push((name, value));
        }
    }
    let status = u16::try_from(response.statusCode()).unwrap_or(0);
    Some(HttpResponse::new(status, headers, Vec::new()))
}

/// The cookies that the session has made one value of, with commas: one of
/// them starts where a name and `=` follow a comma, which is not so in a date.
fn cookies(value: &str) -> impl Iterator<Item = &str> {
    let starts = |rest: &str| {
        let rest = rest.trim_start();
        rest.split_once('=')
            .is_some_and(|(name, _)| !name.is_empty() && !name.contains([' ', ',', ';', '"', '\t']))
    };
    let mut rest = Some(value);
    std::iter::from_fn(move || {
        let whole = rest?;
        let mut cuts = whole.match_indices(',').filter_map(|(at, _)| {
            let (cookie, after) = whole.split_at(at);
            Some((cookie, after.strip_prefix(',')?))
        });
        let cut = cuts.find(|(_, after)| starts(after));
        rest = cut.map(|(_, after)| after);
        Some(cut.map_or(whole, |(cookie, _)| cookie).trim())
    })
}

/// The values of `head`'s headers called `wanted`, in lower case. The session
/// makes one value, with commas, of a header that came more than once.
fn values<'a>(head: &'a HttpResponse, wanted: &'static str) -> impl Iterator<Item = &'a str> {
    let headers = head.headers().iter();
    headers
        .filter(move |(name, _)| name.eq_ignore_ascii_case(wanted))
        .flat_map(|(_, value)| value.split(',').map(str::trim))
}

/// How many bytes the server sends as the body of `head`, the answer to a
/// request of `method`, if it says so.
///
/// # Errors
///
/// The answer names a length that is no number, or two that differ. Nothing
/// would tell a part from the whole, and RFC 9112 (section 6.3) has that
/// handled as an error.
fn expected_length(method: &Method, head: &HttpResponse) -> Result<Option<u64>, ServiceError> {
    // These have no body, whatever length they name (RFC 9112, section 6.3).
    if *method == Method::Head || matches!(head.status(), 100..=199 | 204 | 304) {
        return Ok(None);
    }
    let mut lengths = values(head, "content-length").map(|length| length.parse::<u64>().ok());
    let length = lengths.next();
    if length == Some(None) || lengths.any(|other| Some(other) != length) {
        return Err(ServiceError::new(
            "the response's `Content-Length` is not one number, so nothing tells whether all of \
             it came; its server must send only one",
        ));
    }
    // Chunks say themselves where they end, and the length then says nothing.
    let chunked = values(head, "transfer-encoding").next().is_some();
    Ok(length.flatten().filter(|_| !chunked))
}

#[cfg(test)]
mod tests;
