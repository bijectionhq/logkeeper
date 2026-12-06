use std::collections::{BTreeMap, BTreeSet, VecDeque};

use logkeeper_contract::FeedKey;

use super::position::SourceIncarnation;
use crate::advances::shard::RETENTION_US;

#[derive(Default)]
pub(super) struct OwnerRetention {
    shards: BTreeMap<FeedKey, Shard>,
    deadlines: BTreeSet<(i64, FeedKey)>,
}

struct Shard {
    last_at: i64,
    bytes: usize,
    entries: VecDeque<(u64, i64, usize)>,
    floor: ShardFloor,
}

#[derive(Default)]
pub(super) struct ShardFloor {
    pub(super) owner: u64,
    pub(super) sources: BTreeMap<SourceIncarnation, u64>,
}

pub(super) struct Removed {
    pub(super) key: FeedKey,
    pub(super) positions: Vec<u64>,
    pub(super) retired: bool,
}

impl Shard {
    fn new(at: i64) -> Self {
        Self { last_at: at, bytes: 0, entries: VecDeque::new(), floor: ShardFloor::default() }
    }

    fn deadline(&self) -> Option<i64> {
        self.entries.front().map_or(self.last_at, |&(_, at, _)| at).checked_add(RETENTION_US)
    }

    fn pop(&mut self) -> u64 {
        let (seq, _, bytes) = self.entries.pop_front().expect("retained entry");
        self.bytes -= bytes;
        seq
    }
}

impl OwnerRetention {
    pub(super) fn record(
        &mut self, key: FeedKey, seq: u64, now_us: i64, charge: usize, byte_limit: usize,
    ) -> Removed {
        let shard = self.shards.entry(key.clone()).or_insert_with(|| Shard::new(now_us));
        if let Some(deadline) = shard.deadline() {
            self.deadlines.remove(&(deadline, key.clone()));
        }
        shard.last_at = shard.last_at.max(now_us);
        shard.entries.push_back((seq, shard.last_at, charge));
        shard.bytes += charge;
        let mut positions = Vec::new();
        while shard.bytes > byte_limit {
            positions.push(shard.pop());
        }
        if let Some(deadline) = shard.deadline() {
            self.deadlines.insert((deadline, key.clone()));
        }
        Removed { key, positions, retired: false }
    }

    pub(super) fn expire(&mut self, now_us: i64) -> Option<Removed> {
        if self.deadlines.first()?.0 > now_us {
            return None;
        }
        let (_, key) = self.deadlines.pop_first().expect("due shard");
        let shard = self.shards.get_mut(&key).expect("indexed deadline");
        let mut positions = Vec::new();
        let retired = loop {
            let Some(deadline) = shard.deadline() else { break false };
            if deadline > now_us {
                self.deadlines.insert((deadline, key.clone()));
                break false;
            }
            if shard.entries.is_empty() {
                break true;
            }
            positions.push(shard.pop());
        };
        Some(Removed { key, positions, retired })
    }

    pub(super) fn note_floor(&mut self, key: &FeedKey, seq: u64, source: SourceIncarnation, src_seq: u64) {
        let floor = &mut self.shards.get_mut(key).expect("retained shard").floor;
        floor.owner = seq;
        floor.sources.insert(source, src_seq);
    }

    pub(super) fn reclaim(&mut self, key: &FeedKey) -> ShardFloor {
        self.shards.remove(key).expect("retired shard").floor
    }
}
