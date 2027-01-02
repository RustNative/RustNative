//! The client, against servers of the tests' own on this machine.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};

use p256::ecdsa::SigningKey;
use p256::pkcs8::{EncodePrivateKey as _, EncodePublicKey as _};
use tokio_rustls::rustls::crypto::ring;
use tokio_rustls::rustls::pki_types::PrivatePkcs8KeyDer;
use tokio_rustls::rustls::{ServerConfig, ServerConnection, Stream};

use objc2_security::SecPolicy;

use super::*;

fn run<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(future)
}

#[test]
fn a_request_whose_url_is_none_does_not_quote_it() {
    for url in ["https://a:port/?token=zq-1", "file:///etc/hosts?token=zq-1", "token=zq-1", ""] {
        let refused = parse(url).expect_err("no address of a server");
        assert!(!format!("{refused} {refused:?}").contains("zq-1"), "{refused}");
    }
}

#[test]
fn a_request_that_fails_does_not_quote_its_url() {
    // Nobody listens there any more.
    let port = TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a port")
        .port();
    let request = HttpRequest::get(format!("http://127.0.0.1:{port}/?token=zq-1"));
    let error = run(AppleHttp::new().execute(request)).expect_err("nobody answers");
    assert!(!format!("{error} {error:?}").contains("zq-1"), "{error:?}");
    assert!(error.to_string().contains("127.0.0.1"), "{error}");
}

#[test]
fn cookies_made_one_value_are_told_apart() {
    fn all(value: &str) -> Vec<&str> {
        cookies(value).collect()
    }
    let dated = "a=1; Expires=Wed, 21 Oct 2026 07:28:00 GMT; Path=/";
    assert_eq!(all(&format!("{dated}, b=2; Secure,c=3")), [dated, "b=2; Secure", "c=3"]);
    assert_eq!(all("a=x,y; Path=/"), ["a=x,y; Path=/"]);
    assert_eq!(all("a="), ["a="]);
}

#[test]
fn a_request_round_trips_through_a_local_server() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = listener.local_addr().map_or(0, |address| address.port());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("a connection");
        let mut request = Vec::new();
        let mut buffer = [0_u8; 1024];
        while !String::from_utf8_lossy(&request).contains("hello") {
            let read = stream.read(&mut buffer).unwrap_or(0);
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
        }
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best effort: the peer may already have disconnected, and there is no one left to tell"
        )]
        let _ = stream.write_all(b"HTTP/1.1 201 Created\r\nX-Test: yes\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        String::from_utf8_lossy(&request).into_owned()
    });
    let request = HttpRequest::new(Method::Post, format!("http://127.0.0.1:{port}/echo"))
        .header("X-Client", "rustnative")
        .unwrap()
        .body(b"hello".to_vec());
    let response = run(AppleHttp::new().execute(request)).expect("a response");
    assert_eq!(response.status(), 201);
    assert_eq!(response.body_bytes(), b"ok");
    assert!(response.headers().iter().any(|(name, value)| name == "X-Test" && value == "yes"));
    let seen = server.join().unwrap_or_default();
    assert!(seen.starts_with("POST /echo") && seen.contains("X-Client: rustnative"), "{seen}");
}

/// A server answering `count` connections with `answer(port)`, which
/// returns how many requests it read once `count` have connected.
fn serve(
    count: usize,
    answer: impl Fn(u16) -> Vec<u8> + Send + 'static,
) -> (u16, std::thread::JoinHandle<usize>) {
    serve_heard(count, move |port, _| answer(port))
}

/// Reads a request from `stream`, with its body; its head.
fn read_request(stream: &mut TcpStream) -> String {
    let mut request = Vec::new();
    let mut buffer = [0_u8; 4096];
    let mut wanted = None;
    while wanted.is_none_or(|wanted| request.len() < wanted) {
        let read = stream.read(&mut buffer).unwrap_or(0);
        if read == 0 {
            break;
        }
        request.extend_from_slice(&buffer[..read]);
        let end = request.windows(4).position(|window| window == b"\r\n\r\n");
        if let (None, Some(end)) = (wanted, end) {
            let head = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
            let length = head.lines().find_map(|line| line.strip_prefix("content-length: "));
            wanted = Some(end + 4 + length.map_or(0, |it| it.parse().expect("a length")));
        }
    }
    String::from_utf8_lossy(&request).into_owned()
}

/// [`serve`], whose `answer` also gets the request.
fn serve_heard(
    count: usize,
    answer: impl Fn(u16, &str) -> Vec<u8> + Send + 'static,
) -> (u16, std::thread::JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = listener.local_addr().map_or(0, |address| address.port());
    let server = std::thread::spawn(move || {
        let mut seen = 0;
        for _ in 0..count {
            let Ok((mut stream, _)) = listener.accept() else { break };
            let request = read_request(&mut stream);
            if !request.is_empty() {
                seen += 1;
            }
            #[expect(
                clippy::let_underscore_must_use,
                reason = "best effort: the peer may already have disconnected, and there is no one left to tell"
            )]
            let _ = stream.write_all(&answer(port, &request));
        }
        seen
    });
    (port, server)
}

fn finish(port: u16, count: usize, server: std::thread::JoinHandle<usize>) -> usize {
    for _ in 0..count {
        drop(TcpStream::connect(("127.0.0.1", port)));
    }
    server.join().unwrap_or_default()
}

