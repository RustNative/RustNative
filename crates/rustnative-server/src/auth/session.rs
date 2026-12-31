//! Sessions in an encrypted, authenticated cookie (AES-256-GCM): the
//! server keeps nothing, a client can neither read nor forge its session,
//! and the cookie is `Secure; HttpOnly; SameSite=Lax`.
//!
//! What a stateless cookie cannot do by itself is provided:
//!
//! - **Sign-out that holds.** A cookie cannot be called back, so the server
//!   remembers the sessions it ended ([`EndedSessions`]) until their last
//!   cookie has expired: one that comes back opens as no session, and an
//!   answer still on its way when the person signed out does not sign them
//!   in again (`L9-F5`). [`Sessions::new`] remembers them in this process.
//!   **That covers one instance, until it restarts.** Another instance, or
//!   this one after a restart, accepts a copy of an ended cookie until it
//!   expires (the lifetime given to [`Sessions::new`]). Where there are
//!   several instances, or a copied cookie must stay dead over a restart,
//!   give them one store with [`Sessions::with_ended`]: `DatabaseEnded`
//!   (feature `db`), or your own.
//! - **Key rotation.** [`Sessions::with_previous_keys`] accepts cookies
//!   sealed with older keys and reseals them with the current one on the
//!   next response, so a key can be replaced without signing everyone out.
//! - **Revocation.** Every session has an id and the time it was issued
//!   ([`Session::id`], [`Session::issued`]); [`Sessions::with_revocation`]
//!   asks the application, per request, whether a session is still valid —
//!   a deleted account, "sign out everywhere", a stolen device — against
//!   whatever it records, and a revoked cookie opens as no session.
//!
//! **A change of who is signed in is a new session.** [`Session::sign_in`],
//! [`Session::clear`], and any change of the [`PRINCIPAL_KEY`] value end the
//! session there was and start one with nothing in it but the new
//! principal: a cart, a "confirmed the password" mark, or a tenant of the
//! last person is not the next one's. Name what to keep with
//! [`Session::sign_in_keeping`]. The session a request came with is in
//! [`Session::ended`] once it has ended, for an application that keeps a
//! list of them.
//!
//! **What ends is decided once, when the request is answered**, by comparing
//! the session it came with to the one it leaves with, so the order of the
//! calls does not matter: another person, or none, ends every cookie of the
//! old session, whatever id it carries; a new id for the same person
//! ([`Session::renew`]) ends the old id.
//!
//! Migration, 2026-12: `sign_in`, `clear`, `renew`, and a change of the
//! principal kept the other values (`clear` aside) and forgot the old id;
//! they now drop the values and return the session that ended. Read
//! [`Session::id`] again after signing in: it is another session's.
//! A store of ended sessions that cannot be read ([`Sessions::with_ended`])
//! makes the request an error; it is not taken as nobody being signed in.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use http::{HeaderValue, StatusCode, header};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::PRINCIPAL_KEY;
use super::token::now;
use crate::config::Secret;
use crate::request::{FromRequest, RequestContext};
use crate::response::{Response, ServerError};
use crate::security::Cookie;

/// The session cookie's name. Under `rustnative dev` the browser has it as
/// `dev-session` (Safari keeps no `__Host-` cookie over `http://localhost`), and
/// [`RequestContext::cookie`] and [`Cookie`] take this name for it there too.
/// Only code that reads the `Cookie` or `Set-Cookie` header itself sees the
/// difference.
pub const COOKIE: &str = crate::security::SESSION_COOKIE;

#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
struct Data {
    values: BTreeMap<String, String>,
    expires: u64,
    /// The session's id: random, assigned when it is first sealed.
    #[serde(default)]
    id: String,
    /// When it was first sealed, seconds since the Unix epoch.
    #[serde(default)]
    issued: u64,
    /// The id it had when this person signed in (or it began): renewing
    /// changes the id and keeps this, so that signing out ends every cookie
    /// of the session, whatever id it carries. Empty in one sealed before
    /// 2026-12, whose id it then is.
    #[serde(default)]
    family: String,
    /// When its family began, seconds since the Unix epoch.
    #[serde(default)]
    started: u64,
}

impl Data {
    fn info(&self) -> SessionInfo {
        SessionInfo { id: self.id.clone(), issued: self.issued, values: self.values.clone() }
    }
}

/// A session holds what must not be logged (a pending sign-in's secrets),
/// so it prints its keys, not its values or its id.
impl std::fmt::Debug for Data {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Data")
            .field("keys", &self.values.keys())
            .field("expires", &self.expires)
            .finish_non_exhaustive()
    }
}

/// What a request did to its session.
#[derive(Debug, Clone, Default)]
struct State {
    /// The session the request came with, as it was then.
    opened: Option<Data>,
    data: Data,
    /// A value changed: it is sealed anew, and lasts from now.
    changed: bool,
    /// Only its key changed: it is sealed anew, and lasts no longer.
    reseal: bool,
}

impl State {
    /// Begins a session that holds `values` in place of the one there was.
    fn start_over(&mut self, values: BTreeMap<String, String>) {
        self.data = Data { values, ..Data::default() };
        self.changed = true;
    }

    /// The session the request came with, if another took its place: one that
    /// is renewed keeps its family.
    fn replaced(&self) -> Option<&Data> {
        self.opened.as_ref().filter(|opened| self.data.family != opened.family)
    }

    /// The session the request came with, if it has ended, and the name its
    /// end is recorded under: its family's when another session took its
    /// place, its id's when it only has a new one.
    fn ended(&self) -> Option<(&Data, String)> {
        let opened = self.opened.as_ref()?;
        if self.replaced().is_some() {
            Some((opened, format!("family:{}", opened.family)))
        } else if self.data.id != opened.id {
            Some((opened, format!("id:{}", opened.id)))
        } else {
            None
        }
    }

