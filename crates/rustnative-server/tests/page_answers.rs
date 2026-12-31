//! What a handler says around its page reaches the person: the status, the
//! cookies, a content policy, headers of the application's own. For a page
//! rendered whole, streamed, and partially prerendered.

#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs, reason = "tests")]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use rustnative_core::{Component, Event, Node};
use rustnative_server::{
    AppService, CspNonce, IntoResponse, Json, RequestContext, Response, Security, ServerApp,
    ServerError, get,
};
use rustnative_web::{Head, Page, Strategy};

/// Shows what it is given.
struct Shows(String);

impl Component for Shows {
    type Props = String;
    type Message = ();
    fn new(what: String) -> Self {
        Self(what)
    }
    fn props(&self) -> &String {
        &self.0
    }
    fn set_props(&mut self, what: String) {
        self.0 = what;
    }
    fn view(&self) -> Node {
        assert!(self.0 != "nothing", "a page that does not render");
        Node::label("shows", format!("Hello {}.", self.0))
    }
    fn update(&mut self, _: Event) {}
}

/// The headers beside `Cache-Control` that let a cache keep an answer.
const OTHERS_THAT_SHARE: [&str; 6] = [
    "cdn-cache-control",
    "x-of-a-cdn-cache-control",
    "surrogate-control",
    "edge-control",
    "x-accel-expires",
    "expires",
];

const WAYS: [&str; 3] = ["whole", "streamed", "partial"];

/// A page that shows `what`, rendered in one of the [`WAYS`].
fn page(way: &str, what: &str) -> Page {
    let page = Page::new::<Shows>(Head::new("Shows", "A page."), what.to_owned());
    match way {
        "whole" => page,
        "streamed" => page.strategy(Strategy::Streamed),
        _ => page.partial(),
    }
}

/// `answer` with `headers` added.
fn with(answer: impl IntoResponse, headers: &[(&'static str, &str)]) -> Response {
    let mut response = answer.into_response();
    for (name, value) in headers {
        let (name, value) = (HeaderName::from_static(name), HeaderValue::from_str(value).unwrap());
        response.headers_mut().append(name, value);
    }
    response
}

/// Without the rate limit of 120 requests a minute from one address.
fn app() -> ServerApp {
    ServerApp::new().security(Security { rate_limit: None, ..Security::default() })
}

/// The answer to `method path` as a listener sends it, its body read to the
/// end.
async fn ask(service: &AppService, method: Method, path: &str) -> (StatusCode, HeaderMap, String) {
    let request = http::Request::builder().method(method).uri(path);
    let request = request.body(http_body_util::Full::new(Bytes::new())).unwrap();
    let response = tower_service::Service::call(&mut service.clone(), request).await.unwrap();
    let (parts, body) = response.into_parts();
    let body = http_body_util::BodyExt::collect(body).await.unwrap().to_bytes();
    (parts.status, parts.headers, String::from_utf8(body.to_vec()).unwrap())
}

fn all<'a>(headers: &'a HeaderMap, name: &str) -> Vec<&'a str> {
    headers.get_all(name).iter().map(|value| value.to_str().unwrap()).collect()
}

/// The visitors so far: each is given the next number.
fn next() -> usize {
    static VISITORS: AtomicUsize = AtomicUsize::new(1);
    VISITORS.fetch_add(1, Ordering::Relaxed)
}

