//! Authentication and authorization.
//!
//! - [`session`]: sessions in an encrypted, authenticated cookie.
//! - [`password`]: Argon2id password hashes.
//! - [`token`]: signed bearer tokens.
//! - [`passkey`]: `WebAuthn` passkey registration and sign-in (`C52-2`).
//! - [`oauth`]: provider federation, authorization code with PKCE.
//! - Policies: who may use a route is part of the route's type
//!   ([`crate::MethodRouter::public`], [`crate::MethodRouter::signed_in`],
//!   [`crate::MethodRouter::authorized`]); a route that says nothing does
//!   not compile.

pub mod oauth;
pub mod passkey;
pub mod password;
pub mod session;
pub mod token;

use std::marker::PhantomData;
use std::sync::Arc;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::handler::{Guarded, MethodRouter, Unguarded};
use crate::request::{FromRequest, RequestContext};
use crate::response::ServerError;

/// Who is making the request, as the application models people.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal<P>(pub P);

impl<P: Clone + Send + Sync + 'static> FromRequest for Principal<P> {
    fn from_request(request: &RequestContext) -> Result<Self, ServerError> {
        request.value::<Self>().cloned().ok_or_else(ServerError::unauthorized)
    }
}

/// A rule for who may do something, checked before the handler runs.
pub trait Policy<P>: 'static {
    /// Its name, in the route listing and the API schema.
    const NAME: &'static str;

    /// Whether `principal` may make `request`. Asked on the request's own
    /// thread, and not async: answer from what the principal says, from
    /// memory, or with one look by a key, and give what waits a time limit of
    /// its own.
    ///
    /// # Errors
    ///
    /// It could not be found out (the database is down): the request is
    /// refused with this error, which is logged if it is a `5xx`, and its
    /// handler does not run. Do not answer `false` for it: that tells a person
    /// who has the right that they have none. Give a `5xx` for the same reason,
    /// not the status another service gave you: a `4xx` is a refusal, which is
    /// not logged and which a queued write takes as its last answer.
    fn allows(principal: &P, request: &RequestContext) -> Result<bool, ServerError>;
}

/// Sets up authentication: finds the principal of each request — from the
/// session's signed-in value, or from a bearer token — and attaches it as
/// [`Principal<P>`].
pub struct Authentication<P> {
    tokens: Option<token::TokenSigner>,
    principal: PhantomData<fn() -> P>,
}

/// The session key the signed-in principal is kept under.
pub const PRINCIPAL_KEY: &str = "principal";

impl<P: Serialize + DeserializeOwned + Clone + Send + Sync + 'static> Authentication<P> {
    /// Principals from the session.
    #[must_use]
    pub const fn sessions() -> Self {
        Self { tokens: None, principal: PhantomData }
    }

    /// Also accepts bearer tokens `signer` issued.
    #[must_use]
    pub fn tokens(mut self, signer: token::TokenSigner) -> Self {
        self.tokens = Some(signer);
        self
    }

    /// The middleware (see `ServerApp::before`); install it after the
    /// session middleware.
    #[must_use]
    pub fn middleware(self) -> crate::app::Before {
        crate::app::asks_only(move |request: &mut RequestContext| {
            let from_token = request
                .header("authorization")
                .and_then(|value| value.strip_prefix("Bearer "))
                .map(str::to_owned);
            if let Some(signer) = &self.tokens
                && request.value::<crate::deferred::OwnerKey>().is_none()
            {
                request.insert(crate::deferred::OwnerKey(signer.owner_key()));
            }
            let principal = match (from_token, &self.tokens) {
                (Some(token), Some(signer)) => {
                    let claims = signer.verify(&token).ok_or_else(ServerError::unauthorized)?;
                    let principal = serde_json::from_str::<P>(&claims.subject)
                        .map_err(|_| ServerError::unauthorized())?;
                    // The deferred-write owner of a token client (`L7-F6`),
                    // in its own words, as the session's are the session's: the
                    // person written again may read otherwise each time, or
                    // not be written at all, and would share the owner of
                    // everyone signed out. What leaves the server is a keyed
                    // digest of the name (`crate::deferred::owner`).
                    let named = serde_json::from_str::<serde_json::Value>(&claims.subject)
                        .map_or(claims.subject, |value| value.to_string());
                    request.insert(crate::deferred::TokenPrincipal(named));
                    Some(principal)
                }
                _ => request
                    .value::<session::Session>()
                    .and_then(|session| session.get::<P>(PRINCIPAL_KEY)),
            };
            if let Some(principal) = principal {
                request.insert(Principal(principal));
            }
            Ok(())
        })
    }
}

impl MethodRouter<Unguarded> {
    /// Only signed-in principals of type `P` may use this route (`401`
    /// otherwise).
    #[must_use]
    pub fn signed_in<P: Clone + Send + Sync + 'static>(self) -> MethodRouter<Guarded> {
        let gate: crate::handler::Gate = Arc::new(|request: &mut RequestContext| {
            request.value::<Principal<P>>().map(|_| ()).ok_or_else(ServerError::unauthorized)
        });
        self.guarded(Some(gate), "signed in")
    }

    /// Only principals `Pol` allows may use this route: `401` when no one
    /// is signed in, `403` when the policy refuses, and the policy's own
    /// error when it could not find out.
    #[must_use]
    pub fn authorized<P: Clone + Send + Sync + 'static, Pol: Policy<P>>(
        self,
    ) -> MethodRouter<Guarded> {
        let gate: crate::handler::Gate = Arc::new(|request: &mut RequestContext| {
            let principal =
                request.value::<Principal<P>>().cloned().ok_or_else(ServerError::unauthorized)?;
            if Pol::allows(&principal.0, request)? { Ok(()) } else { Err(ServerError::forbidden()) }
        });
        self.guarded(Some(gate), Pol::NAME)
    }
}
