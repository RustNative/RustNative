//! Provider federation: OAuth 2.0 authorization code with PKCE (RFC 7636),
//! the flow every identity provider supports for a server or a native app,
//! and `OpenID Connect` on top of it for who signed in. The token exchange
//! goes through the core `HttpService` contract, so the same client works
//! on the server and in the Windows app.
//!
//! ```no_run
//! # use rustnative_server::auth::oauth::{Callback, OAuthClient, OAuthError};
//! # use rustnative_server::auth::session::Session;
//! # use rustnative_server::{Redirect, ServerError};
//! # async fn example(http: &dyn rustnative_core::HttpService, session: Session, callback: Callback) -> Result<(), OAuthError> {
//! let client = OAuthClient {
//!     authorize_url: "https://id.example.com/authorize".into(),
//!     token_url: "https://id.example.com/token".into(),
//!     client_id: "app".into(),
//!     redirect_uri: "https://app.example.com/callback".into(),
//!     scopes: vec!["openid".into()],
//!     issuer: Some("https://id.example.com".into()),
//!     sends_iss: true,
//! };
//! // GET /sign-in
//! let to_the_provider = Redirect::external(client.start(&session)?);
//! // GET /callback, whose query is a `Query<Callback>`.
//! let tokens = client.finish(http, &session, &callback).await?;
//! if let Some(who) = tokens.identity {
//!     session.sign_in(&format!("{} {}", who.issuer, who.subject));
//! }
//! # Ok(())
//! # }
//! ```
//!
//! **The identity is verified before it is returned** (`OpenID Connect`
//! Core §3.1.3.7): issuer, audience, authorized party, expiry, issue time,
//! and the nonce of this sign-in. The identity token's signature is not
//! checked: the token comes straight from the token endpoint over TLS,
//! where the specification lets the server's certificate stand for it, so
//! [`OAuthClient::token_url`] must be `https` and its redirects are not
//! followed. An identity token from anywhere else (a browser, an app) is
//! not accepted by anything here.
//!
//! **A sign-in belongs to one browser and one provider.** What
//! [`OAuthClient::start`] must remember it puts in the browser's
//! [`Session`], with the provider it is for; [`OAuthClient::finish`] takes
//! it out, so it is used once, and refuses it on another provider's client
//! before that one is sent anything.
//!
//! **With several providers, give each its own
//! [`OAuthClient::redirect_uri`]**, whose route finishes that provider's
//! client and no other, unless every one of them has
//! [`OAuthClient::sends_iss`]. That is what stops the mix-up attack (RFC
//! 9700 §4.4), where one provider's code is sent to another: a callback
//! shows which provider answered by its `iss` or by the address it came to,
//! and at a shared address a callback without `iss` shows neither. **This is
//! not checked for you**: a client does not know the others there are. RFC
//! 9700 prefers `iss` where the provider has it, since an address of its own
//! does not stop a dishonest provider that registers itself with an honest
//! one under your address.
//!
//! A session holds one started sign-in: starting another replaces it. A program with
//! no web session (the Windows app) keeps a `Session::default()`.
//!
//! **What this client does not do.** It is a public client: it proves
//! itself with PKCE and sends no client secret, so a provider that demands
//! one refuses it. [`OAuthClient::redirect_uri`] is sent as given and not
//! checked, since an app's may be a scheme of its own; register an `https`
//! address of yours for a site.
//!
//! Migration, 2026-12 (`L9-F22`): [`OAuthClient`] has an `issuer`, needed
//! for the `openid` scope, and `sends_iss`; [`OAuthClient::start`] takes the
//! session, can fail, and returns the address to go to;
//! [`OAuthClient::finish`] takes the session and the whole [`Callback`];
//! [`Tokens`] holds [`Secret`]s, and an
//! [`Identity`] in place of the raw `id_token`; errors are [`OAuthError`].

use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rustnative_core::{HttpRequest, HttpService, Method, Redirects};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::session::Session;
use super::token::now;
use crate::config::Secret;
use crate::response::percent_encode;
use crate::security::{constant_time_eq, random_token};

