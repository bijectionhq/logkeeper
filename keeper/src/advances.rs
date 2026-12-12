#[cfg(test)]
pub(crate) mod local_tests;
mod index;
mod outbox;
mod owner;
mod shard;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::ops::Bound::{Excluded, Unbounded};
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};

use logkeeper_contract::{BatchSeal, FeedKey, FeedKeyRange, Scope, SealAdvance, SegmentGenesis, SegmentId};
use logkeeper_proto::Event;

#[cfg(test)]
use self::local_tests::{AdvanceCursor, AdvanceInterval, AdvancePage, Advances, LocalReadError, MAX_ADVANCE_INTERVALS};

use index::RangeIndex;
pub use outbox::{OutboxAdvance, OutboxPosition, OutboxRead};
pub use owner::OwnerStream;
pub(crate) use owner::{OwnerImage, OwnerImageHead, ReplayRecord};
pub(crate) use shard::{AdvanceMeta, AdvanceShard, RETENTION_US, SHARD_BYTES};
use shard::RetainedAdvance;

pub(crate) type ShardKey = (Scope, FeedKey);

pub(crate) enum ShardImage {
    Live(AdvanceShard),
    Removed(u64),
}

#[derive(Default)]
pub(crate) struct AdvanceSnapshot {
    pub(crate) shards: Vec<(ShardKey, ShardImage)>,
    pub(crate) floors: Vec<(Scope, u64)>,
}

#[derive(Clone, Default)]
struct ScopeFeed {
    high: u64,
    retired_floor: u64,
    shards: BTreeMap<FeedKey, AdvanceShard>,
    index: RangeIndex,
}

impl ScopeFeed {
    fn select(
        &self, range: &FeedKeyRange, after: u64, limit: usize,
    ) -> io::Result<Vec<RetainedAdvance>> {
        if limit == 0 || after == self.high {
            return Ok(Vec::new());
        }
        self.index.first(range, after, limit).into_iter()
            .map(|seq| self.shards[self.index.key(seq)].select(seq)).collect()
    }

    fn floor(&self, range: &FeedKeyRange) -> u64 {
        // A removed key leaves only the scope watermark. Remaining keys
        // contribute their exact floors.
        self.retired_floor.max(self.index.floor(range))
    }
}

/// Keeper-local feed with a sequence per scope and a retention shard per feed key.
#[derive(Clone)]
pub(crate) struct AdvanceFeed {
    generation: u128,
    byte_limit: usize,
    scopes: HashMap<Scope, ScopeFeed>,
    deadlines: BTreeSet<(i64, Scope, FeedKey)>,
    dirty: HashSet<ShardKey>,
    removed: HashMap<ShardKey, u64>,
    dirty_floors: HashSet<Scope>,
    dispatch: BTreeSet<ShardKey>,
    last_dispatch: Option<ShardKey>,
}

impl AdvanceFeed {
    fn new(generation: u128) -> Self {
        Self {
            generation,
            byte_limit: SHARD_BYTES,
            scopes: HashMap::new(),
            deadlines: BTreeSet::new(),
            dirty: HashSet::new(),
            removed: HashMap::new(),
            dirty_floors: HashSet::new(),
            dispatch: BTreeSet::new(),
            last_dispatch: None,
        }
    }

