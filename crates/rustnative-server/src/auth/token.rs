//! Signed bearer tokens: `payload.signature`, the payload a subject and an
//! expiry, the signature HMAC-SHA256 under the server's key. Stateless;
//! revoke by rotating the key or keeping expiries short.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::config::Secret;

/// What a token says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claims {
    /// Who it is for (the principal, serialized).
    pub subject: String,
    /// When it expires, in seconds since the Unix epoch.
    pub expires: u64,
}

/// Issues and verifies tokens.
#[derive(Clone)]
pub struct TokenSigner {
    key: Secret<[u8; 32]>,
}

type HmacSha256 = Hmac<Sha256>;

/// Seconds since the Unix epoch; `None` for a clock before it, which
/// verifies nothing rather than everything (`L9-F21`).
pub(crate) fn now() -> Option<u64> {
    seconds(SystemTime::now())
}

fn seconds(clock: SystemTime) -> Option<u64> {
    clock.duration_since(UNIX_EPOCH).ok().map(|since| since.as_secs())
}

impl TokenSigner {
    /// A signer with `key`: 32 bytes of randomness, which the type makes
    /// sure of (`L9-F21`; migration, 2026-11: the key was a `Vec<u8>` of
    /// any length).
    #[must_use]
    pub const fn new(key: Secret<[u8; 32]>) -> Self {
        Self { key }
    }

    /// The key deferred-write owners are digested under (`crate::deferred`).
    pub(crate) fn owner_key(&self) -> Secret<[u8; 32]> {
        crate::deferred::derive_key(&self.key)
    }

    fn sign(&self, payload: &str) -> Option<Vec<u8>> {
        let mut mac = HmacSha256::new_from_slice(self.key.expose()).ok()?;
        mac.update(payload.as_bytes());
        Some(mac.finalize().into_bytes().to_vec())
    }

    /// A token for `subject`, valid for `lifetime`.
    ///
    /// For `auth::Authentication` that is the person as JSON. Write the same
    /// person in the same words each time, a `BTreeSet` and not a `HashSet`, and
    /// no time in it: the words say whose a deferred write is, and one sent again
    /// with a new token that has others is another person's, and runs again.
    #[must_use]
    pub fn issue(&self, subject: impl Into<String>, lifetime: Duration) -> String {
        self.issue_at(now(), subject.into(), lifetime)
    }

    fn issue_at(&self, now: Option<u64>, subject: String, lifetime: Duration) -> String {
        let engine = &base64::engine::general_purpose::URL_SAFE_NO_PAD;
        // A clock before the epoch or a lifetime past the end of time
        // issues a token that is already expired, never one that wraps.
        let expires = now.map_or(0, |now| now.saturating_add(lifetime.as_secs()));
        let claims = Claims { subject, expires };
        let payload = engine.encode(serde_json::to_vec(&claims).unwrap_or_default());
        let signature = engine.encode(self.sign(&payload).unwrap_or_default());
        format!("{payload}.{signature}")
    }

    /// The claims of a genuine, unexpired token.
    #[must_use]
    pub fn verify(&self, token: &str) -> Option<Claims> {
        self.verify_at(now(), token)
    }

    fn verify_at(&self, now: Option<u64>, token: &str) -> Option<Claims> {
        let engine = &base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let (payload, signature) = token.split_once('.')?;
        let expected = self.sign(payload)?;
        let given = engine.decode(signature).ok()?;
        if !crate::security::constant_time_eq(&expected, &given) {
            return None;
        }
        let claims: Claims = serde_json::from_slice(&engine.decode(payload).ok()?).ok()?;
        (claims.expires > now?).then_some(claims)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // L9-F21
    #[test]
    fn a_huge_lifetime_does_not_wrap_into_the_past() {
        let signer = TokenSigner::new(Secret::new([3; 32]));
        let token = signer.issue("ada", Duration::from_secs(u64::MAX));
        assert_eq!(signer.verify(&token).map(|claims| claims.expires), Some(u64::MAX));
        let expired = signer.issue("ada", Duration::ZERO);
        assert_eq!(signer.verify(&expired), None);
    }

    // L9-F21: a clock before 1970 read as the year 1970, when every token
    // ever issued was still good.
    #[test]
    fn a_clock_before_1970_is_no_clock() {
        let hour = Duration::from_secs(3600);
        assert_eq!(seconds(UNIX_EPOCH + hour), Some(3600));
        assert_eq!(seconds(UNIX_EPOCH - hour), None);
        let signer = TokenSigner::new(Secret::new([3; 32]));
        let token = signer.issue_at(Some(1_000), "ada".into(), hour);
        assert!(signer.verify_at(Some(1_001), &token).is_some());
        assert_eq!(signer.verify_at(None, &token), None, "nothing is verified");
        let token = signer.issue_at(None, "ada".into(), hour);
        assert_eq!(signer.verify_at(Some(0), &token), None, "what is issued has expired");
    }
}
