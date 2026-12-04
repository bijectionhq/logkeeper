use std::collections::{BTreeMap, VecDeque};

use logkeeper_contract::{Lsn, Record, chain_base};
use logkeeper_proto::Event;

use super::{Segments, Slot, live::Live};

impl Segments {
    pub fn replay(&mut self, event: Event, now_ms: u64) {
        match event {
            Event::Created { genesis } => {
                let id = genesis.id();
                self.slots.entry(id).or_insert_with(|| {
                    let base = genesis.base;
                    let masking = genesis.masking_base;
                    Slot::Live(Box::new(Live {
                        id,
                        genesis,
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
                    }))
                });
                if let Some(Slot::Live(live)) = self.slots.get(&id)
                    && live.created == now_ms
                    && live.accepted == live.genesis.predecessor_end()
                {
                    self.young.push_back((now_ms, id));
                }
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
                let tombstone = match self.slots.remove(&segment) {
                    Some(Slot::Live(live)) => Slot::Tombstone {
                        accepted: live.accepted,
                        chain: live.chain_at(live.accepted).expect("chain held"),
                        commit: live.commit,
                        last_masking: live.last_masking,
                    },
                    Some(tombstone @ Slot::Tombstone { .. }) => tombstone,
                    None => Slot::Tombstone {
                        accepted: Lsn(0),
                        chain: chain_base(segment),
                        commit: Lsn(0),
                        last_masking: Lsn(0),
                    },
                };
                self.slots.insert(segment, tombstone);
            }
        }
    }
}
