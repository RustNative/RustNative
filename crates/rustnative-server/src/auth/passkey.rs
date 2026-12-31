//! Passkeys (`WebAuthn`, `C52-2`): registration stores a credential's
//! public key; sign-in verifies an assertion signed by it.
//!
//! The server side of the ceremony, for ES256 credentials (the algorithm
//! every platform authenticator supports) with `none` attestation (what
//! passkeys send):
//!
//! 1. [`Passkeys::start_registration`] or [`Passkeys::start_sign_in`]
//!    issues a challenge, records it in the server's [`ChallengeStore`],
//!    and keeps in the browser's [`Session`] what it is for; send it to the
//!    browser or app.
//! 2. Registration: [`Passkeys::register`] consumes the challenge, checks
//!    the client data (type, challenge, origin), the relying party, user
//!    presence and — unless turned off — user verification, and returns
//!    the [`Credential`] to store.
//! 3. Sign-in: [`Passkeys::verify`] consumes the challenge, checks the
//!    same, then the signature over `authenticatorData ||
//!    SHA-256(clientDataJSON)` with the stored key, and that the signature
//!    counter moved forward (a cloned authenticator is refused).
//!
//! **A challenge is for one thing.** It is taken from the session of the
//! browser that finishes the ceremony, never from what the browser sends;
//! one issued to register a passkey signs no one in, and one issued for a
//! person finishes for no other. At sign-in the credential's owner is
//! checked too (`WebAuthn` §7.2, step 6): whom the ceremony was started
//! for, or whom the authenticator names, must be the owner.
//!
//! Migration, 2026-12 (`L9-F13`): `challenge()` and the `challenge: &str`
//! arguments are gone. Start with `start_registration(&session, user)` or
//! `start_sign_in(&session, user)`; `register` takes the session and the
//! user; `verify` takes the session, the credential's owner, and an
//! [`Assertion`] with the `userHandle` the browser sent. The user is the
//! handle you create passkeys with (`user.id`), as bytes. A ceremony in a
//! cross-origin frame is refused.
//!
//! **Why the server remembers challenges.** Sessions here are encrypted
//! cookies the client holds ([`crate::auth::session`]), so a challenge kept
//! only in the session could be replayed: an attacker holding the
//! pre-sign-in cookie and one captured assertion would present both again.
//! The counter does not stop it either — synced passkeys always report
//! zero. So a challenge is valid once, for a few minutes, as recorded on
//! the server: [`MemoryChallenges`] for one instance, or any
//! [`ChallengeStore`] the instances share (a database table) when there are
//! several.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine;
use p256::ecdsa::signature::Verifier;
use p256::ecdsa::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::session::Session;
use crate::response::ServerError;

/// A registered credential, to store with its user.
///
/// As JSON it begins with `"format": 1` (`docs/formats.md`), and only that
/// format is read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "Stored", from = "Stored")]
pub struct Credential {
    /// The credential's id, as the authenticator reports it.
    pub id: Vec<u8>,
    /// Its public key, an uncompressed SEC1 point.
    pub public_key: Vec<u8>,
    /// The last signature counter seen.
    pub sign_count: u32,
}

/// A [`Credential`] as it is stored.
#[derive(Serialize, Deserialize)]
struct Stored {
    /// First, so that another one is refused before the fields it may name
    /// otherwise.
    #[serde(deserialize_with = "stored_format")]
    format: u64,
    id: Vec<u8>,
    public_key: Vec<u8>,
    sign_count: u32,
}

/// The format of a [`Stored`] credential.
const STORED: u64 = 1;

fn stored_format<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    let found = u64::deserialize(deserializer)?;
    if found == STORED {
        return Ok(found);
    }
    let what = "the stored passkey credential";
    let other = rustnative_core::format::OtherFormat { what, found: Some(found), reads: STORED };
    Err(serde::de::Error::custom(other))
}

impl From<Credential> for Stored {
    fn from(credential: Credential) -> Self {
        let Credential { id, public_key, sign_count } = credential;
        Self { format: STORED, id, public_key, sign_count }
    }
}

