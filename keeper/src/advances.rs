use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::io;
use std::ops::Bound::{Excluded, Included, Unbounded};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use logkeeper_contract::{
    AdvanceCursor, AdvanceInterval, AdvancePage, Advances, BatchSeal, Caller, CellId, FeedKey, FeedKeyRange,
    MAX_ADVANCE_INTERVALS, MAX_ADVANCES, Scope, SealAdvance, SegmentGenesis, SegmentId,
};
use logkeeper_proto::{Event, SegRefusal, SegReply};

const RETENTION_US: i64 = 60_000_000;
pub(crate) const SHARD_BYTES: usize = 64 << 20;
pub(crate) type ShardKey = (Scope, FeedKey);

#[derive(Clone)]
pub(crate) struct TimedAdvance {
    pub(crate) at_us: i64,
    pub(crate) entry: SealAdvance,
    charge: usize,
}

impl TimedAdvance {
    pub(crate) fn new(at_us: i64, entry: SealAdvance) -> Self {
        // Charge the full genesis even when multiple entries share it.
        let charge = 512 + entry.genesis.bytes().len();
        Self { at_us, entry, charge }
    }
}

#[derive(Clone, Default)]
pub(crate) struct AdvanceShard {
    pub(crate) floor: u64,
    pub(crate) entries: VecDeque<TimedAdvance>,
    pub(crate) bytes: usize,
}

impl AdvanceShard {
    pub(crate) fn push(&mut self, entry: TimedAdvance) -> bool {
        if entry.entry.sequence <= self.high()
            || self.entries.back().is_some_and(|back| entry.at_us < back.at_us)
        {
            return false;
        }
        self.bytes += entry.charge;
        self.entries.push_back(entry);
        true
    }

    fn high(&self) -> u64 {
        self.entries.back().map_or(self.floor, |entry| entry.entry.sequence)
    }

    fn expires_at(&self) -> Option<i64> {
        self.entries.front()?.at_us.checked_add(RETENTION_US)
    }

    fn evict(&mut self, now_us: i64, byte_limit: usize) {
        while self.bytes > byte_limit || self.expires_at().is_some_and(|at| at <= now_us) {
            let removed = self.entries.pop_front().expect("over retention");
            self.floor = removed.entry.sequence;
            self.bytes -= removed.charge;
        }
    }
}

#[derive(Clone, Default)]
struct ScopeFeed {
    high: u64,
    max_floor: u64,
    shards: BTreeMap<FeedKey, AdvanceShard>,
    active: BTreeSet<FeedKey>,
}

impl ScopeFeed {
    fn update(&mut self, key: &FeedKey) {
        let shard = &self.shards[key];
        self.high = self.high.max(shard.high());
        self.max_floor = self.max_floor.max(shard.floor);
        if shard.entries.is_empty() {
            self.active.remove(key);
        } else {
            self.active.insert(key.clone());
        }
    }

    fn floor(&self, range: &FeedKeyRange, after: u64) -> u64 {
        if after >= self.max_floor {
            return 0;
        }
        let bounds = (Included(&range.start), range.end.as_ref().map_or(Unbounded, Excluded));
        self.shards.range::<FeedKey, _>(bounds).map(|(_, shard)| shard.floor).max().unwrap_or(0)
    }

    fn entries(&self, interval: &AdvanceInterval, after: u64, limit: usize) -> Vec<SealAdvance> {
        if limit == 0 || after == self.high {
            return Vec::new();
        }
        let range = &interval.range;
        let bounds = (Included(&range.start), range.end.as_ref().map_or(Unbounded, Excluded));
        let mut first = BTreeMap::new();
        for key in self.active.range::<FeedKey, _>(bounds) {
            let entries = &self.shards[key].entries;
            let start = entries.partition_point(|entry| entry.entry.sequence <= after);
            for timed in entries.iter().skip(start) {
                let seq = timed.entry.sequence;
                if first.len() == limit {
                    if first.last_key_value().is_some_and(|(&last, _)| seq >= last) {
                        break;
                    }
                    first.pop_last();
                }
                first.insert(seq, &timed.entry);
            }
        }
        first.into_values().cloned().collect()
    }
}

/// Keeper-local feed with a sequence per scope and a retention shard per feed key.
#[derive(Clone)]
pub struct AdvanceFeed {
    generation: u128,
    byte_limit: usize,
    scopes: HashMap<Scope, ScopeFeed>,
    deadlines: BTreeSet<(i64, Scope, FeedKey)>,
    dirty: HashSet<ShardKey>,
}

impl AdvanceFeed {
    fn new(generation: u128) -> Self {
        Self {
            generation,
            byte_limit: SHARD_BYTES,
            scopes: HashMap::new(),
            deadlines: BTreeSet::new(),
            dirty: HashSet::new(),
        }
    }