/// The conformance suite's host: the real client, and a server of the
/// test's own on loopback.
struct Loopback {
    port: u16,
}

impl rustnative_conformance::services::ServiceHost for Loopback {
    fn services(&self) -> rustnative_core::Services {
        rustnative_core::Services::default().with_http(Arc::new(AppleHttp::new()))
    }

    fn block_on<F: Future>(&self, future: F) -> F::Output {
        run(future)
    }

    fn http_origin(&self) -> Option<String> {
        Some(format!("http://127.0.0.1:{}", self.port))
    }
}

// L3-F35: the suite every host runs, against the real client.
#[test]
fn the_client_keeps_the_conformance_suites_http_promises() {
    use rustnative_conformance::services::{HTTP_REQUESTS as EXPECTED, http_answer};
    let next = AtomicUsize::new(0);
    let (port, server) = serve(EXPECTED.len(), move |_| {
        let n = next.fetch_add(1, Ordering::Relaxed);
        http_answer(EXPECTED[n]).to_vec()
    });
    let outcome = rustnative_conformance::services::http(&Loopback { port });
    assert_eq!(outcome, rustnative_conformance::services::Outcome::Passed);
    assert_eq!(finish(port, 0, server), EXPECTED.len(), "requests sent");
}

/// `hello`, compressed.
const GZIP: &[u8] = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\xff\xcb\x48\xcd\xc9\xc9\x07\x00\x86\xa6\x10\x36\x05\x00\x00\x00";

