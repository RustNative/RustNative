//! Protocol upgrades (a WebSocket) of a route that says who may use it: the
//! application's `before` middleware and the route's own guard are asked, as
//! for a page, before the connection is anyone's, and again for as long as it
//! lasts ([`Admission::check`]).

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use bytes::Bytes;
use http::{HeaderMap, Method, StatusCode};
use rustnative_core::{RouteParams, Services};
use tokio::sync::broadcast;

use crate::app::{AppService, AtWork, caught};
use crate::auth::session::Session;
use crate::body::Body;
use crate::handler::{Guarded, MethodRouter};
use crate::request::{Personal, RequestContext, TypeMap};
use crate::response::ServerError;
use crate::scope::RequestScope;

/// Answers an upgrade of a guarded route: the request as the connection
/// received it, and what asks whether it may be. The handler checks the
/// `Origin`, asks [`Admission::check`], and returns the `101` response, or the
/// error to answer instead. The request has a [`LiveImages`](crate::LiveImages)
/// among its extensions, as for an [`Upgrade`](crate::Upgrade).
pub type GuardedUpgrade = Arc<
    dyn Fn(
            http::Request<hyper::body::Incoming>,
            Admission,
        ) -> Result<http::Response<Body>, ServerError>
        + Send
        + Sync,
>;

/// The query parameter that names one of a page's upgrades.
pub const UPGRADE_NAME: &str = rustnative_web::live::PART;

impl MethodRouter<Guarded> {
    /// Also answers an upgrade of this route, on the application's own
    /// listener, for whoever its guard lets in: one that asks for `name` in
    /// the query ([`UPGRADE_NAME`]), or without it where `name` is empty.
    ///
    /// # Panics
    ///
    /// If `name` has anything but ASCII letters, digits, `-` and `_`: a query
    /// would have it in other words, and nobody would find it. A mistake in the
    /// source, found when the application is built.
    #[must_use]
    pub fn upgrade(mut self, name: &str, handler: GuardedUpgrade) -> Self {
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_');
        assert!(
            name.bytes().all(plain),
            "the name {name:?} of a live part has more than ASCII letters, digits, `-` and `_`"
        );
        self.upgrades.push((name.to_owned(), handler));
        self
    }
}

/// `query` without the name of an upgrade, and that name.
pub(crate) fn named(query: &str) -> (String, &str) {
    let mut name = "";
    let rest: Vec<&str> = query
        .split('&')
        .filter(|pair| match pair.split_once('=') {
            Some((UPGRADE_NAME, value)) => {
                name = value;
                false
            }
            _ => !pair.is_empty(),
        })
        .collect();
    (rest.join("&"), name)
}

/// The request a connection came with, to ask of it again and again whether
/// it would be let in now.
#[derive(Clone)]
pub struct Admission {
    pub(crate) service: AppService,
    /// Which of the application's routes it came by.
    pub(crate) route: usize,
    pub(crate) path: String,
    pub(crate) query: String,
    pub(crate) params: RouteParams,
    pub(crate) param_order: Vec<String>,
    pub(crate) headers: HeaderMap,
    pub(crate) peer: SocketAddr,
    pub(crate) address: Option<IpAddr>,
}

impl std::fmt::Debug for Admission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Admission").field("path", &self.path).finish_non_exhaustive()
    }
}

impl Admission {
    /// Asks the application's `before` middleware and the route's guard, as
    /// for a `GET` of the route now: the request with what they attached to
    /// it (the session, the principal), or why it is refused.
    ///
    /// Middleware must expect to be asked more than once for one connection.
    /// It may wait, for a database say, so ask where that holds up nobody.
    ///
    /// # Errors
    ///
    /// What a page of the route would be answered instead: `401` or `403`, and
    /// `5xx` where it cannot be known.
    pub fn check(&self) -> Result<RequestContext, ServerError> {
        let app = &self.service.0.app;
        let (_, pattern, router) = app.routes.get(self.route).ok_or_else(ServerError::not_found)?;
        let mut context = RequestContext {
            path: self.path.clone(),
            route: Arc::clone(pattern),
            query: self.query.clone(),
            method: Method::GET,
            headers: self.headers.clone(),
            body: Bytes::new(),
            params: self.params.clone(),
            param_order: self.param_order.clone(),
            state: Arc::clone(&app.state),
            values: TypeMap::default(),
            scope: RequestScope::default(),
            client: Some(self.peer),
            address: self.address,
            personal: Personal::default(),
            outcome: None,
        };
        app.introduce(&mut context);
        #[cfg(feature = "db")]
        context.insert(crate::deferred::AppKey(self.service.0.owner_key.clone()));
        for (middleware, _) in &app.before {
            caught(|| middleware(&mut context))?;
        }
        if let Some(gate) = &router.gate {
            caught(|| gate(&mut context))?;
        }
        Ok(context)
    }