    /// A process-local generation for an in-process state machine.
    pub fn memory() -> Self {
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

    pub(crate) fn watermarks(&self) -> HashMap<Scope, u64> {
        self.scopes.iter().map(|(scope, state)| (scope.clone(), state.high)).collect()
    }

    /// Change the per-key byte budget. In-process harnesses use this to exercise overflow.
    pub fn set_byte_limit(&mut self, bytes: usize) {
        self.byte_limit = bytes.min(SHARD_BYTES);
        let keys: Vec<_> = self.deadlines.iter().map(|(_, scope, key)| (scope.clone(), key.clone())).collect();
        for (scope, key) in keys {
            self.evict_shard(&scope, &key, i64::MIN);
        }
    }

    /// Record a durable observation in an in-process feed.
    pub fn record(&mut self, segment: SegmentId, genesis: Arc<SegmentGenesis>, seal: BatchSeal, at_us: i64) {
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
        let shard = state.shards.entry(key.clone()).or_default();
        let deadline = shard.expires_at();
        let at_us = shard.entries.back().map_or(at_us, |last| at_us.max(last.at_us));
        let entry = SealAdvance {
            sequence, segment, db: genesis.db.clone(), feed_key: key.clone(), seal, genesis,
        };
        if !shard.push(TimedAdvance::new(at_us, entry)) {
            return false;
        }
        shard.evict(at_us, self.byte_limit);
        let next = shard.expires_at();
        state.update(&key);
        self.update_deadline(&scope, &key, deadline, next);
        self.dirty.insert((scope, key));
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
        let before = shard.floor;
        let old = shard.expires_at();
        shard.evict(now_us, self.byte_limit);
        let next = shard.expires_at();
        if shard.floor != before {
            self.dirty.insert((scope.clone(), key.clone()));
        }
        state.update(key);
        self.update_deadline(scope, key, old, next);
    }

    /// Retire due shards without visiting inactive keys.
    pub fn prune(&mut self, now_us: i64, limit: usize) -> bool {
        for _ in 0..limit {
            let Some((_, scope, key)) = self.deadlines.first().filter(|(at, _, _)| *at <= now_us).cloned() else {
                return false;
            };
            self.evict_shard(&scope, &key, now_us);
        }
        self.deadlines.first().is_some_and(|(at, _, _)| *at <= now_us)
    }

    pub(crate) fn snapshot_dirty(&mut self) -> Vec<(ShardKey, AdvanceShard)> {
        let scopes = &self.scopes;
        self.dirty.drain().map(|(scope, key)| {
            let shard = scopes[&scope].shards[&key].clone();
            ((scope, key), shard)
        }).collect()
    }

    pub(crate) fn restore_shard(&mut self, (scope, key): ShardKey, shard: AdvanceShard) {
        if let Some(at) = shard.expires_at() {
            self.deadlines.insert((at, scope.clone(), key.clone()));
        }
        let state = self.scopes.entry(scope).or_default();
        state.shards.insert(key.clone(), shard);
        state.update(&key);
    }

    /// Read requested intervals in one scope. The caller must authorize the scope.
    pub fn page(&self, scope: &Scope, intervals: &[AdvanceInterval], limit: u32) -> Result<Advances, SegRefusal> {
        if intervals.len() > MAX_ADVANCE_INTERVALS as usize || intervals.is_empty()
            || intervals.iter().any(|interval| !interval.range.valid())
        {
            return Err(SegRefusal::Malformed);
        }
        let limit = limit.min(MAX_ADVANCES) as usize;
        let state = self.scopes.get(scope);
        let high = state.map_or(0, |state| state.high);
        let pages = intervals.iter().enumerate().map(|(index, interval)| {
            let after = interval.cursor.as_ref().map_or(0, |cursor| cursor.sequence);
            let valid = after <= high && interval.cursor.as_ref().is_none_or(|cursor| {
                cursor.generation == self.generation && cursor.scope == *scope
                    && cursor.range.valid() && cursor.range.covers(&interval.range)
            });
            let cursor = |sequence| AdvanceCursor {
                generation: self.generation, sequence, scope: scope.clone(), range: interval.range.clone(),
            };
            let floor = state.map_or(0, |state| state.floor(&interval.range, if valid { after } else { 0 }));
            if !valid || after < floor {
                return Err(SegRefusal::CursorExpired { interval: index as u32, floor: cursor(floor) });
            }
            let entries = state.map_or_else(Vec::new, |state| state.entries(interval, after, limit));
            let sequence = entries.last().map_or(if limit == 0 { after } else { high }, |entry| entry.sequence);
            Ok(AdvancePage { entries, next: cursor(sequence) })
        }).collect::<Result<_, _>>()?;
        Ok(Advances { pages })
    }

    pub fn read(
        &self,
        caller: &Caller,
        keeper_cell: Option<&CellId>,
        scope: &Scope,
        intervals: &[AdvanceInterval],
        limit: u32,
    ) -> SegReply {
        let scoped = logkeeper_law::in_scope(
            caller.scope.cell == scope.cell,
            caller.scope.pool == scope.pool,
            scope.pool.is_reserved(),
        );
        if !scoped || keeper_cell.is_some_and(|cell| *cell != scope.cell) {
            return SegReply::Refused(SegRefusal::NotInScope);
        }
        self.page(scope, intervals, limit)
            .map_or_else(SegReply::Refused, SegReply::Advances)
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
