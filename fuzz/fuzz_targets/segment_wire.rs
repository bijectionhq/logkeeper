//! The wire on its own (`logkeeper-proto`, no keeper and no I/O): the
//! segment-wire decoders, and the keeper frame's checks and reassembly.
//! Whatever decodes re-encodes to bytes that decode to the same value.
#![no_main]

use bytes::Bytes;
use libfuzzer_sys::fuzz_target;
use logkeeper_proto::kwire::{codec, frame};
use logkeeper_proto::wire;

fuzz_target!(|data: &[u8]| {
    if let Some(request) = wire::decode_request(data) {
        assert_eq!(wire::decode_request(&wire::encode_request(&request)), Some(request));
    }
    if let Some(reply) = wire::decode_reply(data) {
        assert_eq!(wire::decode_reply(&wire::encode_reply(&reply)), Some(reply));
    }
    if let Some(event) = wire::decode_event(data) {
        assert_eq!(wire::decode_event(&wire::encode_event(&event)).as_ref(), Some(&event));
    }
    let bytes = Bytes::copy_from_slice(data);
    if let Ok(request) = codec::decode_request(bytes.clone()) {
        assert_eq!(codec::decode_request(codec::encode_request(&request).unwrap()).unwrap(), request);
    }
    if let Ok(reply) = codec::decode_reply(bytes.clone()) {
        assert_eq!(codec::decode_reply(codec::encode_reply(&reply).unwrap()).unwrap(), reply);
    }
    // Frames as a reader meets them: the length check, then the frame checks
    // and reassembly over every frame the input holds.
    let mut rest = bytes;
    let mut partial = None;
    while rest.len() >= 4 {
        let len = u32::from_be_bytes(rest[..4].try_into().unwrap());
        let Ok(len) = frame::frame_len(len) else { return };
        if rest.len() < len {
            return;
        }
        let Ok(decoded) = frame::Decoder::frame(rest.split_to(len)) else { return };
        let assembled = match partial.take() {
            None => frame::assemble(decoded),
            Some(reassembly) => frame::Reassembly::push(reassembly, decoded),
        };
        match assembled {
            Ok(frame::Assembly::Message(message)) => {
                let _ = codec::read_request_body(message);
            }
            Ok(frame::Assembly::Partial(reassembly)) => partial = Some(reassembly),
            Err(_) => return,
        }
    }
});