    fn ended_info(&self) -> Option<SessionInfo> {
        self.ended().map(|(opened, _)| opened.info())
    }
}

/// The request's session; cloning shares it.
#[derive(Debug, Clone, Default)]
pub struct Session(Arc<Mutex<State>>);

impl Session {
    /// The session a cookie opened as, if it did.
    fn opened(opened: Option<(Data, bool)>) -> Self {
        let (opened, reseal) = opened.unzip();
        let state = State {
            data: opened.clone().unwrap_or_default(),
            opened,
            changed: false,
            reseal: reseal.unwrap_or_default(),
        };
        Self(Arc::new(Mutex::new(state)))
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session as it is now, sharing nothing with this one.
    pub(crate) fn detached(&self) -> Self {
        Self(Arc::new(Mutex::new(self.state().clone())))
    }

    /// A value, if set and of type `T`.
    #[must_use]
    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        serde_json::from_str(self.state().data.values.get(key)?).ok()
    }

    /// Sets a value; one that does not serialize leaves the key unset, not
    /// at its old value, and is logged. Setting [`PRINCIPAL_KEY`] to someone else signs
    /// that person in, as [`Self::sign_in`] does.
    pub fn set<T: Serialize>(&self, key: &str, value: &T) {
        self.change(key, written(key, value));
    }

    /// Removes a value. Removing [`PRINCIPAL_KEY`] signs out, as
    /// [`Self::clear`] does.
    pub fn remove(&self, key: &str) {
        self.change(key, None);
    }

    fn change(&self, key: &str, value: Option<String>) {
        let mut held = self.state();
        if key == PRINCIPAL_KEY && held.data.values.get(key) != value.as_ref() {
            held.start_over(value.map(|value| (key.to_owned(), value)).into_iter().collect());
            return;
        }
        match value {
            Some(value) => drop(held.data.values.insert(key.to_owned(), value)),
            None => drop(held.data.values.remove(key)),
        }
        held.changed = true;
    }

    /// Signs `principal` in: the one [`crate::auth::Authentication`] finds
    /// on the next request. This is a new session, holding nothing else
    /// (`L9-F5`). A principal that does not serialize signs no one in, and is
    /// logged. Returns [`Self::ended`].
    pub fn sign_in<P: Serialize>(&self, principal: &P) -> Option<SessionInfo> {
        self.sign_in_keeping(principal, &[])
    }

    /// [`Self::sign_in`], keeping the values under the keys `keep` (a
    /// visitor's cart). Keep nothing that says what the last person was
    /// allowed to do.
    pub fn sign_in_keeping<P: Serialize>(
        &self,
        principal: &P,
        keep: &[&str],
    ) -> Option<SessionInfo> {
        let mut state = self.state();
        let mut values = state.data.values.clone();
        values.retain(|key, _| key != PRINCIPAL_KEY && keep.contains(&key.as_str()));
        if let Some(principal) = written(PRINCIPAL_KEY, principal) {
            values.insert(PRINCIPAL_KEY.to_owned(), principal);
        }
        state.start_over(values);
        state.ended_info()
    }

    /// The session's id, once it has been issued (empty for a session this
    /// request started, by signing in too) — what a revocation record names.
    #[must_use]
    pub fn id(&self) -> String {
        self.state().data.id.clone()
    }

    /// When the session was issued, seconds since the Unix epoch (0 for a
    /// session this request started) — what "sign out everywhere before
    /// this time" compares against.
    #[must_use]
    pub fn issued(&self) -> u64 {
        self.state().data.issued
    }

    /// The session this request came with, as it was then, if the request
    /// has ended it by signing in or out or by [`Self::renew`]: what an
    /// application that lists a person's sessions takes off its list.
    #[must_use]
    pub fn ended(&self) -> Option<SessionInfo> {
        self.state().ended_info()
    }
}

/// `value` as a session holds it under `key`. One that does not serialize is
/// logged, without what it holds.
fn written<T: Serialize>(key: &str, value: &T) -> Option<String> {
    serde_json::to_string(value)
        .map_err(|error| {
            rustnative_core::log::error(&format!(
                "rustnative-server: the session value {key:?} cannot be written, so it is unset: {}",
                rustnative_core::log::json_error(&error)
            ));
        })
        .ok()
}

#[cfg(feature = "serve")]
impl Session {
    /// The family of the session, which stays when it is renewed; empty for one
    /// this request began.
    pub(crate) fn family(&self) -> String {
        self.state().data.family.clone()
    }

    /// The family of the session this request came with, if it has signed its
    /// person out and nobody else in.
    pub(crate) fn signed_out(&self) -> Option<String> {
        let state = self.state();
        let nobody = !state.data.values.contains_key(PRINCIPAL_KEY);
        state.replaced().filter(|_| nobody).map(|opened| opened.family.clone())
    }
}

#[expect(clippy::must_use_candidate, reason = "called to end a session; few need to know which")]
impl Session {
    /// Ends the session (signing out). Returns [`Self::ended`].
    pub fn clear(&self) -> Option<SessionInfo> {
        let mut state = self.state();
        state.start_over(BTreeMap::new());
        state.ended_info()
    }

    /// Issues a new id for the session, keeping its values, and ends the
    /// old id: after a change of what the person may do. Signing in and out
    /// already does. Returns [`Self::ended`].
    pub fn renew(&self) -> Option<SessionInfo> {
        let mut state = self.state();
        state.data.id.clear();
        state.data.issued = 0;
        state.changed = true;
        state.ended_info()
    }
}