/// The client, with the newer of the system's loaders and with the older,
/// which is the only one before macOS 15.4.
fn clients() -> [(&'static str, AppleHttp); 2] {
    let mut older = AppleHttp::new();
    older.bench.classic = true;
    [("newer", AppleHttp::new()), ("older", older)]
}

/// What a request of `method` makes of an answer of these header lines and
/// this body, whose server closes the connection after it, and `says` so.
fn answered(
    http: &AppleHttp,
    method: Method,
    says: bool,
    (status, headers, body): (&str, &str, &[u8]),
) -> Result<Vec<u8>, String> {
    let close = if says { "Connection: close\r\n" } else { "" };
    let mut answer = format!("HTTP/1.1 {status}\r\n{close}{headers}\r\n").into_bytes();
    answer.extend_from_slice(body);
    let (port, server) = serve(1, move |_| answer.clone());
    let request = HttpRequest::new(method, format!("http://127.0.0.1:{port}/"));
    let outcome = run(http.execute(request));
    finish(port, 0, server);
    outcome.map(|response| response.body_bytes().to_vec()).map_err(|error| error.to_string())
}

// Found by the conformance suite: five bytes of a hundred were a whole answer,
// with status 200, where the server closes the connection.
#[test]
fn an_answer_that_breaks_off_is_an_error() {
    let zipped = "Content-Encoding: gzip\r\nContent-Length: 25\r\n";
    let between = ("Transfer-Encoding: chunked\r\n", &b"5\r\nhello\r\n"[..]);
    for (loader, http) in clients() {
        for says in [true, false] {
            for (headers, body) in [
                ("Content-Length: 100\r\n", &b"hello"[..]),
                ("Content-Length: 100\r\n", b""),
                between,
                ("Transfer-Encoding: chunked\r\n", b"a\r\nhello"),
                ("Transfer-Encoding: chunked\r\nContent-Length: 5\r\n", b"5\r\nhello\r\n"),
                (zipped, &GZIP[..21]),
            ] {
                let made = answered(&http, Method::Get, says, ("200 OK", headers, body));
                // What the older loader does not tell; should it ever, this
                // says so.
                let missed = loader == "older" && headers.contains("chunked") && body == between.1;
                let what = format!("{loader}: {headers:?} {body:?}, says so: {says}: {made:?}");
                assert_eq!(made.is_ok(), missed, "{what}");
            }
        }
    }
}

#[test]
fn an_answer_whose_lengths_disagree_is_an_error() {
    for (loader, http) in clients() {
        let answered = |lengths: &[&str]| {
            let named = |length: &&str| format!("Content-Length: {length}\r\n");
            let headers: String = lengths.iter().map(named).collect();
            answered(&http, Method::Get, true, ("200 OK", &headers, b"hello"))
        };
        for lengths in [&["5", "100"][..], &["100", "5"], &["-5"], &["5", "abc"], &["5, 100"]] {
            assert!(answered(lengths).is_err(), "{loader}: {lengths:?}");
        }
        assert_eq!(answered(&["5", "5"]), Ok(b"hello".to_vec()), "{loader}");
    }
}

#[test]
fn an_answer_is_whole_where_its_length_says_nothing_of_a_body() {
    let whole = b"5\r\nhello\r\n0\r\n\r\n";
    let both = ("Transfer-Encoding: chunked\r\nContent-Length: 100\r\n", &whole[..]);
    for (loader, http) in clients() {
        for says in [true, false] {
            for (headers, body) in [
                ("Content-Length: 5\r\n", &b"hello"[..]),
                ("", b"hello"),
                ("Transfer-Encoding: chunked\r\n", whole),
                // The chunks are what counts.
                both,
                // The length is of what was sent, not of what is handed over.
                ("Content-Encoding: gzip\r\nContent-Length: 25\r\n", GZIP),
            ] {
                let made = answered(&http, Method::Get, says, ("200 OK", headers, body));
                let what = format!("{loader}: {headers:?}, says so: {says}: {made:?}");
                // The older loader counts the chunks' bytes as the length, and
                // refuses, which loses nobody a byte.
                if loader == "older" && (headers, body) == both {
                    assert!(made.is_err(), "{what}");
                } else {
                    assert_eq!(made, Ok(b"hello".to_vec()), "{what}");
                }
            }
            for (method, status) in [
                (Method::Head, "200 OK"),
                (Method::Get, "204 No Content"),
                (Method::Get, "304 Not Modified"),
            ] {
                let answer = (status, "Content-Length: 100\r\n", &b""[..]);
                let made = answered(&http, method, says, answer);
                assert_eq!(made, Ok(Vec::new()), "{loader}: {status}, says so: {says}");
            }
        }
    }
}

// The session says a form is sent where a request has a body and no type.
#[test]
fn a_body_goes_out_whole_and_with_no_type_of_the_clients_own() {
    for (loader, http) in clients() {
        let (sent, heard) = std::sync::mpsc::channel();
        let (port, server) = serve_heard(2, move |_, request| {
            sent.send(request.to_ascii_lowercase()).expect("the test waits");
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
        });
        let url = format!("http://127.0.0.1:{port}/");
        let plain = HttpRequest::new(Method::Post, &url).body(b"{}".to_vec());
        let typed = plain.clone().header("Content-Type", "application/json").expect("a header");
        for request in [plain, typed] {
            run(http.execute(request)).expect("an answer");
        }
        finish(port, 0, server);
        let all: Vec<String> = heard.iter().collect();
        assert!(all.iter().all(|it| it.contains("content-length: 2\r\n")), "{loader}: {all:?}");
        assert!(all.iter().all(|it| it.ends_with("\r\n\r\n{}")), "{loader}: {all:?}");
        // The older loader says something in any case; this says nothing.
        let said = all[0].lines().find(|line| line.starts_with("content-type"));
        let wanted = (loader == "older").then_some("content-type: application/octet-stream");
        assert_eq!(said, wanted, "{loader}");
        assert!(all[1].contains("content-type: application/json\r\n"), "{loader}: {all:?}");
    }
}

// The newer loader ended the process, in a queue of its own.
#[test]
fn a_body_goes_with_every_method_that_the_system_sends_one_with() {
    let other = Method::parse("PROPFIND").expect("a verb");
    for (loader, http) in clients() {
        let of = |port: u16, method: &Method| {
            HttpRequest::new(method.clone(), format!("http://127.0.0.1:{port}/"))
                .body(b"body".to_vec())
        };
        for method in [
            Method::Post,
            Method::Put,
            Method::Patch,
            Method::Delete,
            Method::Options,
            other.clone(),
        ] {
            let (port, server) = serve_heard(1, |_, request| {
                let status = if request.ends_with("\r\n\r\nbody") { 200 } else { 400 };
                format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .into()
            });
            let answer = run(http.execute(of(port, &method))).expect("an answer");
            assert_eq!(answer.status(), 200, "{loader}: {method:?}");
            finish(port, 0, server);
        }
        let small = Method::parse("get").expect("a verb");
        for method in [Method::Get, Method::Head, small] {
            let refused = run(http.execute(of(9, &method))).expect_err("the system sends none");
            assert!(refused.to_string().contains(method.as_str()), "{loader}: {refused}");
        }
    }
}

// (One that hangs up at once is lost on the older loader, now and then.)
#[test]
fn an_answer_that_comes_before_the_whole_request_was_read_counts() {
    for (loader, http) in clients() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = listener.local_addr().map_or(0, |address| address.port());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("a connection");
            let mut buffer = [0_u8; 1024];
            let read = stream.read(&mut buffer).expect("the start of the request");
            assert!(read > 0);
            stream
                .write_all(b"HTTP/1.1 413 Too Large\r\nContent-Length: 5\r\nConnection: close\r\n\r\nlarge")
                .expect("the client reads");
            // It is read before the connection is reset.
            std::thread::sleep(std::time::Duration::from_millis(300));
        });
        let request = HttpRequest::new(Method::Post, format!("http://127.0.0.1:{port}/"));
        let request =
            request.body(vec![b'x'; 20_000_000]).timeout(std::time::Duration::from_secs(5));
        let answer = run(http.execute(request));
        server.join().expect("the server");
        let answer = answer.unwrap_or_else(|error| panic!("{loader}: {error}"));
        assert_eq!((answer.status(), answer.body_bytes()), (413, &b"large"[..]), "{loader}");
    }
}

