//! What a request says of who makes it, and where that may go.

use std::fmt;

use super::{HttpRequest, ServiceError, in_the_clear};
use crate::secret::Secret;

/// The headers that say who makes a call (`Authorization: Bearer …`), as every
/// client of the framework takes them that sends a request of its own:
/// [`server_fn::call`](crate::server_fn::call), `HttpSync`, and those of
/// `rustnative-durable`. A slice, an array or a `Vec` of names and values is
/// made into them.
///
/// They go encrypted or stay on this machine ([`in_the_clear`]). To another
/// machine by plain `http` the call is an error, and nothing is sent, unless
/// [`allow_plain_http`](Self::allow_plain_http) was said. Without any header a
/// call goes wherever it is addressed. `Debug` names them and prints none of
/// their values.
///
/// ```
/// use rustnative_core::HttpRequest;
/// use rustnative_core::services::CallerHeaders;
///
/// let ada = CallerHeaders::from(&[("Authorization", "Bearer ada")]);
/// assert!(ada.on(HttpRequest::get("https://api.example.com/")).is_ok());
/// assert!(ada.on(HttpRequest::get("http://localhost:8080/")).is_ok());
/// assert!(ada.on(HttpRequest::get("http://10.0.0.7/")).is_err());
/// assert!(ada.allow_plain_http().on(HttpRequest::get("http://10.0.0.7/")).is_ok());
/// ```
#[derive(Clone, Default)]
pub struct CallerHeaders {
    headers: Vec<(String, Secret<String>)>,
    plain_http: bool,
}

impl CallerHeaders {
    /// Sends them over plain `http` to another machine too, where anyone on the
    /// way can read them and answer in the server's place. For a network that
    /// you trust.
    #[must_use]
    pub const fn allow_plain_http(mut self) -> Self {
        self.plain_http = true;
        self
    }

    /// `request` with these headers. A client of your own asks this before it
    /// sends anything.
    ///
    /// # Errors
    ///
    /// The request would carry them where they can be read on the way, or one
    /// of them is no header ([`HttpRequest::header`]).
    pub fn on(&self, request: HttpRequest) -> Result<HttpRequest, ServiceError> {
        if !self.headers.is_empty() && !self.plain_http && in_the_clear(request.url()) {
            return Err(ServiceError::new(
                "what says who the caller is does not go over plain http to another machine: use \
                 an https address, or say `allow_plain_http`",
            ));
        }
        self.headers.iter().try_fold(request, |request, (name, value)| {
            request.header(name.clone(), value.expose().clone())
        })
    }
}

impl fmt::Debug for CallerHeaders {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        formatter
            .debug_struct("CallerHeaders")
            .field("headers", &names)
            .field("plain_http", &self.plain_http)
            .finish()
    }
}

impl From<Vec<(String, String)>> for CallerHeaders {
    fn from(headers: Vec<(String, String)>) -> Self {
        let headers = headers.into_iter().map(|(name, value)| (name, Secret::new(value)));
        Self { headers: headers.collect(), plain_http: false }
    }
}

impl From<&[(&str, &str)]> for CallerHeaders {
    fn from(headers: &[(&str, &str)]) -> Self {
        let owned = |(name, value): &(&str, &str)| ((*name).to_owned(), (*value).to_owned());
        headers.iter().map(owned).collect::<Vec<_>>().into()
    }
}

impl<const N: usize> From<&[(&str, &str); N]> for CallerHeaders {
    fn from(headers: &[(&str, &str); N]) -> Self {
        headers.as_slice().into()
    }
}

#[cfg(test)]
mod tests {
    use super::{CallerHeaders, HttpRequest};

    #[test]
    fn who_calls_is_not_told_in_plain_text_to_another_machine() {
        let ada = CallerHeaders::from(&[("Authorization", "Bearer zq-marker")]);
        let on = |caller: &CallerHeaders, url: &str| caller.on(HttpRequest::get(url));
        for safe in ["https://api.example.com/", "http://127.0.0.1:8080/", "/_fn/add"] {
            assert_eq!(on(&ada, safe).unwrap().headers().len(), 1, "{safe}");
        }
        let refused = on(&ada, "http://api.example.com/").unwrap_err().to_string();
        assert!(refused.contains("allow_plain_http") && !refused.contains("zq-"), "{refused}");
        assert!(on(&CallerHeaders::default(), "http://api.example.com/").is_ok(), "nobody");
        assert!(on(&ada.clone().allow_plain_http(), "http://api.example.com/").is_ok());
        let printed = format!("{ada:?}");
        assert!(printed.contains("Authorization") && !printed.contains("zq-"), "{printed}");
    }
}
