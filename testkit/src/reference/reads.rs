use bytes::Bytes;

use logkeeper_contract::{
    BoxFuture, DbRef, Fresh, Head, HeadVersion, Lsn, Member, Page, Predecessor, Query, ReadResult, Reads,
    Record, Refusal, SegmentId, SegmentKeyError, SegmentKeys, SegmentRef, Versioned,
    open_record_payload,
};

use super::MemoryLog;

impl MemoryLog {
    pub(super) fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Option<Versioned<Head>>>> {
        Box::pin(async move {
            self.scoped(db)?;
            Ok(self.lock().heads.get(db).map(|(value, version)| Versioned {
                value: value.clone(),
                version: HeadVersion(*version),
            }))
        })
    }

    fn query<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Query>> {
        Box::pin(async move {
            self.scoped(segment.db())?;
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
            self.scoped(segment.db())?;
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
            self.scoped(segment.db())?;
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
            self.scoped(&state.genesis.db)?;
            Ok(SegmentRef::new(state.genesis.clone()))
        })
    }
}

impl Reads for MemoryLog {
    fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Option<Versioned<Head>>>> {
        MemoryLog::head(self, db)
    }

    fn fresh<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Fresh>> {
        MemoryLog::fresh(self, db)
    }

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
}