// Its answer was dropped for a new one when the page was rendered: the person
// got `200`, no cookie, and the framework's policy, and nothing said so.
#[tokio::test]
async fn what_a_handler_says_around_its_page_reaches_the_person() {
    for way in WAYS {
        let around = move |CspNonce(nonce): CspNonce| async move {
            let policy = format!("default-src 'none'; style-src 'nonce-{nonce}'");
            let headers = [
                ("set-cookie", "cart=7; Path=/"),
                ("set-cookie", "theme=dark; Path=/"),
                ("content-security-policy", &*policy),
                ("x-of-the-application", "its own"),
                // The page's to say, of a body that is not made yet.
                ("content-type", "text/plain"),
                ("content-length", "3"),
                ("content-encoding", "gzip"),
                ("cache-control", "public, max-age=60"),
                // What caches in front of the server put above that.
                ("cdn-cache-control", "public, max-age=60"),
                ("x-of-a-cdn-cache-control", "max-age=60"),
                ("surrogate-control", "max-age=60"),
                ("edge-control", "max-age=60"),
                ("x-accel-expires", "60"),
                ("expires", "Thu, 31 Dec 2099 23:59:59 GMT"),
                ("x-rn-offline", "keep"),
            ];
            with((StatusCode::FORBIDDEN, page(way, "ada")), &headers)
        };
        let service = app()
            .route("/", get(around).public())
            .route("/lost", get(move || async move { page(way, "ada").status(404) }).public())
            .route("/plain", get(move || async move { page(way, "ada") }).public())
            .into_service();
        let (status, headers, body) = ask(&service, Method::GET, "/").await;
        assert_eq!(status, 403, "{way}");
        assert!(body.contains("Hello ada.") && body.ends_with("</html>"), "{way}: {body}");
        let cookies = all(&headers, "set-cookie");
        assert_eq!(cookies[..2], ["cart=7; Path=/", "theme=dark; Path=/"], "{way}");
        assert!(cookies.len() == 3 && cookies[2].contains("csrf"), "{way}: {cookies:?}");
        // One policy, and the nonce in it is the page's.
        let [policy] = all(&headers, "content-security-policy")[..] else {
            panic!("{way}: {headers:?}")
        };
        let nonce = policy.strip_prefix("default-src 'none'; style-src 'nonce-").unwrap();
        let nonce = nonce.strip_suffix('\'').unwrap();
        assert!(
            body.contains(&format!("<style data-rn nonce=\"{nonce}\"")),
            "{way}: {policy}: {body}"
        );
        assert_eq!(all(&headers, "x-of-the-application"), ["its own"], "{way}");
        // The framework's other headers are there as on any page.
        assert_eq!(all(&headers, "x-content-type-options"), ["nosniff"], "{way}");
        assert_eq!(all(&headers, "content-type"), ["text/html; charset=utf-8"], "{way}");
        assert_eq!(all(&headers, "cache-control"), ["no-store"], "{way}");
        let the_pages = ["content-length", "content-encoding", "x-rn-offline"];
        for name in the_pages.into_iter().chain(OTHERS_THAT_SHARE) {
            assert!(!headers.contains_key(name), "{way}: {name}: {headers:?}");
        }

        assert_eq!(ask(&service, Method::GET, "/lost").await.0, 404, "{way}: the page's own");
        let (status, headers, _) = ask(&service, Method::GET, "/plain").await;
        assert_eq!((status, all(&headers, "x-rn-offline")), (StatusCode::OK, vec!["keep"]));
    }
}

// The framework's own policy is for an answer that has none.
#[tokio::test]
async fn a_handlers_policy_and_that_of_after_middleware_are_both_held_to() {
    let own =
        || async { with(page("whole", "ada"), &[("content-security-policy", "img-src 'none'")]) };
    let after = |_: &RequestContext, response: &mut Response| {
        let policy = HeaderValue::from_static("object-src 'none'");
        response.headers_mut().append("content-security-policy", policy);
    };
    let service = app().after(Arc::new(after)).route("/", get(own).public()).into_service();
    let (_, headers, _) = ask(&service, Method::GET, "/").await;
    let policies = all(&headers, "content-security-policy");
    assert_eq!(policies, ["img-src 'none'", "object-src 'none'"]);
}

// The shell of a partially prerendered page answers everybody who asks for its
// address, and the browser's worker keeps a page for whoever is there next.
#[tokio::test]
async fn an_answer_with_a_cookie_is_kept_for_nobody_else() {
    for way in WAYS {
        // It reads nothing of the request, and still each answer is one
        // person's: a new visitor's name.
        let begins = move || async move {
            let name = format!("visitor-{}", next());
            let headers = [("set-cookie", &*format!("name={name}")), ("x-visitor", &name)];
            with(page(way, &name), &headers)
        };
        let service = app()
            .route("/", get(begins).public().cached(&["visitors"], Duration::from_secs(60)))
            .into_service();
        let mut before = String::new();
        for _ in 0..2 {
            let (status, headers, body) = ask(&service, Method::GET, "/").await;
            assert_eq!(status, 200, "{way}");
            let [name] = all(&headers, "x-visitor")[..] else { panic!("{way}: {headers:?}") };
            assert_ne!(name, before, "{way}: the one before's");
            assert!(all(&headers, "set-cookie").contains(&&*format!("name={name}")), "{way}");
            assert!(body.contains(&format!("Hello {name}.")), "{way}: {name}: {body}");
            assert!(!headers.contains_key("x-rn-offline"), "{way}: kept on the device");
            name.clone_into(&mut before);
        }
    }
}

