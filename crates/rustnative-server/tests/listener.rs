//! The application's own listener under hostile peers: a connection ceiling,
//! header and body timeouts, and a shutdown that lets the requests in
//! flight finish, each followed by a request the listener still answers.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rustnative_server::app::{After, Outcome};
use rustnative_server::{Security, ServerApp, get};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// What `/huge` answers with, in bytes.
const HUGE: usize = 64 << 20;

fn app(security: Security) -> ServerApp {
    ServerApp::new()
        .security(Security { rate_limit: None, ..security })
        .serve_operations_publicly()
        .route("/ping", get(|| async { "pong" }).public())
        .route("/big", get(|| async { "x".repeat(16 << 20) }).public())
        .route("/huge", get(|| async { "x".repeat(HUGE) }).public())
        .route(
            "/panics",
            get(|| async {
                assert!(!std::hint::black_box(true), "a handler bug");
                "never"
            })
            .public(),
        )
        .upgrade(
            "/upgrade",
            Arc::new(|_, _| {
                assert!(!std::hint::black_box(true), "a bug in an upgrade handler");
                http::Response::new(rustnative_server::Body::from(bytes::Bytes::new()))
            }),
        )
        .route(
            "/stuck",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                "never"
            })
            .public(),
        )
}

async fn listen(security: Security) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(app(security).into_service().serve(listener, std::future::pending()));
    address
}

/// The whole response to a `GET path` on a fresh connection: what arrived
/// before the server closed it, if it did (a connection past the ceiling
/// is reset on Windows).
async fn fetch(address: SocketAddr, path: &str) -> String {
    let mut stream = TcpStream::connect(address).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    let mut response = String::new();
    if stream.write_all(request.as_bytes()).await.is_ok() {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the response read so far is asserted on below"
        )]
        let _ = stream.read_to_string(&mut response).await;
    }
    response
}

/// Whether the server closes `stream` within `within`.
async fn closed_within(stream: &mut TcpStream, within: Duration) -> bool {
    let mut buffer = [0u8; 1024];
    let deadline = Instant::now() + within;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, stream.read(&mut buffer)).await {
            Ok(Ok(0) | Err(_)) => return true,
            Ok(Ok(_)) => {}
            Err(_) => return false,
        }
    }
}

#[tokio::test]
async fn connections_past_the_ceiling_are_closed_and_the_listener_keeps_serving() {
    let address = listen(Security { max_connections: 2, ..Security::default() }).await;
    // Taken in the order they came: these two before the third, however late.
    let held =
        [TcpStream::connect(address).await.unwrap(), TcpStream::connect(address).await.unwrap()];

    let mut third = TcpStream::connect(address).await.unwrap();
    assert!(
        closed_within(&mut third, Duration::from_secs(2)).await,
        "a connection past the ceiling is closed as it arrives"
    );

    drop(held);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream
            .write_all(b"GET /ping HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut response = String::new();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the response read so far is asserted on below"
        )]
        let _ = stream.read_to_string(&mut response).await;
        if response.contains("\r\npong\r\n") {
            break;
        }
        assert!(Instant::now() < deadline, "the freed slots serve again");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_client_that_never_finishes_its_headers_is_cut_off() {
    let address =
        listen(Security { header_timeout: Duration::from_millis(200), ..Security::default() })
            .await;
    let mut slow = TcpStream::connect(address).await.unwrap();
    slow.write_all(b"GET /ping HTTP/1.1\r\nHost: te").await.unwrap();
    assert!(closed_within(&mut slow, Duration::from_secs(3)).await, "the header timeout applies");
    assert!(fetch(address, "/ping").await.contains("\r\npong\r\n"));
}

#[tokio::test]
async fn a_body_slower_than_its_deadline_is_refused() {
    let address =
        listen(Security { body_timeout: Duration::from_millis(200), ..Security::default() }).await;
    let mut slow = TcpStream::connect(address).await.unwrap();
    slow.write_all(
        b"POST /ping HTTP/1.1\r\nHost: test\r\nContent-Length: 100\r\nConnection: close\r\n\r\nonly ten b",
    )
    .await
    .unwrap();
    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(3), slow.read_to_string(&mut response))
        .await
        .expect("the body deadline answers")
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 408"), "{response}");
    assert!(fetch(address, "/ping").await.contains("\r\npong\r\n"));
}

/// How long the shutdown tests wait for what is to come: only for a failure
/// to end them, below `Security::handler_timeout`.
const LONG: Duration = Duration::from_secs(30);

