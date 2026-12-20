//! Following a redirect by [`Redirects::Follow`]'s rules, in one place.
//!
//! [`HttpRequest::redirected`] turns a request and a redirect answer into
//! the next request. A layer that has to check each hop — a scope's
//! origin guard (`L3-F35`) — sends with [`Redirects::Stop`] and follows
//! with it, so every hop passes the check before anything is sent there.

use super::{HttpRequest, HttpResponse, Method, Redirects, ServiceError, is_credential_header};

impl HttpRequest {
    /// Whether `status` is a redirect [`Redirects::Follow`] follows.
    #[must_use]
    pub const fn is_redirect(status: u16) -> bool {
        matches!(status, 301 | 302 | 303 | 307 | 308)
    }

    /// The request that follows `response`, a redirect answering this
    /// request, by [`Redirects::Follow`]'s rules: the `Location` resolved
    /// against this request's URL (RFC 3986 §5.2); never from `https` to
    /// `http`; without [`super::CREDENTIAL_HEADERS`] when it leaves the
    /// origin; and, for a `303` or a `301`/`302` answering a `POST`, a `GET`
    /// with neither body nor `Content-*` headers. `None` when `response` is
    /// not a redirect or names no location.
    ///
    /// # Errors
    ///
    /// The redirect leads from `https` to `http`, or to a URL that is not
    /// `http` or `https`.
    #[must_use]
    pub fn redirected(&self, response: &HttpResponse) -> Option<Result<Self, ServiceError>> {
        if !Self::is_redirect(response.status()) {
            return None;
        }
        let location = response
            .headers()
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("location"))
            .map(|(_, value)| value.trim())?;
        Some(self.follow(response.status(), location))
    }

    fn follow(&self, status: u16, location: &str) -> Result<Self, ServiceError> {
        let url = resolve(&self.url, location).ok_or_else(|| {
            ServiceError::new(format!("a redirect to {location:?} is not followed"))
        })?;
        let (from, to) = (scheme_of(&self.url), scheme_of(&url));
        if from.eq_ignore_ascii_case("https") && !to.eq_ignore_ascii_case("https") {
            return Err(ServiceError::new("a redirect from https to http is not followed"));
        }
        let mut next = self.clone();
        let same_origin = origin(&self.url) == origin(&url);
        next.url = url;
        if !same_origin {
            next.headers.retain(|(name, _)| !is_credential_header(name));
        }
        let as_get = status == 303 || (matches!(status, 301 | 302) && self.method == Method::Post);
        if as_get && self.method != Method::Head {
            next.method = Method::Get;
            next.body.clear();
            next.headers.retain(|(name, _)| !name.to_ascii_lowercase().starts_with("content-"));
        }
        Ok(next.redirects(Redirects::Stop))
    }
}

/// `scheme://authority` of absolute `url`, lower-cased.
fn origin(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    format!("{scheme}://{authority}").to_ascii_lowercase()
}

fn scheme_of(url: &str) -> &str {
    url.split_once("://").map_or("", |(scheme, _)| scheme)
}

/// `reference` resolved against absolute `base` (RFC 3986 §5.2.2), when the
/// result is an `http` or `https` URL.
fn resolve(base: &str, reference: &str) -> Option<String> {
    let (scheme, rest) = base.split_once("://")?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    let base_path = tail.split(['?', '#']).next().unwrap_or("");
    let base_query = tail.split('#').next().unwrap_or("").strip_prefix(base_path).unwrap_or("");
    let resolved = if let Some((reference_scheme, reference_rest)) = split_scheme(reference) {
        let after = reference_rest.strip_prefix("//")?;
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        let (reference_authority, reference_tail) = after.split_at(end);
        let (path, suffix) = split_path(reference_tail);
        format!(
            "{}://{reference_authority}{}{suffix}",
            reference_scheme.to_ascii_lowercase(),
            remove_dot_segments(path)
        )
    } else if let Some(after) = reference.strip_prefix("//") {
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        let (reference_authority, reference_tail) = after.split_at(end);
        let (path, suffix) = split_path(reference_tail);
        format!("{scheme}://{reference_authority}{}{suffix}", remove_dot_segments(path))
    } else {
        let (path, suffix) = split_path(reference);
        if path.is_empty() {
            let suffix = if suffix.starts_with('?') {
                suffix.to_owned()
            } else {
                format!("{base_query}{suffix}")
            };
            format!("{scheme}://{authority}{base_path}{suffix}")
        } else if path.starts_with('/') {
            format!("{scheme}://{authority}{}{suffix}", remove_dot_segments(path))
        } else {
            let merged = match base_path.rfind('/') {
                Some(slash) => format!("{}{path}", base_path.get(..=slash).unwrap_or_default()),
                None => format!("/{path}"),
            };
            format!("{scheme}://{authority}{}{suffix}", remove_dot_segments(&merged))
        }
    };
    let lower = resolved.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://")).then_some(resolved)
}

