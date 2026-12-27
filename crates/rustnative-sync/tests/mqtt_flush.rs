//! What an MQTT server or client writes is flushed (L9-F7): a stream that
//! buffers, as a TLS one does, may keep the end of a packet until then. The
//! stream here keeps all of it. Time is paused and nothing goes over a
//! network.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a failed expectation in an integration test is the test failing"
)]

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use rustnative_sync::bus::{Broker, BusMessage, Connect, QoS};
use rustnative_sync::mqtt::{Anonymous, MqttClient, MqttLimits, MqttServer, Packet};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};

/// Keeps what is written until it is flushed.
struct Held {
    stream: DuplexStream,
    held: Vec<u8>,
}

impl AsyncRead for Held {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(context, buffer)
    }
}

impl AsyncWrite for Held {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.held.extend_from_slice(bytes);
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        while !this.held.is_empty() {
            let written = ready!(Pin::new(&mut this.stream).poll_write(context, &this.held))?;
            this.held.drain(..written);
        }
        Pin::new(&mut this.stream).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.as_mut().poll_flush(context))?;
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

/// A stream that keeps what is written to it, and its other end.
fn pair() -> (Held, DuplexStream) {
    let (stream, other) = tokio::io::duplex(64);
    (Held { stream, held: Vec::new() }, other)
}

fn message(payload: &[u8]) -> BusMessage {
    let payload = payload.to_vec();
    BusMessage { topic: "t".into(), payload, qos: QoS::AtLeastOnce, retain: false }
}

/// The next packet, or `None` when none comes within `seconds`.
async fn next(stream: &mut DuplexStream, seconds: u64) -> Option<Packet> {
    let packet = Packet::read(stream);
    tokio::time::timeout(Duration::from_secs(seconds), packet).await.ok()?.ok()
}

async fn write(stream: &mut DuplexStream, packet: &Packet) {
    stream.write_all(&packet.encode().unwrap()).await.unwrap();
}

// L9-F7
#[tokio::test(start_paused = true)]
async fn the_server_flushes_each_packet() {
    let broker = Broker::new();
    let server = MqttServer::new(broker.clone(), Anonymous, MqttLimits::default());
    let (theirs, mut device) = pair();
    tokio::spawn(async move { server.serve_stream(theirs).await });
    let connect = Packet::Connect {
        client_id: "device".into(),
        clean_session: true,
        keep_alive: 30,
        will: None,
        login: None,
    };
    write(&mut device, &connect).await;
    let accepted = Packet::ConnAck { session_present: false, code: 0 };
    assert_eq!(next(&mut device, 1).await, Some(accepted));
    let filters = vec![("t".into(), QoS::AtLeastOnce)];
    write(&mut device, &Packet::Subscribe { id: 1, filters }).await;
    assert_eq!(next(&mut device, 1).await, Some(Packet::SubAck { id: 1, granted: vec![1] }));
    // Larger than the pipe, so that it leaves in pieces.
    let large = message(&[7; 1_000]);
    broker.publish(&large);
    let delivery = Packet::Publish { message: large, id: Some(1), duplicate: false };
    assert_eq!(next(&mut device, 1).await, Some(delivery));
    write(&mut device, &Packet::PingReq).await;
    assert_eq!(next(&mut device, 1).await, Some(Packet::PingResp));
}

// L9-F7
#[tokio::test(start_paused = true)]
async fn the_client_flushes_each_packet() {
    let (mine, mut server) = pair();
    let session = Connect { client_id: "device".into(), clean_session: true, will: None };
    let accept = async {
        let connect = next(&mut server, 1).await;
        assert!(matches!(connect, Some(Packet::Connect { .. })), "{connect:?}");
        write(&mut server, &Packet::ConnAck { session_present: false, code: 0 }).await;
    };
    let (client, ()) = tokio::join!(MqttClient::over(mine, session, None), accept);
    let mut client = client.unwrap();

    let grant = async {
        let filters = vec![("t".into(), QoS::AtLeastOnce)];
        assert_eq!(next(&mut server, 1).await, Some(Packet::Subscribe { id: 1, filters }));
        write(&mut server, &Packet::SubAck { id: 1, granted: vec![1] }).await;
    };
    let (subscribed, ()) = tokio::join!(client.subscribe("t", QoS::AtLeastOnce), grant);
    subscribed.unwrap();

    let publish = |message| Packet::Publish { message, id: Some(2), duplicate: false };
    let large = message(&[7; 1_000]);
    let (published, arrived) = tokio::join!(client.publish(large.clone()), next(&mut server, 1));
    published.unwrap();
    assert_eq!(arrived, Some(publish(large)));

    write(&mut server, &publish(message(b"x"))).await;
    assert_eq!(next(&mut server, 1).await, Some(Packet::PubAck(2)), "its answer");
    assert_eq!(next(&mut server, 16).await, Some(Packet::PingReq), "its sign of life");
}