/// A server with a request in flight: `/held` tells that it has it, and answers
/// `done` when it is let.
struct InFlight {
    address: SocketAddr,
    stop: tokio::sync::oneshot::Sender<()>,
    /// Told as `serve` hears of the shutdown.
    stopping: tokio::sync::oneshot::Receiver<()>,
    answer: Arc<tokio::sync::Notify>,
    response: tokio::task::JoinHandle<String>,
    served: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl InFlight {
    async fn start(shutdown_grace: Duration) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (taken, answer) = <(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>::default();
        let held = {
            let (taken, answer) = (Arc::clone(&taken), Arc::clone(&answer));
            move || {
                let (taken, answer) = (Arc::clone(&taken), Arc::clone(&answer));
                async move {
                    taken.notify_one();
                    answer.notified().await;
                    "done"
                }
            }
        };
        let service = app(Security { shutdown_grace, ..Security::default() })
            .route("/held", get(held).public())
            .into_service();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let (noticed, stopping) = tokio::sync::oneshot::channel::<()>();
        let served = tokio::spawn(service.serve(listener, async move {
            stopped.await.expect("the test stops it");
            noticed.send(()).expect("the test hears of it");
        }));
        let response = tokio::spawn(fetch(address, "/held"));
        tokio::time::timeout(LONG, taken.notified()).await.expect("the handler has the request");
        Self { address, stop, stopping, answer, response, served }
    }
}

// That the request was in flight, and `serve` still waiting for it, was left to
// 100 ms each, which a stalled disk outlasted. What happens decides now: the handler answers only once `serve` has begun to stop, so one that
// stops at once has cut it off.
#[tokio::test]
async fn shutdown_lets_requests_in_flight_finish_then_stops_accepting() {
    let InFlight { address, stop, stopping, answer, response, served } =
        InFlight::start(LONG * 2).await;
    stop.send(()).unwrap();
    tokio::time::timeout(LONG, stopping).await.expect("serve hears of the shutdown").unwrap();
    assert!(!served.is_finished(), "serve waits for the request in flight");
    answer.notify_one();

    let response = tokio::time::timeout(LONG, response)
        .await
        .expect("the request in flight finishes")
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response:?}");
    assert!(response.contains("\r\ndone\r\n"), "{response:?}");
    tokio::time::timeout(LONG, served)
        .await
        .expect("serve returns once the request has finished")
        .unwrap()
        .unwrap();
    assert!(TcpStream::connect(address).await.is_err(), "nothing is accepted after shutdown");
}

#[tokio::test]
async fn shutdown_waits_for_requests_in_flight_only_as_long_as_its_grace() {
    let grace = Duration::from_millis(200);
    let InFlight { stop, stopping, answer, response, served, .. } = InFlight::start(grace).await;
    let started = Instant::now();
    stop.send(()).unwrap();
    tokio::time::timeout(LONG, stopping).await.expect("serve hears of the shutdown").unwrap();
    // The handler is never let answer: nothing but the grace ends the wait.
    tokio::time::timeout(LONG, served)
        .await
        .expect("serve returns after its grace")
        .unwrap()
        .unwrap();
    assert!(started.elapsed() >= grace, "it waited: {:?}", started.elapsed());
    let response = tokio::time::timeout(LONG, response).await.expect("it is cut off").unwrap();
    assert_eq!(response, "", "nobody answered");
    drop(answer);
}