impl From<Stored> for Credential {
    fn from(stored: Stored) -> Self {
        let Stored { id, public_key, sign_count, .. } = stored;
        Self { id, public_key, sign_count }
    }
}

/// Why a ceremony did not start, or did not finish. Nobody is signed in or
/// registered by one that ends so.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PasskeyError {
    /// What the browser sent does not check out.
    Refused(&'static str),
    /// The [`ChallengeStore`] could not be asked, so nobody knows whether the
    /// ceremony is right. Answer it as the failure it is, not as a refusal:
    /// the person did nothing wrong, and starts again.
    Store(ServerError),
}

impl std::fmt::Display for PasskeyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(reason) => write!(formatter, "passkey refused: {reason}"),
            // Without its words, for they are not the browser's to read: the
            // log has them, and `source`.
            Self::Store(_) => formatter.write_str("the passkey challenges could not be asked"),
        }
    }
}

impl std::error::Error for PasskeyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Refused(_) => None,
            Self::Store(error) => Some(error),
        }
    }
}

/// Where issued challenges are remembered until used, so each is accepted
/// once (see the module documentation for why the session cannot hold
/// them).
///
/// Both are asked on the thread of the handler that calls [`Passkeys`], and
/// neither is async. A store that waits for a database or a network holds that
/// thread up: call `Passkeys` inside `tokio::task::spawn_blocking` then, with
/// a clone of the [`Session`]. Give what waits a time limit of its own: anybody
/// may start a ceremony.
pub trait ChallengeStore: Send + Sync {
    /// Records `challenge` as issued, valid for `lifetime`.
    ///
    /// # Errors
    ///
    /// It could not be recorded: the ceremony does not start.
    fn issue(&self, challenge: &str, lifetime: Duration) -> Result<(), ServerError>;
    /// Consumes `challenge`: `true` exactly once for an issued, unexpired
    /// challenge, `false` for anything else.
    ///
    /// # Errors
    ///
    /// It could not be asked, or not be used up. Nobody is signed in then: a
    /// challenge that stays unused could be answered twice.
    fn take(&self, challenge: &str) -> Result<bool, ServerError>;
}

/// Challenges remembered in this process — right for one server instance.
/// Behind a load balancer the ceremony's second request can reach another
/// instance, which refuses it; share a store there
/// ([`Passkeys::with_challenge_store`]).
///
/// It remembers 100,000 at most; one more forgets the oldest, whose
/// ceremony then has to start again, so that starting many, which needs no
/// account, cannot use up the server's memory.
#[derive(Debug, Default)]
pub struct MemoryChallenges {
    issued: Mutex<Issued>,
}

#[derive(Debug, Default)]
struct Issued {
    expires: HashMap<String, Instant>,
    /// The same challenges, and used ones, oldest first.
    order: VecDeque<(Instant, String)>,
}

const CHALLENGES: usize = 100_000;

impl Issued {
    fn add(&mut self, challenge: &str, now: Instant, lifetime: Duration, most: usize) {
        while let Some((expires, _)) = self.order.front() {
            if *expires > now && self.order.len() < most {
                break;
            }
            if let Some((_, oldest)) = self.order.pop_front() {
                self.expires.remove(&oldest);
            }
        }
        self.order.push_back((now + lifetime, challenge.to_owned()));
        self.expires.insert(challenge.to_owned(), now + lifetime);
    }

    /// Whether `challenge` was issued and is still good at `now`; it is not
    /// from here on.
    fn take(&mut self, challenge: &str, now: Instant) -> bool {
        self.expires.remove(challenge).is_some_and(|expires| expires > now)
    }
}

impl ChallengeStore for MemoryChallenges {
    fn issue(&self, challenge: &str, lifetime: Duration) -> Result<(), ServerError> {
        let mut issued = self.issued.lock().unwrap_or_else(PoisonError::into_inner);
        issued.add(challenge, Instant::now(), lifetime, CHALLENGES);
        Ok(())
    }

