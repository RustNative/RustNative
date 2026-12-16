//! The MQTT packet decoder: the first byte is the fixed header, the rest
//! the body. A packet it accepts encodes and decodes back to itself.
#![no_main]
use libfuzzer_sys::fuzz_target;
use rustnative_sync::mqtt::Packet;

fuzz_target!(|data: &[u8]| {
    let Some((&header, body)) = data.split_first() else { return };
    let Ok(packet) = Packet::decode(header, body) else { return };
    let Ok(encoded) = packet.encode() else { return };
    let (&header, rest) = encoded.split_first().expect("an encoded packet has a header");
    // Past the fixed header, the remaining-length varint, then the body.
    let length = rest.iter().position(|byte| byte & 0x80 == 0).expect("a length") + 1;
    match Packet::decode(header, &rest[length..]) {
        Ok(again) => assert_eq!(again, packet),
        Err(error) => panic!("{packet:?} encodes to bytes it refuses: {error}"),
    }
});
