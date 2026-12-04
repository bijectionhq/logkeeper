use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque, hash_map::Entry};
use std::io;
use std::ops::Bound::{Excluded, Included, Unbounded};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use logkeeper_contract::{
    AdvanceCursor, AdvanceInterval, AdvancePage, Advances, BatchSeal, FeedKey, MAX_ADVANCE_INTERVALS,
    MAX_ADVANCES, Scope, SealAdvance, SegmentGenesis, SegmentId,
};
use logkeeper_proto::{Event, SegRefusal, SegReply};

use super::{Caller, Segments, Slot};

/// Number of advances retained per keeper, across all scopes.
pub(crate) const ADVANCE_RETENTION: usize = 4096;

/// Keeper-local bounded advance index with ordered seeks by scope and feed key.
#[derive(Clone)]
pub struct AdvanceFeed {
    incarnation: u128,
    limit: usize,
    floor: u64,
    entries: VecDeque<SealAdvance>,
    scopes: HashMap<Scope, BTreeMap<FeedKey, BTreeSet<u64>>>,
    geneses: HashMap<SegmentId, (Arc<SegmentGenesis>, usize)>,
}

impl AdvanceFeed {
    fn new(incarnation: u128) -> Self {
        Self {
            incarnation,
            limit: ADVANCE_RETENTION,
            floor: 0,
            entries: VecDeque::new(),
            scopes: HashMap::new(),
            geneses: HashMap::new(),
        }
    }

    /// A process-local incarnation for an in-process state machine.
    pub fn memory() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self::new(u128::from(NEXT.fetch_add(1, Ordering::Relaxed)))
    }

    pub(crate) fn fresh() -> io::Result<Self> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Self::new(u128::from_be_bytes(bytes)))
    }

    /// Adjust the count bound, retiring entries immediately if necessary.
    pub fn set_retention(&mut self, limit: usize) {
        self.limit = limit.min(ADVANCE_RETENTION);
        self.evict();
    }

    fn high(&self) -> u64 {
        self.entries.back().map_or(self.floor, |entry| entry.keeper_seq)
    }

    pub fn record(&mut self, segment: SegmentId, genesis: Arc<SegmentGenesis>, seal: BatchSeal) {
        let keeper_seq = self.high().checked_add(1).expect("keeper sequence exhausted");
        let retained = self.geneses.entry(segment).or_insert((genesis, 0));
        retained.1 += 1;
        let genesis = Arc::clone(&retained.0);
        let db = genesis.db.clone();
        let feed_key = genesis.feed_key.clone();
        let scope = Scope { cell: db.cell.clone(), pool: db.pool.clone() };
        self.scopes.entry(scope).or_default().entry(feed_key.clone()).or_default().insert(keeper_seq);
        self.entries.push_back(SealAdvance { keeper_seq, segment, db, feed_key, seal, genesis });
        self.evict();
    }

    fn evict(&mut self) {
        while self.entries.len() > self.limit {
            let removed = self.entries.pop_front().expect("over retention");
            self.floor = removed.keeper_seq;
            let (_, count) = self.geneses.get_mut(&removed.segment).expect("retained genesis");
            *count -= 1;
            if *count == 0 {
                self.geneses.remove(&removed.segment);
            }
            let scope = Scope { cell: removed.db.cell, pool: removed.db.pool };
            if let Entry::Occupied(mut scope) = self.scopes.entry(scope) {
                let keys = scope.get_mut();
                let seqs = keys.get_mut(&removed.feed_key).expect("indexed advance");
                seqs.remove(&self.floor);
                if seqs.is_empty() {
                    keys.remove(&removed.feed_key);
                }
                if keys.is_empty() {
                    scope.remove();
                }
            }
        }
    }

    /// Read requested intervals in one scope. The caller must authorize the scope.
    pub fn page(
        &self,
        scope: &Scope,
        intervals: &[AdvanceInterval],
        limit: u32,
    ) -> Result<Advances, SegRefusal> {
        if intervals.len() > MAX_ADVANCE_INTERVALS as usize || intervals.is_empty()
            || intervals.iter().any(|interval| !interval.range.valid())
        {
            return Err(SegRefusal::Malformed);
        }
        let limit = limit.min(MAX_ADVANCES) as usize;
        let high = self.high();
        let pages = intervals.iter().enumerate().map(|(index, interval)| {
            let after = interval.cursor.as_ref().map_or(0, |cursor| cursor.keeper_seq);
            if after < self.floor || after > high
                || interval.cursor.as_ref().is_some_and(|cursor| {
                    cursor.incarnation != self.incarnation || cursor.scope != *scope
                        || !cursor.range.valid() || !cursor.range.covers(&interval.range)
                })
            {
                return Err(SegRefusal::CursorExpired {
                    interval: index as u32, floor: self.floor, incarnation: self.incarnation,
                });
            }
            let entries = self.interval_entries(scope, interval, after, limit);
            let keeper_seq = entries.last().map_or_else(
                || if limit == 0 { after } else { high },
                |entry| entry.keeper_seq,
            );
            Ok(AdvancePage {
                entries,
                next: AdvanceCursor {
                    incarnation: self.incarnation,
                    keeper_seq,
                    scope: scope.clone(),
                    range: interval.range.clone(),
                },
            })
        }).collect::<Result<_, _>>()?;
        Ok(Advances { pages })
    }

    fn interval_entries(
        &self,
        scope: &Scope,
        interval: &AdvanceInterval,
        after: u64,
        limit: usize,
    ) -> Vec<SealAdvance> {
        let Some(keys) = self.scopes.get(scope).filter(|_| limit != 0 && after < self.high()) else {
            return Vec::new();
        };
        let start = Included(&interval.range.start);
        let end = interval.range.end.as_ref().map_or(Unbounded, Excluded);
        let mut first = BTreeSet::new();
        for (_, seqs) in keys.range::<FeedKey, _>((start, end)) {
            for seq in seqs.range((Excluded(after), Unbounded)) {
                if first.len() == limit {
                    if first.last().is_some_and(|last| seq >= last) {
                        break;
                    }
                    first.pop_last();
                }
                first.insert(*seq);
            }
        }
        first.into_iter().map(|seq| self.entries[(seq - self.floor - 1) as usize].clone()).collect()
    }

    pub(crate) fn snapshot(&self) -> (u64, Vec<SealAdvance>) {
        (self.floor, self.entries.iter().cloned().collect())
    }

    pub(crate) fn restore_floor(&mut self, floor: u64) {
        self.floor = floor;
    }
}

