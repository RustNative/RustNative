//! Responses: what a handler returns, HTML that escapes by construction,
//! and typed error pages.

use std::fmt;

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use serde::Serialize;

/// A response, with its whole body.
pub type Response = http::Response<Bytes>;

/// What a handler may return.
pub trait IntoResponse {
    /// The response.
    fn into_response(self) -> Response;
}

fn with_type(status: StatusCode, content_type: &'static str, body: impl Into<Bytes>) -> Response {
    let mut response = http::Response::new(body.into());
    *response.status_mut() = status;
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}

impl IntoResponse for Response {
    fn into_response(self) -> Response {
        self
    }
}

impl IntoResponse for &'static str {
    fn into_response(self) -> Response {
        with_type(StatusCode::OK, "text/plain; charset=utf-8", self)
    }
}

impl IntoResponse for String {
    fn into_response(self) -> Response {
        with_type(StatusCode::OK, "text/plain; charset=utf-8", self)
    }
}

impl IntoResponse for StatusCode {
    fn into_response(self) -> Response {
        let mut response = http::Response::new(Bytes::new());
        *response.status_mut() = self;
        response
    }
}

impl<T: IntoResponse> IntoResponse for (StatusCode, T) {
    fn into_response(self) -> Response {
        let mut response = self.1.into_response();
        *response.status_mut() = self.0;
        response
    }
}

impl<T: IntoResponse, E: IntoResponse> IntoResponse for Result<T, E> {
    fn into_response(self) -> Response {
        match self {
            Ok(value) => value.into_response(),
            Err(error) => error.into_response(),
        }
    }
}

/// The headers that say how one body is sent. Of another body they are wrong.
pub(crate) const OF_ONE_BODY: [&str; 6] = [
    "accept-ranges",
    "content-encoding",
    "content-length",
    "content-range",
    "trailer",
    "transfer-encoding",
];

/// Gives `made`, which is sent in place of what a handler returned, the
/// `headers` the handler had set on that. Where both have one, `made`'s stays:
/// it is of the body that is sent.
pub(crate) fn keep_headers(mut headers: HeaderMap, made: &mut Response) {
    for name in OF_ONE_BODY {
        headers.remove(name);
    }
    headers.extend(std::mem::take(made.headers_mut()));
    *made.headers_mut() = headers;
}

/// A JSON body (and, as an extractor, a JSON request body).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Json<T>(pub T);

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        match serde_json::to_vec(&self.0) {
            Ok(body) => with_type(StatusCode::OK, "application/json", body),
            Err(error) => ServerError::unanswered(error.to_string()),
        }
    }
}

/// HTML that is safe by construction: text is escaped as it goes in, and
/// the only way to add markup unescaped is [`Html::trusted`], which takes a
/// `&'static str` — markup written in the source, never a runtime string.
/// Output escaping cannot be bypassed by accident.
///
/// ```
/// use rustnative_server::Html;
///
/// let name = "<script>alert(1)</script>";
/// let page = Html::trusted("<p>Hello, ").text(name).and_trusted("</p>");
/// assert_eq!(page.as_str(), "<p>Hello, &lt;script&gt;alert(1)&lt;/script&gt;</p>");
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Html(String);

impl Html {
    /// Escaped text.
    #[must_use]
    pub fn escaped(text: &str) -> Self {
        Self::default().text(text)
    }

    /// Markup written in the source.
    #[must_use]
    pub fn trusted(markup: &'static str) -> Self {
        Self(markup.to_owned())
    }

    /// Appends escaped `text`.
    #[must_use]
    pub fn text(mut self, text: &str) -> Self {
        escape_into(&mut self.0, text);
        self
    }

    /// Appends markup written in the source.
    #[must_use]
    pub fn and_trusted(mut self, markup: &'static str) -> Self {
        self.0.push_str(markup);
        self
    }

    /// Appends other safe HTML.
    #[must_use]
    pub fn html(mut self, other: &Self) -> Self {
        self.0.push_str(&other.0);
        self
    }

    /// Markup this crate built by escaping every value in it.
    pub(crate) const fn from_escaped(markup: String) -> Self {
        Self(markup)
    }

    /// The markup.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Escapes `&`, `<`, `>`, `"`, and `'`: the web backend's one escaper
/// (Appendix-1 D5), so the server and the page renderer cannot diverge.
pub(crate) use rustnative_web::html::escape_into;

impl IntoResponse for Html {
    fn into_response(self) -> Response {
        with_type(StatusCode::OK, "text/html; charset=utf-8", self.0)
    }
}

/// `text` with every byte outside RFC 3986's unreserved set percent-encoded:
/// one path segment, or one query value.
pub(crate) fn percent_encode(text: &str) -> String {
    encode(text, |byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte))
}

fn encode(text: &str, plain: impl Fn(u8) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if plain(byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            for digit in [byte >> 4, byte & 15] {
                out.push(char::from(b"0123456789ABCDEF"[usize::from(digit)]));
            }
        }
    }
    out
}

/// A redirect: within this site ([`Self::see_other`], [`Self::temporary`]),
/// or, said by name, to another ([`Self::external`]).
///
/// A redirect within the site takes a path on it (`/notes?saved=x`), so one
/// built from a request's `next` parameter cannot send the visitor
/// elsewhere. Any other target (`https://…`, `//host`, `notes`) is answered
/// with a logged `500` and no `Location` (migration, 2026-12: it was sent
/// as given; use [`Self::external`] for another site).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redirect {
    status: StatusCode,
    /// The `Location`, or the target refused.
    location: Result<HeaderValue, String>,
}

