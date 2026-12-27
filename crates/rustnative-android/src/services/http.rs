//! HTTP over `HttpsURLConnection`: the system's trust store, the
//! application's network security config (cleartext policy, user CAs), and
//! the system proxy. With [`CertificatePins`], a pinned host's connection is
//! made first, the SHA-256 of its leaf certificate checked against the pins
//! — the same digest the Linux and Windows backends check — and only then
//! is the request written; redirects are not followed for a pinned host.
//!
//! The request's limits (`L3-F36`): its time limit is a watchdog that
//! disconnects at the deadline (each phase's timeout is also the time
//! left); a body past its response limit fails the request; and
//! `RnServices.exchange` follows redirects itself, not the platform:
//! at most `MAX_REDIRECTS`, never from `https` to `http`, and without
//! credential headers to another origin ([`Redirects::Stop`] follows none).
//! Headers arrive checked by [`HttpRequest::header`] (`L6-F5`).

use std::sync::Arc;

use rustnative_core::services::Redirects;
use rustnative_core::{
    CertificatePins, HostPins, HttpRequest, HttpResponse, HttpService, ServiceError,
};

use super::{java, off_thread};
use crate::jni_host::{Arg, Class, JavaRef, Ret};

/// The HTTP service.
#[derive(Debug, Clone)]
pub struct AndroidHttp {
    pins: Arc<CertificatePins>,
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
        Self { pins: Arc::new(CertificatePins::new()) }
    }

    /// The service, refusing a pinned host whose certificate matches none
    /// of its pins.
    #[must_use]
    pub fn with_pins(mut self, pins: CertificatePins) -> Self {
        self.pins = Arc::new(pins);
        self
    }
}

#[async_trait::async_trait]
impl HttpService for AndroidHttp {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let pins = Arc::clone(&self.pins);
        off_thread(move || send(&pins, &request)).await?
    }
}

fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    if authority.starts_with('[') {
        return authority
            .split_once(']')
            .map_or(authority, |(host, _)| host.trim_start_matches('['));
    }
    authority.split(':').next().unwrap_or_default()
}

fn field(response: &JavaRef, name: &str, signature: &str) -> Result<Ret, ServiceError> {
    java(Class::Services, name, signature, &[Arg::Obj(response)])
}

const RESPONSE: &str = "Ldev/rustnative/android/RnServices$Response;";

fn send(pins: &CertificatePins, request: &HttpRequest) -> Result<HttpResponse, ServiceError> {
    let timeout = i32::try_from(request.time_limit().as_millis()).unwrap_or(i32::MAX).max(1);
    let limit = i32::try_from(request.response_limit()).unwrap_or(i32::MAX);
    let follow = request.redirect_policy() == Redirects::Follow;
    let host = host(request.url()).to_owned();
    let digests = match pins.lookup(&host) {
        HostPins::Pinned(digests) => Some(digests),
        HostPins::NotPinned => None,
        HostPins::NotPlain => {
            return Err(ServiceError::new(format!(
                "{host:?} is not a plain host, and may be a pinned one"
            )));
        }
    };
    let headers: Vec<String> =
        request.headers().iter().flat_map(|(name, value)| [name.clone(), value.clone()]).collect();
    // A redirect into one of these is not followed: Rust checks pins
    // before a request is written, which a hop inside `exchange` skips
    // (review N4).
    let pinned_hosts: Vec<String> = pins.hosts().map(str::to_owned).collect();
    let response = java(
        Class::Services,
        "open",
        &format!("(Ljava/lang/String;Ljava/lang/String;[Ljava/lang/String;ZIZI[Ljava/lang/String;){RESPONSE}"),
        &[
            Arg::Str(request.method().as_str()),
            Arg::Str(request.url()),
            Arg::Strs(&headers),
            Arg::Bool(digests.is_some()),
            Arg::Int(timeout),
            Arg::Bool(follow),
            Arg::Int(limit),
            Arg::Strs(&pinned_hosts),
        ],
    )?
    .obj()
    .ok_or_else(|| ServiceError::new("the request could not be made"))?;
    let error = |response: &JavaRef| {
        field(response, "error", &format!("({RESPONSE})Ljava/lang/String;")).map(Ret::string)
    };
    if let Some(message) = error(&response)? {
        return Err(ServiceError::new(message));
    }
    if let Some(digests) = digests {
        let digest = match field(&response, "digest", &format!("({RESPONSE})[B"))? {
            Ret::Bytes(Some(digest)) => <[u8; 32]>::try_from(digest.as_slice()).ok(),
            _ => None,
        };
        if !digest.is_some_and(|digest| digests.contains(&digest)) {
            field(&response, "close", &format!("({RESPONSE})V"))?;
            return Err(ServiceError::new(format!(
                "{host}'s certificate matches none of its pins"
            )));
        }
    }
    java(
        Class::Services,
        "exchange",
        &format!("({RESPONSE}[B)V"),
        &[Arg::Obj(&response), Arg::Bytes(request.body_bytes())],
    )?;
    if let Some(message) = error(&response)? {
        return Err(ServiceError::new(message));
    }
    let status = match field(&response, "status", &format!("({RESPONSE})I"))? {
        Ret::Int(status) => u16::try_from(status).unwrap_or(0),
        _ => 0,
    };
    let flat = field(&response, "headers", &format!("({RESPONSE})[Ljava/lang/String;"))?.strings();
    let headers = flat.chunks_exact(2).map(|pair| (pair[0].clone(), pair[1].clone())).collect();
    let body = match field(&response, "body", &format!("({RESPONSE})[B"))? {
        Ret::Bytes(Some(body)) => body,
        _ => Vec::new(),
    };
    Ok(HttpResponse::new(status, headers, body))
}

#[cfg(test)]
mod tests {
    use super::host;

    #[test]
    fn the_host_is_found_in_any_url() {
        assert_eq!(host("https://example.com/a?b"), "example.com");
        assert_eq!(host("https://user:pw@example.com:8443/"), "example.com");
        assert_eq!(host("http://[::1]:8080/x"), "::1");
        assert_eq!(host("example.com"), "example.com");
    }
}
