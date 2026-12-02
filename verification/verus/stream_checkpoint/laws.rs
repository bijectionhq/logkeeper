use super::{
    checkpoint_bytes::{SnapshotMetadata, checkpoint_step, decode_snapshot_metadata,
        encode_snapshot_metadata},
    wal_bytes::{be32_inverse, be64_inverse, be128_inverse, crc32, decode_frame_body,
        decode_frame_header, encode_frame},
};
use vstd::prelude::*;

verus! {
    fn checkpoint_machine_retire_after_index(stage: u8, event: u8) {
        let next = checkpoint_step(stage, event);
        assert(next == Some(5u8) <==> stage == 4 && event == 4);
        assert(next == Some(0u8) <==> stage == 5 && event == 5);
    }

    fn snapshot_load_identity<'a>(row: SnapshotMetadata, content: &'a [u8])
        -> (restored: (SnapshotMetadata, &'a [u8]))
        requires row.tag <= 2, content@.len() <= u32::MAX,
        ensures restored.0.tag == row.tag, restored.0.stream == row.stream,
            restored.0.count == row.count, restored.0.cut == row.cut, restored.0.floor == row.floor,
            restored.1@ == content@,
    {
        let encoded = encode_snapshot_metadata(row);
        let decoded = decode_snapshot_metadata(encoded.as_slice()).unwrap();
        proof {
            let bytes = encoded@;
            let stream = bytes.subrange(1, 17);
            let count = bytes.subrange(17, 25);
            let cut = bytes.subrange(25, 33);
            let floor = bytes.subrange(33, 41);
            be128_inverse(row.stream, stream);
            be128_inverse(decoded.stream, stream);
            be64_inverse(row.count, count);
            be64_inverse(decoded.count, count);
            be64_inverse(row.cut, cut);
            be64_inverse(decoded.cut, cut);
            be64_inverse(row.floor, floor);
            be64_inverse(decoded.floor, floor);
        }
        (decoded, snapshot_content_round_trip(content))
    }

    // Genesis, ballots, attachments, links, leaves, and payloads all use this
    // frame. The load returns its exact body, even when it contains zero bytes.
    fn snapshot_content_round_trip(content: &[u8]) -> (loaded: &[u8])
        requires content@.len() <= u32::MAX,
        ensures loaded@ == content@,
    {
        let header = encode_frame(&[], content).unwrap();
        proof {
            be32_inverse(content@.len() as u32, header@.take(4));
            be32_inverse(crc32(content@), header@.subrange(4, 8));
        }
        let (len, crc) = decode_frame_header(header.as_slice(), 8u64 + content.len() as u64,
            u32::MAX as usize).unwrap();
        proof {
            be32_inverse(len, header@.take(4));
            be32_inverse(crc, header@.subrange(4, 8));
        }
        let valid = decode_frame_body(len, crc, content);
        assert(valid);
        content
    }
}