    fn take(&self, challenge: &str) -> Result<bool, ServerError> {
        let mut issued = self.issued.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(issued.take(challenge, Instant::now()))
    }
}

/// The session key a started ceremony is kept under.
const PENDING: &str = "passkey";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Purpose {
    Register,
    SignIn,
}

/// A started ceremony.
#[derive(Serialize, Deserialize)]
struct Pending {
    challenge: String,
    purpose: Purpose,
    /// Whom it is for; `None` until the authenticator says.
    user: Option<Vec<u8>>,
}

/// What the browser returns from `navigator.credentials.get`, decoded.
#[derive(Debug, Clone, Copy)]
pub struct Assertion<'a> {
    /// `response.clientDataJSON`.
    pub client_data: &'a [u8],
    /// `response.authenticatorData`.
    pub auth_data: &'a [u8],
    /// `response.signature`.
    pub signature: &'a [u8],
    /// `response.userHandle`, when there is one.
    pub user_handle: Option<&'a [u8]>,
}

/// The relying party: its id (a domain), the origin pages come from, and
/// the challenges it has issued.
#[derive(Clone)]
pub struct Passkeys {
    rp_id: String,
    origin: String,
    challenges: Arc<dyn ChallengeStore>,
    lifetime: Duration,
    user_verification: bool,
}

impl std::fmt::Debug for Passkeys {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Passkeys")
            .field("rp_id", &self.rp_id)
            .field("origin", &self.origin)
            .field("lifetime", &self.lifetime)
            .field("user_verification", &self.user_verification)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
    #[serde(rename = "crossOrigin", default)]
    cross_origin: bool,
}

/// The longest credential id (`WebAuthn` §7.1).
const CREDENTIAL_ID: usize = 1023;

const USER_PRESENT: u8 = 0x01;
const USER_VERIFIED: u8 = 0x04;
const BACKUP_ELIGIBLE: u8 = 0x08;
const BACKED_UP: u8 = 0x10;
const ATTESTED: u8 = 0x40;

fn fail<T>(reason: &'static str) -> Result<T, PasskeyError> {
    Err(PasskeyError::Refused(reason))
}

/// The store's own error, also in the log: an application may answer every
/// error of a ceremony alike.
fn unasked(error: ServerError) -> PasskeyError {
    rustnative_core::log::error(&format!(
        "rustnative-server: the store of passkey challenges could not be asked, so the ceremony \
         is over: {error}"
    ));
    PasskeyError::Store(error)
}

impl Passkeys {
    /// The relying party `rp_id` (`example.com`) serving `origin`
    /// (`https://example.com`), remembering its challenges in this process
    /// for five minutes each and requiring user verification.
    #[must_use]
    pub fn new(rp_id: impl Into<String>, origin: impl Into<String>) -> Self {
        Self {
            rp_id: rp_id.into(),
            origin: origin.into(),
            challenges: Arc::new(MemoryChallenges::default()),
            lifetime: Duration::from_secs(300),
            user_verification: true,
        }
    }

    /// Remembers challenges in `store` instead — one every instance shares,
    /// when there is more than one.
    #[must_use]
    pub fn with_challenge_store(mut self, store: Arc<dyn ChallengeStore>) -> Self {
        self.challenges = store;
        self
    }

    /// Whether a ceremony must show the person was verified (a biometric or
    /// the device's PIN) rather than merely present. On by default: a
    /// passkey that is the only factor must be verified. Turn it off only
    /// where the passkey is a second factor after a password.
    #[must_use]
    pub const fn require_user_verification(mut self, required: bool) -> Self {
        self.user_verification = required;
        self
    }

    fn start(
        &self,
        session: &Session,
        purpose: Purpose,
        user: Option<&[u8]>,
    ) -> Result<String, PasskeyError> {
        let challenge = crate::security::random_token(32);
        self.challenges.issue(&challenge, self.lifetime).map_err(unasked)?;
        let user = user.map(<[u8]>::to_vec);
        session.set(PENDING, &Pending { challenge: challenge.clone(), purpose, user });
        Ok(challenge)
    }