// The system's loaders refuse most of these by themselves; this is for what
// one of them lets through.
#[test]
fn an_answer_says_itself_whether_it_is_whole() {
    let whole = |method: &Method, status, headers: &[(&str, &str)], read, sent| {
        let owned = |(name, value): &(&str, &str)| ((*name).to_owned(), (*value).to_owned());
        let head = HttpResponse::new(status, headers.iter().map(owned).collect(), Vec::new());
        is_whole(method, &head, read, sent).map_err(|error| error.to_string())
    };
    let (get, five) = (Method::Get, ("Content-Length", "5"));
    let zipped = ("Content-Encoding", "gzip");
    assert_eq!(whole(&get, 200, &[five], 5, 5), Ok(()));
    let short = whole(&get, 200, &[five], 4, 4).expect_err("a part");
    assert!(short.contains("4 of its 5 bytes"), "{short}");
    assert_eq!(whole(&get, 200, &[], 5, 5), Ok(()), "it says nothing");
    assert_eq!(whole(&get, 200, &[five, ("Transfer-Encoding", "chunked")], 2, 9), Ok(()));
    assert_eq!(whole(&get, 200, &[five, zipped], 50, 5), Ok(()));
    whole(&get, 200, &[five, zipped], 50, 4).expect_err("a part of what was sent");
    assert_eq!(whole(&Method::Head, 200, &[five], 0, 0), Ok(()));
}

#[test]
fn the_systems_refusal_of_plain_http_says_what_to_do() {
    let error = |code| {
        // SAFETY: no information goes with it.
        unsafe {
            NSError::errorWithDomain_code_userInfo(ns_string!("NSURLErrorDomain"), code, None)
        }
    };
    let refused = failed("host.example", &error(-1022)).to_string();
    assert!(refused.contains("host.example") && refused.contains("Info.plist"), "{refused}");
    let other = failed("host.example", &error(-1004)).to_string();
    assert!(other.contains("-1004") && !other.contains("Info.plist"), "{other}");
}

#[test]
fn nothing_is_kept_from_one_request_to_the_next() {
    let (sent, heard) = std::sync::mpsc::channel();
    let (port, server) = serve_heard(2, move |_, head| {
        sent.send(head.to_ascii_lowercase()).expect("the test waits");
        b"HTTP/1.1 200 OK\r\nSet-Cookie: a=1; Path=/\r\nSet-Cookie: b=2\r\nETag: \"1\"\r\nCache-Control: max-age=600\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
    });
    for _ in 0..2 {
        let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"));
        let answer = run(AppleHttp::new().execute(request)).expect("an answer");
        let cookies = answer.headers().iter().filter(|(name, _)| name == "Set-Cookie");
        assert_eq!(
            cookies.map(|(_, value)| value.as_str()).collect::<Vec<_>>(),
            ["a=1; Path=/", "b=2"]
        );
    }
    assert_eq!(finish(port, 0, server), 2, "each was asked for");
    let heads: Vec<String> = heard.iter().collect();
    assert!(!heads[1].contains("cookie") && !heads[1].contains("if-none-match"), "{heads:?}");
}

#[test]
fn a_requests_own_user_agent_goes_out_alone() {
    let heads = Arc::new(Mutex::new(Vec::new()));
    let heard = Arc::clone(&heads);
    let (port, server) = serve_heard(2, move |_, head| {
        heard.lock().expect("unpoisoned").push(head.to_owned());
        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
    });
    let request = || HttpRequest::new(Method::Get, format!("http://127.0.0.1:{port}/"));
    let own = request().header("user-agent", "Notes/2").expect("a header");
    for request in [request(), own] {
        let outcome = run(AppleHttp::new().execute(request));
        assert_eq!(outcome.map(|response| response.status()).ok(), Some(200));
    }
    finish(port, 0, server);
    let heads = heads.lock().expect("unpoisoned");
    let agents = |head: &str| -> Vec<String> {
        head.lines()
            .filter(|line| line.to_ascii_lowercase().starts_with("user-agent:"))
            .map(|line| line.split_once(':').map_or("", |(_, value)| value).trim().to_owned())
            .collect()
    };
    assert_eq!(agents(&heads[0]), ["RustNative"], "the client's");
    assert_eq!(agents(&heads[1]), ["Notes/2"], "the request's own, once");
}

// L3-F35: as core says, and as the Windows backend does.
#[test]
fn a_post_turned_get_by_a_redirect_carries_no_body_headers() {
    let next = AtomicUsize::new(0);
    let heads = Arc::new(Mutex::new(Vec::new()));
    let heard = Arc::clone(&heads);
    let (port, server) = serve_heard(2, move |port, head| {
        heard.lock().expect("unpoisoned").push(head.to_owned());
        if next.fetch_add(1, Ordering::Relaxed) == 0 {
            format!("HTTP/1.1 303 See Other\r\nLocation: http://127.0.0.1:{port}/done\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
        } else {
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
        }
    });
    let request = HttpRequest::new(Method::Post, format!("http://127.0.0.1:{port}/form"))
        .header("Content-Type", "application/json")
        .expect("a header")
        .body(b"{}".to_vec());
    let outcome = run(AppleHttp::new().execute(request));
    finish(port, 0, server);
    assert_eq!(outcome.map(|response| response.status()).ok(), Some(200));
    let heads = heads.lock().expect("unpoisoned");
    assert!(heads.len() == 2 && heads[1].starts_with("GET /done"), "{heads:?}");
    assert!(!heads[1].to_ascii_lowercase().contains("content-type"), "{heads:?}");
}

#[test]
fn a_request_nobody_waits_for_is_cancelled() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = listener.local_addr().map_or(0, |address| address.port());
    let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"));
    let service = AppleHttp::new();
    let mut waiting = service.execute(request);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(waiting.as_mut().poll(&mut context).is_pending());
    let (mut stream, _) = listener.accept().expect("a connection");
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).expect("a timeout");
    let mut buffer = [0_u8; 1024];
    assert!(stream.read(&mut buffer).expect("a request") > 0);
    drop(waiting);
    // The rest of the request, if any, and then the end.
    while stream.read(&mut buffer).expect("the client hung up in time") > 0 {}
}

