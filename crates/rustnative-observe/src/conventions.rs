//! Semantic conventions: the attribute names every span of a kind uses,
//! so a dashboard reads a render, a task, a service call, a request, or a
//! job from any application the same way. HTTP names follow OpenTelemetry's.
//!
//! There is no name here for a URL or a path: both carry tokens and
//! people's names (`/reset/<token>`, `?access_token=`), so a request is
//! described by its route.

/// The request method.
pub const HTTP_METHOD: &str = "http.request.method";
/// The response status.
pub const HTTP_STATUS: &str = "http.response.status_code";
/// The host an outgoing request went to, with its port if the URL names one.
pub const SERVER_ADDRESS: &str = "server.address";
/// The route pattern of an outgoing request, when the caller named it
/// ([`crate::TracedHttp::route`]).
pub const URL_TEMPLATE: &str = "url.template";
/// The route pattern that answered.
pub const HTTP_ROUTE: &str = "http.route";
/// The component a render span rendered.
pub const COMPONENT: &str = "rustnative.component";
/// Why it rendered (or skipped).
pub const RENDER_REASON: &str = "rustnative.render.reason";
/// A task's owner.
pub const TASK_OWNER: &str = "rustnative.task.owner";
/// A service call's service.
pub const SERVICE: &str = "rustnative.service";
/// A job's kind.
pub const JOB_KIND: &str = "rustnative.job.kind";
/// A job's attempt.
pub const JOB_ATTEMPT: &str = "rustnative.job.attempt";

/// The key of an attribute that was left out ([`crate::Tracer::allowing`]).
pub const LEFT_OUT: &str = "rustnative.telemetry.left_out";
/// How many records were lost before they could be exported.
pub const LOST: &str = "rustnative.telemetry.lost";

/// The attributes a [`crate::Tracer`] exports unless it is told of more
/// ([`crate::Tracer::allowing`]). None of them holds text a person typed or
/// saw.
pub const EXPORTED: &[&str] = &[
    HTTP_METHOD,
    HTTP_STATUS,
    SERVER_ADDRESS,
    URL_TEMPLATE,
    HTTP_ROUTE,
    COMPONENT,
    RENDER_REASON,
    TASK_OWNER,
    SERVICE,
    JOB_KIND,
    JOB_ATTEMPT,
    LEFT_OUT,
    LOST,
];

/// The host of an `http` or `https` URL, with its port if it names one:
/// letters, digits, dots, hyphens and underscores, or an address in
/// brackets. None for any other URL, a relative one among them, and none
/// when an `@` comes after the host, in a path (`/@ada`) as well: a password
/// with a `/`, `?` or `#` in it reads as if the name before it were the host.
#[must_use]
pub fn host_of(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let (authority, after) = match rest.find(['/', '\\', '?', '#']) {
        Some(end) => rest.split_at(end),
        None => (rest, ""),
    };
    if after.contains('@') {
        return None;
    }
    let address = authority.rsplit_once('@').map_or(authority, |(_, address)| address);
    let (host, port) = if let Some(rest) = address.strip_prefix('[') {
        let (host, port) = rest.split_once(']')?;
        if !host.bytes().all(|byte| byte.is_ascii_hexdigit() || matches!(byte, b':' | b'.')) {
            return None;
        }
        (host, if port.is_empty() { None } else { Some(port.strip_prefix(':')?) })
    } else {
        let (host, port) =
            address.split_once(':').map_or((address, None), |(host, port)| (host, Some(port)));
        if !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
        {
            return None;
        }
        (host, port)
    };
    let numeric = |port: &str| port.len() <= 5 && port.bytes().all(|byte| byte.is_ascii_digit());
    // No name in the DNS is longer.
    ((1..=253).contains(&host.len()) && port.is_none_or(numeric)).then_some(address)
}

/// `method`, if HTTP defines it; `_OTHER` for an extension, as
/// OpenTelemetry has it: any token can be one.
pub(crate) fn verb(method: &str) -> &'static str {
    const KNOWN: [&str; 9] =
        ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "CONNECT", "TRACE"];
    KNOWN.into_iter().find(|known| *known == method).unwrap_or("_OTHER")
}