/// The scheme of `reference`, when it has one (`scheme:` before any `/`,
/// `?`, or `#`).
fn split_scheme(reference: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = reference.split_once(':')?;
    let valid = scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    valid.then_some((scheme, rest))
}

/// A reference's path, and its query and fragment.
fn split_path(reference: &str) -> (&str, &str) {
    let end = reference.find(['?', '#']).unwrap_or(reference.len());
    reference.split_at(end)
}

/// RFC 3986 §5.2.4.
fn remove_dot_segments(path: &str) -> String {
    let mut output: Vec<&str> = Vec::new();
    let segments: Vec<&str> = path.split('/').collect();
    let last = segments.len().saturating_sub(1);
    let mut trailing = false;
    for (index, segment) in segments.iter().enumerate() {
        match *segment {
            "." => trailing = index == last,
            ".." => {
                if output.len() > 1 {
                    output.pop();
                }
                trailing = index == last;
            }
            segment => {
                output.push(segment);
                trailing = false;
            }
        }
    }
    let mut joined = output.join("/");
    if !joined.starts_with('/') && path.starts_with('/') {
        joined.insert(0, '/');
    }
    if trailing && !joined.ends_with('/') {
        joined.push('/');
    }
    joined
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_resolve_as_rfc_3986_says() {
        // RFC 3986 §5.4.1, against base http://a/b/c/d;p?q.
        let base = "http://a/b/c/d;p?q";
        for (reference, expected) in [
            ("g", "http://a/b/c/g"),
            ("./g", "http://a/b/c/g"),
            ("g/", "http://a/b/c/g/"),
            ("/g", "http://a/g"),
            ("//g", "http://g"),
            ("?y", "http://a/b/c/d;p?y"),
            ("g?y", "http://a/b/c/g?y"),
            ("#s", "http://a/b/c/d;p?q#s"),
            ("g#s", "http://a/b/c/g#s"),
            ("", "http://a/b/c/d;p?q"),
            (".", "http://a/b/c/"),
            ("..", "http://a/b/"),
            ("../g", "http://a/b/g"),
            ("../..", "http://a/"),
            ("../../g", "http://a/g"),
            ("../../../g", "http://a/g"),
            ("/./g", "http://a/g"),
            ("/../g", "http://a/g"),
            ("https://b/x/../y", "https://b/y"),
        ] {
            assert_eq!(resolve(base, reference).as_deref(), Some(expected), "{reference:?}");
        }
        assert_eq!(resolve(base, "file:///etc/passwd"), None);
        assert_eq!(resolve(base, "javascript:alert(1)"), None);
    }

    #[test]
    fn a_redirect_keeps_credentials_in_its_origin_and_drops_a_posts_body() {
        let request = HttpRequest::new(Method::Post, "https://api.example.com/a")
            .header("Authorization", "Bearer t")
            .unwrap()
            .header("Content-Type", "application/json")
            .unwrap()
            .body(b"{}".to_vec());
        let answer = |status, to: &str| {
            HttpResponse::new(status, vec![("Location".into(), to.into())], Vec::new())
        };
        let same = request.redirected(&answer(307, "/b")).unwrap().unwrap();
        assert_eq!(same.url(), "https://api.example.com/b");
        assert_eq!(same.method(), &Method::Post, "307 keeps the method");
        assert!(same.headers().iter().any(|(name, _)| name == "Authorization"));
        let other = request.redirected(&answer(303, "https://cdn.example.com/c")).unwrap().unwrap();
        assert_eq!(other.method(), &Method::Get);
        assert_eq!(other.body_bytes(), b"", "a 303 drops the body");
        assert!(other.headers().is_empty(), "{:?}", other.headers());
        assert!(request.redirected(&answer(302, "http://api.example.com/")).unwrap().is_err());
        assert!(request.redirected(&answer(200, "/b")).is_none());
    }
}
