//! Requests and typed extractors: a handler names what it needs in its
//! parameters (`Path<T>`, `Query<T>`, `Json<T>`, `Form<T>`, `State<T>`,
//! `Scope`, …) and receives it already parsed, or the request is refused
//! with a `400` before the handler runs.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use http::{HeaderMap, Method};
use rustnative_core::RouteParams;
use serde::de::DeserializeOwned;

use crate::response::{Json, ServerError};
use crate::scope::RequestScope;

/// Values of any type, one per type.
#[derive(Clone, Default)]
pub(crate) struct TypeMap(HashMap<TypeId, Arc<dyn Any + Send + Sync>>);

impl TypeMap {
    pub(crate) fn insert<T: Send + Sync + 'static>(&mut self, value: T) {
        self.0.insert(TypeId::of::<T>(), Arc::new(value));
    }

    pub(crate) fn get<T: 'static>(&self) -> Option<&T> {
        self.0.get(&TypeId::of::<T>()).and_then(|value| value.downcast_ref())
    }
}

/// Whether a handler read something that differs from one visitor to the
/// next and that the response cache's key does not hold — a cookie, the
/// session or another middleware value, the client's address, the body, a
/// header other than `Accept` and `Accept-Language`. A response built after such
/// a read is never shared (`L9-F9`, `L9-F38`): the request records it as
/// the handler reads, so no handler has to remember to say so.
#[derive(Clone, Default)]
pub(crate) struct Personal(Arc<std::sync::atomic::AtomicBool>);

impl Personal {
    fn note(&self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether anything personal was read.
    pub(crate) fn read(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Everything a handler can know about the request it is answering.
pub struct RequestContext {
    pub(crate) method: Method,
    pub(crate) path: String,
    pub(crate) route: Arc<str>,
    pub(crate) query: String,
    pub(crate) headers: HeaderMap,
    pub(crate) body: Bytes,
    pub(crate) params: RouteParams,
    pub(crate) param_order: Vec<String>,
    pub(crate) state: Arc<TypeMap>,
    pub(crate) values: TypeMap,
    pub(crate) scope: RequestScope,
    pub(crate) client: Option<SocketAddr>,
    pub(crate) address: Option<std::net::IpAddr>,
    pub(crate) personal: Personal,
    pub(crate) outcome: Option<crate::app::Outcome>,
}

impl RequestContext {
    /// The same request, for what runs beside or after its handler: the
    /// body stays with the handler, and what this copy reads is not what
    /// the handler read.
    pub(crate) fn copy(&self) -> Self {
        Self {
            method: self.method.clone(),
            path: self.path.clone(),
            route: Arc::clone(&self.route),
            query: self.query.clone(),
            headers: self.headers.clone(),
            body: Bytes::new(),
            params: self.params.clone(),
            param_order: self.param_order.clone(),
            state: Arc::clone(&self.state),
            values: self.values.clone(),
            scope: self.scope.clone(),
            client: self.client,
            address: self.address,
            personal: Personal::default(),
            outcome: self.outcome,
        }
    }

    /// How the request was answered: `Some` in after-middleware, `None`
    /// before.
    #[must_use]
    pub const fn outcome(&self) -> Option<crate::app::Outcome> {
        self.outcome
    }

    /// The method.
    #[must_use]
    pub fn method(&self) -> &Method {
        &self.method
    }

    /// The path, below any mount prefix.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The pattern of the route that answers (`/notes/:id`): what a log or a
    /// trace names the request by, since a path holds its parameters. Below
    /// any mount prefix, as [`Self::path`] is. Empty when no route answers (a
    /// `404`, a health page, an asset), which only after-middleware sees.
    #[must_use]
    pub fn route(&self) -> &str {
        &self.route
    }

    /// The headers. Reading them all makes the response personal (it is
    /// never cached).
    #[must_use]
    pub fn headers(&self) -> &HeaderMap {
        self.personal.note();
        &self.headers
    }

    /// The body. The response cache's key does not hold it, so reading it
    /// makes the response personal. What builds a handler's parameter from the
    /// body asks here (migration, 2026-12, `L9-F9`: a cached `GET` that read a
    /// body answered everyone with one caller's).
    #[must_use]
    pub fn body(&self) -> &Bytes {
        self.personal.note();
        &self.body
    }

    /// A header's value, if present and text. Any header but `Accept` and
    /// `Accept-Language` (which the response cache keys by) makes the
    /// response personal.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        if !name.eq_ignore_ascii_case("accept") && !name.eq_ignore_ascii_case("accept-language") {
            self.personal.note();
        }
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    /// A cookie's value; reading it makes the response personal.
    #[must_use]
    pub fn cookie(&self, name: &str) -> Option<&str> {
        self.personal.note();
        self.cookie_unnoted(name)
    }

    /// A cookie's value, for the pipeline's own use before the handler.
    pub(crate) fn cookie_unnoted(&self, name: &str) -> Option<&str> {
        cookie_in(&self.headers, name)
    }

    /// A value a middleware attached to this request (the session, the
    /// principal, …); reading one makes the response personal.
    #[must_use]
    pub fn value<T: 'static>(&self) -> Option<&T> {
        self.personal.note();
        self.values.get()
    }

    /// Attaches a value for the handler and later middleware.
    pub fn insert<T: Send + Sync + 'static>(&mut self, value: T) {
        self.values.insert(value);
    }