// The shell stays, and what is around it is each answer's own.
#[tokio::test]
async fn a_kept_shell_brings_nobody_the_headers_of_the_one_before() {
    let shell = || async {
        let visitor = next().to_string();
        with(page("partial", &visitor), &[("x-visitor", &visitor)])
    };
    // A refusal at the same address, and then the page.
    let refuses = || async {
        static CAME: AtomicUsize = AtomicUsize::new(0);
        match CAME.fetch_add(1, Ordering::Relaxed) {
            1 => page("partial", "ada").into_response(),
            _ => (StatusCode::FORBIDDEN, page("partial", "nobody")).into_response(),
        }
    };
    let service = app()
        .route("/", get(shell).public())
        .route("/refuses", get(refuses).public())
        .into_service();
    let (_, first, shown) = ask(&service, Method::GET, "/").await;
    let (_, second, again) = ask(&service, Method::GET, "/").await;
    let greets =
        |body: &str| body.split("Hello ").nth(1).unwrap().split('.').next().unwrap().to_owned();
    assert_eq!(greets(&shown), greets(&again), "the shell is kept");
    assert_ne!(first["x-visitor"], second["x-visitor"]);

    for (status, shows) in [(403, "nobody"), (200, "ada"), (403, "nobody")] {
        let (is, _, body) = ask(&service, Method::GET, "/refuses").await;
        assert_eq!((is.as_u16(), &*greets(&body)), (status, shows));
    }
}

// An error is rendered again, for what the client takes, and lost the same.
#[tokio::test]
async fn what_a_handler_says_around_an_error_reaches_the_person() {
    let failed = || Err::<&str, _>(ServerError::not_found());
    // A JSON object's keys are strings.
    let unmade = || Json(BTreeMap::from([((1, 2), 3)]));
    let headers = [
        ("www-authenticate", "Bearer"),
        ("set-cookie", "sid=; Max-Age=0"),
        ("set-cookie", "hint=; Max-Age=0"),
        ("content-length", "3"),
    ];
    let page_that_fails = move || async move {
        let page = with(page("whole", "nothing"), &headers);
        with(page, &[("cache-control", "public, max-age=60")])
    };
    let service = app()
        .route(
            "/error",
            get(move || async move { with(ServerError::unauthorized(), &headers) }).public(),
        )
        .route(
            "/status",
            get(|| async {
                (StatusCode::BAD_GATEWAY, ServerError::internal("the password is zq-1"))
            })
            .public(),
        )
        .route("/page", get(page_that_fails).public())
        // What was to be sent with a success, and is none.
        .route("/failed", get(move || async move { (StatusCode::CREATED, failed()) }).public())
        .route("/unmade", get(move || async move { (StatusCode::ACCEPTED, unmade()) }).public())
        .into_service();
    for (path, status) in [("/error", 401), ("/page", 500)] {
        for accept in ["text/html", "application/json"] {
            let request = http::Request::get(path).header("accept", accept);
            let answer = service.handle(request.body(Bytes::new()).unwrap(), None).await;
            assert_eq!(answer.status(), status, "{path}");
            assert_eq!(all(answer.headers(), "www-authenticate"), ["Bearer"], "{path}");
            let cookies = all(answer.headers(), "set-cookie");
            assert_eq!(cookies[..2], ["sid=; Max-Age=0", "hint=; Max-Age=0"], "{path}");
            for name in ["content-length", "cache-control"] {
                let value = answer.headers().get(name);
                assert!(value.is_none_or(|value| value == "no-store"), "{path}: {name}: {value:?}");
            }
            let [kind] = all(answer.headers(), "content-type")[..] else { panic!("{path}") };
            assert!(kind.starts_with(accept), "{path}: {kind}");
        }
    }
    let (status, _, body) = ask(&service, Method::GET, "/status").await;
    assert_eq!(status, 502);
    assert!(!body.contains("zq-1"), "{body}");
    assert_eq!(ask(&service, Method::GET, "/failed").await.0, 404);
    assert_eq!(ask(&service, Method::GET, "/unmade").await.0, 500);
}

