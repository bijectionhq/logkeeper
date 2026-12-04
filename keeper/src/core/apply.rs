use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use logkeeper_contract::{Lsn, Record, chain_base};
use logkeeper_proto::Event;

use super::{Segments, Slot, live::Live};

impl Segments {
    pub fn replay(&mut self, event: Event, now_ms: u64) {
        if let Some((segment, genesis, seal)) = self.event_advance(&event) {
            self.advances.record(segment, genesis, seal);
        }
        self.replay_slot(event, now_ms);
    }

    pub(crate) fn replay_slot(&mut self, event: Event, now_ms: u64) {
        match event {
            Event::Created { genesis } => {
                let id = genesis.id();
                if self.slots.contains_key(&id) {
                    return;
                }
                let base = genesis.base;
                let masking = genesis.masking_base;
                self.restore_slot(id, Slot::Live(Box::new(Live {
                    id,
                    genesis: Arc::new(genesis),
                    records: VecDeque::new(),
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
                if let Some(Slot::Live(live)) = self.slots.get_mut(&segment)
                    && let Ok(skip) = live.extension(at, &records)
                {
                    let new: Vec<Record> = records.into_iter().skip(skip).collect();
                    live.extend(new, &seals);
                    live.last_heard = now_ms;
                }
                self.untrack_populated(segment);
            }
            Event::SealNoted { segment, seal } => {
                self.restore_note(segment, &seal);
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
                    Some(Slot::Tombstone { .. }) => return,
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
    }
}