#[test]
fn redirects_stop_at_the_limit() {
    // L3-F36
    let (port, server) = serve(8, |port| {
        format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
    });
    let outcome =
        run(AppleHttp::new().execute(HttpRequest::get(format!("http://127.0.0.1:{port}/"))));
    let seen = finish(port, 8, server);
    assert!(seen <= 6 && outcome.is_err(), "{seen} requests: {outcome:?}");
}

#[test]
fn credentials_do_not_follow_a_redirect_to_another_host() {
    // L3-F36 (review I1)
    let foreign = TcpListener::bind("127.0.0.1:0").expect("a port");
    let other = foreign.local_addr().map_or(0, |address| address.port());
    let abroad = std::thread::spawn(move || {
        let Ok((mut stream, _)) = foreign.accept() else { return String::new() };
        let mut request = Vec::new();
        let mut buffer = [0_u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut buffer).unwrap_or(0);
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
        }
        #[expect(
            clippy::let_underscore_must_use,
            reason = "best effort: the peer may already have disconnected, and there is no one left to tell"
        )]
        let _ =
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        String::from_utf8_lossy(&request).into_owned()
    });
    let (port, home) = serve(1, move |_| {
        format!("HTTP/1.1 302 Found\r\nLocation: http://localhost:{other}/foreign\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
    });
    let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"))
        .header("Authorization", "Bearer secret")
        .and_then(|request| request.header("Cookie", "session=secret"))
        .and_then(|request| request.header("X-Kept", "yes"))
        .expect("headers");
    let outcome = run(AppleHttp::new().execute(request));
    let _ = finish(port, 1, home);
    let seen = abroad.join().unwrap_or_default();
    assert_eq!(outcome.map(|response| response.status()).ok(), Some(200), "{seen}");
    assert!(
        seen.contains("/foreign") && seen.to_ascii_lowercase().contains("x-kept: yes"),
        "{seen}"
    );
    assert!(!seen.contains("secret"), "{seen}");
}

#[test]
fn a_response_past_the_limit_fails() {
    // L3-F36
    let (port, server) = serve(1, |_| {
        let mut answer =
            b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n".to_vec();
        answer.extend(std::iter::repeat_n(b'x', 4096));
        answer
    });
    let request = HttpRequest::get(format!("http://127.0.0.1:{port}/")).max_response_bytes(1000);
    let outcome = run(AppleHttp::new().execute(request));
    let _ = finish(port, 1, server);
    assert!(outcome.is_err_and(|error| error.to_string().contains("limit")));
}

// L3-F36: some clocks count no further.
#[test]
fn a_time_limit_longer_than_the_clock_counts_is_not_a_short_one() {
    for limit in [std::time::Duration::from_millis(1 << 32), std::time::Duration::MAX] {
        let (port, server) = serve(1, |_| {
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
        });
        let request = HttpRequest::get(format!("http://127.0.0.1:{port}/")).timeout(limit);
        let outcome = run(AppleHttp::new().execute(request));
        let _ = finish(port, 1, server);
        assert_eq!(outcome.map(|response| response.status()).ok(), Some(200), "{limit:?}");
    }
}

#[test]
fn a_silent_server_times_out() {
    // L3-F36
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = listener.local_addr().map_or(0, |address| address.port());
    let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"))
        .timeout(std::time::Duration::from_millis(500));
    let started = std::time::Instant::now();
    let outcome = run(AppleHttp::new().execute(request));
    assert!(outcome.is_err_and(|error| error.to_string().contains("timed out")));
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    drop(listener);
}

/// Whether this machine reaches `host` at all, in ten seconds an address.
fn reach(host: &str) -> std::io::Result<()> {
    use std::net::{TcpStream, ToSocketAddrs as _};
    let mut outcome = Err(std::io::Error::other("it has no address"));
    for address in host.to_socket_addrs()? {
        outcome = TcpStream::connect_timeout(&address, std::time::Duration::from_secs(10));
        if outcome.is_ok() {
            break;
        }
    }
    outcome.map(drop)
}

#[test]
fn a_pinned_host_is_refused_over_plain_http_and_on_a_mismatch() {
    let pins = CertificatePins::new().pin("example.com", [0; 32], [1; 32]).expect("a host");
    let http = AppleHttp::new().with_pins(pins);
    let outcome = run(http.execute(HttpRequest::get("http://example.com/")));
    assert!(outcome.is_err_and(|error| error.to_string().contains("plain HTTP")));
    // Over TLS the real certificate matches no pin: refused, if this
    // machine can reach the host at all.
    if let Err(error) = reach("example.com:443") {
        eprintln!("not over TLS: example.com is out of reach: {error}");
        return;
    }
    match run(http.execute(HttpRequest::get("https://example.com/"))) {
        Err(error) => assert!(error.to_string().contains("none of its pins"), "{error}"),
        Ok(response) => panic!("a mismatched pin was accepted: {}", response.status()),
    }
    // The key it showed, pinned, is answered, by the system's own judgement.
    let shown = locked(&http.bench.shown).expect("it showed a key");
    let pins = CertificatePins::new().pin("example.com", shown, [1; 32]).expect("a host");
    let answer =
        run(AppleHttp::new().with_pins(pins).execute(HttpRequest::get("https://example.com/")));
    assert_eq!(answer.expect("the pinned key").status(), 200);
}