    /// Starts registering a passkey for `user` (the handle your passkeys
    /// are created with, `user.id`), who must be the person signed in.
    /// Returns the challenge, base64url, to send to the browser. One
    /// [`Self::register`] in this session accepts it, within its lifetime.
    ///
    /// # Errors
    ///
    /// [`PasskeyError::Store`]: the challenge could not be recorded.
    pub fn start_registration(
        &self,
        session: &Session,
        user: &[u8],
    ) -> Result<String, PasskeyError> {
        self.start(session, Purpose::Register, Some(user))
    }

    /// Starts a sign-in: of `user`, when they said who they are (a passkey
    /// after a password must), or of whoever the authenticator names.
    /// Returns the challenge, base64url, to send to the browser. One
    /// [`Self::verify`] in this session accepts it, within its lifetime.
    ///
    /// # Errors
    ///
    /// [`PasskeyError::Store`]: the challenge could not be recorded.
    pub fn start_sign_in(
        &self,
        session: &Session,
        user: Option<&[u8]>,
    ) -> Result<String, PasskeyError> {
        self.start(session, Purpose::SignIn, user)
    }

    /// Ends the ceremony `session` started, which must have been for
    /// `purpose`, and checks the client data against it. Returns whom it
    /// was for.
    fn finish(
        &self,
        session: &Session,
        purpose: Purpose,
        client_data: &[u8],
    ) -> Result<Option<Vec<u8>>, PasskeyError> {
        let pending: Pending = session
            .get(PENDING)
            .ok_or(PasskeyError::Refused("no ceremony was started in this session"))?;
        // Spent now, whatever happens next: a replayed or repeated ceremony
        // fails here, whatever cookie comes with it.
        session.remove(PENDING);
        if !self.challenges.take(&pending.challenge).map_err(unasked)? {
            return fail(
                "challenge not issued here, already used, or expired (several instances must \
                 share one ChallengeStore)",
            );
        }
        if pending.purpose != purpose {
            return fail("the challenge was issued for another ceremony");
        }
        let data: ClientData = serde_json::from_slice(client_data)
            .map_err(|_| PasskeyError::Refused("client data"))?;
        let kind = match purpose {
            Purpose::Register => "webauthn.create",
            Purpose::SignIn => "webauthn.get",
        };
        if data.kind != kind {
            return fail("wrong ceremony");
        }
        if !crate::security::constant_time_eq(
            data.challenge.as_bytes(),
            pending.challenge.as_bytes(),
        ) {
            return fail("challenge");
        }
        if data.origin != self.origin || data.cross_origin {
            return fail("origin");
        }
        Ok(pending.user)
    }

    fn check_authenticator(&self, auth_data: &[u8]) -> Result<(u8, u32), PasskeyError> {
        if auth_data.len() < 37 {
            return fail("authenticator data");
        }
        let rp_hash = Sha256::digest(self.rp_id.as_bytes());
        if auth_data[..32] != rp_hash[..] {
            return fail("relying party");
        }
        let flags = auth_data[32];
        if flags & USER_PRESENT == 0 {
            return fail("user not present");
        }
        if self.user_verification && flags & USER_VERIFIED == 0 {
            return fail("user not verified");
        }
        if flags & BACKED_UP != 0 && flags & BACKUP_ELIGIBLE == 0 {
            return fail("backed up, but not eligible to be");
        }
        let count =
            u32::from_be_bytes([auth_data[33], auth_data[34], auth_data[35], auth_data[36]]);
        Ok((flags, count))
    }

