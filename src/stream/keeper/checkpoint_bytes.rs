//! Checkpoint row codecs: life row tags, snapshot metadata rows and the
//! checkpoint frame header.

use super::wal_bytes::{
    FRAME_HEADER_BYTES, decode_u64, decode_u128, encode_frame, encode_u64, encode_u128, take,
};

#[cfg(verus_keep_ghost)]
use super::wal_bytes::{be64, be64_inverse, be128, be128_inverse, crc32, frame_header_spec};
#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

/// Row tags: 0 Live, 2 Gone, 3 the keeper-wide row (its `floor` is the
/// create floor). Tag 1 (the deleted Departed lifecycle) is invalid. Absent
/// has no row.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == if tag == 0 || tag == 2 || tag == 3 { Some(tag) } else { None },
))]
pub(super) fn life_row_tag(tag: u8) -> Option<u8> {
    if tag == 0 || tag == 2 || tag == 3 { Some(tag) } else { None }
}

#[cfg_attr(verus_keep_ghost, verus_verify)]
pub(super) const SNAPSHOT_METADATA_BYTES: usize = 1 + 16 + 8 + 8 + 8;

pub(super) struct SnapshotMetadata {
    pub tag: u8,
    pub stream: u128,
    pub count: u64,
    pub cut: u64,
    pub floor: u64,
}

#[cfg(verus_keep_ghost)]
verus! {
    pub(super) open spec fn snapshot_metadata(row: SnapshotMetadata) -> Seq<u8> {
        seq![row.tag] + be128(row.stream) + be64(row.count) + be64(row.cut) + be64(row.floor)
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out@ == snapshot_metadata(row)))]
pub(super) fn encode_snapshot_metadata(row: SnapshotMetadata) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(SNAPSHOT_METADATA_BYTES);
    bytes.push(row.tag);
    bytes.extend_from_slice(&encode_u128(row.stream));
    bytes.extend_from_slice(&encode_u64(row.count));
    bytes.extend_from_slice(&encode_u64(row.cut));
    bytes.extend_from_slice(&encode_u64(row.floor));
    bytes
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out.is_some() == (bytes@.len() == SNAPSHOT_METADATA_BYTES
        && (bytes@[0] == 0 || bytes@[0] == 2 || bytes@[0] == 3)),
    out matches Some(row) ==> bytes@ == snapshot_metadata(row),
))]
pub(super) fn decode_snapshot_metadata(bytes: &[u8]) -> Option<SnapshotMetadata> {
    if bytes.len() != SNAPSHOT_METADATA_BYTES {
        return None;
    }
    let (tag, rest) = take::<1>(bytes)?;
    let tag = life_row_tag(tag[0])?;
    let (stream, rest) = take::<16>(rest)?;
    let (count, rest) = take::<8>(rest)?;
    let (cut, rest) = take::<8>(rest)?;
    let (floor, _) = take::<8>(rest)?;
    let row = SnapshotMetadata {
        tag,
        stream: decode_u128(stream),
        count: decode_u64(count),
        cut: decode_u64(cut),
        floor: decode_u64(floor),
    };
    #[cfg(verus_keep_ghost)]
    proof! {
        be128_inverse(row.stream, bytes@.subrange(1, 17));
        be64_inverse(row.count, bytes@.subrange(17, 25));
        be64_inverse(row.cut, bytes@.subrange(25, 33));
        be64_inverse(row.floor, bytes@.subrange(33, 41));
        assert(bytes@ =~= snapshot_metadata(row));
    }
    Some(row)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    match out {
        Some(header) => body@.len() <= u32::MAX
            && header@ == frame_header_spec(body@.len() as u32, crc32(body@)),
        None => body@.len() > u32::MAX,
    }
))]
pub(super) fn snapshot_frame_header(body: &[u8]) -> Option<[u8; FRAME_HEADER_BYTES]> {
    encode_frame(&[], body)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == if stage != event { None }
        else if stage == 0 { Some(1u8) }
        else if stage == 1 { Some(2u8) }
        else if stage == 2 { Some(3u8) }
        else if stage == 3 { Some(4u8) }
        else if stage == 4 { Some(5u8) }
        else if stage == 5 { Some(0u8) } else { None },
))]
pub(super) fn checkpoint_step(stage: u8, event: u8) -> Option<u8> {
    if stage != event || stage > 5 {
        None
    } else if stage == 5 {
        Some(0)
    } else {
        Some(stage + 1)
    }
}
