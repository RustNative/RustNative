//! Entry points for the fuzz targets in `fuzz/` into readers that are not
//! public API. Present only with the `fuzzing` feature; not for
//! applications.

use http::HeaderMap;

use crate::auth::session::Sessions;

/// Cookie `name`'s value, read from `headers` as a request reads it.
#[must_use]
pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    crate::request::cookie_in(headers, name)
}

/// How many bytes the passkey CBOR reader takes for one item of `bytes`,
/// or `None` when it refuses them.
#[must_use]
pub fn cbor(bytes: &[u8]) -> Option<usize> {
    crate::auth::passkey::cbor::read(bytes).map(|(_, used)| used)
}

/// Whether `bytes` read as a passkey's COSE public key.
#[must_use]
pub fn cose_key(bytes: &[u8]) -> bool {
    crate::auth::passkey::cose_key(bytes).is_ok()
}

/// How many bytes of `bytes` one HTTP/1.1 chunked body decodes to, or
/// `None` when it is malformed or cut short.
#[must_use]
pub fn chunked(bytes: &[u8]) -> Option<usize> {
    crate::serverless::unchunk(bytes).map(|body| body.len())
}

/// The body length of the request in a function URL `event`, or `None` when
/// it is not one.
#[must_use]
pub fn lambda_event(event: &serde_json::Value) -> Option<usize> {
    crate::serverless::lambda::request(event).map(|request| request.body().len())
}

/// Whether `sealed` opens as a session cookie of `sessions`.
#[must_use]
pub fn session_opens(sessions: &Sessions, sealed: &str) -> bool {
    sessions.opens(sealed)
}

/// `plain` sealed the way `sessions` seals its cookie, so a fuzz target
/// reaches the session data's reading past the seal.
#[must_use]
pub fn session_seal(sessions: &Sessions, plain: &[u8]) -> Option<String> {
    sessions.seal_bytes(plain)
}
