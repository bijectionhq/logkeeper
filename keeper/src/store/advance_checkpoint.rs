use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::io::{self, Read, Write};
use std::sync::Arc;

use logkeeper_contract::{BATCH_SEAL_BYTES, BatchSeal, SealAdvance, SegmentGenesis, SegmentId};

use crate::advances::{ADVANCE_RETENTION, AdvanceFeed};

use super::format::{corrupt, frame, required_frame};

/// Ordered suffix at the global manifest cut. The high-water mark is the
/// floor plus its length. Every frame after the header represents one
/// sequence, with the genesis only on its segment's first occurrence.
pub(super) fn write(
    out: &mut impl Write,
    floor: u64,
    entries: &[SealAdvance],
) -> io::Result<()> {
    let mut header = floor.to_be_bytes().to_vec();
    header.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    frame(out, &header)?;
    let mut seen = HashSet::new();
    for entry in entries {
        let mut bytes = entry.segment.0.to_be_bytes().to_vec();
        entry.seal.put(&mut bytes);
        if seen.insert(entry.segment) {
            bytes.extend_from_slice(&entry.genesis.bytes());
        }
        frame(out, &bytes)?;
    }
    Ok(())
}

pub(super) fn read(input: &mut impl Read, feed: &mut AdvanceFeed) -> io::Result<()> {
    let header: [u8; 12] = required_frame(input)?.try_into()
        .map_err(|_| corrupt("invalid advance checkpoint header"))?;
    let floor = u64::from_be_bytes(header[..8].try_into().expect("fixed width"));
    let count = u32::from_be_bytes(header[8..].try_into().expect("fixed width")) as usize;
    if count > ADVANCE_RETENTION || floor.checked_add(count as u64).is_none() {
        return Err(corrupt("invalid advance checkpoint range"));
    }
    feed.restore_floor(floor);
    let mut segments: HashMap<SegmentId, Arc<SegmentGenesis>> = HashMap::new();
    for _ in 0..count {
        let bytes = required_frame(input)?;
        let (id, rest) = bytes.split_at_checked(16).ok_or_else(|| corrupt("missing advance id"))?;
        let segment = SegmentId(u128::from_be_bytes(id.try_into().expect("fixed width")));
        let (seal, genesis) = rest.split_at_checked(BATCH_SEAL_BYTES)
            .ok_or_else(|| corrupt("missing advance seal"))?;
        let seal = BatchSeal::decode(seal).ok_or_else(|| corrupt("invalid advance seal"))?;
        let genesis = match segments.entry(segment) {
            Entry::Occupied(entry) if genesis.is_empty() => Arc::clone(entry.get()),
            Entry::Occupied(_) => return Err(corrupt("duplicate advance genesis")),
            Entry::Vacant(entry) => {
                let genesis = SegmentGenesis::decode(genesis)
                    .filter(|genesis| genesis.id() == segment && genesis.well_formed())
                    .ok_or_else(|| corrupt("invalid advance genesis"))?;
                Arc::clone(entry.insert(Arc::new(genesis)))
            }
        };
        feed.record(segment, genesis, seal);
    }
    Ok(())
}
