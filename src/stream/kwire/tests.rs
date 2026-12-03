use std::io::ErrorKind;

use bytes::Bytes;
use tokio::io::AsyncReadExt as _;

use super::{
    Reply, Request,
    codec::{
        decode_reply, decode_request, encode_reply, encode_request, read_reply, read_request,
        write_reply, write_request,
    },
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

#[tokio::test]
async fn continued_frames_deliver_one_complete_message() {
    let request = Request::Segment {
        body: Bytes::from(vec![0xa7; super::MAX_FRAME_BYTES + 1024]),
    };
    let mut frames = Vec::new();
    write_request(&mut frames, &request).await.unwrap();
    let first_end = 4 + u32::from_be_bytes(frames[..4].try_into().unwrap()) as usize;
    assert_eq!(first_end, super::MAX_FRAME_BYTES);
    assert!(first_end < frames.len());

    assert!(read_request(&mut &frames[..first_end]).await.is_err());
    assert!(read_request(&mut &frames[first_end..]).await.is_err());

    // A changed continuation with a valid physical CRC fails the message CRC.
    let mut changed_tail = frames[first_end + 8..frames.len() - 4].to_vec();
    *changed_tail.last_mut().unwrap() ^= 1;
    let changed_frame = frame_with_valid_checksum(&changed_tail);
    let mut corrupted = (&frames[..first_end]).chain(changed_frame.as_ref());
    let error = read_request(&mut corrupted).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "kwire fragmented message checksum mismatch"
    );

    let next = self::request();
    let next_start = frames.len();
    write_request(&mut frames, &next).await.unwrap();
    assert_eq!(
        &frames[next_start..],
        encode_request(&next).unwrap().as_ref()
    );
    let mut stream = frames.as_slice();
    assert!(read_request(&mut stream).await.unwrap() == request);
    assert_eq!(read_request(&mut stream).await.unwrap(), next);
    assert!(stream.is_empty());
    drop(frames);

    let reply = Reply::Segment {
        body: Bytes::from(vec![0x5a; super::MAX_FRAME_BYTES + 1024]),
    };
    let mut frames = Vec::new();
    write_reply(&mut frames, &reply).await.unwrap();
    assert!(frames.len() > super::MAX_FRAME_BYTES);
    assert!(read_reply(&mut frames.as_slice()).await.unwrap() == reply);
}

#[tokio::test]
async fn continuations_reject_noncanonical_lengths_and_offsets() {
    const HEADER_BYTES: usize = 1 + 8 + 8 + 4;
    let mut fragment = vec![0; HEADER_BYTES + 1];
    fragment[0] = 0xff;

    for (total, offset) in [
        (1, 0), // Fits in a single frame.
        (super::MAX_FRAME_BYTES as u64, 1),
        (super::MAX_FRAME_BYTES as u64, 0), // The first fragment must fill its frame.
        (u64::MAX, 0),
    ] {
        fragment[1..9].copy_from_slice(&total.to_be_bytes());
        fragment[9..17].copy_from_slice(&u64::to_be_bytes(offset));
        let frame = frame_with_valid_checksum(&fragment);
        assert!(read_request(&mut frame.as_ref()).await.is_err());
    }
}
