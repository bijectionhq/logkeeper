use bytes::Bytes;

use logkeeper_contract::{
    BatchSeal, BoxFuture, DbRef, Feed, Fresh, Head, HeadReads, Lsn, Member, Page, PlainBatch, Predecessor, Query, ReadResult, SegmentReads,
    Record, RecoveryBound, Refusal, SegmentId, SegmentKeyError, SegmentKeys, SegmentRef, Versioned,
    feed_via, open_record_payload,
};

use super::MemoryLog;

impl MemoryLog {
    pub(super) fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Option<Versioned<Head>>>> {
        Box::pin(async move {
            self.scoped_cell(db)?;
            let record = self.lock().head_record(db)?.cloned();
            if let Some(record) = &record {
                self.scoped_head(db, &record.head)?;
            }
            Ok(record.map(Versioned::from))
        })
    }

    fn query<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Query>> {
        Box::pin(async move {
            self.scoped_segment(segment)?;
            let world = self.lock();
            let state = world.segments.get(&segment.id).ok_or(Refusal::NotFound)?;
            let end = state.end();
            // `accept_on_minority`: one member holds records above `end`.
            let target = Lsn(end.0 + world.hooks.minority_len(segment.id));
            Ok(Query {
                fenced: state.fenced,
                target,
                commit: end,
                last_masking: state.last_masking(end),
            })
        })
    }

    fn predecessor<'a>(
        &'a self,
        segment: &'a SegmentRef,
    ) -> BoxFuture<'a, ReadResult<Option<SegmentRef>>> {
        Box::pin(async move {
            self.scoped_segment(segment)?;
            let Predecessor::Segment { id, .. } = &segment.genesis.predecessor else {
                return Ok(None);
            };
            let world = self.lock();
            let state = world.segments.get(id).ok_or(Refusal::NotFound)?;
            Ok(Some(SegmentRef::new(state.genesis.clone())))
        })
    }

    fn read<'a>(
        &'a self,
        segment: &'a SegmentRef,
        from: Lsn,
        max: usize,
    ) -> BoxFuture<'a, ReadResult<Page>> {
        Box::pin(async move {
            self.scoped_segment(segment)?;
            let segment_keys = self.lock().segment_keys.clone();
            let (raw_records, committed, sealed, chain) = {
                let world = self.lock();
                let state = world
                    .segments
                    .get(&segment.id)
                    .filter(|state| !state.dropped)
                    .ok_or(Refusal::NotFound)?;
                let recorded = world.ends.get(&segment.id).copied();
                let committed = recorded.unwrap_or_else(|| state.end());
                let from = from.max(state.genesis.base);
                if from < state.base {
                    return Err(Refusal::Trimmed { base: state.base });
                }
                let base = state.genesis.base.0;
                let start = from.0;
                let raw: Vec<(Lsn, Record)> = (start..=committed.0)
                    .take(max)
                    .map(|at| (Lsn(at), state.records[(at - base) as usize].clone()))
                    .collect();
                if let Some((last, _)) = raw.last() {
                    let end = state.end_holding(*last).ok_or(Refusal::Corrupted)?;
                    for batch_end in state.batch_ends.range(from..=end).map(|(end, _)| *end) {
                        state.checked_plain_batch(segment.id, batch_end)?;
                    }
                }
                let chain = match raw.last() {
                    Some((last, _)) => state.chain_at(segment.id, *last),
                    None => state.chain_at(segment.id, Lsn(start.saturating_sub(1))),
                };
                (raw, committed, recorded.is_some(), chain)
            };
            if raw_records.is_empty() {
                return Ok(Page {
                    records: Vec::new(),
                    committed,
                    sealed,
                    chain,
                });
            }
            let seg_key = segment_keys
                .get(segment.db(), segment.id)
                .await
                .map_err(|e| match e {
                    SegmentKeyError::Punctured => Refusal::Punctured,
                    SegmentKeyError::NotFound => Refusal::NotFound,
                    _ => Refusal::Unreachable,
                })?;
            let mut records = Vec::with_capacity(raw_records.len());
            for (pos, rec) in raw_records {
                let pt = open_record_payload(
                    &seg_key.key,
                    segment.id,
                    pos,
                    rec.masking,
                    &rec.bytes,
                )
                .map_err(|_| Refusal::Corrupted)?;
                records.push((
                    pos,
                    Record {
                        bytes: Bytes::from(pt),
                        masking: rec.masking,
                        plain_commit: rec.plain_commit,
                    },
                ));
            }
            Ok(Page {
                records,
                committed,
                sealed,
                chain,
            })
        })
    }

    fn fresh<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Fresh>> {
        Box::pin(async move {
            loop {
                let head = self.head(db).await?.ok_or(Refusal::NotFound)?;
                let Some(segment) = head.value.segment() else {
                    return Ok(Fresh::Settled(head));
                };
                let query = self.query(&segment).await?;
                if query.committed() {
                    return Ok(Fresh::Hot {
                        head,
                        segment,
                        query,
                    });
                }
                if self.head(db).await?.map(|h| h.version) == Some(head.version) {
                    return Err(Refusal::Unreachable);
                }
            }
        })
    }

    fn genesis<'a>(
        &'a self,
        segment: SegmentId,
        _members: &'a [Member],
    ) -> BoxFuture<'a, ReadResult<SegmentRef>> {
        Box::pin(async move {
            let world = self.lock();
            let state = world
                .segments
                .get(&segment)
                .filter(|state| !state.dropped)
                .ok_or(Refusal::NotFound)?;
            self.scoped_domain(&state.genesis.db, &state.genesis.domain)?;
            Ok(SegmentRef::new(state.genesis.clone()))
        })
    }
}