// L6-F33: a pin named the certificate, which every renewal changes.
#[test]
fn a_pin_names_the_key_of_a_certificate() {
    rustnative_conformance::certificates::key_pins(key_digest);
}

// U44's review A1: a host written another way than its pin was looked up
// as one without pins, and connected to. On the first hop and on a later.
#[test]
fn a_client_with_pins_sends_nothing_to_a_host_it_cannot_look_up() {
    let pins = CertificatePins::new().pin("localhost", [0; 32], [1; 32]).expect("a host");
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    listener.set_nonblocking(true).expect("a port that can be asked");
    let quiet = listener.local_addr().map_or(0, |address| address.port());
    // Either refusal is right, and only a connection is wrong.
    let hosts = ["LOCALHOST.", "127%2E0%2E0%2E1", "\u{ff4c}ocalhost", "localhost\u{3002}", "127.1"];
    for host in hosts {
        let pins = pins.clone().pin("127.0.0.1", [0; 32], [1; 32]).expect("a host");
        let request = HttpRequest::get(format!("http://{host}:{quiet}/"));
        let error = run(AppleHttp::new().with_pins(pins).execute(request));
        let error = error.expect_err(host).to_string();
        assert!(
            ["plain HTTP", "not a plain host", "not an HTTP URL"]
                .iter()
                .any(|why| error.contains(why)),
            "{host}: {error}"
        );
    }
    for host in ["LOCALHOST.", "127.1"] {
        let (port, server) = serve(1, move |_| {
            format!("HTTP/1.1 302 Found\r\nLocation: http://{host}:{quiet}/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
        });
        let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"));
        let outcome = run(AppleHttp::new().with_pins(pins.clone()).execute(request));
        assert_eq!(finish(port, 0, server), 1, "the first hop has no pins");
        assert!(outcome.is_err(), "{host}: {outcome:?}");
    }
    let nobody = listener.accept().map(|_| ()).expect_err("something was sent");
    assert_eq!(nobody.kind(), std::io::ErrorKind::WouldBlock);
}

// Core marks what a redirect leads to `Redirects::Stop`: a client that
// reads the policy from it again follows one redirect only.
#[test]
fn every_redirect_of_a_chain_is_followed() {
    let next = AtomicUsize::new(0);
    let (port, server) = serve(4, move |port| {
        match next.fetch_add(1, Ordering::Relaxed) {
            hop @ 0..3 => format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/{hop}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes(),
            _ => b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        }
    });
    let request = HttpRequest::get(format!("http://127.0.0.1:{port}/"));
    let outcome = run(AppleHttp::new().execute(request));
    let seen = finish(port, 4, server);
    assert_eq!((outcome.map(|response| response.status()).ok(), seen), (Some(200), 4));
}

/// A key of this test's own, made from `number`.
fn key(number: u8) -> SigningKey {
    SigningKey::from_slice(&[number; 32]).expect("a key")
}

fn public(key: &SigningKey) -> Vec<u8> {
    let key = p256::PublicKey::from(key.verifying_key());
    key.to_public_key_der().expect("a public key").as_bytes().to_vec()
}

/// What pins `key`.
fn pin(key: &SigningKey) -> [u8; 32] {
    sha256(&public(key)).expect("a digest")
}

/// A certificate for `localhost` and `key`, in DER.
fn certificate(serial: u8, key: &SigningKey) -> Vec<u8> {
    use p256::ecdsa::signature::Signer as _;
    rustnative_conformance::certificates::certificate("localhost", serial, &public(key), |signed| {
        let signature: p256::ecdsa::Signature = key.sign(signed);
        signature.to_der().as_bytes().to_vec()
    })
}

impl Bench {
    /// What lets the server of `challenge` through, where the certificates
    /// that this client trusts instead of the system's vouch for it.
    pub(super) fn vouched(
        &self,
        challenge: &NSURLAuthenticationChallenge,
    ) -> Option<Retained<NSURLCredential>> {
        use objc2_core_foundation::{CFArray, CFData};
        if self.trusted.is_empty() {
            return None;
        }
        let space = challenge.protectionSpace();
        // SAFETY: as in `Hop::accepts`.
        let trust: *const SecTrust = unsafe { msg_send![&*space, serverTrust] };
        // SAFETY: as in `Hop::accepts`.
        let trust = unsafe { trust.as_ref() }?;
        let certificates = self.trusted.iter().map(|der| {
            // SAFETY: the default allocator, and bytes that are copied.
            unsafe { SecCertificate::with_data(None, &CFData::from_bytes(der)) }
        });
        let certificates: Vec<_> = certificates.collect::<Option<_>>()?;
        let anchors = CFArray::from_retained_objects(&certificates);
        // SAFETY: an array of certificates, as the function asks for.
        let taken = unsafe { trust.set_anchor_certificates(Some(anchors.as_opaque())) };
        // Not the rules for a server's certificate: nobody would give one that
        // is good for thirty years.
        // SAFETY: no requirement, and a policy, as the function asks for.
        let judged = unsafe { trust.set_policies(&SecPolicy::new_basic_x509()) };
        // SAFETY: no error is asked for.
        let trusted =
            taken == 0 && judged == 0 && unsafe { trust.evaluate_with_error(std::ptr::null_mut()) };
        // SAFETY: the method takes a trust object, which it keeps.
        trusted.then(|| unsafe {
            msg_send![NSURLCredential::class(), credentialForTrust: std::ptr::from_ref(trust)]
        })
    }
}

/// A session with the loader and the proxy of `bench`.
pub(super) fn session(bench: &Bench) -> Retained<NSURLSession> {
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSDictionary, NSNumber, ns_string};
    let configuration = configuration(!bench.classic);
    if let Some(port) = bench.proxy {
        let (on, host) = (NSNumber::new_bool(true), ns_string!("127.0.0.1"));
        let port = NSNumber::new_u16(port);
        let values: [&AnyObject; 3] = [&on, host, &port];
        let names = [ns_string!("HTTPSEnable"), ns_string!("HTTPSProxy"), ns_string!("HTTPSPort")];
        let proxy = NSDictionary::<NSString, AnyObject>::from_slices(&names, &values);
        // SAFETY: the names and the kinds of value that `CFProxySupport.h`
        // gives.
        unsafe { configuration.setConnectionProxyDictionary(Some(proxy.cast_unchecked())) };
    }
    NSURLSession::sessionWithConfiguration(&configuration)
}

