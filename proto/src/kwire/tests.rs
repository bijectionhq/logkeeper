use std::io::ErrorKind;

use bytes::Bytes;

use super::{
    Reply, Request,
    codec::{decode_reply, decode_request, encode_reply, encode_request, read_request_body, request_body},
    frame::{Assembly, Decoder, assemble, frame_len, physical_frames},
};

fn request() -> Request {
    Request::Segment {
        body: Bytes::from_static(b"\xf2segment request"),
    }
}

fn reply() -> Reply {
    Reply::Segment {
        body: Bytes::from_static(b"\xf2segment reply"),
    }
}

fn frame_with_valid_checksum(body: &[u8]) -> Bytes {
    let mut frame = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(b"LKW1");
    frame.extend_from_slice(body);
    let crc = crc32fast::hash(&frame[4..]);
    frame.extend_from_slice(&crc.to_be_bytes());
    frame.into()
}

#[test]
fn segment_messages_round_trip_with_canonical_bytes() {
    let wire = encode_request(&request()).unwrap();
    assert_eq!(decode_request(wire.clone()).unwrap(), request());
    assert_eq!(&wire[4..8], b"LKW1");
    assert_eq!(wire[8], 19);
    let wire = encode_reply(&reply()).unwrap();
    assert_eq!(decode_reply(wire.clone()).unwrap(), reply());
    assert_eq!(wire[8], 0xac);
}

#[test]
fn every_torn_prefix_and_every_single_bit_change_are_rejected() {
    let wire = encode_request(&request()).unwrap();
    assert_torn_or_corrupt(&wire, |frame| decode_request(frame).is_err());
    let wire = encode_reply(&reply()).unwrap();
    assert_torn_or_corrupt(&wire, |frame| decode_reply(frame).is_err());
}

fn assert_torn_or_corrupt(wire: &Bytes, rejects: impl Fn(Bytes) -> bool) {
    for i in 0..wire.len() {
        assert!(rejects(wire.slice(..i)), "accepted torn frame of {i} bytes");
        for bit in 0..8 {
            let mut corrupted = wire.to_vec();
            corrupted[i] ^= 1 << bit;
            assert!(
                rejects(corrupted.into()),
                "accepted corrupt byte {i}, bit {bit}"
            );
        }
    }
    let mut trailing = wire.to_vec();
    trailing.push(0);
    assert!(rejects(trailing.into()));
}

#[test]
fn retired_kernel_tags_are_refused() {
    // Tag 3 was the rev-3 Accept; 10 was Enrollment.
    for tag in [1u8, 3, 10, 18, 20] {
        let frame = frame_with_valid_checksum(&[tag, 0, 0, 0, 0]);
        assert!(decode_request(frame).is_err(), "tag {tag}");
    }
    let frame = frame_with_valid_checksum(&[0x82, 0, 0, 0, 0]);
    assert!(decode_reply(frame).is_err());
}

#[test]
fn encoder_rejects_an_oversized_frame_before_copying_the_payload() {
    let body: Bytes = vec![0; super::MAX_FRAME_BYTES].into();
    assert_eq!(
        encode_request(&Request::Segment { body }).unwrap_err().kind(),
        ErrorKind::InvalidData,
    );
}

/// A message larger than a frame is laid out as continuation frames and
/// reassembled, without I/O; `logkeeper-net`'s frame I/O runs the same over a
/// socket.
#[test]
fn a_large_message_splits_into_frames_and_reassembles() {
    let request = Request::Segment {
        body: Bytes::from(vec![0xa7; super::MAX_FRAME_BYTES + 1024]),
    };
    let body = request_body(&request).unwrap();
    let frames: Vec<Vec<u8>> = physical_frames(&body)
        .iter()
        .map(|frame| frame.parts().concat())
        .collect();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].len(), super::MAX_FRAME_BYTES);
    let decode = |frame: &[u8]| {
        let len = u32::from_be_bytes(frame[..4].try_into().unwrap());
        assert_eq!(frame_len(len).unwrap(), frame.len());
        Decoder::frame(Bytes::copy_from_slice(frame)).unwrap()
    };
    let Assembly::Partial(partial) = assemble(decode(&frames[0])).unwrap() else {
        panic!("the first of two frames is not a message");
    };
    let Assembly::Message(message) = partial.push(decode(&frames[1])).unwrap() else {
        panic!("the last frame completes the message");
    };
    assert!(read_request_body(message).unwrap() == request);
    // A continuation alone is not a message.
    assert!(assemble(decode(&frames[1])).is_err());
}