/// Remembers which sessions have ended, until no cookie of theirs is left
/// (see the module documentation). Instances that share sessions must share
/// one.
#[async_trait::async_trait]
pub trait EndedSessions: Send + Sync {
    /// Remembers until `until` (seconds since the Unix epoch) that `key`
    /// has ended. The answer waits for it, and no other request does
    /// (migration, 2026-12: it was not async).
    ///
    /// # Errors
    ///
    /// It could not be recorded: the request that signed out answers this
    /// error, so no one is told they are signed out when they may not be.
    async fn end(&self, key: &str, until: u64) -> Result<(), ServerError>;

    /// Whether `key` has ended. Asked on the request's own thread, twice for
    /// each request with a session, since middleware is not async: answer from
    /// memory, or with one look by a key ([`DatabaseEnded`] reads a row by its
    /// primary key, and such a read waits for no writer).
    ///
    /// # Errors
    ///
    /// It could not be asked: the request that came with the session answers
    /// this error, on public routes too, and its cookie stays as it is.
    /// Nobody is told they are signed out because a store was down.
    fn has_ended(&self, key: &str) -> Result<bool, ServerError>;
}

/// The ended sessions of one process: what [`Sessions::new`] uses.
///
/// ponytail: one entry for each session ended within one lifetime (about
/// 100 bytes), swept as it doubles; a server that ends millions a day uses
/// `DatabaseEnded`.
#[derive(Debug, Default)]
pub struct MemoryEnded(Mutex<(HashMap<String, u64>, usize)>);

#[async_trait::async_trait]
impl EndedSessions for MemoryEnded {
    async fn end(&self, key: &str, until: u64) -> Result<(), ServerError> {
        self.end_at(key, until, now().unwrap_or_default());
        Ok(())
    }

    fn has_ended(&self, key: &str) -> Result<bool, ServerError> {
        Ok(self.0.lock().unwrap_or_else(PoisonError::into_inner).0.contains_key(key))
    }
}

impl MemoryEnded {
    fn end_at(&self, key: &str, until: u64, now: u64) {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (ended, sweep_at) = &mut *held;
        if ended.len() >= *sweep_at {
            ended.retain(|_, until| *until > now);
            *sweep_at = (ended.len() * 2).max(1024);
        }
        ended.insert(key.to_owned(), until);
    }
}

/// The ended sessions in a database (table `_ended_sessions`), so they stay
/// ended over a restart and for every process that opens the file.
#[cfg(feature = "db")]
#[derive(Debug, Clone)]
pub struct DatabaseEnded(crate::db::Db);

#[cfg(feature = "db")]
const ENDED: crate::db::OwnTables = crate::db::OwnTables {
    name: "ended-sessions",
    format: 1,
    create: "CREATE TABLE IF NOT EXISTS _ended_sessions (key TEXT PRIMARY KEY, until INTEGER NOT NULL) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS _ended_sessions_until ON _ended_sessions (until);",
    deleted: Some("a session that was ended before it expired is good again, for whoever kept its cookie"),
};

#[cfg(feature = "db")]
impl DatabaseEnded {
    /// Remembers them in `db`. Call it once, at the start: it waits for its
    /// turn to write on the calling thread.
    ///
    /// # Errors
    ///
    /// The table cannot be made, or is in another format.
    pub fn new(db: crate::db::Db) -> Result<Self, crate::db::DbError> {
        use crate::db::rusqlite::TransactionBehavior::Immediate;
        let mut connection = db.blocking_writer()?;
        let transaction = connection.transaction_with_behavior(Immediate)?;
        ENDED.open(&transaction)?;
        transaction.commit()?;
        drop(connection);
        Ok(Self(db))
    }
}

#[cfg(feature = "db")]
#[async_trait::async_trait]
impl EndedSessions for DatabaseEnded {
    async fn end(&self, key: &str, until: u64) -> Result<(), ServerError> {
        let key = key.to_owned();
        let until = i64::try_from(until).unwrap_or(i64::MAX);
        // Recorded also when the request that asked has ended.
        let scope = crate::RequestScope::default();
        let ended = self.0.transaction(&scope, move |transaction| {
            transaction.execute(
                "INSERT INTO _ended_sessions (key, until) VALUES (?1, ?2) \
                 ON CONFLICT (key) DO UPDATE SET until = max(until, excluded.until)",
                (key, until),
            )?;
            let now = i64::try_from(now().unwrap_or_default()).unwrap_or_default();
            transaction.execute("DELETE FROM _ended_sessions WHERE until <= ?1", [now])?;
            Ok(())
        });
        Ok(ended.await?)
    }

    fn has_ended(&self, key: &str) -> Result<bool, ServerError> {
        let connection = self.0.get()?;
        let found = connection
            .prepare("SELECT 1 FROM _ended_sessions WHERE key = ?1")
            .and_then(|mut statement| statement.exists([key]))
            .map_err(crate::db::DbError::from)?;
        Ok(found)
    }
}

/// What a revocation check is told about a session.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionInfo {
    /// Its id.
    pub id: String,
    /// When it was issued, seconds since the Unix epoch.
    pub issued: u64,
    /// Its values, as JSON text by key — for a check keyed by user.
    pub values: BTreeMap<String, String>,
}

/// Prints the values' keys only, and no id: see [`Session`].
impl std::fmt::Debug for SessionInfo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SessionInfo")
            .field("issued", &self.issued)
            .field("keys", &self.values.keys())
            .finish_non_exhaustive()
    }
}