/// A provider's endpoints and this application's registration with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthClient {
    /// The provider's authorization endpoint; a query it already has is
    /// kept.
    pub authorize_url: String,
    /// The provider's token endpoint: `https`, or `http` on this machine
    /// for a test provider.
    pub token_url: String,
    /// This application's client id.
    pub client_id: String,
    /// Where the provider sends the person back: another address for each
    /// provider, unless every one has `sends_iss` (see the module
    /// documentation).
    pub redirect_uri: String,
    /// The scopes asked for; `openid` asks who the person is.
    pub scopes: Vec<String>,
    /// The provider's issuer identifier, exactly as its discovery document
    /// gives it: whose word on who the person is counts. The `openid` scope
    /// needs it.
    pub issuer: Option<String>,
    /// Whether the provider names itself in every callback: its discovery
    /// document has `authorization_response_iss_parameter_supported`. A
    /// callback without `iss` is then refused (RFC 9207 §2.4).
    pub sends_iss: bool,
}

/// The session key a started sign-in is kept under.
const PENDING: &str = "oauth";

/// One started sign-in: its secrets, and the provider they are for.
#[derive(Clone, Serialize, Deserialize)]
struct Pending {
    state: String,
    verifier: String,
    nonce: String,
    client_id: String,
    token_url: String,
    issuer: Option<String>,
}

/// The query the provider sends the person back with (`Query<Callback>`).
#[derive(Clone, Default, Deserialize)]
pub struct Callback {
    /// The code to exchange.
    #[serde(default)]
    pub code: Option<String>,
    /// The state that came back.
    #[serde(default)]
    pub state: Option<String>,
    /// Who answered (RFC 9207), when the provider says.
    #[serde(default)]
    pub iss: Option<String>,
    /// Why there is no code (`access_denied`).
    #[serde(default)]
    pub error: Option<String>,
}

impl fmt::Debug for Callback {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Callback")
            .field("iss", &self.iss)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// What the provider returned, checked.
#[derive(Debug, Clone)]
pub struct Tokens {
    /// The access token (a bearer token).
    pub access_token: Secret<String>,
    /// A refresh token, when granted.
    pub refresh_token: Option<Secret<String>>,
    /// Who signed in, verified; `None` unless `openid` was asked for.
    pub identity: Option<Identity>,
}

/// Who signed in, as the provider says and this application verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The provider's issuer identifier.
    pub issuer: String,
    /// The person's id at that provider. Only the issuer and this together
    /// name a person; an email address does not.
    pub subject: String,
    /// Every claim of the token (`email`, `email_verified`, `name`, …).
    pub claims: Map<String, Value>,
}

/// Why a sign-in did not finish.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum OAuthError {
    /// The client is set up wrongly.
    Configuration(&'static str),
    /// The callback is not the answer to this sign-in (a forged callback).
    State,
    /// The callback comes from another provider than the sign-in was
    /// started with, or does not say which it comes from.
    Issuer,
    /// The provider said no, with this code.
    Denied(String),
    /// The provider could not be reached.
    Transport(String),
    /// The provider's token endpoint answered with this status.
    Refused(u16),
    /// The provider's answer is not one to use.
    Response(&'static str),
    /// The identity token does not verify.
    Identity(&'static str),
}

impl fmt::Display for OAuthError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Configuration(what) => write!(formatter, "the OAuth client: {what}"),
            Self::State => formatter.write_str("the sign-in state does not match"),
            Self::Issuer => formatter.write_str("another provider answered"),
            Self::Denied(code) => write!(formatter, "the provider said no: {code}"),
            Self::Transport(error) => write!(formatter, "the provider: {error}"),
            Self::Refused(status) => write!(formatter, "the provider refused: {status}"),
            Self::Response(what) => write!(formatter, "the provider's answer: {what}"),
            Self::Identity(what) => write!(formatter, "the identity token: {what}"),
        }
    }
}

impl std::error::Error for OAuthError {}

/// The query parameters a sign-in sets.
const PARAMETERS: [&str; 8] = [
    "response_type",
    "client_id",
    "redirect_uri",
    "scope",
    "state",
    "nonce",
    "code_challenge",
    "code_challenge_method",
];

/// The longest token answer read.
const TOKEN_ANSWER: usize = 256 * 1024;

/// How far ahead of this server's clock a provider's may be, in seconds.
const CLOCK_AHEAD: f64 = 300.0;

/// Whether what is sent to `url` cannot be read or answered by a network in
/// between: `https`, or `http` that never leaves this machine.
fn private(url: &str) -> bool {
    let (rest, local_only) = match (url.strip_prefix("https://"), url.strip_prefix("http://")) {
        (Some(rest), _) => (rest, false),
        (None, Some(rest)) => (rest, true),
        _ => return false,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next(),
        None => authority.split(':').next(),
    };
    !local_only || matches!(host, Some("localhost" | "127.0.0.1" | "::1"))
}