    /// The page the connection belongs to: its path below any mount prefix, and
    /// its query without the name of the upgrade.
    #[must_use]
    pub fn page(&self) -> (&str, &str) {
        (&self.path, &self.query)
    }

    /// Whether the route lets in whoever comes ([`MethodRouter::public`]).
    #[must_use]
    pub fn is_public(&self) -> bool {
        self.service
            .0
            .app
            .routes
            .get(self.route)
            .is_some_and(|(_, _, router)| router.gate.is_none())
    }

    /// The client's address, as [`crate::Security::client_address`] decides it.
    #[must_use]
    pub const fn client(&self) -> Option<IpAddr> {
        self.address
    }

    /// `services` with the request a page's components have
    /// (`rustnative_web::RequestInfo`): its path, query, parameters and
    /// headers, and no token.
    #[must_use]
    pub fn describe(&self, context: &RequestContext, services: Services) -> Services {
        services.with_extension(Arc::new(crate::web::request_info(context, "", "", "")))
    }

    /// What says that work goes on for the connection, also once it has ended:
    /// for as long as something it returned is kept, the application waits for
    /// it when it shuts down, as for a request (`Security::shutdown_grace`).
    /// None once the application is gone.
    pub fn work(&self) -> impl Fn() -> Option<Working> + Send + Sync + use<> {
        let app = Arc::downgrade(&self.service.0);
        move || app.upgrade().map(|app| Working { _work: AtWork::new(&app) })
    }

    /// The sessions somebody signs out of on this instance from here on.
    #[must_use]
    pub fn ends(&self) -> Ends {
        Ends(self.service.0.ends.subscribe())
    }
}

/// Work that the application waits for when it shuts down, until this is
/// dropped ([`Admission::work`]).
#[must_use = "the application waits for it only while it is kept"]
pub struct Working {
    _work: AtWork,
}

impl std::fmt::Debug for Working {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Working").finish_non_exhaustive()
    }
}

/// Whether `error` says that the person may not be here (`401`, `403`), so
/// that asking again is no use. Anything else may be another at the next
/// instance, or later: `404` from one that has not the route yet, `429`.
#[must_use]
pub fn is_denial(error: &ServerError) -> bool {
    matches!(error.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
}

/// The sessions that somebody signs out of on this instance.
#[derive(Debug)]
pub struct Ends(broadcast::Receiver<String>);

impl Ends {
    /// Waits until the session `family` ([`session_family`]) is signed out of,
    /// or for ever where it is empty. It may come back early where many are at
    /// once: check then.
    pub async fn of(&mut self, family: &str) {
        loop {
            match self.0.recv().await {
                Ok(ended) if ended != family || family.is_empty() => {}
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => return,
                Err(broadcast::error::RecvError::Closed) => std::future::pending().await,
            }
        }
    }
}

/// How many ends a slow connection may miss before it is only told that there
/// were some.
pub(crate) const ENDS: usize = 64;

/// What names the session `context` came with, however often it is renewed;
/// empty without one: for [`Ends::of`].
#[must_use]
pub fn session_family(context: &RequestContext) -> String {
    context.values.get::<Session>().map(Session::family).unwrap_or_default()
}

/// Whom `context` is signed in as, in the words of the session or the token
/// itself (`auth::Authentication`): the same for the same cookie or token,
/// each time.
#[must_use]
pub fn signed_in_as(context: &RequestContext) -> Option<String> {
    crate::deferred::signed_in_as(context)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::named;
    use crate::{ServerError, get};

    // `LiveProps::here("my table")` asks for `my%20table`, and found nothing.
    #[test]
    #[should_panic(expected = "the name \"my table\" of a live part")]
    fn a_name_that_a_query_would_change_is_refused_when_the_application_is_built() {
        let handler = Arc::new(|_, _| Err(ServerError::not_found()));
        drop(
            get(|| async { "" })
                .public()
                .upgrade("table-2_b", handler.clone())
                .upgrade("my table", handler),
        );
    }

    #[test]
    fn the_name_of_an_upgrade_is_no_part_of_the_pages_query() {
        assert_eq!(named("order=7&_rn_live=tally&x"), ("order=7&x".to_owned(), "tally"));
        assert_eq!(named("_rn_live=tally"), (String::new(), "tally"));
        assert_eq!(named("order=7"), ("order=7".to_owned(), ""));
        assert_eq!(named(""), (String::new(), ""));
    }
}