    /// Checks a registration (`clientDataJSON`, `attestationObject`) that
    /// `session` started for `user`, and returns the credential to store
    /// with them.
    ///
    /// **Store its id as unique, and fail the registration when it is stored
    /// already** (`WebAuthn` §7.1, step 22): a sign-in looks the credential
    /// up by its id, and one id with two owners signs in as the wrong one.
    /// What is stored is yours, so this cannot check it.
    ///
    /// # Errors
    ///
    /// Anything that does not check out, and [`PasskeyError::Store`] when
    /// that could not be found out.
    pub fn register(
        &self,
        session: &Session,
        user: &[u8],
        client_data: &[u8],
        attestation_object: &[u8],
    ) -> Result<Credential, PasskeyError> {
        if self.finish(session, Purpose::Register, client_data)?.as_deref() != Some(user) {
            return fail("the registration was started for someone else");
        }
        let (object, _) =
            cbor::read(attestation_object).ok_or(PasskeyError::Refused("attestation"))?;
        let auth_data = object
            .get_text("authData")
            .and_then(cbor::Value::bytes)
            .ok_or(PasskeyError::Refused("authData"))?;
        let (flags, sign_count) = self.check_authenticator(auth_data)?;
        if flags & ATTESTED == 0 || auth_data.len() < 55 {
            return fail("no credential");
        }
        let id_length = usize::from(u16::from_be_bytes([auth_data[53], auth_data[54]]));
        if id_length > CREDENTIAL_ID {
            return fail("credential id");
        }
        let id_end = 55 + id_length;
        let id = auth_data.get(55..id_end).ok_or(PasskeyError::Refused("credential id"))?.to_vec();
        let public_key = cose_key(&auth_data[id_end..])?;
        Ok(Credential { id, public_key, sign_count })
    }

    /// Checks the sign-in that `session` started, with the stored
    /// `credential` whose id the browser sent and whose counter this
    /// advances. `owner` is the user handle of the account the credential
    /// is stored with: who is signed in when this succeeds.
    ///
    /// # Errors
    ///
    /// Anything that does not check out, including a credential that is
    /// not the person's the sign-in was started for, and a counter that did
    /// not move forward; and [`PasskeyError::Store`] when that could not be
    /// found out.
    pub fn verify(
        &self,
        session: &Session,
        owner: &[u8],
        credential: &mut Credential,
        assertion: &Assertion<'_>,
    ) -> Result<(), PasskeyError> {
        let Assertion { client_data, auth_data, signature, user_handle } = *assertion;
        let expected = self.finish(session, Purpose::SignIn, client_data)?;
        if expected.is_none() && user_handle.is_none() {
            return fail("nothing says who is signing in");
        }
        if [expected.as_deref(), user_handle].into_iter().flatten().any(|user| user != owner) {
            return fail("the credential is someone else's");
        }
        let (_, sign_count) = self.check_authenticator(auth_data)?;
        let key = VerifyingKey::from_sec1_bytes(&credential.public_key)
            .map_err(|_| PasskeyError::Refused("stored key"))?;
        let signature =
            Signature::from_der(signature).map_err(|_| PasskeyError::Refused("signature"))?;
        let mut signed = auth_data.to_vec();
        signed.extend_from_slice(&Sha256::digest(client_data));
        key.verify(&signed, &signature).map_err(|_| PasskeyError::Refused("signature"))?;
        if (sign_count != 0 || credential.sign_count != 0) && sign_count <= credential.sign_count {
            return fail("counter went backwards: a cloned authenticator");
        }
        credential.sign_count = sign_count;
        Ok(())
    }

    /// base64url-decodes what a browser sends.
    ///
    /// # Errors
    ///
    /// It is not base64url.
    pub fn decode(text: &str) -> Result<Vec<u8>, PasskeyError> {
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(text.trim_end_matches('='))
            .map_err(|_| PasskeyError::Refused("base64"))
    }
}

/// The COSE key at the start of `input`, as an uncompressed SEC1 point:
/// kty 2 (EC2), alg -7 (ES256), crv 1 (P-256), x -2, y -3.
pub(crate) fn cose_key(input: &[u8]) -> Result<Vec<u8>, PasskeyError> {
    let (key, _) = cbor::read(input).ok_or(PasskeyError::Refused("public key"))?;
    let is = |label: i64, value: i64| key.get_int(label).and_then(cbor::Value::int) == Some(value);
    if !is(1, 2) || !is(3, -7) || !is(-1, 1) {
        return fail("only ES256 credentials");
    }
    let mut public_key = vec![0x04];
    for (label, name) in [(-2, "x"), (-3, "y")] {
        let coordinate = key
            .get_int(label)
            .and_then(cbor::Value::bytes)
            .filter(|bytes| bytes.len() == 32)
            .ok_or(PasskeyError::Refused(name))?;
        public_key.extend_from_slice(coordinate);
    }
    VerifyingKey::from_sec1_bytes(&public_key).map_err(|_| PasskeyError::Refused("public key"))?;
    Ok(public_key)
}