    /// A process-local generation for an in-process state machine.
    #[cfg(test)]
    pub(crate) fn memory() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self::new(u128::from(NEXT.fetch_add(1, Ordering::Relaxed)))
    }

    pub(crate) fn unloaded() -> Self {
        Self::new(0)
    }

    pub(crate) fn fresh() -> io::Result<Self> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Self::new(u128::from_be_bytes(bytes)))
    }

    pub(crate) fn generation(&self) -> u128 {
        self.generation
    }

    pub(crate) fn set_generation(&mut self, generation: u128) {
        self.generation = generation;
    }

    pub(crate) fn has_source_work(&self, scope: &Scope) -> bool {
        self.scopes
            .get(scope)
            .is_some_and(|state| !state.shards.is_empty())
    }

    pub(crate) fn scope_high(&self, scope: &Scope) -> u64 {
        self.scopes.get(scope).map_or(0, |state| state.high)
    }

    pub(crate) fn watermarks(&self) -> HashMap<Scope, u64> {
        self.scopes.iter().map(|(scope, state)| (scope.clone(), state.high)).collect()
    }

    /// Change the per-key byte budget. In-process harnesses use this to exercise overflow.
    #[cfg(test)]
    pub(crate) fn set_byte_limit(&mut self, bytes: usize) {
        self.byte_limit = bytes.min(SHARD_BYTES);
        let keys: Vec<_> = self.scopes.iter().flat_map(|(scope, state)| {
            state.shards.keys().map(move |key| (scope.clone(), key.clone()))
        }).collect();
        for (scope, key) in keys {
            self.evict_shard(&scope, &key, i64::MIN);
        }
    }

    /// Record a durable observation in an in-process feed.
    #[cfg(test)]
    pub(crate) fn record(&mut self, segment: SegmentId, genesis: Arc<SegmentGenesis>, seal: BatchSeal, at_us: i64) {
        let scope = scope_of(&genesis);
        let sequence = self.scopes.get(&scope).map_or(0, |state| state.high)
            .checked_add(1).expect("advance sequence exhausted");
        assert!(self.record_at(sequence, segment, genesis, seal, at_us));
    }

    pub(crate) fn record_at(
        &mut self, sequence: u64, segment: SegmentId, genesis: Arc<SegmentGenesis>, seal: BatchSeal, at_us: i64,
    ) -> bool {
        let scope = scope_of(&genesis);
        let key = genesis.feed_key.clone();
        let state = self.scopes.entry(scope.clone()).or_default();
        let previous = state.shards.get(&key);
        if sequence <= previous.map_or(0, AdvanceShard::high) || !state.index.insert(&key, sequence) {
            return false;
        }
        let old = previous.and_then(AdvanceShard::deadline);
        let shard = state.shards.entry(key.clone()).or_insert_with(|| AdvanceShard::new(at_us));
        let entry = SealAdvance {
            sequence, segment, db: genesis.db.clone(), feed_key: key.clone(), seal, genesis,
        };
        shard.push(entry, at_us);
        state.high = state.high.max(sequence);
        let next = shard.deadline();
        self.update_deadline(&scope, &key, old, next);
        let shard_key = (scope, key);
        self.removed.remove(&shard_key);
        self.dirty.insert(shard_key.clone());
        self.dispatch.insert(shard_key.clone());
        self.evict_shard(&shard_key.0, &shard_key.1, at_us);
        true
    }

    fn update_deadline(&mut self, scope: &Scope, key: &FeedKey, old: Option<i64>, next: Option<i64>) {
        if old != next {
            if let Some(at) = old {
                self.deadlines.remove(&(at, scope.clone(), key.clone()));
            }
            if let Some(at) = next {
                self.deadlines.insert((at, scope.clone(), key.clone()));
            }
        }
    }

    fn evict_shard(&mut self, scope: &Scope, key: &FeedKey, now_us: i64) {
        let state = self.scopes.get_mut(scope).expect("indexed scope");
        let shard = state.shards.get_mut(key).expect("indexed shard");
        let old = shard.deadline();
        let before = shard.floor;
        shard.evict(now_us, self.byte_limit, |sequence| state.index.remove(key, sequence));
        let floor = shard.floor;
        let next = if shard.retired(now_us) {
            state.shards.remove(key);
            state.index.set_floor(key, 0);
            if floor > state.retired_floor {
                state.retired_floor = floor;
                self.dirty_floors.insert(scope.clone());
            }
            let removed = (scope.clone(), key.clone());
            self.dirty.remove(&removed);
            self.dispatch.remove(&removed);
            self.removed.insert(removed, floor);
            None
        } else {
            if floor != before {
                state.index.set_floor(key, floor);
                self.dirty.insert((scope.clone(), key.clone()));
            }
            shard.deadline()
        };
        self.update_deadline(scope, key, old, next);
    }

    /// Retire due shards without visiting inactive keys.
    pub(crate) fn prune(&mut self, now_us: i64, limit: usize) -> bool {
        for _ in 0..limit {
            let Some((_, scope, key)) = self.deadlines.first().filter(|(at, _, _)| *at <= now_us).cloned() else {
                return false;
            };
            self.evict_shard(&scope, &key, now_us);
        }
        self.deadlines.first().is_some_and(|(at, _, _)| *at <= now_us)
    }

    pub(crate) fn has_dirty(&self) -> bool {
        !self.dirty.is_empty() || self.has_removals()
    }

    /// Take activation hints in bounded turns. A key becoming dirty again
    /// cannot keep keys later in the index from getting a turn.
    pub(crate) fn take_dispatch(&mut self, limit: usize) -> Vec<ShardKey> {
        let mut keys = Vec::new();
        for _ in 0..limit {
            let next = self.last_dispatch.as_ref()
                .and_then(|last| self.dispatch.range::<ShardKey, _>((Excluded(last), Unbounded)).next())
                .or_else(|| self.dispatch.first());
            let Some(key) = next.cloned() else { break };
            self.dispatch.remove(&key);
            self.last_dispatch = Some(key.clone());
            keys.push(key);
        }
        keys
    }

    pub(crate) fn has_removals(&self) -> bool {
        !self.removed.is_empty()
    }

    pub(crate) fn snapshot_dirty(&mut self) -> AdvanceSnapshot {
        let scopes = &self.scopes;
        let shards = std::mem::take(&mut self.dirty).into_iter().map(|(scope, key)| {
            let shard = scopes[&scope].shards[&key].clone();
            ((scope, key), ShardImage::Live(shard))
        }).chain(std::mem::take(&mut self.removed).into_iter().map(|(key, floor)| (key, ShardImage::Removed(floor))))
            .collect();
        let floors = std::mem::take(&mut self.dirty_floors).into_iter().map(|scope| {
            let floor = scopes[&scope].retired_floor;
            (scope, floor)
        }).collect();
        AdvanceSnapshot { shards, floors }
    }

    pub(crate) fn restore_floor(&mut self, scope: Scope, floor: u64) {
        let state = self.scopes.entry(scope.clone()).or_default();
        state.high = state.high.max(floor);
        state.retired_floor = state.retired_floor.max(floor);
    }

    pub(crate) fn restore_removed(&mut self, key: ShardKey, floor: u64) {
        self.restore_floor(key.0.clone(), floor);
        self.dirty_floors.insert(key.0.clone());
        self.removed.insert(key, floor);
    }

    pub(crate) fn restore_shard(&mut self, (scope, key): ShardKey, shard: AdvanceShard) -> bool {
        if let Some(at) = shard.deadline() {
            self.deadlines.insert((at, scope.clone(), key.clone()));
        }
        let state = self.scopes.entry(scope.clone()).or_default();
        state.high = state.high.max(shard.high());
        if shard.floor != 0 {
            state.index.set_floor(&key, shard.floor);
        }
        if !shard.index.iter().all(|meta| state.index.insert(&key, meta.sequence)) {
            return false;
        }
        if !shard.index.is_empty() {
            self.dispatch.insert((scope, key.clone()));
        }
        state.shards.insert(key, shard).is_none()
    }

    #[cfg(test)]
    pub(crate) fn page(&self, scope: &Scope, intervals: &[AdvanceInterval], limit: u32) -> Result<Advances, LocalReadError> {
        if intervals.len() > MAX_ADVANCE_INTERVALS as usize || intervals.is_empty()
            || intervals.iter().any(|interval| !interval.range.valid())
        {
            return Err(LocalReadError::Malformed);
        }
        let limit = limit.min(logkeeper_contract::MAX_ADVANCES) as usize;
        let state = self.scopes.get(scope);
        let high = state.map_or(0, |state| state.high);
        let cursor = |interval: &AdvanceInterval, sequence| AdvanceCursor {
            generation: self.generation, sequence, scope: scope.clone(), range: interval.range.clone(),
        };
        let mut positions = Vec::with_capacity(intervals.len());
        for (index, interval) in intervals.iter().enumerate() {
            let after = interval.cursor.as_ref().map_or(0, |cursor| cursor.sequence);
            let valid = after <= high && interval.cursor.as_ref().is_none_or(|cursor| {
                cursor.generation == self.generation && cursor.scope == *scope
                    && cursor.range.valid() && cursor.range.covers(&interval.range)
            });
            let floor = state.map_or(0, |state| state.floor(&interval.range));
            if !valid || after < floor {
                return Err(LocalReadError::CursorExpired { interval: index as u32, floor: cursor(interval, floor) });
            }
            positions.push(after);
        }
        let pages = intervals.iter().zip(positions).map(|(interval, after)| {
            let selected = state.map_or_else(|| Ok(Vec::new()), |state| state.select(&interval.range, after, limit))
                .map_err(|_| LocalReadError::Unavailable)?;
            let entries = selected.into_iter().map(RetainedAdvance::load).collect::<io::Result<Vec<_>>>()
                .map_err(|_| LocalReadError::Unavailable)?;
            let sequence = entries.last().map_or(if limit == 0 { after } else { high }, |entry| entry.sequence);
            Ok(AdvancePage { entries, next: cursor(interval, sequence) })
        }).collect::<Result<_, _>>()?;
        Ok(Advances { pages })
    }


}

pub(crate) fn scope_of(genesis: &SegmentGenesis) -> Scope {
    Scope { cell: genesis.db.cell.clone(), pool: genesis.db.pool.clone() }
}

pub(crate) fn advance_seal(event: &Event) -> Option<(SegmentId, BatchSeal)> {
    match event {
        Event::Accepted { segment, seals, .. } if seals.len() == 1 => Some((*segment, seals[0])),
        Event::SealNoted { segment, seal } => Some((*segment, *seal)),
        _ => None,
    }
}