    /// The application state of type `T`.
    #[must_use]
    pub fn state<T: 'static>(&self) -> Option<&T> {
        self.state.get()
    }

    /// The request's task scope.
    #[must_use]
    pub const fn scope(&self) -> &RequestScope {
        &self.scope
    }

    /// The peer's address — the client, or the proxy in front of it — when
    /// the host reported one. Reading it makes the response personal
    /// (migration, 2026-11: no longer `const`).
    #[must_use]
    pub fn client(&self) -> Option<SocketAddr> {
        self.personal.note();
        self.client
    }

    /// The client's address as [`crate::Security::client_address`] decides
    /// it: the peer, or the nearest untrusted address a trusted proxy
    /// forwarded. What the rate limit is keyed by. Reading it makes the
    /// response personal (migration, 2026-11: no longer `const`).
    #[must_use]
    pub fn client_address(&self) -> Option<std::net::IpAddr> {
        self.personal.note();
        self.address
    }

    /// Whether the client prefers JSON to HTML.
    #[must_use]
    pub fn wants_json(&self) -> bool {
        self.header("accept").is_some_and(|accept| {
            accept.contains("application/json") && !accept.contains("text/html")
        })
    }
}

/// The path the application is mounted at ([`crate::ServerApp::prefix`]),
/// without a trailing slash: what a link to one of its own pages begins
/// with. The same for every visitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountPrefix(pub String);

impl FromRequest for MountPrefix {
    fn from_request(request: &RequestContext) -> Result<Self, ServerError> {
        Ok(request.values.get::<Self>().cloned().unwrap_or_else(|| Self(String::new())))
    }
}

/// Something a handler parameter can be built from.
pub trait FromRequest: Sized {
    /// Builds it, or refuses the request.
    ///
    /// # Errors
    ///
    /// The response the request gets instead (usually `400`).
    fn from_request(request: &RequestContext) -> Result<Self, ServerError>;
}

/// The route's parameters, parsed: a single value, a tuple in pattern
/// order, or a struct by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path<T>(pub T);

impl<T: DeserializeOwned> FromRequest for Path<T> {
    fn from_request(request: &RequestContext) -> Result<Self, ServerError> {
        // In the order the pattern names them, so a tuple reads left to right.
        let values: Vec<(&str, &str)> = request
            .param_order
            .iter()
            .filter_map(|name| Some((name.as_str(), request.params.get(name)?)))
            .collect();
        let as_map = || {
            serde_json::Value::Object(
                values.iter().map(|(key, value)| ((*key).to_owned(), scalar(value))).collect(),
            )
        };
        let text = |value: &&str| serde_json::Value::String((*value).to_owned());
        // Numbers read as numbers first; a type that wants text gets text.
        let attempts = [
            values.first().map(|(_, value)| scalar(value)),
            values.first().map(|(_, value)| text(value)),
            Some(serde_json::Value::Array(values.iter().map(|(_, value)| scalar(value)).collect())),
            Some(serde_json::Value::Array(values.iter().map(|(_, value)| text(value)).collect())),
            Some(as_map()),
            Some(serde_json::Value::Object(
                values.iter().map(|(key, value)| ((*key).to_owned(), text(value))).collect(),
            )),
        ];
        attempts
            .into_iter()
            .flatten()
            .find_map(|value| serde_json::from_value(value).ok())
            .map(Path)
            .ok_or_else(|| ServerError::bad_request("The address has an invalid parameter"))
    }
}

/// A route parameter as JSON: a number or boolean where it reads as one,
/// a string otherwise.
fn scalar(value: &str) -> serde_json::Value {
    serde_json::from_str::<serde_json::Value>(value)
        .ok()
        .filter(|parsed| parsed.is_number() || parsed.is_boolean())
        .unwrap_or_else(|| serde_json::Value::String(value.to_owned()))
}

/// Decodes `application/x-www-form-urlencoded` pairs: at most
/// [`rustnative_web::request::MAX_FIELDS`] of them, or the request is
/// refused (`L7-F11`).
pub(crate) fn form_pairs(text: &str) -> Result<Vec<(String, String)>, ServerError> {
    rustnative_web::request::form_pairs(text)
        .map_err(|error| ServerError::bad_request(format!("Invalid input: {error}")))
}

