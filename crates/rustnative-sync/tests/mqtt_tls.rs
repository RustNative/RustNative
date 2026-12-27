//! MQTT behind a real TLS stack (L9-F7): the application accepts and wraps
//! each connection, as the `mqtt` module's docs have it, and hands it to
//! `MqttServer::serve_stream`. The certificate is a test's
//! (`fixtures/tls/README.md`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::io;
use std::sync::Arc;
use std::time::Duration;

use rustnative_sync::bus::{Broker, BrokerLimits, BusMessage, Connect, LocalBus, QoS};
use rustnative_sync::mqtt::{Acl, Login, MqttClient, MqttLimits, MqttServer};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, DuplexStream};
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::crypto::{CryptoProvider, ring};
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use tokio_rustls::rustls::{CertificateError, ClientConfig, Error, RootCertStore, ServerConfig};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const CERTIFICATE: &[u8] = include_bytes!("fixtures/tls/test-only-certificate.pem");
const KEY: &[u8] = include_bytes!("fixtures/tls/test-only-key.pem");

fn certificate() -> CertificateDer<'static> {
    CertificateDer::from_pem_slice(CERTIFICATE).unwrap()
}

/// The cryptography of both sides.
#[expect(
    deprecated,
    reason = "the note is that it has no post-quantum key exchange; these tests stay on this machine"
)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(ring::default_provider())
}

/// The application: its TLS in front of the MQTT server.
#[derive(Clone)]
struct Application {
    tls: TlsAcceptor,
    server: MqttServer,
}

impl Application {
    /// One place, for one connection and one session of a client's.
    fn new(broker: &Broker) -> Self {
        let acl = Acl::new().user("sensor", b"s3cret", &["#"], &["#"]);
        let limits = MqttLimits { max_connections: 1, ..MqttLimits::default() };
        let key = PrivateKeyDer::from_pem_slice(KEY).unwrap();
        let config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate()], key)
            .unwrap();
        Self {
            tls: TlsAcceptor::from(Arc::new(config)),
            server: MqttServer::new(broker.clone(), acl, limits),
        }
    }

    /// Serves one connection; the error is the handshake's.
    async fn serve<S>(self, stream: S) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let stream = self.tls.accept(stream).await?;
        self.server.serve_stream(stream).await;
        Ok(())
    }
}

/// The device's side of the handshake; it trusts `roots`.
async fn wrap<S>(stream: S, roots: RootCertStore) -> io::Result<TlsStream<S>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let config = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = ServerName::try_from("mqtt.test").unwrap();
    TlsConnector::from(Arc::new(config)).connect(name, stream).await
}

fn trusted() -> RootCertStore {
    let mut roots = RootCertStore::empty();
    roots.add(certificate()).unwrap();
    roots
}

fn message(topic: &str, payload: &[u8], qos: QoS) -> BusMessage {
    BusMessage { topic: topic.into(), payload: payload.to_vec(), qos, retain: false }
}

async fn sensor<S>(stream: S) -> MqttClient
where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let will = Some(message("status", b"offline", QoS::AtLeastOnce));
    let connect = Connect { client_id: "sensor".into(), clean_session: true, will };
    let login = Login { username: "sensor".into(), password: Some(b"s3cret".to_vec()) };
    let stream = wrap(stream, trusted()).await.unwrap();
    MqttClient::over(stream, connect, Some(login)).await.unwrap()
}

async fn next(client: &mut MqttClient) -> Vec<u8> {
    let next = tokio::time::timeout(Duration::from_secs(10), client.incoming.recv());
    next.await.expect("it arrives").expect("the connection is open").payload
}

/// Opens a connection to `application` through a small pipe.
fn open(application: &Application) -> (DuplexStream, tokio::task::JoinHandle<io::Result<()>>) {
    let (mine, theirs) = tokio::io::duplex(1024);
    (mine, tokio::spawn(application.clone().serve(theirs)))
}

// L9-F7, over a socket.
#[tokio::test]
async fn a_client_publishes_and_receives_over_tls() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let application = Application::new(&Broker::new());
    let serving = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        application.serve(stream).await
    });
    let mut client = sensor(tokio::net::TcpStream::connect(address).await.unwrap()).await;
    client.subscribe("t", QoS::ExactlyOnce).await.unwrap();
    for (payload, qos) in [(b"1", QoS::AtLeastOnce), (b"2", QoS::ExactlyOnce)] {
        client.publish(message("t", payload, qos)).await.unwrap();
        assert_eq!(next(&mut client).await, payload);
    }
    client.disconnect().await;
    serving.await.unwrap().unwrap();
}

// L9-F7: a message of many TLS records, through a pipe that holds less than
// one, both ways.
#[tokio::test(start_paused = true)]
async fn a_message_larger_than_a_tls_record_arrives_whole() {
    let (stream, _serving) = open(&Application::new(&Broker::new()));
    let mut client = sensor(stream).await;
    client.subscribe("t", QoS::AtLeastOnce).await.unwrap();
    let large: Vec<u8> = (0..100_000u32).flat_map(u32::to_le_bytes).take(200_000).collect();
    client.publish(message("t", &large, QoS::AtLeastOnce)).await.unwrap();
    assert!(next(&mut client).await == large, "whole, and in order");
}

// L9-F7: a client that vanishes leaves nothing behind, at any point.
#[tokio::test(start_paused = true)]
async fn a_client_that_vanishes_leaves_its_place_and_its_will() {
    let broker = Broker::with_limits(BrokerLimits { max_sessions: 2, ..BrokerLimits::default() });
    let mut watcher = {
        let connect = Connect { client_id: "watcher".into(), clean_session: true, will: None };
        LocalBus::connect(&broker, connect).unwrap()
    };
    assert!(watcher.subscribe("status", QoS::AtLeastOnce));
    let application = Application::new(&broker);

    // In the middle of its first record.
    let (mut stream, serving) = open(&application);
    stream.write_all(&[0x16, 3, 1, 2, 0, 1]).await.unwrap();
    drop(stream);
    assert!(serving.await.unwrap().is_err(), "the handshake failed");

    // After its first message, before the server's answer.
    let (mine, theirs) = tokio::io::duplex(1024);
    let hello = tokio::time::timeout(Duration::from_secs(1), wrap(mine, trusted())).await;
    assert!(hello.is_err(), "nobody answers yet");
    assert!(application.clone().serve(theirs).await.is_err(), "the handshake failed");
    assert!(watcher.incoming.try_recv().is_err(), "neither was a client");

    // Connected: the stream ends without TLS's own goodbye.
    let (stream, serving) = open(&application);
    sensor(stream).await.vanish();
    serving.await.unwrap().unwrap();
    assert_eq!(watcher.incoming.try_recv().unwrap().payload, b"offline");

    let (stream, _serving) = open(&application);
    sensor(stream).await.subscribe("t", QoS::AtLeastOnce).await.expect("the place is free");
}

// L9-F7
#[tokio::test(start_paused = true)]
async fn a_client_does_not_talk_to_a_server_it_does_not_trust() {
    let application = Application::new(&Broker::new());
    let (stream, serving) = open(&application);
    let error = wrap(stream, RootCertStore::empty()).await.unwrap_err();
    let why = error.get_ref().and_then(|error| error.downcast_ref::<Error>());
    assert_eq!(why, Some(&Error::InvalidCertificate(CertificateError::UnknownIssuer)));
    assert!(serving.await.unwrap().is_err(), "the server hears of it, and serves nobody");

    let (stream, _serving) = open(&application);
    sensor(stream).await.disconnect().await;
}
