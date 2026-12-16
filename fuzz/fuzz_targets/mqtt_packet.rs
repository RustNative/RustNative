//! The MQTT packet reader. The first byte picks the entry: the stream
//! reader (`Packet::read_limited`, which reads the remaining-length varint,
//! caps it at four bytes, and checks it against the limit before allocating
//! the body) against a reference reading of the same frame; or the decoder,
//! given the fixed-header byte and a body. A packet the decoder accepts
//! encodes to a frame whose remaining length is its body's, and decodes
//! back to itself.
#![no_main]
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use libfuzzer_sys::fuzz_target;
use rustnative_sync::mqtt::Packet;

const LIMIT: usize = 1024;

/// Runs a future over an in-memory stream, which is never pending.
fn ready<T>(future: impl Future<Output = T>) -> T {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("reading a byte slice was pending"),
    }
}

/// The remaining length at the start of `bytes` and how many bytes it
/// took, if it is complete within four bytes.
fn varint(bytes: &[u8]) -> Option<(usize, usize)> {
    let mut length = 0usize;
    for (at, byte) in bytes.iter().take(4).enumerate() {
        length += usize::from(byte & 0x7F) << (7 * at);
        if byte & 0x80 == 0 {
            return Some((length, at + 1));
        }
    }
    None
}

fuzz_target!(|data: &[u8]| {
    let Some((&pick, data)) = data.split_first() else { return };
    if pick & 1 == 0 {
        let read = ready(Packet::read_limited(&mut &data[..], LIMIT));
        let expected = data.split_first().and_then(|(&header, rest)| {
            let (length, used) = varint(rest)?;
            let body = rest.get(used..used.checked_add(length)?)?;
            (length <= LIMIT).then(|| Packet::decode(header, body))
        });
        match (read, expected) {
            (Ok(packet), Some(Ok(reference))) => assert_eq!(packet, reference),
            (Err(_), None | Some(Err(_))) => {}
            (read, expected) => panic!("read {read:?}, but the frame reads as {expected:?}"),
        }
        return;
    }
    let Some((&header, body)) = data.split_first() else { return };
    let Ok(packet) = Packet::decode(header, body) else { return };
    let Ok(encoded) = packet.encode() else { return };
    let (&header, rest) = encoded.split_first().expect("an encoded packet has a header");
    let (length, used) = varint(rest).expect("a remaining length of at most four bytes");
    assert_eq!(length, rest.len() - used, "the remaining length is the body's");
    match Packet::decode(header, &rest[used..]) {
        Ok(again) => assert_eq!(again, packet),
        Err(error) => panic!("{packet:?} encodes to bytes it refuses: {error}"),
    }
});