impl MemoryLog {
    /// HEADS-v1 H3: the seal of the last batch at or below the committed
    /// position (`query`'s `commit`, the segment's end here); `None` while
    /// no batch is.
    fn latest_seal<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Option<BatchSeal>>> {
        Box::pin(async move {
            self.scoped_segment(segment)?;
            let world = self.lock();
            let state = world.segments.get(&segment.id).ok_or(Refusal::NotFound)?;
            let commit = state.end();
            state.batch_ends.range(..=commit).next_back()
                .map(|(last, _)| state.checked_plain_batch(segment.id, *last).map(|batch| batch.seal))
                .transpose()
        })
    }

    /// HEADS-v1 H4: the seals of batches ending in `(after, committed]`,
    /// ascending, at most `max`; `Trimmed` below the retained base,
    /// `Punctured` once dropped.
    fn seals_after<'a>(
        &'a self,
        segment: &'a SegmentRef,
        after: Lsn,
        max: usize,
    ) -> BoxFuture<'a, ReadResult<Vec<BatchSeal>>> {
        Box::pin(async move {
            self.scoped_segment(segment)?;
            let world = self.lock();
            let state = world.segments.get(&segment.id).ok_or(Refusal::NotFound)?;
            if state.dropped {
                return Err(Refusal::Punctured);
            }
            let committed = world.ends.get(&segment.id).copied().unwrap_or_else(|| state.end());
            let from = Lsn(after.0.saturating_add(1)).max(state.genesis.base);
            if max == 0 || from > committed {
                return Ok(Vec::new());
            }
            if from < state.base {
                return Err(Refusal::Trimmed { base: state.base });
            }
            let mut ends: Vec<Lsn> = state
                .batch_ends
                .keys()
                .copied()
                .filter(|end| *end >= from && *end <= committed)
                .collect();
            ends.sort();
            ends.into_iter()
                .take(max)
                .map(|last| state.checked_plain_batch(segment.id, last).map(|batch| batch.seal))
                .collect()
        })
    }

    /// HEADS-v1 H9: the seal of the batch holding `at`.
    fn seal_holding<'a>(&'a self, segment: &'a SegmentRef, at: Lsn) -> BoxFuture<'a, ReadResult<BatchSeal>> {
        Box::pin(async move {
            self.scoped_segment(segment)?;
            let world = self.lock();
            let state = world.segments.get(&segment.id).ok_or(Refusal::NotFound)?;
            if state.dropped {
                return Err(Refusal::Punctured);
            }
            let committed = world.ends.get(&segment.id).copied().unwrap_or_else(|| state.end());
            if at < state.genesis.base || at > committed {
                return Err(Refusal::NotFound);
            }
            if at < state.base {
                return Err(Refusal::Trimmed { base: state.base });
            }
            let last = state
                .end_holding(at)
                .filter(|last| *last <= committed)
                .ok_or(Refusal::NotFound)?;
            state.checked_plain_batch(segment.id, last).map(|batch| batch.seal)
        })
    }
}

