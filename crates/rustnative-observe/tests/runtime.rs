//! On real runtimes: the documented executor runs a client over Tokio's own
//! sockets, the exporter may be let go of in async code (the U48 review's M3
//! and M4), and a request the server cuts off has a span that says so (M8).
//! Every socket here is on the loopback interface.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in a test is the test failing"
)]

use std::future::pending;
use std::io::{Read as _, Write as _};
use std::sync::Arc;
use std::time::Duration;

use rustnative_core::{HttpRequest, HttpResponse, HttpService, ServiceError, TokioExecutor};
use rustnative_observe::memory::MemoryExporter;
use rustnative_observe::server::{Caller, middleware};
use rustnative_observe::{OtlpExporter, Telemetry, Tracer};
use rustnative_server::{Security, ServerApp, get};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

/// The least a client over Tokio's sockets does.
struct Sockets(std::net::SocketAddr);

#[async_trait::async_trait]
impl HttpService for Sockets {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, ServiceError> {
        let failed = |error: std::io::Error| ServiceError::new(error.to_string());
        let mut stream = TcpStream::connect(self.0).await.map_err(failed)?;
        stream.write_all(request.body_bytes()).await.map_err(failed)?;
        stream.shutdown().await.map_err(failed)?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.map_err(failed)?;
        let status = answer.parse().map_err(|_| ServiceError::new("not a status"))?;
        Ok(HttpResponse::new(status, Vec::new(), Vec::new()))
    }
}

#[tokio::test]
async fn the_frameworks_executor_runs_a_client_over_tokios_sockets() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let collector = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut body = String::new();
        stream.read_to_string(&mut body).unwrap();
        stream.write_all(b"200").unwrap();
        body
    });

    let telemetry = Telemetry::granted();
    let executor = Arc::new(TokioExecutor::dedicated(1));
    let http = Arc::new(Sockets(address));
    let otlp = OtlpExporter::new(http, "http://collector", &telemetry, executor, 10);
    let tracer = Tracer::new("app", &telemetry, vec![Box::new(otlp.clone())]);
    drop(tracer.span("over a socket", None));
    let flushed = otlp.flush(Duration::from_secs(10)).await;
    assert!(flushed.is_complete() && flushed.accepted == 1, "{flushed:?}");
    assert!(collector.join().unwrap().contains("over a socket"));

    // These have the last handle to the runtime, and this is async code
    // (re-review R2).
    drop((tracer, otlp));
}

#[tokio::test]
async fn a_request_that_took_too_long_has_a_span_that_says_so() {
    let exporter = MemoryExporter::default();
    let tracer = Tracer::new("app", &Telemetry::granted(), vec![Box::new(exporter.clone())]);
    let (before, after) = middleware(tracer, Caller::Untrusted);
    let security = Security { handler_timeout: Duration::from_millis(50), ..Security::default() };
    let app = ServerApp::new()
        .security(security)
        .before(before)
        .after(after)
        .route("/slow", get(|| async { pending::<&'static str>().await }).public());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(app.into_service().serve(listener, pending::<()>()));

    let mut stream = TcpStream::connect(address).await.unwrap();
    let request = b"GET /slow HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n";
    stream.write_all(request).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 503"), "{answer}");
    // The cut-off task is dropped by the runtime when it next comes to it.
    for _ in 0..1000 {
        if !exporter.spans().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }
    server.abort();
    let span = exporter.spans().pop().expect("the request has a span");
    assert_eq!(span.name, "GET /slow");
    let said = span.error.unwrap_or_else(|| "nothing".to_owned());
    assert!(said.contains("timed out"), "the span said {said}");
}