/// The subset of CBOR `WebAuthn` uses.
pub(crate) mod cbor {
    /// A decoded item.
    #[derive(Debug, Clone, PartialEq)]
    pub(crate) enum Value<'a> {
        Int(i64),
        Bytes(&'a [u8]),
        Text(&'a str),
        Array(Vec<Value<'a>>),
        Map(Vec<(Value<'a>, Value<'a>)>),
        Other,
    }

    impl<'a> Value<'a> {
        pub(crate) const fn int(&self) -> Option<i64> {
            if let Self::Int(value) = self { Some(*value) } else { None }
        }

        pub(crate) const fn bytes(&self) -> Option<&'a [u8]> {
            if let Self::Bytes(value) = self { Some(value) } else { None }
        }

        fn entry(&self, key: &Value<'_>) -> Option<&Value<'a>> {
            let Self::Map(entries) = self else { return None };
            entries.iter().find(|(candidate, _)| candidate == key).map(|(_, value)| value)
        }

        pub(crate) fn get_text(&self, key: &str) -> Option<&Value<'a>> {
            self.entry(&Value::Text(key))
        }

        pub(crate) fn get_int(&self, key: i64) -> Option<&Value<'a>> {
            self.entry(&Value::Int(key))
        }
    }

    fn argument(input: &[u8], info: u8) -> Option<(u64, usize)> {
        Some(match info {
            0..=23 => (u64::from(info), 0),
            24 => (u64::from(*input.first()?), 1),
            25 => (u64::from(u16::from_be_bytes(input.get(..2)?.try_into().ok()?)), 2),
            26 => (u64::from(u32::from_be_bytes(input.get(..4)?.try_into().ok()?)), 4),
            27 => (u64::from_be_bytes(input.get(..8)?.try_into().ok()?), 8),
            _ => return None,
        })
    }

    /// Reads one item; returns it and how many bytes it took.
    pub(crate) fn read(input: &[u8]) -> Option<(Value<'_>, usize)> {
        read_depth(input, 0)
    }

    fn read_depth(input: &[u8], depth: u8) -> Option<(Value<'_>, usize)> {
        if depth > 16 {
            return None;
        }
        let head = *input.first()?;
        let (major, info) = (head >> 5, head & 0x1f);
        let (argument, extra) = argument(&input[1..], info)?;
        let mut at = 1 + extra;
        let length = usize::try_from(argument).ok()?;
        // More items than any ceremony has is refused, not cut short: what
        // was left would be read as something else.
        if matches!(major, 4 | 5) && length > 1024 {
            return None;
        }
        let value = match major {
            0 => Value::Int(i64::try_from(argument).ok()?),
            1 => Value::Int(-1 - i64::try_from(argument).ok()?),
            2 => {
                let bytes = input.get(at..at.checked_add(length)?)?;
                at += length;
                Value::Bytes(bytes)
            }
            3 => {
                let bytes = input.get(at..at.checked_add(length)?)?;
                at += length;
                Value::Text(std::str::from_utf8(bytes).ok()?)
            }
            4 => {
                let mut items = Vec::new();
                for _ in 0..length {
                    let (item, used) = read_depth(&input[at..], depth + 1)?;
                    at += used;
                    items.push(item);
                }
                Value::Array(items)
            }
            5 => {
                let mut entries = Vec::new();
                for _ in 0..length {
                    let (key, used) = read_depth(&input[at..], depth + 1)?;
                    at += used;
                    let (value, used) = read_depth(&input[at..], depth + 1)?;
                    at += used;
                    entries.push((key, value));
                }
                Value::Map(entries)
            }
            _ => Value::Other,
        };
        Some((value, at))
    }
}

