use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use logkeeper_contract::{BatchSeal, Lsn, Record, SegmentGenesis, SegmentId, chain_base};
use logkeeper_proto::{Event, SegRefusal};

use crate::advances::advance_seal;

use super::{Segments, Slot, live::Live};

impl Segments {
    /// Repair emits Accepted on a fenced segment and has no feed entry.
    pub fn event_advance(&self, event: &Event) -> Option<(SegmentId, Arc<SegmentGenesis>, BatchSeal)> {
        let (segment, seal) = advance_seal(event)?;
        let Slot::Live(live) = self.slots.get(&segment)? else { return None };
        (!live.fenced).then(|| (segment, Arc::clone(&live.genesis), seal))
    }

    /// Replays one persisted change to the segment slots.
    pub fn replay(&mut self, event: Event, now_ms: u64) -> Result<(), SegRefusal> {
        match event {
            Event::Created { genesis } => {
                let id = genesis.id();
                if self.slots.contains_key(&id) {
                    return Ok(());
                }
                let base = genesis.base;
                let masking = genesis.masking_base;
                self.restore_slot(id, Slot::Live(Box::new(Live {
                    id,
                    genesis: Arc::new(genesis),
                    records: VecDeque::new(),
                    trimmed_commits: Vec::new(),
                    chains: VecDeque::new(),
                    base_chain: chain_base(id),
                    seals: BTreeMap::new(),
                    tip: None,
                    signed: None,
                    base,
                    accepted: Lsn(base.0 - 1),
                    commit: Lsn(base.0 - 1),
                    fenced: false,
                    last_masking: masking,
                    last_heard: now_ms,
                    created: now_ms,
                })));
            }
            Event::Accepted {
                segment,
                at,
                records,
                seals,
                ..
            } => {
                let Some(Slot::Live(live)) = self.slots.get_mut(&segment) else {
                    return Err(SegRefusal::NotFound);
                };
                let skip = live.extension(at, &records)?;
                for seal in &seals {
                    if !live.verifies(seal) || !seal.span_valid(live.genesis.base) {
                        return Err(SegRefusal::Forged);
                    }
                    if let Some(held) = live.reseal_conflict(seal) {
                        return Err(SegRefusal::Equivocated { held: Some(held) });
                    }
                    if skip == records.len() {
                        live.check_plain(seal, at, &records)?;
                    }
                }
                let new: Vec<Record> = records.into_iter().skip(skip).collect();
                if !new.is_empty() {
                    live.check_plain_extension(Lsn(at.0 + skip as u64), &new, &seals)?;
                }
                live.extend(new, &seals);
                live.last_heard = now_ms;
                self.untrack_populated(segment);
            }
            Event::SealNoted { segment, seal } => {
                self.restore_note(segment, &seal)?;
            }
            Event::Fenced { segment } => {
                if let Some(Slot::Live(live)) = self.slots.get_mut(&segment) {
                    live.fenced = true;
                }
            }
            Event::Trimmed { segment, through } => {
                if let Some(Slot::Live(live)) = self.slots.get_mut(&segment) {
                    live.trim(through);
                }
            }
            Event::Dropped { segment } => {
                let tombstone = match self.slots.get(&segment) {
                    Some(Slot::Live(live)) => Slot::Tombstone {
                        issued_ms: (live.genesis.nonce >> 64) as u64,
                        accepted: live.accepted,
                        chain: live.chain_at(live.accepted).expect("chain held"),
                        commit: live.commit,
                        last_masking: live.last_masking,
                    },
                    Some(Slot::Tombstone { .. }) => return Ok(()),
                    None => Slot::Tombstone {
                        issued_ms: 0,
                        accepted: Lsn(0),
                        chain: chain_base(segment),
                        commit: Lsn(0),
                        last_masking: Lsn(0),
                    },
                };
                self.restore_slot(segment, tombstone);
            }
        }
        Ok(())
    }
}
