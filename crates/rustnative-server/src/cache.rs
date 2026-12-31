//! Response caching with tag-based invalidation (incremental
//! regeneration): a public `GET` route declared `cached` keeps its
//! rendered response until it expires or a tag it carries is invalidated
//! — `cache.invalidate("notes")` when notes change regenerates every page
//! that shows them on its next request. An answer that was being made when
//! its tag was invalidated goes to whoever asked and is not stored: it may
//! show what was there before. The cache's state is queryable
//! (`ServerApp::cache_inspection`, behind a policy).
//!
//! Only public routes are cached, and a cached response never carries a
//! cookie: what is stored is the handler's output, before the pipeline
//! adds anything specific to one visitor. A response that says it must not
//! be shared (`Cache-Control: no-store` or `private`) is never stored —
//! which is every rendered page, because a page carries its request's
//! content-security-policy nonce and request-forgery token. A page's
//! shareable part is cached through its prerendered shell instead
//! (`Strategy::PartiallyPrerendered`).
//!
//! The key is the path and query and the request headers a response may
//! vary by — the languages and the formats the client accepts — so one
//! visitor's language is never served to another. The cache holds at most
//! [`ResponseCache::DEFAULT_CAPACITY`] entries; past that the entry nearest
//! its expiry is dropped first.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::response::Response;

#[derive(Clone)]
struct Entry {
    response: Response,
    tags: Vec<&'static str>,
    expires: Instant,
    hits: u64,
}

/// The cache; cloning shares it.
#[derive(Clone)]
pub struct ResponseCache {
    state: Arc<Mutex<State>>,
    capacity: usize,
}

/// What a cache holds, and what is being made for it.
#[derive(Default)]
struct State {
    entries: HashMap<String, Entry>,
    /// The answers being made: their tags, and whether one was invalidated
    /// since. As many as requests run.
    making: HashMap<u64, (&'static [&'static str], bool)>,
    next: u64,
}

/// A place for one answer, taken before it is made ([`ResponseCache::fill`]).
pub(crate) struct Fill {
    cache: ResponseCache,
    id: u64,
    key: String,
    tags: &'static [&'static str],
    ttl: Duration,
}

impl Drop for Fill {
    fn drop(&mut self) {
        self.cache.lock().making.remove(&self.id);
    }
}

impl Default for ResponseCache {
    fn default() -> Self {
        Self { state: Arc::default(), capacity: Self::DEFAULT_CAPACITY }
    }
}

impl Fill {
    /// Stores the answer, unless it must not be shared or one of its tags
    /// was invalidated while it was made.
    pub(crate) fn put(self, response: &Response) {
        self.put_at(response, Instant::now());
    }

    fn put_at(mut self, response: &Response, now: Instant) {
        if !response.status().is_success()
            || response.headers().contains_key(http::header::SET_COOKIE)
            || !shareable(response)
            // It is sent as the error it is, whatever status the handler set.
            || response.extensions().get::<crate::ServerError>().is_some()
        {
            return;
        }
        let entry = Entry {
            response: response.clone(),
            tags: self.tags.to_vec(),
            expires: now + self.ttl,
            hits: 0,
        };
        let key = std::mem::take(&mut self.key);
        let mut state = self.cache.lock();
        if state.making.get(&self.id).is_none_or(|(_, stale)| *stale) {
            return;
        }
        let entries = &mut state.entries;
        if entries.len() >= self.cache.capacity && !entries.contains_key(&key) {
            entries.retain(|_, entry| entry.expires > now);
            if entries.len() >= self.cache.capacity {
                let soonest = entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.expires)
                    .map(|(key, _)| key.clone());
                if let Some(soonest) = soonest {
                    entries.remove(&soonest);
                }
            }
        }
        entries.insert(key, entry);
    }
}

/// The cache key for a request: its path and query and the headers a
/// response may vary by (see the module documentation).
#[must_use]
pub(crate) fn key(path: &str, query: &str, headers: &http::HeaderMap) -> String {
    let header = |name: http::header::HeaderName| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    format!(
        "{path}?{query}\u{0}{}\u{0}{}",
        header(http::header::ACCEPT_LANGUAGE),
        header(http::header::ACCEPT)
    )
}

