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