impl OAuthClient {
    fn asks_who(&self) -> bool {
        self.scopes.iter().any(|scope| scope == "openid")
    }

    fn check(&self) -> Result<(), OAuthError> {
        if !private(&self.authorize_url) || !private(&self.token_url) {
            return Err(OAuthError::Configuration("its endpoints must be https"));
        }
        if self.authorize_url.contains('#') {
            return Err(OAuthError::Configuration("authorize_url must have no fragment"));
        }
        if self.asks_who() && self.issuer.is_none() {
            return Err(OAuthError::Configuration("the openid scope needs the issuer"));
        }
        if self.sends_iss && self.issuer.is_none() {
            return Err(OAuthError::Configuration("sends_iss needs the issuer to compare with"));
        }
        Ok(())
    }

    /// Starts a sign-in for the browser `session` is of, and returns where
    /// to send it (`Redirect::external`).
    ///
    /// # Errors
    ///
    /// The client is set up wrongly: an endpoint that is not `https`, the
    /// `openid` scope or `sends_iss` with no issuer, or an `authorize_url` that sets a
    /// parameter a sign-in sets.
    pub fn start(&self, session: &Session) -> Result<String, OAuthError> {
        self.check()?;
        let pending = Pending {
            state: random_token(16),
            verifier: random_token(32),
            nonce: random_token(16),
            client_id: self.client_id.clone(),
            token_url: self.token_url.clone(),
            issuer: self.issuer.clone(),
        };
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(pending.verifier.as_bytes()));
        let scope = self.scopes.join(" ");
        let nonce = if self.asks_who() { pending.nonce.as_str() } else { "" };
        // A query the endpoint already has is kept, and no parameter is
        // given twice (RFC 6749 §3.1).
        let mut url = self.authorize_url.clone();
        if let Some((_, query)) = self.authorize_url.split_once('?') {
            let mut names = query.split('&').map(|pair| pair.split('=').next().unwrap_or(pair));
            if names.any(|name| PARAMETERS.contains(&name)) {
                return Err(OAuthError::Configuration("authorize_url sets a sign-in parameter"));
            }
            if !query.is_empty() && !query.ends_with('&') {
                url.push('&');
            }
        } else {
            url.push('?');
        }
        let values = [
            "code",
            &self.client_id,
            &self.redirect_uri,
            &scope,
            &pending.state,
            nonce,
            &challenge,
            "S256",
        ];
        let pairs: Vec<String> = PARAMETERS
            .iter()
            .zip(values)
            .filter(|(_, value)| !value.is_empty())
            .map(|(name, value)| format!("{name}={}", percent_encode(value)))
            .collect();
        url.push_str(&pairs.join("&"));
        session.set(PENDING, &pending);
        Ok(url)
    }

    /// Finishes the sign-in `session` started with this client: checks the `callback`,
    /// exchanges its code, and verifies who signed in.
    ///
    /// # Errors
    ///
    /// The callback is not this sign-in's, the provider said no or could
    /// not be reached, or what it answered does not check out.
    pub async fn finish(
        &self,
        http: &dyn HttpService,
        session: &Session,
        callback: &Callback,
    ) -> Result<Tokens, OAuthError> {
        self.check()?;
        let pending: Pending = session.get(PENDING).ok_or(OAuthError::State)?;
        let state = callback.state.as_deref().unwrap_or_default();
        if !constant_time_eq(state.as_bytes(), pending.state.as_bytes()) {
            return Err(OAuthError::State);
        }
        // This is its callback, so it is used now, whatever comes of it.
        session.remove(PENDING);
        let began = (&pending.client_id, &pending.token_url, &pending.issuer);
        let ours = (&self.client_id, &self.token_url, &self.issuer);
        if began != ours {
            return Err(OAuthError::Issuer);
        }
        // Before anything the answer says is believed, an error included
        // (RFC 9207 §2.4): an `iss` with nothing to compare it with is from
        // a provider not known to send one.
        match &callback.iss {
            Some(iss) if self.issuer.as_ref() != Some(iss) => return Err(OAuthError::Issuer),
            None if self.sends_iss => return Err(OAuthError::Issuer),
            _ => {}
        }
        if let Some(error) = &callback.error {
            // It came through the browser and goes to a log.
            let code = error.chars().filter(char::is_ascii_graphic).take(64).collect();
            return Err(OAuthError::Denied(code));
        }
        let code = callback.code.as_deref().ok_or(OAuthError::Response("there is no code"))?;
        let body = format!(
            "grant_type=authorization_code&code={}&redirect_uri={}&client_id={}&code_verifier={}",
            percent_encode(code),
            percent_encode(&self.redirect_uri),
            percent_encode(&self.client_id),
            percent_encode(&pending.verifier)
        );
        let transport =
            |error: rustnative_core::ServiceError| OAuthError::Transport(error.to_string());
        // Not followed elsewhere: this endpoint's certificate is what
        // vouches for the answer.
        let request = HttpRequest::new(Method::Post, self.token_url.clone())
            .header("content-type", "application/x-www-form-urlencoded")
            .and_then(|request| request.header("accept", "application/json"))
            .map_err(transport)?
            .redirects(Redirects::Stop)
            .max_response_bytes(TOKEN_ANSWER)
            .body(body.into_bytes());
        let response = http.execute(request).await.map_err(transport)?;
        if !(200..300).contains(&response.status()) {
            return Err(OAuthError::Refused(response.status()));
        }
        let answer: Answer = serde_json::from_slice(response.body_bytes())
            .map_err(|_| OAuthError::Response("it is not a token answer"))?;
        // A token of a type this client does not know must not be used
        // (RFC 6749 §7.1).
        if !answer.token_type.eq_ignore_ascii_case("bearer") {
            return Err(OAuthError::Response("the access token is not a bearer token"));
        }
        let identity = match &self.issuer {
            Some(issuer) if self.asks_who() => {
                let token = answer.id_token.ok_or(OAuthError::Identity("there is none"))?;
                let now = now().ok_or(OAuthError::Identity("this server's clock is not set"))?;
                Some(verify(&token, issuer, &self.client_id, &pending.nonce, now)?)
            }
            _ => None,
        };
        Ok(Tokens {
            access_token: answer.access_token,
            refresh_token: answer.refresh_token,
            identity,
        })
    }
}