#[cfg(test)]
mod tests {
    use super::{Issued, Passkeys, cbor};
    use std::time::{Duration, Instant};

    #[test]
    fn what_a_browser_sends_is_read_as_base64url() {
        for text in ["-_8", "-_8="] {
            assert_eq!(Passkeys::decode(text).unwrap(), [0xfb, 0xff], "{text}");
        }
        for text in ["+/8", "-_8 ", "-"] {
            assert!(Passkeys::decode(text).is_err(), "{text}");
        }
    }

    // Anyone can start a ceremony, so what is remembered is bounded.
    #[test]
    fn challenges_past_the_most_forget_the_oldest() {
        let (mut issued, now, life) = (Issued::default(), Instant::now(), Duration::from_secs(9));
        for name in ["a", "b", "c", "d"] {
            issued.add(name, now, life, 3);
        }
        assert_eq!((issued.expires.len(), issued.order.len()), (3, 3));
        assert!(!issued.expires.contains_key("a"));
        issued.add("e", now + life, life, 3);
        assert_eq!((issued.expires.len(), issued.order.len()), (1, 1), "the expired ones went");
    }

    #[test]
    fn a_challenge_is_good_once_and_until_its_time_is_over() {
        let (mut issued, now, life) = (Issued::default(), Instant::now(), Duration::from_secs(9));
        for name in ["in time", "at the end"] {
            issued.add(name, now, life, 3);
        }
        assert!(issued.take("in time", now + Duration::new(8, 999_999_999)));
        assert!(!issued.take("in time", now), "taken already");
        assert!(!issued.take("at the end", now + life));
        assert!(!issued.take("at the end", now), "taken, though too late");
    }

    #[test]
    fn a_cbor_number_is_read_in_each_of_its_lengths() {
        let numbers: [(&[u8], i64); 6] = [
            (&[0x17], 23),
            (&[0x18, 0xff], 255),
            (&[0x19, 1, 0], 256),
            (&[0x1a, 0, 1, 0, 0], 65_536),
            (&[0x1b, 0, 0, 0, 1, 0, 0, 0, 0], 4_294_967_296),
            (&[0x3a, 0, 1, 0, 0], -65_537),
        ];
        for (bytes, number) in numbers {
            assert_eq!(cbor::read(bytes), Some((cbor::Value::Int(number), bytes.len())));
            assert_eq!(cbor::read(&bytes[..bytes.len() - 1]), None, "{number}, cut short");
        }
    }

    // Each level is a call: without an end, a few kilobytes of them take the
    // server's stack.
    #[test]
    fn cbor_nested_deeper_than_sixteen_is_refused() {
        // What opens a level, and what closes it.
        let levels: [(&str, &[u8], &[u8]); 3] = [
            ("an array", &[0x81], &[]),
            ("a map's value", &[0xa1, 0], &[]),
            ("a map's key", &[0xa1], &[0]),
        ];
        for (what, open, close) in levels {
            for (depth, reads) in [(16, true), (17, false)] {
                let bytes = [&open.repeat(depth)[..], &[0], &close.repeat(depth)].concat();
                assert_eq!(cbor::read(&bytes).is_some(), reads, "{what}, {depth} deep");
            }
        }
    }

    // L9-F13 (sibling): entry 1,025 was read as whatever came next.
    #[test]
    fn a_cbor_array_or_map_too_long_is_refused_not_cut_short() {
        // The low bits, 25, say that a two-byte count follows.
        for (first, items) in [(0x99u8, 1), (0xb9, 2)] {
            for (count, reads) in [(1024u16, true), (1025, false)] {
                let mut bytes = vec![first];
                bytes.extend_from_slice(&count.to_be_bytes());
                bytes.resize(3 + usize::from(count) * items, 0);
                let used = cbor::read(&bytes).map(|(_, used)| used);
                assert_eq!(used, reads.then_some(bytes.len()), "{first:#x} {count}");
            }
        }
    }
}
