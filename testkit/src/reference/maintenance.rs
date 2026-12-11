use logkeeper_contract::{
    BoxFuture, Checkpoint, FenceCertificate, Lsn, Maintenance, Refusal, SegmentKeys, SegmentRef,
    UnknownCause, WriteError, WriteResult, admit_drop,
};

use super::MemoryLog;

impl MemoryLog {
    /// The keepers' fence. A handle whose key is the segment's
    /// `genesis.writer` is admitted at once (never `NotSilent`), as is any
    /// caller once the segment is fenced or its writer silenced
    /// (`MemoryLogWorld::silence`); others wait out `quiet`. Fencing again
    /// is idempotent and answers the same `E`.
    fn fence<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, WriteResult<FenceCertificate>> {
        Box::pin(async move {
            self.scoped_domain(segment.db())?;
            let mut world = self.lock();
            world.check_split_open(segment.db())?;
            match self.fence_locked(&mut world, segment.id) {
                Ok(fenced) => Ok(fenced.3),
                // `lose_quorum`: the fence was sent and reached no quorum.
                Err(Refusal::Unreachable) if world.hooks.lost_quorum(segment.id) => {
                    Err(WriteError::unknown(UnknownCause::Keepers))
                }
                Err(refusal) => Err(refusal.into()),
            }
        })
    }

    fn trim<'a>(
        &'a self,
        segment: &'a SegmentRef,
        coverage: &'a Checkpoint,
    ) -> BoxFuture<'a, WriteResult<()>> {
        Box::pin(async move {
            self.scoped_own(segment.db())?;
            if segment.genesis.writer != self.key {
                return Err(Refusal::NotWriter.into());
            }
            if coverage.db != *segment.db() || coverage.through.0.checked_add(1).is_none() {
                return Err(Refusal::InvalidBasis.into());
            }
            let verifier = self.lock().identities.clone();
            let roots = self.roots();
            coverage.verify(verifier.as_ref(), roots.as_ref())?;
            let mut world = self.lock();
            let state = world
                .segments
                .get_mut(&segment.id)
                .ok_or(Refusal::NotFound)?;
            let new_base = coverage
                .through
                .min(state.end())
                .0
                .checked_add(1)
                .ok_or(Refusal::InvalidBasis)?;
            state.base = state.base.max(Lsn(new_base));
            Ok(())
        })
    }

    fn drop_segment<'a>(
        &'a self,
        segment: &'a SegmentRef,
        coverage: &'a Checkpoint,
    ) -> BoxFuture<'a, WriteResult<()>> {
        Box::pin(async move {
            self.scoped_domain(segment.db())?;
            let (verifier, segment_keys) = {
                let w = self.lock();
                (w.identities.clone(), w.segment_keys.clone())
            };
            let roots = self.roots();
            admit_drop(self, self, segment, coverage, verifier.as_ref(), roots.as_ref()).await?;
            // Delete K_S first, then drop keeper bytes (IDEAL §0.1).
            segment_keys
                .delete(segment.db(), segment.id)
                .await
                .map_err(|_| WriteError::unknown(UnknownCause::Keepers))?;
            if let Some(state) = self.lock().segments.get_mut(&segment.id) {
                state.dropped = true;
            }
            Ok(())
        })
    }
}

impl Maintenance for MemoryLog {
    fn fence<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, WriteResult<FenceCertificate>> {
        MemoryLog::fence(self, segment)
    }

    fn trim<'a>(&'a self, segment: &'a SegmentRef, coverage: &'a Checkpoint) -> BoxFuture<'a, WriteResult<()>> {
        MemoryLog::trim(self, segment, coverage)
    }

    fn drop_segment<'a>(
        &'a self,
        segment: &'a SegmentRef,
        coverage: &'a Checkpoint,
    ) -> BoxFuture<'a, WriteResult<()>> {
        MemoryLog::drop_segment(self, segment, coverage)
    }
}