// The status the handler set is a success, and the page is none: kept as one, it
// would fail for everybody until the cache lets it go.
#[tokio::test]
async fn a_page_that_failed_once_is_not_kept_as_a_success() {
    let recovers = || async {
        static CAME: AtomicUsize = AtomicUsize::new(0);
        let shows = if CAME.fetch_add(1, Ordering::Relaxed) == 0 { "nothing" } else { "ada" };
        page("whole", shows)
    };
    let kept = get(recovers).public().cached(&["pages"], Duration::from_secs(60));
    let service = app().route("/", kept).into_service();
    assert_eq!(ask(&service, Method::GET, "/").await.0, 500);
    let (status, _, body) = ask(&service, Method::GET, "/").await;
    assert_eq!(status, 200);
    assert!(body.contains("Hello ada."), "{body}");
}

// The handler may have said it of what did not come about: `403` for one person
// is not the answer for the next.
#[tokio::test]
async fn an_error_is_not_sent_as_one_that_others_may_have() {
    let public = [("cache-control", "public, max-age=60")];
    let mut every = public.to_vec();
    every.extend(OTHERS_THAT_SHARE.map(|name| (name, "max-age=60")));
    let private = [("cache-control", "private, max-age=5"), ("cdn-cache-control", "public")];
    // A JSON object's keys are strings.
    let unmade = || Json(BTreeMap::from([((1, 2), 3)]));
    let service = app()
        .route(
            "/forbidden",
            get(move || async move { with(ServerError::forbidden(), &public) }).public(),
        )
        .route(
            "/missing",
            get(move || {
                let every = every.clone();
                async move { with(ServerError::not_found(), &every) }
            })
            .public(),
        )
        .route("/unmade", get(move || async move { with(unmade(), &public) }).public())
        .route(
            "/asks-first",
            get(|| async { with(ServerError::not_found(), &[("cache-control", "no-cache")]) })
                .public(),
        )
        .route(
            "/private",
            get(move || async move { with(ServerError::not_found(), &private) }).public(),
        )
        .into_service();
    for (path, status, keeps) in [
        ("/forbidden", 403, "no-store"),
        ("/missing", 404, "no-store"),
        ("/unmade", 500, "no-store"),
        ("/asks-first", 404, "no-store"),
        // That forbids it as well, and is the handler's.
        ("/private", 404, "private, max-age=5"),
    ] {
        let (is, headers, _) = ask(&service, Method::GET, path).await;
        assert_eq!(
            (is.as_u16(), &*all(&headers, "cache-control")),
            (status, &[keeps][..]),
            "{path}"
        );
        for name in OTHERS_THAT_SHARE {
            assert!(!headers.contains_key(name), "{path}: {name}: {headers:?}");
        }
    }
}

// Sent with the error's own status, it was kept by the one the handler set.
#[tokio::test]
async fn an_error_with_the_status_of_a_success_is_not_kept() {
    let recovers = || async {
        static CAME: AtomicUsize = AtomicUsize::new(0);
        let first = CAME.fetch_add(1, Ordering::Relaxed) == 0;
        (StatusCode::CREATED, if first { Err(ServerError::not_found()) } else { Ok("there") })
    };
    let kept = get(recovers).public().cached(&["things"], Duration::from_secs(60));
    let service = app().route("/", kept).into_service();
    assert_eq!(ask(&service, Method::GET, "/").await.0, 404);
    for _ in 0..2 {
        let (status, _, body) = ask(&service, Method::GET, "/").await;
        assert_eq!((status, &*body), (StatusCode::CREATED, "there"));
    }
}