// L9-F43 (refuted; kept as the guard): quiet keep-alive connections, each
// after one complete request, hold every slot; hyper's header deadline for
// the next request gives them back, so a new client is served within it.
#[tokio::test]
async fn idle_kept_alive_connections_give_their_slots_back() {
    let timeout = Duration::from_millis(500);
    let address =
        listen(Security { max_connections: 4, header_timeout: timeout, ..Security::default() })
            .await;
    let mut held = Vec::new();
    for _ in 0..4 {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(b"GET /ping HTTP/1.1\r\nHost: test\r\n\r\n").await.unwrap();
        let mut buffer = [0u8; 1024];
        let read = stream.read(&mut buffer).await.unwrap();
        assert!(String::from_utf8_lossy(&buffer[..read]).contains("pong"));
        held.push(stream);
    }
    let started = Instant::now();
    for stream in &mut held {
        assert!(
            closed_within(stream, timeout * 4).await,
            "an idle kept-alive connection is closed"
        );
    }
    let deadline = started + timeout * 4;
    loop {
        if fetch(address, "/ping").await.contains("\r\npong\r\n") {
            break;
        }
        assert!(Instant::now() < deadline, "a new client is served within the idle timeout");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(held);
}

// L9-F43 guard: the header deadline is for the whole head, not for each
// byte.
#[tokio::test]
async fn headers_sent_a_byte_at_a_time_still_meet_one_deadline() {
    let timeout = Duration::from_millis(500);
    let address = listen(Security { header_timeout: timeout, ..Security::default() }).await;
    let mut slow = TcpStream::connect(address).await.unwrap();
    let started = Instant::now();
    let trickle = async {
        for byte in b"GET /ping HTTP/1.1\r\nHost: test\r\nX-Pad: aaaaaaaaaaaaaaaaaaaaaaa" {
            if slow.write_all(&[*byte]).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    #[expect(
        clippy::let_underscore_must_use,
        reason = "the test only waits for the work to settle; whether it finished in time is checked after"
    )]
    let _ = tokio::time::timeout(Duration::from_secs(10), trickle).await;
    assert!(
        started.elapsed() < timeout * 4,
        "cut off at the header deadline: {:?}",
        started.elapsed()
    );
}

// L9-F43: a client that asks for a large response and never reads it
// stalls the server's write (its receive buffer is made small, so the
// response cannot fit the buffers on any system); the write deadline gives
// that slot back too.
#[tokio::test]
async fn a_client_that_never_reads_its_response_gives_its_slot_back() {
    let timeout = Duration::from_millis(500);
    let address =
        listen(Security { max_connections: 2, header_timeout: timeout, ..Security::default() })
            .await;
    let mut held = Vec::new();
    for _ in 0..2 {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(4096).unwrap();
        let mut stream = socket.connect(address).await.unwrap();
        stream.write_all(b"GET /big HTTP/1.1\r\nHost: test\r\n\r\n").await.unwrap();
        held.push(stream);
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let deadline = Instant::now() + timeout * 6;
    loop {
        let served =
            tokio::time::timeout(Duration::from_millis(500), fetch(address, "/ping")).await;
        if served.is_ok_and(|response| response.contains("\r\npong\r\n")) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "a new client is served once the stalled writes are cut off"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(held);
}

// L9-F43: a client that keeps reading its response, but below
// `min_send_rate`, is cut off too, and its slot serves another client. Windows
// takes a write whole for a client that has not read it, and the slot comes
// free then too: what the client gets in the end tells the two apart.
#[tokio::test]
async fn a_client_that_reads_too_slowly_gives_its_slot_back() {
    let timeout = Duration::from_millis(500);
    let address = listen(Security {
        max_connections: 1,
        header_timeout: timeout,
        // 32 MiB a window: far above what the reader takes.
        min_send_rate: 64 * 1024 * 1024,
        ..Security::default()
    })
    .await;
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(4096).unwrap();
    let mut slow = socket.connect(address).await.unwrap();
    slow.write_all(b"GET /huge HTTP/1.1\r\nHost: test\r\n\r\n").await.unwrap();
    // A few MB a second: well under the floor, but fast enough that no
    // single wait of the server's lasts the window, so a deadline on each
    // wait alone would never cut it off; the 64 MiB take many seconds.
    let served = Arc::new(AtomicBool::new(false));
    let trickle = tokio::spawn({
        let served = Arc::clone(&served);
        async move {
            let (mut buffer, mut got) = ([0u8; 8192], 0);
            loop {
                match slow.read(&mut buffer).await {
                    Ok(0) | Err(_) => return got,
                    Ok(more) => got += more,
                }
                // Once the slot is free, only what is left of it counts.
                if !served.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }
        }
    });
    let deadline = Instant::now() + timeout * 6;
    loop {
        let answer =
            tokio::time::timeout(Duration::from_millis(500), fetch(address, "/ping")).await;
        if answer.is_ok_and(|response| response.contains("\r\npong\r\n")) {
            break;
        }
        assert!(Instant::now() < deadline, "the slow reader is cut off and its slot freed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    served.store(true, Ordering::SeqCst);
    let got = tokio::time::timeout(Duration::from_secs(30), trickle).await;
    let got = got.expect("the connection ends").unwrap();
    assert!(got < HUGE, "it got all {got} bytes and was not cut off");
}

// L9-F8: a handler that panics is a 500, not a reset connection, and one
// slower than its deadline is a 503.
#[tokio::test]
async fn a_panicking_or_stuck_handler_is_answered() {
    let address =
        listen(Security { handler_timeout: Duration::from_millis(300), ..Security::default() })
            .await;
    let response = fetch(address, "/panics").await;
    assert!(response.starts_with("HTTP/1.1 500"), "{response}");
    let started = Instant::now();
    let response = fetch(address, "/stuck").await;
    assert!(response.starts_with("HTTP/1.1 503"), "{response}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(fetch(address, "/ping").await.contains("pong"));
}

// L9-F8: and so is a handler of a protocol upgrade, which had no guard.
#[tokio::test]
async fn a_panicking_upgrade_handler_is_answered() {
    let told = Arc::new(std::sync::Mutex::new(Vec::new()));
    let after: After = Arc::new({
        let told = Arc::clone(&told);
        move |request, _| told.lock().unwrap().push(request.outcome())
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = app(Security::default()).after(after).into_service();
    tokio::spawn(service.serve(listener, std::future::pending()));
    let response = fetch(address, "/upgrade").await;
    assert!(response.starts_with("HTTP/1.1 500"), "{response:?}");
    assert!(response.contains("x-content-type-options: nosniff"), "{response}");
    assert!(!response.contains("a bug"), "it says nothing of the inside: {response}");
    assert_eq!(*told.lock().unwrap(), [Some(Outcome::Interrupted)], "not a refusal");
    assert!(fetch(address, "/ping").await.contains("pong"));
}

// Requests on the application's own listener count in its metrics.
#[tokio::test]
async fn listener_requests_count_in_the_metrics() {
    let address = listen(Security::default()).await;
    assert!(fetch(address, "/ping").await.contains("pong"));
    let metrics = fetch(address, "/metrics").await;
    let total =
        metrics.lines().find_map(|line| line.strip_prefix("http_requests_total ")).map(str::trim);
    assert_eq!(total, Some("1"), "{metrics}");
}
