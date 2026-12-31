//! Following a redirect by [`Redirects::Follow`]'s rules, in one place.
//!
//! [`HttpRequest::redirected`] turns a request and a redirect answer into
//! the next request. A layer that has to check each hop — a scope's
//! origin guard (`L3-F35`) — sends with [`Redirects::Stop`] and follows
//! with it, so every hop passes the check before anything is sent there.

use super::{HttpRequest, HttpResponse, Method, Redirects, ServiceError, is_origin_header};

impl HttpRequest {
    /// Whether `status` is a redirect [`Redirects::Follow`] follows.
    #[must_use]
    pub const fn is_redirect(status: u16) -> bool {
        matches!(status, 301 | 302 | 303 | 307 | 308)
    }

    /// The request that follows `response`, a redirect answering this
    /// request, by [`Redirects::Follow`]'s rules: the `Location` resolved
    /// against this request's URL (RFC 3986 §5.2); never from `https` to
    /// `http`; without the headers for its own origin
    /// ([`is_origin_header`]) when it leaves that ([`same_origin`]); and, for a
    /// `303` or a `301`/`302` answering a `POST`, a `GET` with neither body nor
    /// `Content-*` headers. `None` when `response` is not a redirect or names no
    /// location.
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
            // Not where to: an application's own address may carry a sign-in's code.
            ServiceError::new("a redirect to what is no http or https URL is not followed")
        })?;
        let (from, to) = (scheme_of(&self.url), scheme_of(&url));
        if from.eq_ignore_ascii_case("https") && !to.eq_ignore_ascii_case("https") {
            return Err(ServiceError::new("a redirect from https to http is not followed"));
        }
        let mut next = self.clone();
        let same_origin = same_origin(&self.url, &url);
        next.url = url;
        if !same_origin {
            next.headers.retain(|(name, _)| !is_origin_header(name));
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

/// The origin of absolute `url`: its scheme, host, and port, in lower case
/// and with the port that `http`, `https`, `ws` and `wss` leave out. `None` when it has none, or
/// when its host could be read two ways (one with `user@`, a backslash, or a
/// space before the path): programs differ on which host such a URL names.
///
/// The one reading of an origin, for redirects, grants, and credentials. To
/// compare two, ask [`same_origin`].
#[must_use]
pub fn origin(url: &str) -> Option<(String, String, String)> {
    let (scheme, rest) = split_scheme(url)?;
    let (scheme, rest) = (scheme.to_ascii_lowercase(), rest.strip_prefix("//")?);
    let authority = rest.split(['/', '?', '#']).next()?.to_ascii_lowercase();
    if authority.is_empty() || authority.contains(|c: char| "@\\".contains(c) || c <= ' ') {
        return None;
    }
    // The colons inside an IPv6 literal's brackets are not a port's.
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.contains(']') => (host, port),
        _ => (authority.as_str(), ""),
    };
    let port = match (port, scheme.as_str()) {
        ("", "https" | "wss") => "443",
        ("", "http" | "ws") => "80",
        (port, _) => port,
    };
    Some((scheme.clone(), host.to_owned(), port.to_owned()))
}

/// Whether both URLs have an [`origin`] and it is the same. Two URLs without
/// one say nothing about each other, so comparing two [`origin`]s with `==`
/// is a mistake: `None` equals `None`.
#[must_use]
pub fn same_origin(one: &str, other: &str) -> bool {
    origin(one).is_some_and(|one| origin(other) == Some(one))
}

/// Whether what is sent to `url` can be read on the way: it has a scheme that
/// is not known to encrypt (`https`, `wss` and `mqtts` do), and leads to another
/// machine than this one, or nobody can tell where to ([`origin`]). A path alone
/// has no way of its own, and is no such URL.
///
/// The one rule for whatever says who somebody is: a client that would send
/// that refuses, unless its application said `allow_plain_http`.
#[must_use]
pub fn in_the_clear(url: &str) -> bool {
    // What some programs pass over before a scheme.
    let url = url.trim_start_matches(|c: char| c <= ' ');
    let encrypts = |scheme: &str| {
        ["https", "wss", "mqtts"].iter().any(|known| known.eq_ignore_ascii_case(scheme))
    };
    split_scheme(url).is_some_and(|(scheme, _)| !encrypts(scheme))
        && origin(url).is_none_or(|(_, host, _)| !is_this_machine(&host))
}

