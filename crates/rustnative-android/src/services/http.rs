//! HTTP over `HttpsURLConnection`: the system's trust store, the
//! application's network security config (cleartext policy, user CAs), and
//! the system proxy. With [`CertificatePins`], the key of the leaf certificate
//! of the host connected to is checked against its pins during the connection
//! (`RnHttp.connect`, `hosts.rs`), by the same SHA-256 digest the Linux and Windows
//! backends check, so no byte of a request reaches a server that does not
//! match — whatever the request carries, and on every hop (L6-F33). A client
//! with pins refuses a URL whose host is not a plain name before connecting.
//!
//! The request's limits (`L3-F36`): its time limit is a watchdog that
//! disconnects at the deadline (each phase's timeout is also the time
//! left), over all hops; a body past its response limit fails the request.
//! Redirects are followed here, by `HttpRequest::redirected`, the rules
//! every backend shares (L3-F35): at most [`HttpRequest::MAX_REDIRECTS`],
//! never from `https` to `http`, and without credential headers to another
//! origin ([`Redirects::Stop`] follows none, and a pinned host's redirect
//! is handed back). A request that carries a body, or may, is sent once: when
//! the connection ends before the answer the caller hears of it, and decides.
//! Headers arrive checked by
//! [`HttpRequest::header`] (`L6-F5`).

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Instant;

use rustnative_core::services::Redirects;
use rustnative_core::{CertificatePins, HttpRequest, HttpResponse, HttpService, ServiceError};

use super::{hosts, java, off_thread};
use crate::jni_host::{Arg, Class, Ret};

/// The HTTP service.
#[derive(Debug, Clone)]
pub struct AndroidHttp {
    pins: Arc<CertificatePins>,
    /// Which pins these are, to `RnHttp`: 0 for none, else a number given
    /// out once. A connection is reused only under the number it was
    /// approved under, so the pins of a number never change.
    client: i64,
}

impl Default for AndroidHttp {
    fn default() -> Self {
        Self::new()
    }
}

impl AndroidHttp {
    /// A service with no pins.
    #[must_use]
    pub fn new() -> Self {
        Self { pins: Arc::new(CertificatePins::new()), client: 0 }
    }

    /// The service, refusing a pinned host whose certificate is for none of
    /// its keys.
    ///
    /// A service with pins, and its clones, reuse only connections they made
    /// themselves, and take no answer from the application's
    /// `HttpResponseCache`. One without pins does both as the platform does.
    #[must_use]
    pub fn with_pins(mut self, pins: CertificatePins) -> Self {
        static NEXT: AtomicI64 = AtomicI64::new(1);
        self.client =
            if pins.hosts().next().is_some() { NEXT.fetch_add(1, Ordering::Relaxed) } else { 0 };
        self.pins = Arc::new(pins);
        self
    }
}

#[async_trait::async_trait]
impl HttpService for AndroidHttp {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let service = self.clone();
        off_thread(move || service.send(&request)).await?
    }
}

const RESPONSE: &str = "Ldev/rustnative/android/RnHttp$Response;";

impl AndroidHttp {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, ServiceError> {
        let deadline = request.deadline_from(Instant::now());
        let mut request = request.clone();
        let follow = request.redirect_policy() == Redirects::Follow;
        // The request itself, and each redirect: every hop connects again, held
        // to the pins of the host it leads to. A pinned host's own redirect is
        // the answer, as on Windows: what was meant for that host does not go
        // on to one its pins do not cover.
        for _ in 0..=HttpRequest::MAX_REDIRECTS {
            let pinned = hosts::before_connecting(&self.pins, request.url())?;
            let (response, pinned) =
                hosts::held_to(&self.pins, pinned, || exchange(self.client, &request, deadline))?;
            match request.redirected(&response).filter(|_| follow && !pinned) {
                Some(next) => request = next?,
                None => return Ok(response),
            }
        }
        Err(ServiceError::new(format!("more than {} redirects", HttpRequest::MAX_REDIRECTS)))
    }
}

/// One request, its answer, and whether the host that gave it has pins
/// (`RnHttp.exchange`), on this thread, which the verifier asks from.
fn exchange(
    client: i64,
    request: &HttpRequest,
    deadline: Instant,
) -> Result<(HttpResponse, bool), ServiceError> {
    let left = deadline.saturating_duration_since(Instant::now()).as_millis();
    if left == 0 {
        return Err(ServiceError::new("the request timed out"));
    }
    let headers: Vec<String> =
        request.headers().iter().flat_map(|(name, value)| [name.clone(), value.clone()]).collect();
    let response = java(
        Class::Http,
        "exchange",
        &format!("(JLjava/lang/String;Ljava/lang/String;[Ljava/lang/String;[BII){RESPONSE}"),
        &[
            Arg::Long(client),
            Arg::Str(request.method().as_str()),
            Arg::Str(request.url()),
            Arg::Strs(&headers),
            Arg::Bytes(request.body_bytes()),
            Arg::Int(i32::try_from(left).unwrap_or(i32::MAX)),
            Arg::Int(i32::try_from(request.response_limit()).unwrap_or(i32::MAX)),
        ],
    )?
    .obj()
    .ok_or_else(|| ServiceError::new("the request could not be made"))?;
    let field = |name: &str, kind: &str| {
        java(Class::Http, name, &format!("({RESPONSE}){kind}"), &[Arg::Obj(&response)])
    };
    if let Some(message) = field("error", "Ljava/lang/String;")?.string() {
        return Err(ServiceError::new(message));
    }
    let status = match field("status", "I")? {
        Ret::Int(status) => u16::try_from(status).unwrap_or(0),
        _ => 0,
    };
    let flat = field("headers", "[Ljava/lang/String;")?.strings();
    let headers =
        flat.as_chunks::<2>().0.iter().map(|pair| (pair[0].clone(), pair[1].clone())).collect();
    let body = match field("body", "[B")? {
        Ret::Bytes(Some(body)) => body,
        _ => Vec::new(),
    };
    Ok((HttpResponse::new(status, headers, body), field("pinned", "Z")?.bool()))
}
