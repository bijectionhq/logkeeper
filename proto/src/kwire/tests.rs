use std::io::ErrorKind;

use bytes::Bytes;

use super::{
    Assembly, Decoder, Reply, Request, assemble, decode_reply, decode_request, encode_reply,
    encode_request, frame_len, read_request_body,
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

#[test]
fn a_whole_request_can_be_read_through_the_frame_layer() {
    let wire = encode_request(&request()).unwrap();
    let len = u32::from_be_bytes(wire[..4].try_into().unwrap());
    assert_eq!(frame_len(len).unwrap(), wire.len());
    let Assembly::Message(message) = assemble(Decoder::frame(wire).unwrap()).unwrap() else {
        panic!("a whole frame completes the message");
    };
    assert_eq!(read_request_body(message).unwrap(), request());
}

#[test]
fn a_large_request_reassembles_from_canonical_continuations() {
    let payload = vec![0xa7; super::MAX_FRAME_BYTES];
    let mut body = vec![19];
    body.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    body.extend_from_slice(&payload);
    let checksum = crc32fast::hash(&body).to_be_bytes();
    let fragment_size = super::MAX_FRAME_BYTES - 12 - 21;
    let decode = |offset: usize| {
        let mut fragment = vec![0xff];
        fragment.extend_from_slice(&(body.len() as u64).to_be_bytes());
        fragment.extend_from_slice(&(offset as u64).to_be_bytes());
        fragment.extend_from_slice(&checksum);
        fragment.extend_from_slice(&body[offset..(offset + fragment_size).min(body.len())]);
        let frame = frame_with_valid_checksum(&fragment);
        let len = u32::from_be_bytes(frame[..4].try_into().unwrap());
        assert_eq!(frame_len(len).unwrap(), frame.len());
        Decoder::frame(frame).unwrap()
    };
    let Assembly::Partial(partial) = assemble(decode(0)).unwrap() else {
        panic!("the first of two frames is partial");
    };
    assert!(assemble(decode(fragment_size)).is_err());
    let Assembly::Message(message) = partial.push(decode(fragment_size)).unwrap() else {
        panic!("the final frame completes the message");
    };
    assert_eq!(read_request_body(message).unwrap(), Request::Segment { body: payload.into() });
}