impl Segments {
    pub(crate) fn read_advances(
        &self,
        caller: &Caller,
        scope: &Scope,
        intervals: &[AdvanceInterval],
        limit: u32,
    ) -> SegReply {
        let scoped = logkeeper_law::in_scope(
            caller.scope.cell == scope.cell,
            caller.scope.pool == scope.pool,
            scope.pool.is_reserved(),
        );
        if !scoped || self.cell.as_ref().is_some_and(|cell| *cell != scope.cell) {
            return SegReply::Refused(SegRefusal::NotInScope);
        }
        self.advances.page(scope, intervals, limit)
            .map_or_else(SegReply::Refused, SegReply::Advances)
    }

    /// Repair emits Accepted on a fenced segment and has no feed entry.
    pub(crate) fn event_advance(&self, event: &Event) -> Option<(SegmentId, Arc<SegmentGenesis>, BatchSeal)> {
        let (segment, seal) = advance_seal(event)?;
        let Slot::Live(live) = self.slots.get(&segment)? else { return None };
        (!live.fenced).then(|| (segment, Arc::clone(&live.genesis), seal))
    }
}

pub(crate) fn advance_seal(event: &Event) -> Option<(SegmentId, BatchSeal)> {
    match event {
        Event::Accepted { segment, seals, .. } if seals.len() == 1 => Some((*segment, seals[0])),
        Event::SealNoted { segment, seal } => Some((*segment, *seal)),
        _ => None,
    }
}