#[derive(Deserialize)]
struct Answer {
    access_token: Secret<String>,
    token_type: String,
    #[serde(default)]
    refresh_token: Option<Secret<String>>,
    #[serde(default)]
    id_token: Option<String>,
}

#[derive(Deserialize)]
struct Header {
    alg: String,
    #[serde(default)]
    crit: Option<Value>,
}

/// The identity in `token`, which came from the token endpoint itself:
/// `OpenID Connect` Core §3.1.3.7, at `now` (Unix seconds).
fn verify(
    token: &str,
    issuer: &str,
    client: &str,
    nonce: &str,
    now: u64,
) -> Result<Identity, OAuthError> {
    let refuse = OAuthError::Identity;
    let mut parts = token.split('.');
    let (Some(header), Some(claims), Some(signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(refuse("it is not a signed token"));
    };
    let decode = |part: &str| URL_SAFE_NO_PAD.decode(part).ok();
    let header: Header = decode(header)
        .and_then(|json| serde_json::from_slice(&json).ok())
        .ok_or(refuse("its header cannot be read"))?;
    if header.alg.eq_ignore_ascii_case("none") || signature.is_empty() || header.crit.is_some() {
        return Err(refuse("it is unsigned, or signed in a way not understood"));
    }
    let claims: Map<String, Value> = decode(claims)
        .and_then(|json| serde_json::from_slice(&json).ok())
        .ok_or(refuse("its claims cannot be read"))?;
    let text = |name: &str| claims.get(name).and_then(Value::as_str);
    let time = |name: &str| claims.get(name).and_then(Value::as_f64);
    if text("iss") != Some(issuer) {
        return Err(refuse("another issuer made it"));
    }
    // This client and no other: an audience not known here is not trusted.
    let for_us = match claims.get("aud") {
        Some(Value::String(audience)) => audience == client,
        Some(Value::Array(audiences)) => {
            !audiences.is_empty() && audiences.iter().all(|one| one.as_str() == Some(client))
        }
        _ => false,
    };
    if !for_us || claims.get("azp").is_some_and(|azp| azp.as_str() != Some(client)) {
        return Err(refuse("it is for another application"));
    }
    let now = std::time::Duration::from_secs(now).as_secs_f64();
    if !time("exp").is_some_and(|expires| now < expires) {
        return Err(refuse("it has expired"));
    }
    if !time("iat").is_some_and(|issued| issued <= now + CLOCK_AHEAD) {
        return Err(refuse("it is not issued yet"));
    }
    if !text("nonce").is_some_and(|given| constant_time_eq(given.as_bytes(), nonce.as_bytes())) {
        return Err(refuse("it answers another sign-in"));
    }
    let subject = text("sub")
        .filter(|subject| !subject.is_empty() && subject.len() <= 255 && subject.is_ascii())
        .ok_or(refuse("it names no one"))?
        .to_owned();
    Ok(Identity { issuer: issuer.to_owned(), subject, claims })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn token(header: &Value, claims: &Value, signature: &str) -> String {
        let part = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
        format!("{}.{}.{signature}", part(header), part(claims))
    }

    fn claims() -> Value {
        serde_json::json!({
            "iss": "https://id.example.com", "sub": "ada", "aud": "app",
            "exp": NOW + 60, "iat": NOW, "nonce": "n", "email": "ada@example.com",
        })
    }

    fn check(token: &str) -> Result<Identity, OAuthError> {
        verify(token, "https://id.example.com", "app", "n", NOW)
    }

    // L9-F22: each rule of OpenID Connect Core 3.1.3.7, one wrong claim at
    // a time.
    #[test]
    fn an_identity_token_that_fails_any_check_is_refused() {
        let rs256 = serde_json::json!({ "alg": "RS256" });
        let who = check(&token(&rs256, &claims(), "sig")).unwrap();
        assert_eq!(
            (who.subject.as_str(), who.claims["email"].as_str()),
            ("ada", Some("ada@example.com"))
        );
        let mut accepted = Vec::new();
        for (claim, wrong, why) in [
            ("iss", serde_json::json!("https://id.example.com/"), "another issuer made it"),
            ("aud", serde_json::json!("other"), "it is for another application"),
            ("aud", serde_json::json!(["app", "other"]), "it is for another application"),
            ("aud", serde_json::json!([]), "it is for another application"),
            ("azp", serde_json::json!("other"), "it is for another application"),
            ("exp", serde_json::json!(NOW), "it has expired"),
            ("exp", Value::Null, "it has expired"),
            ("iat", serde_json::json!(NOW + 3600), "it is not issued yet"),
            ("iat", Value::Null, "it is not issued yet"),
            ("nonce", serde_json::json!("another"), "it answers another sign-in"),
            ("nonce", Value::Null, "it answers another sign-in"),
            ("sub", serde_json::json!(""), "it names no one"),
            ("sub", Value::Null, "it names no one"),
        ] {
            let mut changed = claims();
            changed[claim] = wrong.clone();
            if check(&token(&rs256, &changed, "sig")) != Err(OAuthError::Identity(why)) {
                accepted.push(format!("{claim}={wrong}"));
            }
        }
        // All of them at once, so that each check is seen on its own.
        assert!(accepted.is_empty(), "not refused for its own reason: {}", accepted.join(" "));
        let mut several = claims();
        several["aud"] = serde_json::json!(["app"]);
        several["azp"] = serde_json::json!("app");
        assert!(check(&token(&rs256, &several, "sig")).is_ok());
        for (header, signature) in [
            (serde_json::json!({ "alg": "none" }), ""),
            (serde_json::json!({ "alg": "None" }), "sig"),
            (serde_json::json!({ "alg": "RS256" }), ""),
            (serde_json::json!({ "alg": "RS256", "crit": ["b64"] }), "sig"),
            (serde_json::json!({}), "sig"),
        ] {
            assert!(check(&token(&header, &claims(), signature)).is_err(), "{header}");
        }
        for broken in ["", "a", "a.b", "a.b.c", "a.b.c.d"] {
            assert!(check(broken).is_err(), "{broken}");
        }
    }

    #[test]
    fn only_https_or_this_machine_is_private() {
        for good in [
            "https://id.example.com/token",
            "http://127.0.0.1:9/t",
            "http://[::1]:9/t",
            "http://localhost",
        ] {
            assert!(private(good), "{good}");
        }
        for bad in [
            "http://id.example.com/token",
            "http://127.0.0.1:9@evil.example/t",
            "http://localhost.evil.example/",
            "https://",
            "ftp://localhost/",
            "id.example.com",
        ] {
            assert!(!private(bad), "{bad}");
        }
    }
}