fn pairs_to<T: DeserializeOwned>(pairs: Vec<(String, String)>) -> Result<T, ServerError> {
    // Each value is read as its field's type asks: a number, a boolean,
    // text — so a numeric-looking value for a text field stays text.
    rustnative_web::request::from_pairs(pairs)
        .map_err(|error| ServerError::bad_request(format!("Invalid input: {error}")))
}

/// Every cookie in `headers`, `name=value`: of each `Cookie` line, since
/// HTTP/2 may give a cookie its own, and as bytes, since one cookie that is
/// no text says nothing of its neighbours.
///
/// Only spaces and tabs around one are dropped. Any other space is part of
/// its name to a browser, which lets any site beside this one set such a
/// cookie: without the space it would be one of the `__Host-` cookies.
pub(crate) fn cookies(headers: &HeaderMap) -> impl Iterator<Item = &[u8]> {
    let lines = headers.get_all(http::header::COOKIE).iter();
    lines.flat_map(|line| line.as_bytes().split(|byte| *byte == b';')).map(<[u8]>::trim_ascii)
}

/// Cookie `name`'s value in `headers`' `Cookie` lines.
pub(crate) fn cookie_in<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let name = crate::security::cookie_name(name);
    cookies(headers).find_map(|cookie| {
        let (key, value) = std::str::from_utf8(cookie).ok()?.split_once('=')?;
        (key == name).then_some(value)
    })
}

/// The query string, parsed; more than
/// [`rustnative_web::request::MAX_FIELDS`] fields is a `400`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query<T>(pub T);

impl<T: DeserializeOwned> FromRequest for Query<T> {
    fn from_request(request: &RequestContext) -> Result<Self, ServerError> {
        pairs_to(form_pairs(&request.query)?).map(Query)
    }
}

/// A URL-encoded form body, parsed; more than
/// [`rustnative_web::request::MAX_FIELDS`] fields is a `400`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form<T>(pub T);

impl<T: DeserializeOwned> FromRequest for Form<T> {
    fn from_request(request: &RequestContext) -> Result<Self, ServerError> {
        let text = std::str::from_utf8(request.body())
            .map_err(|_| ServerError::bad_request("The form is not UTF-8"))?;
        let pairs = form_pairs(text)?.into_iter().filter(|(key, _)| key != "_csrf").collect();
        pairs_to(pairs).map(Form)
    }
}

/// Whether `value` names JSON: `application/json` or an
/// `application/…+json` type, with any parameters.
fn is_json(value: &str) -> bool {
    let essence = value.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    essence == "application/json"
        || essence.strip_prefix("application/").is_some_and(|subtype| subtype.ends_with("+json"))
}

/// A JSON body, parsed. The request must say it is JSON: a body sent as
/// `text/plain` (which any page may send cross-site, with no preflight) is
/// refused with a `415` before it is read.
impl<T: DeserializeOwned> FromRequest for Json<T> {
    fn from_request(request: &RequestContext) -> Result<Self, ServerError> {
        // Before its type is looked at: an `Option` of this answers a body of
        // another type, too.
        let body = request.body();
        let content_type = request.headers.get(http::header::CONTENT_TYPE);
        if !content_type.and_then(|value| value.to_str().ok()).is_some_and(is_json) {
            return Err(ServerError::new(
                http::StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "The body must be sent as application/json",
            ));
        }
        serde_json::from_slice(body)
            .map(Json)
            .map_err(|error| ServerError::bad_request(format!("Invalid JSON: {error}")))
    }
}

/// Application state registered with `ServerApp::state`.
#[derive(Debug, Clone)]
pub struct State<T>(pub T);

impl<T: Clone + 'static> FromRequest for State<T> {
    fn from_request(request: &RequestContext) -> Result<Self, ServerError> {
        request.state::<T>().cloned().map(State).ok_or_else(|| {
            ServerError::internal(format!("no state of type {}", std::any::type_name::<T>()))
        })
    }
}

/// The request's task scope: work spawned in it is cancelled when the
/// response is sent.
impl FromRequest for RequestScope {
    fn from_request(request: &RequestContext) -> Result<Self, ServerError> {
        Ok(request.scope.clone())
    }
}

/// The request's headers (which makes the response personal).
impl FromRequest for HeaderMap {
    fn from_request(request: &RequestContext) -> Result<Self, ServerError> {
        Ok(request.headers().clone())
    }
}

/// The raw body.
impl FromRequest for Bytes {
    fn from_request(request: &RequestContext) -> Result<Self, ServerError> {
        Ok(request.body().clone())
    }
}

impl<T: FromRequest> FromRequest for Option<T> {
    fn from_request(request: &RequestContext) -> Result<Self, ServerError> {
        Ok(T::from_request(request).ok())
    }
}