/// A TLS server that shows `certificate`, for `key`, and answers each request
/// with `204`; its port, and how many bytes of requests it has read.
fn secure(certificate: Vec<u8>, key: &SigningKey) -> (u16, Arc<AtomicUsize>) {
    #[expect(
        deprecated,
        reason = "the note is that it has no post-quantum key exchange; these tests stay on this machine"
    )]
    let provider = Arc::new(ring::default_provider());
    let private = p256::SecretKey::from(key).to_pkcs8_der().expect("a private key");
    let private = PrivatePkcs8KeyDer::from(private.as_bytes().to_vec());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS 1.2 and 1.3")
        .with_no_client_auth()
        .with_single_cert(vec![certificate.into()], private.into())
        .expect("a certificate for the key");
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = listener.local_addr().map_or(0, |address| address.port());
    let heard = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&heard);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (config, count) = (Arc::clone(&config), Arc::clone(&count));
            std::thread::spawn(move || {
                // A client that hangs up ends only its own connection.
                drop(talk(stream, config, &count));
            });
        }
    });
    (port, heard)
}

fn talk(mut tcp: TcpStream, config: Arc<ServerConfig>, count: &AtomicUsize) -> std::io::Result<()> {
    let mut tls = ServerConnection::new(config).expect("a connection");
    let mut tls = Stream::new(&mut tls, &mut tcp);
    let (mut buffer, mut held) = ([0_u8; 4096], Vec::new());
    loop {
        let read = tls.read(&mut buffer)?;
        if read == 0 {
            return Ok(());
        }
        count.fetch_add(read, Ordering::SeqCst);
        held.extend_from_slice(&buffer[..read]);
        if held.ends_with(b"private") {
            held.clear();
            tls.write_all(b"HTTP/1.1 204 No Content\r\n\r\n")?;
        }
    }
}

/// A request with a body to the server at `port`.
fn private(port: u16) -> HttpRequest {
    HttpRequest::new(Method::Post, format!("https://localhost:{port}/")).body(b"private".to_vec())
}

/// A client that trusts `certificates` and those alone.
fn trusting(pins: &CertificatePins, certificates: &[Vec<u8>]) -> AppleHttp {
    let mut http = AppleHttp::new().with_pins(pins.clone());
    http.bench.trusted = Arc::new(certificates.to_vec());
    http
}

// L6-F33: over TLS, against servers whose certificates the client trusts, so
// that the pins alone decide.
#[test]
fn a_renewed_certificate_and_the_backup_keys_are_answered_and_another_keys_hears_nothing() {
    let (current, backup, other) = (key(1), key(2), key(3));
    // (serial number, key, whether its server is to be answered by)
    let shown = [(1, &current, true), (2, &current, true), (1, &backup, true), (1, &other, false)];
    let all: Vec<_> = shown.iter().map(|(serial, key, _)| certificate(*serial, key)).collect();
    let pins = CertificatePins::new()
        .pin("localhost", pin(&current), pin(&backup))
        .expect("two keys of a host");
    for ((serial, key, answered), der) in shown.into_iter().zip(&all) {
        let (port, heard) = secure(der.clone(), key);
        // Unpinned, each is a server like any other.
        let unpinned = run(trusting(&CertificatePins::new(), &all).execute(private(port)));
        assert_eq!(unpinned.expect("it is trusted").status(), 204);
        let before = heard.load(Ordering::SeqCst);
        assert!(before > 0);
        let outcome = run(trusting(&pins, &all).execute(private(port)));
        if answered {
            assert_eq!(outcome.expect("a pinned key").status(), 204, "serial {serial}");
            assert!(heard.load(Ordering::SeqCst) > before);
        } else {
            let error = outcome.expect_err("another key").to_string();
            assert!(error.contains("none of its pins"), "{error}");
            assert_eq!(heard.load(Ordering::SeqCst), before, "bytes of a request");
        }
    }
}