/// Whether a session has been revoked: asked for each request that comes with
/// one, and for each answer that changes one.
///
/// An error when that could not be found out, as when a database is down.
/// Nobody is let in and nobody signed out by it: the request is answered
/// `503`, whatever status the error has, its session and its cookie stay as
/// they are, and the reason is logged. It is asked on the request's own task
/// and is not async: answer from memory, or give what waits for a database a
/// time limit of its own.
///
/// Judge by the session's id, by when it was issued, by who is signed in, or
/// by what the server itself keeps. The other values are kept in the cookie
/// alone, and the browser may send an older one. To end a session from a
/// handler, call [`Session::clear`].
pub type Revocation = Arc<dyn Fn(&SessionInfo) -> Result<bool, ServerError> + Send + Sync>;

impl FromRequest for Session {
    fn from_request(request: &RequestContext) -> Result<Self, ServerError> {
        request
            .value::<Self>()
            .cloned()
            .ok_or_else(|| ServerError::internal("sessions are not set up"))
    }
}

/// Seals bytes with AES-256-GCM under a 32-byte key (a random nonce per
/// seal; URL-safe base64 out) and opens them again: what the session
/// cookie is, for anything else the server hands a client to give back
/// unchanged (a live session's state snapshot). `purpose` is bound into
/// each seal, so a value sealed for one use never opens as another's, even
/// under the same key.
#[derive(Clone)]
pub struct Sealer {
    cipher: Arc<Aes256Gcm>,
    previous: Arc<Vec<Aes256Gcm>>,
}

impl Sealer {
    /// Seals with `key`.
    #[must_use]
    pub fn new(key: &Secret<[u8; 32]>) -> Self {
        Self {
            cipher: Arc::new(Aes256Gcm::new(key.expose().into())),
            previous: Arc::new(Vec::new()),
        }
    }

    /// Also opens values sealed with `keys`, the keys this one replaced.
    #[must_use]
    pub fn with_previous_keys(mut self, keys: &[Secret<[u8; 32]>]) -> Self {
        self.previous =
            Arc::new(keys.iter().map(|key| Aes256Gcm::new(key.expose().into())).collect());
        self
    }

    /// `plain`, sealed for `purpose`; `None` only if the operating system
    /// has no random nonce to give.
    #[must_use]
    pub fn seal(&self, purpose: &[u8], plain: &[u8]) -> Option<String> {
        let mut nonce = [0u8; 12];
        getrandom::getrandom(&mut nonce).ok()?;
        let mut sealed = nonce.to_vec();
        let payload = Payload { msg: plain, aad: purpose };
        sealed.extend(self.cipher.encrypt(&Nonce::from(nonce), payload).ok()?);
        Some(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sealed))
    }

    /// What `sealed` holds, and whether a previous key sealed it (so it
    /// should be resealed); `None` for anything forged, tampered, or sealed
    /// for another purpose.
    #[must_use]
    pub fn open(&self, purpose: &[u8], sealed: &str) -> Option<(Vec<u8>, bool)> {
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(sealed).ok()?;
        let (nonce, ciphertext) = bytes.split_first_chunk::<12>()?;
        let nonce = Nonce::from(*nonce);
        let payload = || Payload { msg: ciphertext, aad: purpose };
        match self.cipher.decrypt(&nonce, payload()) {
            Ok(plain) => Some((plain, false)),
            Err(_) => Some((
                self.previous.iter().find_map(|cipher| cipher.decrypt(&nonce, payload()).ok())?,
                true,
            )),
        }
    }
}

/// The session middleware, keyed by a 32-byte secret.
#[derive(Clone)]
pub struct Sessions {
    sealer: Sealer,
    /// The key deferred-write owners are digested under (`crate::deferred`).
    owner_key: Secret<[u8; 32]>,
    lifetime: Duration,
    /// The longest a session lasts, however often it changes.
    longest: Option<Duration>,
    revoked: Option<Revocation>,
    ended: Arc<dyn EndedSessions>,
}

/// The most a browser keeps of a cookie, its name and value together (RFC
/// 6265bis §5.6); it ignores a larger one and keeps the one it had.
const COOKIE_LIMIT: usize = 4096;

/// The session cookie's seal purpose: empty, as cookies were sealed before
/// purposes existed.
const COOKIE_PURPOSE: &[u8] = b"";

impl Sessions {
    /// Sessions encrypted with `key`, lasting `lifetime` from their last
    /// change (with no other end: see [`Self::with_longest`]).
    #[must_use]
    pub fn new(key: &Secret<[u8; 32]>, lifetime: Duration) -> Self {
        Self {
            sealer: Sealer::new(key),
            owner_key: crate::deferred::derive_key(key),
            lifetime,
            longest: None,
            revoked: None,
            ended: Arc::new(MemoryEnded::default()),
        }
    }

    /// Also accepts cookies sealed with `keys` — the keys this one
    /// replaced — resealing them with the current key on their next
    /// response. Drop an old key once every session it sealed has expired.
    #[must_use]
    pub fn with_previous_keys(mut self, keys: &[Secret<[u8; 32]>]) -> Self {
        self.sealer = self.sealer.with_previous_keys(keys);
        self
    }

    /// Asks `revoked` whether each session opened is revoked; a revoked one
    /// opens as no session at all.
    #[must_use]
    pub fn with_revocation(mut self, revoked: Revocation) -> Self {
        self.revoked = Some(revoked);
        self
    }

    /// Remembers ended sessions in `store` instead of this process: one
    /// every instance shares, when there are several.
    #[must_use]
    pub fn with_ended(mut self, store: Arc<dyn EndedSessions>) -> Self {
        self.ended = store;
        self
    }

    /// Ends each session `longest` after its person signed in, however
    /// often it changes; they sign in again.
    #[must_use]
    pub const fn with_longest(mut self, longest: Duration) -> Self {
        self.longest = Some(longest);
        self
    }

