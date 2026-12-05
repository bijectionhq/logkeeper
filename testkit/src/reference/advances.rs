use std::sync::Arc;

use logkeeper_contract::{
    AdvanceInterval, Advances, BatchSeal, BoxFuture, KeeperId, MAX_ADVANCE_INTERVALS, MAX_ADVANCES, PoolFeed, ReadResult,
    Refusal, Scope, SegmentRef,
};
use logkeeper_keeper::AdvanceFeed;
use logkeeper_proto::SegRefusal;

use super::{MemoryLog, MemoryLogWorld};

impl MemoryLogWorld {
    /// Simulate losing the keeper advance history.
    pub fn reset_advance_feed(&mut self, keeper: KeeperId) {
        if let Some(feed) = self.advances.get_mut(&keeper) {
            *feed = AdvanceFeed::memory();
        }
    }

    /// Test retention without generating the default window of entries.
    pub fn set_advance_byte_limit(&mut self, keeper: KeeperId, limit: usize) {
        if let Some(feed) = self.advances.get_mut(&keeper) {
            feed.set_byte_limit(limit);
        }
    }

    pub(super) fn record_advances(&mut self, segment: &SegmentRef, seals: &[BatchSeal]) {
        let genesis = Arc::new(segment.genesis.clone());
        for member in segment.members() {
            if let Some(feed) = self.advances.get_mut(&member.keeper) {
                for seal in seals {
                    feed.record(segment.id, Arc::clone(&genesis), *seal, logkeeper_keeper::wall_us());
                }
            }
        }
    }
}

impl PoolFeed for MemoryLog {
    fn advances<'a>(
        &'a self,
        keeper: KeeperId,
        scope: &'a Scope,
        intervals: &'a [AdvanceInterval],
        limit: usize,
    ) -> BoxFuture<'a, ReadResult<Advances>> {
        Box::pin(async move {
            if self.cell != scope.cell || self.pool != scope.pool || scope.pool.is_reserved() {
                return Err(Refusal::NotInScope);
            }
            if intervals.is_empty() || intervals.len() > MAX_ADVANCE_INTERVALS as usize
                || intervals.iter().any(|interval| !interval.range.valid())
            {
                return Err(Refusal::InvalidBasis);
            }
            let limit = limit.min(MAX_ADVANCES as usize) as u32;
            let mut world = self.lock();
            let feed = world.advances.get_mut(&keeper).ok_or(Refusal::Unreachable)?;
            feed.prune(logkeeper_keeper::wall_us(), usize::MAX);
            feed.page(scope, intervals, limit)
                .map_err(|refusal| match refusal {
                    SegRefusal::CursorExpired { interval, floor } => Refusal::CursorExpired { interval, floor },
                    _ => Refusal::Corrupted,
                })
        })
    }
}