// Review of key-pins: a pin comes on top of the system's own check, and does
// not stand in for it.
#[test]
fn a_pinned_key_does_not_make_a_certificate_trusted() {
    let key = key(4);
    let der = certificate(1, &key);
    let pins = CertificatePins::new().pin("localhost", pin(&key), [0; 32]).expect("a host's keys");
    let (port, heard) = secure(der.clone(), &key);
    let outcome = run(trusting(&pins, &[]).execute(private(port)));
    assert!(outcome.is_err(), "nobody vouches for it: {outcome:?}");
    assert_eq!(heard.load(Ordering::SeqCst), 0, "bytes of a request");
    // It was that alone: the same request, once the client trusts it.
    let outcome = run(trusting(&pins, &[der]).execute(private(port)));
    assert_eq!(outcome.expect("trusted and pinned").status(), 204);
}

// F-42: a proxy's own answer was the pinned host's.
#[test]
fn what_a_proxy_answers_itself_is_not_the_pinned_hosts_answer() {
    let pins = CertificatePins::new().pin("pinned.example", [0; 32], [1; 32]).expect("a host");
    for status in [200, 403, 407, 502, 307] {
        let (port, proxy) = serve(1, move |_| {
            format!("HTTP/1.1 {status} No\r\nLocation: https://other.example/\r\nContent-Length: 5\r\nConnection: close\r\n\r\nproxy").into_bytes()
        });
        for pins in [pins.clone(), CertificatePins::new()] {
            let mut http = AppleHttp::new().with_pins(pins);
            http.bench.proxy = Some(port);
            let request = HttpRequest::get("https://pinned.example/");
            let outcome = run(http.execute(request.timeout(std::time::Duration::from_secs(3))));
            assert!(outcome.is_err(), "{status}: {outcome:?}");
        }
        assert_eq!(finish(port, 0, proxy), 1, "{status}: the proxy was asked");
    }
}

// The system hands over no such answer by itself today; this is for the day
// that it does.
#[test]
fn an_answer_over_a_connection_that_showed_no_pinned_key_is_refused() {
    let hop = Hop::new(Ivars {
        flight: Weak::new(),
        request: HttpRequest::get("https://pinned.example/"),
        host: "pinned.example".to_owned(),
        pins: Some(vec![[0; 32]]),
        heard: Mutex::default(),
        bench: Bench::default(),
    });
    let url = NSURL::URLWithString(ns_string!("https://pinned.example/")).expect("a URL");
    let answer = NSHTTPURLResponse::initWithURL_statusCode_HTTPVersion_headerFields(
        NSHTTPURLResponse::alloc(),
        &url,
        200,
        None,
        None,
    );
    let answer = answer.expect("an answer");
    let Some(Heard::Failed(error)) = hop.ends_with(&answer) else { panic!("it went on") };
    assert!(error.to_string().contains("pinned.example"), "{error}");
    locked(&hop.ivars().heard).checked = true;
    assert!(hop.ends_with(&answer).is_none(), "its key was looked at");
}

// Decided by the client, since a pinned host is one with a certificate.
#[test]
fn a_pinned_hosts_redirect_is_not_followed() {
    let pins = CertificatePins::new().pin("localhost", [0; 32], [1; 32]).expect("a host");
    let hop = |pins: Option<Vec<[u8; 32]>>, checked| {
        let hop = Hop::new(Ivars {
            flight: Weak::new(),
            request: HttpRequest::get("https://localhost/"),
            host: "localhost".to_owned(),
            pins,
            heard: Mutex::new(Hearing { checked, ..Hearing::default() }),
            bench: Bench::default(),
        });
        let (url, _) = parse("https://localhost/").expect("a URL");
        let fields = objc2_foundation::NSDictionary::from_slices(
            &[objc2_foundation::ns_string!("Location")],
            &[objc2_foundation::ns_string!("https://elsewhere.example/")],
        );
        let redirect = NSHTTPURLResponse::initWithURL_statusCode_HTTPVersion_headerFields(
            NSHTTPURLResponse::alloc(),
            &url,
            302,
            None,
            Some(&fields),
        )
        .expect("a response");
        hop.ends_with(&redirect)
    };
    let HostPins::Pinned(digests) = pins.lookup("localhost") else { panic!("it is pinned") };
    assert!(matches!(hop(None, false), Some(Heard::Onward(_))), "an unpinned host's is");
    assert!(hop(Some(digests.clone()), true).is_none(), "it is the answer");
    assert!(matches!(hop(Some(digests), false), Some(Heard::Failed(_))), "nobody was checked");
}

#[test]
fn a_part_of_the_client_that_panics_refuses_the_request() {
    let flight = Flight::start(&HttpRequest::get("https://localhost/"));
    let hop = Hop::new(Ivars {
        flight: Arc::downgrade(&flight),
        request: HttpRequest::get("https://localhost/"),
        host: "localhost".to_owned(),
        pins: None,
        heard: Mutex::default(),
        bench: Bench::default(),
    });
    assert_eq!(hop.guarded(|| -> bool { panic!("the certificate could not be read") }), None);
    assert!(flight.reason().is_some_and(|reason| reason.contains("inside the client")));
}