impl HeadReads for MemoryLog {
    fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Option<Versioned<Head>>>> {
        MemoryLog::head(self, db)
    }

    fn fresh<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Fresh>> {
        MemoryLog::fresh(self, db)
    }

    fn feed<'a>(&'a self, db: &'a DbRef, from: Lsn, max: usize) -> BoxFuture<'a, ReadResult<Feed>> {
        Box::pin(feed_via(self, self, db, from, max))
    }
}

impl SegmentReads for MemoryLog {
    fn query<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Query>> {
        MemoryLog::query(self, segment)
    }

    fn read<'a>(&'a self, segment: &'a SegmentRef, from: Lsn, max: usize) -> BoxFuture<'a, ReadResult<Page>> {
        MemoryLog::read(self, segment, from, max)
    }

    fn predecessor<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Option<SegmentRef>>> {
        MemoryLog::predecessor(self, segment)
    }

    fn genesis<'a>(&'a self, segment: SegmentId, members: &'a [Member]) -> BoxFuture<'a, ReadResult<SegmentRef>> {
        MemoryLog::genesis(self, segment, members)
    }

    fn latest_seal<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Option<BatchSeal>>> {
        MemoryLog::latest_seal(self, segment)
    }

    fn seals_after<'a>(&'a self, segment: &'a SegmentRef, after: Lsn, max: usize) -> BoxFuture<'a, ReadResult<Vec<BatchSeal>>> {
        MemoryLog::seals_after(self, segment, after, max)
    }

    fn plain_batch<'a>(&'a self, segment: &'a SegmentRef, at: Lsn) -> BoxFuture<'a, ReadResult<PlainBatch>> {
        Box::pin(async move {
            self.scoped_segment(segment)?;
            let world = self.lock();
            let state = world.segments.get(&segment.id).ok_or(Refusal::NotFound)?;
            if state.dropped {
                return Err(Refusal::Punctured);
            }
            let committed = world.ends.get(&segment.id).copied().unwrap_or_else(|| state.end());
            let last = state.end_holding(at).filter(|last| *last <= committed).ok_or(Refusal::NotFound)?;
            state.checked_plain_batch(segment.id, last)
        })
    }

    fn seal_holding<'a>(&'a self, segment: &'a SegmentRef, at: Lsn) -> BoxFuture<'a, ReadResult<BatchSeal>> {
        MemoryLog::seal_holding(self, segment, at)
    }

    fn recovery_bound<'a>(
        &'a self,
        segment: &'a SegmentRef,
        held: &'a BatchSeal,
    ) -> BoxFuture<'a, ReadResult<RecoveryBound>> {
        Box::pin(async move {
            self.scoped_segment(segment)?;
            let genesis = segment.genesis.header();
            if segment.id != genesis.id()
                || !genesis.well_formed()
                || held.previous_last >= held.last
                || !held.span_valid(genesis.base)
                || !held.verifies_batch(&genesis)
            {
                return Err(Refusal::Corrupted);
            }
            let world = self.lock();
            let state = world.segments.get(&segment.id).ok_or(Refusal::NotFound)?;
            if state.dropped {
                return Err(Refusal::Punctured);
            }
            if state.base > genesis.base {
                return Err(Refusal::Trimmed { base: state.base });
            }
            if held.last > state.end() {
                return Err(Refusal::Unreachable);
            }
            if !state.batch_ends.contains_key(&held.last) {
                return Err(Refusal::Corrupted);
            }
            // These batch ends and ciphertext records are the reference
            // quorum's authoritative chain. The held seal must name one of
            // its batches, with the original start and both digests.
            for (end, _) in state.batch_ends.range(..=held.last) {
                state.checked_plain_batch(segment.id, *end)?;
            }
            let stored = state.seal_at(segment.id, held.last, state.end());
            let span = logkeeper_law::SealSpan {
                previous_last: held.previous_last.0,
                last: held.last.0,
            };
            let through = logkeeper_law::recovery_bound(
                stored.previous_last.0,
                span,
                held.previous == stored.previous,
            )
            .filter(|_| held.reseals(&stored))
            .map(Lsn)
            .ok_or(Refusal::Corrupted)?;
            Ok(RecoveryBound { through, seal: *held })
        })
    }
}