/// One cached response, as inspection lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CachedEntry {
    /// The request path and query.
    pub key: String,
    /// The varying request headers' values it was stored for: the accepted
    /// languages and formats (empty where the request had none).
    pub vary: Vec<String>,
    /// Its tags.
    pub tags: Vec<String>,
    /// Seconds until it expires.
    pub expires_in: u64,
    /// How often it was served from the cache.
    pub hits: u64,
}

impl ResponseCache {
    /// How many responses a cache holds unless told otherwise.
    pub const DEFAULT_CAPACITY: usize = 1024;

    /// An empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty cache holding at most `capacity` responses.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self { state: Arc::default(), capacity: capacity.max(1) }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A fresh cached response for `key`.
    pub(crate) fn get(&self, key: &str) -> Option<Response> {
        let entries = &mut self.lock().entries;
        let entry = entries.get_mut(key)?;
        if entry.expires <= Instant::now() {
            entries.remove(key);
            return None;
        }
        entry.hits += 1;
        Some(entry.response.clone())
    }

    /// Announces that the answer for `key` is about to be made. Call this
    /// before anything it shows is read.
    pub(crate) fn fill(&self, key: String, tags: &'static [&'static str], ttl: Duration) -> Fill {
        let mut state = self.lock();
        let id = state.next;
        state.next += 1;
        state.making.insert(id, (tags, false));
        Fill { cache: self.clone(), id, key, tags, ttl }
    }

    /// How many responses are cached.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    /// Whether nothing is cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Drops every response carrying `tag`; returns how many. One that is
    /// being made now is not stored either.
    pub fn invalidate(&self, tag: &str) -> usize {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let State { entries, making, .. } = &mut *state;
        for (tags, stale) in making.values_mut() {
            *stale |= tags.contains(&tag);
        }
        let before = entries.len();
        entries.retain(|_, entry| !entry.tags.contains(&tag));
        before - entries.len()
    }

    /// What is cached.
    #[must_use]
    pub fn entries(&self) -> Vec<CachedEntry> {
        let now = Instant::now();
        let mut listed: Vec<CachedEntry> = self
            .lock()
            .entries
            .iter()
            .map(|(key, entry)| CachedEntry {
                key: key.split('\u{0}').next().unwrap_or_default().to_owned(),
                vary: key.split('\u{0}').skip(1).map(str::to_owned).collect(),
                tags: entry.tags.iter().map(|tag| (*tag).to_owned()).collect(),
                expires_in: entry.expires.saturating_duration_since(now).as_secs(),
                hits: entry.hits,
            })
            .collect();
        listed.sort_by(|a, b| a.key.cmp(&b.key));
        listed
    }
}

/// Whether `response` may be served to someone other than the request it
/// answered: not `no-store`, not `private`.
fn shareable(response: &Response) -> bool {
    !response.headers().get_all(http::header::CACHE_CONTROL).iter().any(forbids)
}

/// Whether a header with this value lets no shared cache keep the answer.
pub(crate) fn forbids(value: &http::HeaderValue) -> bool {
    value.to_str().is_ok_and(|value| {
        value
            .split(',')
            .map(|part| part.trim().to_ascii_lowercase())
            .any(|directive| directive == "no-store" || directive == "private")
    })
}

/// The headers in `headers` that say who may keep the answer, and how long.
/// Caches in front of a server put those of their own above `Cache-Control`.
pub(crate) fn who_keeps(headers: &http::HeaderMap) -> Vec<http::HeaderName> {
    let says = |name: &&http::HeaderName| {
        matches!(
            name.as_str(),
            "cache-control"
                | "expires"
                | "surrogate-control"
                | "cdn-cache-control"
                | "edge-control"
                | "x-accel-expires"
        ) || name.as_str().ends_with("-cdn-cache-control")
    };
    headers.keys().filter(says).cloned().collect()
}