    /// Whether the session `data` is of was signed out or replaced since.
    fn has_ended(&self, data: &Data) -> Result<bool, ServerError> {
        for (kind, name) in [("id", &data.id), ("family", &data.family)] {
            if !name.is_empty() && self.ended.has_ended(&format!("{kind}:{name}"))? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// When a session whose family began at `started` ends at the latest.
    fn last(&self, started: u64) -> u64 {
        self.longest.map_or(u64::MAX, |longest| started.saturating_add(longest.as_secs()))
    }

    /// Decrypts a cookie value: the data, and whether it was sealed with a
    /// previous key (so it should be resealed). `None` for anything forged,
    /// tampered, expired, ended, or revoked; an error when it cannot be
    /// known whether it has ended or is revoked.
    fn open(&self, sealed: &str) -> Result<Option<(Data, bool)>, ServerError> {
        let Some((data, rotated)) = self.read(sealed) else { return Ok(None) };
        if self.has_ended(&data)? || self.is_revoked(&data)? {
            return Ok(None);
        }
        Ok(Some((data, rotated)))
    }

    /// Whether the application says that the session `data` is of is revoked.
    fn is_revoked(&self, data: &Data) -> Result<bool, ServerError> {
        let Some(revoked) = &self.revoked else { return Ok(false) };
        revoked(&data.info()).map_err(|error| {
            ServerError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("whether a session is revoked could not be found out: {error}"),
            )
        })
    }

    /// [`Self::open`], from the cookie alone.
    fn read(&self, sealed: &str) -> Option<(Data, bool)> {
        // A clock before 1970 opens nothing rather than everything
        // (`L9-F21`).
        self.read_at(sealed, now()?)
    }

    fn read_at(&self, sealed: &str, now: u64) -> Option<(Data, bool)> {
        let (plain, rotated) = self.sealer.open(COOKIE_PURPOSE, sealed)?;
        let mut data: Data = serde_json::from_slice(&plain).ok()?;
        if data.family.is_empty() {
            data.family.clone_from(&data.id);
            data.started = data.issued;
        }
        (data.expires.min(self.last(data.started)) > now).then_some((data, rotated))
    }

    /// Whether `sealed` opens as a session (the `session_cookie` fuzz
    /// target's way in).
    #[cfg(feature = "fuzzing")]
    pub(crate) fn opens(&self, sealed: &str) -> bool {
        self.open(sealed).is_ok_and(|opened| opened.is_some())
    }

    /// `plain` sealed as a session cookie is (the `session_cookie` fuzz
    /// target's way past the seal, whatever the cookie's purpose).
    #[cfg(feature = "fuzzing")]
    pub(crate) fn seal_bytes(&self, plain: &[u8]) -> Option<String> {
        self.sealer.seal(COOKIE_PURPOSE, plain)
    }

    /// `data` as it is to be sealed: named, and lasting from now if
    /// `changed`. `None` without a clock.
    fn stamped(&self, mut data: Data, changed: bool) -> Option<Data> {
        let now = now()?;
        if data.id.is_empty() {
            data.id = crate::security::random_token(16);
            data.issued = now;
        }
        if data.family.is_empty() {
            data.family.clone_from(&data.id);
            data.started = now;
        }
        if changed {
            data.expires = now.saturating_add(self.lifetime.as_secs());
        }
        data.expires = data.expires.min(self.last(data.started));
        Some(data)
    }

    /// The cookie for `data`; `None` without randomness, or when a browser
    /// would not keep it.
    fn seal(&self, data: &Data) -> Option<String> {
        let sealed = self.sealer.seal(COOKIE_PURPOSE, &serde_json::to_vec(data).ok()?)?;
        if COOKIE.len() + sealed.len() > COOKIE_LIMIT {
            rustnative_core::log::error(&format!(
                "rustnative-server: a session of {} bytes does not fit a cookie ({COOKIE_LIMIT}): it ends; keep an id in it, not the data",
                sealed.len()
            ));
            return None;
        }
        Some(sealed)
    }

    /// The cookie to send for `state`: `Ok(None)` for none.
    async fn answer(&self, state: State) -> Result<Option<Cookie>, ServerError> {
        if !state.changed && !state.reseal {
            return Ok(None);
        }
        // Ended since this request came, by another that signed out or in:
        // that one's answer decides what the browser holds. A session this
        // request itself began has no family yet.
        if self.has_ended(&state.data)? {
            return Ok(None);
        }
        let ended = state.ended().map(|(opened, name)| (opened.expires, name));
        let known = !state.data.id.is_empty();
        let next = if state.data.values.is_empty() {
            None
        } else {
            self.stamped(state.data, state.changed)
        };
        let revoked = next.as_ref().map_or(Ok(false), |data| self.is_revoked(data))?;
        // Last of what can fail: once the end is recorded, the browser must
        // get the cookie that takes the old one's place.
        if let Some((expires, name)) = ended {
            // Another answer may have sent a cookie of it that lasts from now.
            let latest = now().map_or(u64::MAX, |now| now.saturating_add(self.lifetime.as_secs()));
            self.ended.end(&name, latest.max(expires)).await?;
        }
        let removal = Ok(Cookie::removal(COOKIE).ok());
        let Some(data) = next else { return removal };
        if revoked {
            return if known { Ok(None) } else { removal };
        }
        // A session that cannot be sealed ends, rather than leave the
        // browser the one it had before the change.
        let Some(sealed) = self.seal(&data) else { return removal };
        let left = data.expires.saturating_sub(now().unwrap_or(data.expires));
        // Both are the framework's own name and a base64 seal, so a refusal
        // here is a bug, not input; it sends no cookie.
        Ok(Cookie::new(COOKIE, sealed).ok().map(|cookie| cookie.max_age(Duration::from_secs(left))))
    }

    /// The middleware pair: attach the session before the handler, and send
    /// it with the answer if it changed. A refused request sends it too, so
    /// a session that `before` middleware ended is gone from the browser
    /// after a `401`. What a handler did to it before it panicked or ran out
    /// of time is dropped, an ended session with it; what `before`
    /// middleware did is kept.
    ///
    /// When the store of ended sessions or the [`Revocation`] fails, the
    /// answer is that error and
    /// the browser keeps the cookie it has: the person is as signed in as
    /// they were, and can try again. That is every request that comes with a
    /// session, to a public page, to sign in or out: only visitors without
    /// one are answered until the store is back.
    #[must_use]
    pub fn middleware(self) -> (crate::app::Before, crate::app::After) {
        let reader = self.clone();
        let before = crate::app::asks_only(move |request: &mut RequestContext| {
            let opened = match request.cookie(COOKIE) {
                Some(sealed) => reader.open(sealed)?,
                None => None,
            };
            request.insert(Session::opened(opened));
            request.insert(crate::deferred::OwnerKey(reader.owner_key.clone()));
            Ok(())
        });
        let sessions = Arc::new(self);
        let after: crate::app::After =
            Arc::new(move |request: &RequestContext, response: &mut Response| {
                let Some(session) = request.value::<Session>() else { return };
                let (sessions, state) = (Arc::clone(&sessions), session.state().clone());
                crate::app::Later::on(response, async move {
                    let answer = sessions.answer(state).await;
                    move |response: &mut Response| {
                        let cookie = answer.unwrap_or_else(|error| {
                            *response = error.render(false);
                            None
                        });
                        if let Some(value) = cookie
                            .and_then(|cookie| HeaderValue::from_str(&cookie.to_string()).ok())
                        {
                            response.headers_mut().append(header::SET_COOKIE, value);
                        }
                    }
                });
            });
        (before, after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(values: &[(&str, &str)]) -> Session {
        let values = values.iter().map(|(key, value)| ((*key).to_owned(), format!("\"{value}\"")));
        let data = Data {
            values: values.collect(),
            expires: 0,
            id: "seen".into(),
            issued: 1,
            family: "first".into(),
            started: 1,
        };
        Session::opened(Some((data, false)))
    }

    /// What a handler does to its session, by name.
    type Change = (&'static str, fn(&Session));

    // L9-F5: the id a visitor had before signing in stayed the id of the
    // session that was signed in, unless each sign-in remembered `renew`;
    // then the old id was lost, and the last person's values stayed.
    #[test]
    fn a_change_of_who_is_signed_in_is_a_new_session() {
        let changes: [Change; 5] = [
            ("sign_in", |session| drop(session.sign_in(&"Ada"))),
            ("sign_in again", |session| drop(session.sign_in(&"Grace"))),
            ("set", |session| session.set(PRINCIPAL_KEY, &"Ada")),
            ("remove", |session| session.remove(PRINCIPAL_KEY)),
            ("clear", |session| drop(session.clear())),
        ];
        for (name, change) in changes {
            let session = seen(&[(PRINCIPAL_KEY, "Grace"), ("step_up", "yes")]);
            change(&session);
            assert_eq!((session.id().as_str(), session.issued()), ("", 0), "{name}");
            assert_eq!(session.get::<String>("step_up"), None, "{name}: another's value stayed");
            assert_eq!(session.ended().unwrap().id, "seen", "{name}: the old id is told");
        }
        let session = seen(&[("cart", "tea"), ("step_up", "yes")]);
        let ended = session.sign_in_keeping(&"Ada", &["cart"]).unwrap();
        assert_eq!(ended.id, "seen");
        assert_eq!(session.get::<String>("cart").as_deref(), Some("tea"), "kept by name");
        assert_eq!(session.get::<String>("step_up"), None, "not named, not kept");
        // Anything else keeps the session, and its revocation record.
        let session = seen(&[(PRINCIPAL_KEY, "Ada")]);
        session.set("theme", &"light");
        session.set(PRINCIPAL_KEY, &"Ada");
        assert_eq!(session.id(), "seen");
        assert_eq!(session.ended(), None);
        assert_eq!(session.issued(), 1);
        // A new id for the same person keeps the values and the family.
        assert_eq!(session.renew().unwrap().id, "seen");
        assert_eq!(session.get::<String>("theme").as_deref(), Some("light"));
        assert_eq!(session.state().data.family, "first");
    }

    fn sessions() -> Sessions {
        Sessions::new(&Secret::new([5; 32]), Duration::from_secs(3600))
    }

    fn answer(sessions: &Sessions, session: &Session) -> Result<Option<Cookie>, ServerError> {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(sessions.answer(session.state().clone()))
    }

    /// The cookie's value `sessions` answers with for `session`.
    fn answered(sessions: &Sessions, session: &Session) -> Option<String> {
        let cookie = answer(sessions, session).unwrap()?.to_string();
        let value = cookie.split(';').next()?.strip_prefix(COOKIE)?.strip_prefix('=')?;
        Some(value.to_owned())
    }

    fn opened(sessions: &Sessions, sealed: &str) -> Option<Session> {
        let opened = sessions.open(sealed).unwrap()?;
        Some(Session::opened(Some(opened)))
    }

    fn signed_in(sessions: &Sessions) -> String {
        let session = Session::default();
        session.sign_in(&"Ada");
        answered(sessions, &session).unwrap()
    }

    // L9-F5: whichever of two requests of one session answers last, a
    // signed-out one stays signed out.
    #[test]
    fn no_other_answer_brings_back_a_session_that_was_signed_out() {
        let others: [Change; 3] = [
            ("sets a value", |session| session.set("theme", &"dark")),
            ("empties it", |session| session.remove("theme")),
            ("renews it", |session| drop(session.renew())),
        ];
        for (name, other) in others {
            let sessions = sessions();
            let cookie = signed_in(&sessions);
            let [out, late, early] = [(); 3].map(|()| opened(&sessions, &cookie).unwrap());
            other(&early);
            let before = answered(&sessions, &early).unwrap();
            assert!(opened(&sessions, &before).is_some(), "{name}");
            out.clear();
            assert_eq!(answered(&sessions, &out).as_deref(), Some(""), "{name}: removed");
            other(&late);
            assert_eq!(answered(&sessions, &late), None, "{name}: the late one says nothing");
            for sealed in [&cookie, &before] {
                assert!(opened(&sessions, sealed).is_none(), "{name}: a cookie of it still opens");
            }
        }
    }

    // Re-review R3: `renew` before `clear` or `sign_in` ended the old id
    // only, so the cookie another tab had renewed to stayed signed in.
    #[test]
    fn signing_out_ends_every_cookie_of_the_session_whatever_was_called_before() {
        let orders: [Change; 4] = [
            ("renew, clear", |session| {
                session.renew();
                assert_eq!(session.clear().unwrap().issued, session.ended().unwrap().issued);
            }),
            ("clear, renew", |session| {
                session.clear();
                session.renew();
            }),
            ("renew, sign_in", |session| {
                session.renew();
                assert!(session.sign_in(&"Grace").is_some(), "the ended session is told");
            }),
            ("sign_in, renew", |session| {
                session.sign_in(&"Grace");
                session.renew();
            }),
        ];
        for (name, calls) in orders {
            let sessions = sessions();
            let cookie = signed_in(&sessions);
            let [one, other] = [(); 2].map(|()| opened(&sessions, &cookie).unwrap());
            one.renew();
            let renewed = answered(&sessions, &one).unwrap();
            calls(&other);
            answered(&sessions, &other);
            for sealed in [&cookie, &renewed] {
                assert!(opened(&sessions, sealed).is_none(), "{name}: the old session still opens");
            }
        }
    }

    // L9-F5: a store that cannot record the sign-out is an error, not a
    // sign-out that may not hold.
    #[test]
    fn a_sign_out_that_cannot_be_recorded_is_an_error() {
        struct Down;
        #[async_trait::async_trait]
        impl EndedSessions for Down {
            async fn end(&self, _: &str, _: u64) -> Result<(), ServerError> {
                Err(ServerError::internal("down"))
            }
            fn has_ended(&self, _: &str) -> Result<bool, ServerError> {
                Err(ServerError::internal("down"))
            }
        }
        let cookie = signed_in(&sessions());
        let session = opened(&sessions(), &cookie).unwrap();
        session.clear();
        let down = sessions().with_ended(Arc::new(Down));
        assert!(answer(&down, &session).is_err());
        // Re-review R9: it opened as no session, and so as signed out.
        assert!(down.open(&cookie).is_err(), "one that cannot be asked about is an error");
    }

    // Re-review 2, S2: the old id was ended before the store was asked about
    // the family, so an error between the two signed the person out.
    #[test]
    fn a_renewal_the_store_fails_half_way_leaves_the_session_as_it_was() {
        #[derive(Default)]
        struct Half(MemoryEnded, std::sync::atomic::AtomicBool);
        #[async_trait::async_trait]
        impl EndedSessions for Half {
            async fn end(&self, key: &str, until: u64) -> Result<(), ServerError> {
                self.0.end(key, until).await
            }
            fn has_ended(&self, key: &str) -> Result<bool, ServerError> {
                if self.1.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(ServerError::internal("down"));
                }
                self.0.has_ended(key)
            }
        }
        let store = Arc::new(Half::default());
        let sessions = sessions().with_ended(Arc::clone(&store) as _);
        let cookie = signed_in(&sessions);
        let session = opened(&sessions, &cookie).unwrap();
        session.renew();
        store.1.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(answer(&sessions, &session).is_err());
        store.1.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(opened(&sessions, &cookie).is_some(), "signed out by a renewal that failed");
    }

    // Revoked by the application while a request of the session ran.
    #[test]
    fn a_session_revoked_before_its_answer_gets_no_new_cookie() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let revoked = Arc::new(AtomicBool::new(false));
        let asked = Arc::clone(&revoked);
        let sessions =
            sessions().with_revocation(Arc::new(move |_| Ok(asked.load(Ordering::SeqCst))));
        let known = opened(&sessions, &signed_in(&sessions)).unwrap();
        known.set("theme", &"dark");
        let new = Session::default();
        new.sign_in(&"Ada");
        revoked.store(true, Ordering::SeqCst);
        assert_eq!(answered(&sessions, &known), None, "what the browser has opens nothing now");
        assert_eq!(answered(&sessions, &new).as_deref(), Some(""), "not signed in: removed");
    }

    #[cfg(feature = "db")]
    #[test]
    fn a_session_ended_in_the_database_stays_ended_for_another_instance() {
        let db = crate::db::Db::memory("ended-sessions", 1).unwrap();
        let instance = || sessions().with_ended(Arc::new(DatabaseEnded::new(db.clone()).unwrap()));
        let (one, other) = (instance(), instance());
        let cookie = signed_in(&one);
        let session = opened(&other, &cookie).unwrap();
        session.clear();
        answered(&one, &session);
        assert!(opened(&other, &cookie).is_none());
    }

    // What a live session goes by: whose page it is, and who has left it.
    #[cfg(feature = "serve")]
    #[test]
    fn a_session_tells_its_family_and_who_was_signed_out_of_it() {
        let changes: [(Change, &str, Option<&str>); 5] = [
            (("nothing", |_| ()), "first", None),
            (("renew", |session| drop(session.renew())), "first", None),
            (("clear", |session| drop(session.clear())), "", Some("first")),
            (("remove", |session| session.remove(PRINCIPAL_KEY)), "", Some("first")),
            (("sign_in", |session| drop(session.sign_in(&"Ada"))), "", None),
        ];
        for ((name, change), family, signed_out) in changes {
            let session = seen(&[(PRINCIPAL_KEY, "Grace")]);
            change(&session);
            assert_eq!(session.family(), family, "{name}");
            assert_eq!(session.signed_out().as_deref(), signed_out, "{name}");
        }
        assert_eq!(Session::default().signed_out(), None, "nobody came");
    }

    #[test]
    fn a_session_opens_until_the_second_it_ends() {
        let data = |expires, started| Data {
            values: BTreeMap::from([(PRINCIPAL_KEY.to_owned(), "\"Ada\"".to_owned())]),
            expires,
            id: "it".into(),
            issued: started,
            family: "it".into(),
            started,
        };
        let opens = |sessions: &Sessions, data: &Data, now| {
            sessions.read_at(&sessions.seal(data).unwrap(), now).is_some()
        };
        let (plain, longest) = (sessions(), sessions().with_longest(Duration::from_secs(60)));
        for (sessions, data) in [(&plain, data(160, 0)), (&longest, data(9000, 100))] {
            assert!(opens(sessions, &data, 159));
            assert!(!opens(sessions, &data, 160));
        }
    }

    // One forgotten too early is signed in again; one kept for good is memory
    // that anybody can fill.
    #[test]
    fn ended_sessions_are_remembered_until_no_cookie_of_theirs_opens() {
        let store = MemoryEnded::default();
        let held = || {
            let held = store.0.lock().unwrap();
            (held.0.len(), held.1)
        };
        for index in 0..1024 {
            store.end_at(&index.to_string(), if index < 600 { 11 } else { 10 }, 9);
        }
        assert_eq!(held(), (1024, 1024));
        store.end_at("next", 11, 10);
        assert_eq!(held(), (601, 1200), "swept, and again once there are twice as many");
        assert!(store.has_ended("599").unwrap());
        assert!(!store.has_ended("600").unwrap(), "its cookies opened until 10");
    }

    // A browser keeps a cookie whose name and value have 4096 bytes together.
    #[test]
    fn a_session_is_sealed_up_to_the_largest_cookie_a_browser_keeps() {
        let sessions = sessions();
        let session = opened(&sessions, &signed_in(&sessions)).unwrap();
        let sizes = (2700..3100).filter_map(|length| {
            session.set("notes", &"x".repeat(length));
            Some(COOKIE.len() + sessions.seal(&session.state().data)?.len())
        });
        assert_eq!(sizes.max(), Some(4096));
    }

    #[test]
    fn a_session_too_large_for_a_cookie_ends() {
        let sessions = sessions();
        let session = opened(&sessions, &signed_in(&sessions)).unwrap();
        session.set("notes", &"x".repeat(4000));
        assert_eq!(answered(&sessions, &session).as_deref(), Some(""), "removed, not ignored");
    }

    #[test]
    fn a_session_lasts_no_longer_than_its_longest() {
        let sessions = sessions().with_longest(Duration::from_secs(60));
        let session = opened(&sessions, &signed_in(&sessions)).unwrap();
        let now = now().unwrap();
        session.state().data.started = now - 30;
        session.set("theme", &"dark");
        session.renew();
        let sealed = answered(&sessions, &session).unwrap();
        let (data, _) = sessions.open(&sealed).unwrap().unwrap();
        assert!(data.expires <= now + 31, "{}", data.expires - now);
        let old = opened(&sessions, &sealed).unwrap();
        old.state().data.started = now - 61;
        let sealed = sessions.seal(&old.state().data).unwrap();
        assert!(sessions.open(&sealed).unwrap().is_none());
    }

    // A replaced key resealed the session as if it had just been used.
    #[test]
    fn a_session_sealed_anew_for_its_key_lasts_no_longer() {
        let before = sessions();
        let session = opened(&before, &signed_in(&before)).unwrap();
        session.state().data.expires -= 1000;
        let sealed = before.seal(&session.state().data).unwrap();
        let after = Sessions::new(&Secret::new([6; 32]), Duration::from_secs(3600))
            .with_previous_keys(&[Secret::new([5; 32])]);
        let opened = opened(&after, &sealed).unwrap();
        let resealed = answered(&after, &opened).unwrap();
        let expires = session.state().data.expires;
        assert_eq!(after.open(&resealed).unwrap().unwrap().0.expires, expires);
    }

    struct Unwritable;

    impl Serialize for Unwritable {
        fn serialize<S: serde::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("no"))
        }
    }

    // L9-F5 (sibling): the previous person stayed signed in.
    #[test]
    fn a_principal_that_does_not_serialize_signs_no_one_in() {
        let session = seen(&[(PRINCIPAL_KEY, "Grace")]);
        session.sign_in(&Unwritable);
        assert_eq!(session.get::<String>(PRINCIPAL_KEY), None);
    }

    #[test]
    fn a_printed_session_shows_no_value_and_no_id() {
        let session = seen(&[("oauth", "the-verifier")]);
        let info = SessionInfo {
            id: "seen".into(),
            issued: 1,
            values: BTreeMap::from([("oauth".into(), "the-verifier".into())]),
        };
        for text in [format!("{session:?}"), format!("{info:?}")] {
            assert!(text.contains("oauth"), "{text}");
            assert!(!text.contains("the-verifier") && !text.contains("seen"), "{text}");
        }
    }
}
