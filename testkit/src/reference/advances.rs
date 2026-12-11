use std::sync::Arc;
use std::time::Duration;

use logkeeper_contract::{
    AdvanceStream, BatchSeal, BoxFuture, FeedKeyRange, HeldAdvance, KeeperId, OwnerCursor,
    OwnerPage, OwnerReadError, PoolFeed, ReadResult, Refusal, SegmentRef,
};

use super::{MemoryLog, MemoryLogWorld};

impl MemoryLogWorld {
    pub(super) fn record_advances(&mut self, segment: &SegmentRef, seals: &[BatchSeal]) {
        let genesis = Arc::new(segment.genesis.clone());
        for member in segment.members() {
            for seal in seals {
                self.advances.record(
                    member.keeper,
                    segment.id,
                    Arc::clone(&genesis),
                    *seal,
                    logkeeper_keeper::wall_us(),
                );
            }
        }
    }
}

impl PoolFeed for MemoryLog {
    fn advances<'a>(
        &'a self,
        stream: &'a AdvanceStream,
        view: u64,
        owners: &'a [KeeperId],
        cursor: Option<&'a OwnerCursor>,
        interval: &'a FeedKeyRange,
        limit: usize,
    ) -> BoxFuture<'a, ReadResult<OwnerPage>> {
        Box::pin(async move {
            self.check_stream(stream)?;
            if view == 0 {
                return Err(Refusal::Busy);
            }
            logkeeper::read_advance_owners(
                stream,
                owners,
                interval,
                cursor,
                limit,
                |owner, cursor, limit| {
                    Box::pin(async move {
                        self.lock()
                            .advances
                            .page(stream, owner, cursor, interval, limit)
                    })
                },
            )
            .await
            .map_err(read_error)
        })
    }

    fn advance_position<'a>(
        &'a self,
        stream: &'a AdvanceStream,
        view: u64,
        owners: &'a [KeeperId],
    ) -> BoxFuture<'a, ReadResult<OwnerCursor>> {
        Box::pin(async move {
            self.check_stream(stream)?;
            if view == 0 {
                return Err(Refusal::Busy);
            }
            let owner = *owners.first().ok_or(Refusal::Unreachable)?;
            self.lock()
                .advances
                .position(stream, owner)
                .map_err(read_error)
        })
    }

    fn await_advance<'a>(
        &'a self,
        view: u64,
        cursor: &'a OwnerCursor,
        bound: Duration,
    ) -> BoxFuture<'a, ReadResult<HeldAdvance>> {
        Box::pin(async move {
            self.check_stream(&cursor.stream)?;
            if view == 0 {
                return Err(Refusal::Busy);
            }
            let changed = self.lock().advances.changed();
            crate::advance_feeds::hold(changed, cursor, bound, || {
                self.lock().advances.position(&cursor.stream, cursor.owner)
            })
            .await
            .map_err(read_error)
        })
    }
}

impl MemoryLog {
    /// R88 `Domain`, as `Log` and its keepers decide it: this cell's data
    /// pool, the handle's own or one whose forwarded geneses name the
    /// handle's storage domain (unknown: refused, fail closed).
    fn check_stream(&self, stream: &AdvanceStream) -> ReadResult<()> {
        if self.cell != stream.scope.cell || stream.scope.pool.is_reserved() {
            return Err(Refusal::NotInScope);
        }
        if self.pool == stream.scope.pool
            || self.lock().advances.pool_domain(&stream.scope).as_ref() == Some(&self.domain)
        {
            Ok(())
        } else {
            Err(Refusal::NotInScope)
        }
    }
}

fn read_error(error: OwnerReadError) -> Refusal {
    match error {
        OwnerReadError::Invalid => Refusal::Corrupted,
        OwnerReadError::Busy => Refusal::Busy,
        OwnerReadError::Unavailable => Refusal::Unreachable,
        OwnerReadError::CursorExpired { floor } => Refusal::CursorExpired { floor },
    }
}