impl Redirect {
    /// `303 See Other`: after a form post, to a page of this site to `GET`.
    #[must_use]
    pub fn see_other(path: impl Into<String>) -> Self {
        Self { status: StatusCode::SEE_OTHER, location: local(path.into()) }
    }

    /// `307 Temporary Redirect`: the same method, at another path here.
    #[must_use]
    pub fn temporary(path: impl Into<String>) -> Self {
        Self { status: StatusCode::TEMPORARY_REDIRECT, location: local(path.into()) }
    }

    /// `303 See Other` to an absolute `http` or `https` URL, on any site:
    /// an identity provider's page. The URL must come from the application,
    /// never from the request.
    #[must_use]
    pub fn external(url: impl Into<String>) -> Self {
        let url = url.into();
        let absolute = url
            .split_once("://")
            .is_some_and(|(scheme, rest)| matches!(scheme, "http" | "https") && !rest.is_empty());
        let location = if absolute { location(&url) } else { Err(url) };
        Self { status: StatusCode::SEE_OTHER, location }
    }
}

/// `path` as a `Location` on this site. Browsers read `\` as `/` and skip
/// tabs and line breaks, so those are percent-encoded before the target is
/// judged by its first two characters.
fn local(path: String) -> Result<HeaderValue, String> {
    if path.starts_with('/') && !path.starts_with("//") { location(&path) } else { Err(path) }
}

fn location(target: &str) -> Result<HeaderValue, String> {
    let encoded = encode(target, |byte| byte.is_ascii_graphic() && byte != b'\\');
    HeaderValue::try_from(encoded).map_err(|_| target.to_owned())
}

impl IntoResponse for Redirect {
    fn into_response(self) -> Response {
        match self.location {
            Ok(location) => {
                let mut response = self.status.into_response();
                response.headers_mut().insert(header::LOCATION, location);
                response
            }
            Err(target) => ServerError::unanswered(format!(
                "a redirect to {target:?}, which is not a path here"
            )),
        }
    }
}

/// Marks a response as [`ServerError::unanswered`].
#[derive(Clone, Copy)]
pub(crate) struct Unanswered;

/// A failed request, rendered as an error page: JSON for a client that
/// accepts it, HTML otherwise (see `ServerApp`). A server error's message
/// is logged, never shown: the page says only what went wrong in general.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerError {
    status: StatusCode,
    message: String,
}

impl ServerError {
    /// An error with `status` and a message the client may see.
    ///
    /// A handler that answers `5xx`, `408`, `425` or `429` must not have
    /// committed anything: the same write, sent again with its
    /// `Idempotency-Key`, then runs again ([`crate::deferred`]).
    #[must_use]
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }

    /// `400 Bad Request`.
    #[must_use]
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    /// `401 Unauthorized`.
    #[must_use]
    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "Sign in to continue")
    }

    /// `403 Forbidden`.
    #[must_use]
    pub fn forbidden() -> Self {
        Self::new(StatusCode::FORBIDDEN, "You do not have access to this")
    }

    /// `404 Not Found`.
    #[must_use]
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "Not found")
    }

    /// `500 Internal Server Error`; `detail` is logged, not shown.
    #[must_use]
    pub fn internal(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, detail)
    }

    /// The `500` for what a handler returned and this crate could not make a
    /// response of: the handler is done, and may have committed.
    pub(crate) fn unanswered(detail: impl Into<String>) -> Response {
        let mut response = Self::internal(detail).into_response();
        response.extensions_mut().insert(Unanswered);
        response
    }

    /// The status.
    #[must_use]
    pub const fn status(&self) -> StatusCode {
        self.status
    }

    /// What the client is shown.
    #[must_use]
    pub fn public_message(&self) -> &str {
        if self.status.is_server_error() { "Something went wrong" } else { &self.message }
    }

    /// The page for a client that prefers JSON or HTML.
    #[must_use]
    pub fn render(&self, json: bool) -> Response {
        if self.status.is_server_error() {
            rustnative_core::log::error(&format!(
                "rustnative-server: {}: {}",
                self.status, self.message
            ));
        }
        if json {
            let body = serde_json::json!({ "error": self.public_message() }).to_string();
            with_type(self.status, "application/json", body)
        } else {
            let page = Html::trusted("<!doctype html><title>")
                .text(self.status.canonical_reason().unwrap_or("Error"))
                .and_trusted("</title><h1>")
                .text(self.status.canonical_reason().unwrap_or("Error"))
                .and_trusted("</h1><p>")
                .text(self.public_message())
                .and_trusted("</p>");
            with_type(self.status, "text/html; charset=utf-8", page.0)
        }
    }
}

impl fmt::Display for ServerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.status, self.message)
    }
}

impl std::error::Error for ServerError {}

impl IntoResponse for ServerError {
    fn into_response(self) -> Response {
        // Rendered as HTML here; the application re-renders it by the
        // request's `Accept` (see `app`), where the request is known.
        let mut response = self.render(false);
        response.extensions_mut().insert(self);
        response
    }
}