/// Takes from `headers`, which are an error's, each that would have a cache
/// give it to others, and returns their names. One that forbids that stays. Where
/// one was taken and no `Cache-Control` is left, it is `no-store`: with nothing
/// said a cache may keep a `404` for as long as it thinks right.
pub(crate) fn share_with_nobody(headers: &mut http::HeaderMap) -> Vec<http::HeaderName> {
    let mut shares = who_keeps(headers);
    shares.retain(|name| !headers.get_all(name).iter().any(forbids));
    for name in &shares {
        headers.remove(name);
    }
    if !shares.is_empty() {
        let nobody = http::HeaderValue::from_static("no-store");
        headers.entry(http::header::CACHE_CONTROL).or_insert(nobody);
    }
    shares
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(cache_control: Option<&'static str>) -> Response {
        let mut response = http::Response::new(bytes::Bytes::from_static(b"body"));
        if let Some(value) = cache_control {
            response
                .headers_mut()
                .insert(http::header::CACHE_CONTROL, http::HeaderValue::from_static(value));
        }
        response
    }

    #[test]
    fn a_response_that_must_not_be_shared_is_not_stored() {
        let cache = ResponseCache::new();
        for (key, control) in
            [("page", "no-store"), ("mine", "max-age=0, private"), ("public", "public, max-age=60")]
        {
            cache.fill(key.into(), &[], Duration::from_secs(60)).put(&response(Some(control)));
        }
        assert_eq!(cache.len(), 1);
        assert!(cache.get("public").is_some());
        assert!(!cache.is_empty());
    }

    #[test]
    fn the_key_varies_by_language_and_format() {
        let mut english = http::HeaderMap::new();
        english.insert(http::header::ACCEPT_LANGUAGE, http::HeaderValue::from_static("en"));
        let mut german = http::HeaderMap::new();
        german.insert(http::header::ACCEPT_LANGUAGE, http::HeaderValue::from_static("de"));
        assert_ne!(key("/notes", "", &english), key("/notes", "", &german));
        assert_eq!(key("/notes", "", &english), key("/notes", "", &english.clone()));
    }

    #[test]
    fn the_cache_is_bounded() {
        let cache = ResponseCache::with_capacity(3);
        for index in 0..10_u64 {
            cache
                .fill(index.to_string(), &[], Duration::from_secs(60 + index))
                .put(&response(None));
        }
        assert_eq!(cache.len(), 3);
        assert!(cache.get("9").is_some(), "the newest stays");
        assert!(cache.get("0").is_none(), "the one nearest expiry went first");
        // An answer made anew takes its own place, not another's.
        cache.fill("9".into(), &[], Duration::from_secs(60)).put(&response(None));
        assert_eq!(cache.len(), 3);
    }

    #[test]
    fn a_full_cache_drops_all_that_expired_before_anything_fresh() {
        let cache = ResponseCache::with_capacity(3);
        let now = Instant::now();
        let put = |key: &str, seconds, at| {
            cache.fill(key.into(), &[], Duration::from_secs(seconds)).put_at(&response(None), at);
        };
        put("one", 60, now);
        put("two", 60, now);
        put("fresh", 3600, now);
        // At that very moment `get` gives neither of the two out any more.
        put("new", 3600, now + Duration::from_secs(60));
        let mut kept: Vec<_> = cache.entries().into_iter().map(|entry| entry.key).collect();
        kept.sort();
        assert_eq!(kept, ["fresh", "new"]);
    }

    #[test]
    fn an_answer_with_a_cookie_or_an_error_is_not_stored() {
        let cache = ResponseCache::new();
        let mut with_cookie = response(None);
        with_cookie
            .headers_mut()
            .insert(http::header::SET_COOKIE, http::HeaderValue::from_static("sid=ada"));
        let mut failed = response(None);
        *failed.status_mut() = http::StatusCode::NOT_FOUND;
        // An error that a handler gave another status.
        let mut disguised = response(None);
        disguised.extensions_mut().insert(crate::ServerError::internal("down"));
        for answer in [with_cookie, failed, disguised] {
            cache.fill("page".into(), &[], Duration::from_secs(60)).put(&answer);
            assert!(cache.is_empty(), "{answer:?}");
        }
    }

    #[test]
    fn answers_made_at_once_are_told_apart_and_leave_nothing_behind() {
        let cache = ResponseCache::new();
        let notes = cache.fill("notes".into(), &["notes"], Duration::from_secs(60));
        let users = cache.fill("users".into(), &["users"], Duration::from_secs(60));
        let dropped = cache.fill("failed".into(), &["users"], Duration::from_secs(60));
        cache.invalidate("notes");
        drop(dropped);
        notes.put(&response(None));
        users.put(&response(None));
        let kept: Vec<_> = cache.entries().into_iter().map(|entry| entry.key).collect();
        assert_eq!(kept, ["users"], "the notes changed while their answer was made");
        // Each request adds one: what stays is never given back.
        assert!(cache.lock().making.is_empty());
        cache.fill("notes".into(), &["notes"], Duration::from_secs(60)).put(&response(None));
        assert_eq!(cache.invalidate("notes"), 1, "of two");
    }
}