/// Whether `host`, as [`origin`] gives it, is this machine, which nothing on
/// the network can read the traffic of.
fn is_this_machine(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host == "[::1]"
        || host.parse::<std::net::Ipv4Addr>().is_ok_and(|address| address.is_loopback())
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
    fn a_redirect_that_is_not_followed_is_not_quoted() {
        let request = HttpRequest::get("https://a/");
        let refused = request.follow(302, "app://signed-in?code=zq-1").unwrap_err();
        assert!(!format!("{refused} {refused:?}").contains("zq-1"), "{refused}");
    }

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

    // L8-F12, L3-F36: one reading of an origin, and none where the host is
    // ambiguous.
    #[test]
    fn an_origin_is_read_one_way_or_not_at_all() {
        let of = |scheme: &str, host: &str, port: &str| {
            Some((scheme.to_owned(), host.to_owned(), port.to_owned()))
        };
        assert_eq!(origin("HTTPS://API.example.com/a?b#c"), of("https", "api.example.com", "443"));
        assert_eq!(origin("https://api.example.com:443"), of("https", "api.example.com", "443"));
        assert_eq!(origin("http://[::1]/"), of("http", "[::1]", "80"));
        assert_eq!(origin("http://[::1]:8080/"), of("http", "[::1]", "8080"));
        assert_eq!(origin("wss://a.example/live"), of("wss", "a.example", "443"));
        assert!(same_origin("ws://a.example", "ws://a.example:80/live"));
        assert!(!same_origin("ws://a.example:443", "wss://a.example"));
        for none in
            ["/a", "api.example.com", "https://", "https:///a", "https://a@b/", "https://a\\b/"]
                .into_iter()
                .chain(["//a/b", "/a?next=https://b/", " https://a/"])
        {
            assert_eq!(origin(none), None, "{none}");
            assert!(!same_origin(none, none), "{none}");
        }
    }

    #[test]
    fn only_what_is_encrypted_or_stays_here_is_not_in_the_clear() {
        for safe in [
            "https://api.example",
            "WSS://api.example/live",
            "http://LOCALHOST:1/",
            "ws://app.localhost",
            "mqtt://127.9.0.1:1883",
            "ws://[::1]:9/live",
            "/a/path",
            "",
        ] {
            assert!(!in_the_clear(safe), "{safe}");
        }
        for plain in [
            "http://api.example",
            " HTTP://api.example",
            "http://localhost.evil.example",
            "http://127.0.0.1.evil.example",
            "http://localhost@evil.example",
            "http:\\\\evil.example",
            "ws://notlocalhost",
            "ws://127.1",
            "ws://0.0.0.0",
            "ws://192.168.0.2",
            "mqtt://[::2]:1883",
            "mqtt://broker.example",
            // Java's reads it as what follows.
            "url:http://api.example",
            "gopher://api.example",
        ] {
            assert!(in_the_clear(plain), "{plain}");
        }
    }

    #[test]
    fn a_redirect_keeps_credentials_only_where_both_hosts_are_known() {
        let kept = |from: &str, to: &str| {
            let request =
                HttpRequest::new(Method::Get, from).header("Authorization", "Bearer t").unwrap();
            let answer =
                HttpResponse::new(307, vec![("Location".into(), to.to_owned())], Vec::new());
            !request.redirected(&answer).unwrap().unwrap().headers().is_empty()
        };
        assert!(kept("https://api.example.com/a", "https://api.example.com:443/b"));
        assert!(!kept("https://api.example.com/a", "https://api.example.com:444/b"));
        assert!(!kept("https://evil.test\\@api.example.com/a", "/b"), "which host is it?");
        // A `Location` with no scheme: `//` names a host, and nothing else
        // does, since the next URL is written out with this one's.
        let base = "https://api.example.com/a";
        for own in ["/\\evil.test/x", "\\\\evil.test/x", "/\t/evil.test/x"] {
            assert!(kept(base, own), "{own:?}");
        }
        for foreign in ["//evil.test/x", "//evil.test\\@api.example.com/", "///evil.test/x"] {
            assert!(!kept(base, foreign), "{foreign:?}");
        }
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

    // The rule `rustnative_data::Endpoint` adds them by.
    #[test]
    fn a_redirect_to_another_host_takes_no_mutations_key_or_owner_along() {
        let request = HttpRequest::new(Method::Post, "https://api.example.com/a")
            .header("Idempotency-Key", "k-1")
            .unwrap()
            .header("x-rn-owner", "alice")
            .unwrap()
            .header("X-RN-Signed-Out", "1")
            .unwrap()
            .header("Accept", "application/json")
            .unwrap();
        let sent = |status, to: &str| {
            let headers = vec![("Location".into(), to.into())];
            let next = request.redirected(&HttpResponse::new(status, headers, Vec::new()));
            next.unwrap()
                .unwrap()
                .headers()
                .iter()
                .map(|(name, _)| name.clone())
                .collect::<Vec<_>>()
        };
        for status in [302, 303, 307, 308] {
            for other in ["https://cdn.example.com/a", "https://api.example.com:8443/a"] {
                assert_eq!(sent(status, other), ["Accept"], "{status} to {other}");
            }
            assert_eq!(sent(status, "/b").len(), 4, "{status} at home");
        }
    }
}
