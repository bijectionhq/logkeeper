use std::time::Instant;

use bytes::Bytes;

use logkeeper_contract::{
    Appended, BatchSeal, BoxFuture, Checkpoint, Digest32, Head, KeeperId, Lsn, Next, Pending,
    Predecessor, ReadResult, Record, Refusal, ResealFailed, Sealed, SegmentId, SegmentKeyError,
    SegmentKeys, SegmentRef, TimeWitness, UnknownCause, WriteError, WriteResult, Writer,
    seal_record_payload,
};

use super::{MemoryLog, MemoryLogWorld, MemoryWriter};

fn check_writer_epoch(world: &MemoryLogWorld, segment: &SegmentRef) -> ReadResult<()> {
    world.check_split_open(segment.db())?;
    match world.head_record(segment.db())?.map(|record| &record.head) {
        Some(Head::Hot {
            segment: current, ..
        }) if *current == segment.id => Ok(()),
        _ => Err(Refusal::Fenced),
    }
}

impl MemoryLog {
    /// `checkpoint` for a `through` in a sealed predecessor of `segment`'s
    /// chain (at most 64 links): `Sealed` with the link's fence certificate
    /// at `E`; below `E`, `Committed` with the predecessor writer's seal
    /// (`commit = E`) only if this handle wrote it, else `Needed { E }`.
    fn checkpoint_predecessor(
        &self,
        world: &MemoryLogWorld,
        segment: &SegmentRef,
        through: Lsn,
        root: Digest32,
        last_masking: Lsn,
    ) -> ReadResult<Checkpoint> {
        let mut cursor = segment.genesis.clone();
        for _ in 0..64 {
            let Predecessor::Segment {
                id,
                end,
                chain,
                fence,
                ..
            } = &cursor.predecessor
            else {
                break;
            };
            let Some(pred) = world.segments.get(id) else {
                break;
            };
            if pred.genesis.base <= through && through <= *end {
                if last_masking < pred.genesis.masking_base || last_masking > through {
                    return Err(Refusal::InvalidBasis);
                }
                let pred_ref = SegmentRef::new(pred.genesis.clone());
                if through == *end {
                    return Ok(Checkpoint::sealed(
                        &pred_ref,
                        through,
                        *chain,
                        root,
                        last_masking,
                        fence.clone(),
                    ));
                }
                let authored = self
                    .authored
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .contains(id);
                if !authored {
                    return Err(Refusal::Needed { through: *end });
                }
                if !pred.batch_ends.contains_key(&through) {
                    return Err(Refusal::NotFound);
                }
                let at = pred.chain_at(*id, through);
                let seal = pred.seal_at(*id, through, *end);
                return Ok(Checkpoint::committed(
                    &pred_ref,
                    through,
                    at,
                    root,
                    last_masking,
                    seal,
                ));
            }
            cursor = pred.genesis.clone();
        }
        Err(Refusal::NotFound)
    }

    fn append<'a>(
        &'a self,
        segment: &'a SegmentRef,
        at: Lsn,
        records: Vec<Record>,
    ) -> BoxFuture<'a, WriteResult<Appended>> {
        Box::pin(async move {
            check_writer_epoch(&self.lock(), segment)?;
            // A keeper expired the segment (the `expire` test hook): the
            // tombstone answers `Expired` before `Fenced`.
            if segment.genesis.writer == self.key && self.lock().hooks.expired(segment.id) {
                return Err(Refusal::Expired.into());
            }
            // A seal over a held writer fences its segment: its appends are
            // definitely `Fenced`, before anything else.
            if segment.genesis.writer == self.key
                && self
                    .lock()
                    .segments
                    .get(&segment.id)
                    .is_some_and(|state| state.fenced)
            {
                return Err(Refusal::Fenced.into());
            }
            // A writer that saw `Equivocated` (`forge_resign`) is
            // compromised: `Fenced` before sending, as a withdrawn handle.
            if segment.genesis.writer == self.key && self.lock().hooks.compromised(segment.id) {
                return Err(Refusal::Fenced.into());
            }
            if segment.genesis.writer != self.key
                || !self
                    .owned
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .contains(&segment.id)
            {
                return Err(Refusal::NotWriter.into());
            }
            let segment_keys = self.lock().segment_keys.clone();
            let seg_key =
                segment_keys
                    .get(segment.db(), segment.id)
                    .await
                    .map_err(|e| match e {
                        SegmentKeyError::Punctured => Refusal::Punctured,
                        _ => Refusal::Unreachable,
                    })?;
            let mut world = self.lock();
            check_writer_epoch(&world, segment)?;
            let lifetime = world.segment_lifetime;
            let max_records = world.max_segment_records;
            // The fault hooks: an age on the set keeper clock, and a send no
            // quorum acknowledges (`lose_quorum`, `limit_appends`).
            let age = world.hooks.age(segment.id);
            let unacknowledged = world.hooks.append_fault(segment.id, &self.key);
            let forged = world.hooks.forged.contains(&segment.id);
            let acks = [KeeperId(1), KeeperId(2)]
                .map(|keeper| (keeper, world.hooks.keeper_micros(keeper)));
            let state = world
                .segments
                .get_mut(&segment.id)
                .ok_or(Refusal::NotFound)?;
            if state.dropped
                || logkeeper_law::roll_due(
                    age.unwrap_or_else(|| state.created_at.elapsed()).as_nanos(),
                    state.encryptions,
                    lifetime.as_nanos(),
                    max_records,
                )
                || state.encryptions.saturating_add(records.len() as u64) > max_records
            {
                return Err(Refusal::Expired.into());
            }
            if state.fenced {
                return Err(Refusal::Fenced.into());
            }
            let next = Lsn(state.end().0 + 1);
            if at != next {
                return Err(Refusal::Gap {
                    accepted: state.end(),
                }
                .into());
            }
            if records.is_empty() {
                return Ok(Appended {
                    end: state.end(),
                    chain: state.chain(segment.id),
                    witnessed: TimeWitness::default(),
                });
            }
            if let Some(error) = unacknowledged {
                return Err(error);
            }
            at.0.checked_add(records.len() as u64)
                .ok_or(Refusal::Exhausted)?;
            let mut sealed = Vec::with_capacity(records.len());
            for (i, record) in records.into_iter().enumerate() {
                state.encryptions = state.encryptions.saturating_add(1);
                let pos = Lsn(at.0 + i as u64);
                let ct = seal_record_payload(
                    &seg_key.key,
                    segment.id,
                    pos,
                    record.masking,
                    &record.bytes,
                )
                .map_err(|_| Refusal::Unreachable)?;
                sealed.push(Record {
                    bytes: Bytes::from(ct),
                    masking: record.masking,
                    plain_commit: record.plain_commit,
                });
            }
            if forged && sealed.len() >= 2 {
                // `forge_resign`: the members hold these records under the
                // impostor's split seals and refuse the writer's seal.
                let commit = state.end();
                let previous = state.chain(segment.id);
                let root =
                    logkeeper_contract::plain_root(at, sealed.iter().map(|r| r.plain_commit))
                        .expect("bounded batch");
                let mut sealed = sealed.into_iter();
                state.append_batch(sealed.by_ref().take(1));
                state.append_batch(sealed);
                let last = state.end();
                state.last_heard = Instant::now();
                let first = state.seal_at(segment.id, at, commit);
                let held = state.seal_at(segment.id, last, commit);
                let sent = BatchSeal::sign_batch(
                    &state.signer,
                    segment.id,
                    last,
                    Lsn(at.0 - 1),
                    previous,
                    state.chain(segment.id),
                    root,
                    commit,
                );
                world.record_advances(segment, &[first, held]);
                world.hooks.forged.remove(&segment.id);
                world.hooks.compromised.insert(segment.id);
                return Err(Refusal::Equivocated {
                    held: Some(Box::new(held)),
                    sent: Box::new(sent),
                }
                .into());
            }
            state.append_batch(sealed.into_iter());
            let end = state.end();
            let chain = state.chain(segment.id);
            state.last_heard = Instant::now();
            let seal = state.seal_at(segment.id, end, end);
            world.record_advances(segment, &[seal]);
            world.hooks.appended(segment.id, &self.key);
            Ok(Appended {
                end,
                chain,
                witnessed: TimeWitness::of(acks.to_vec()),
            })
        })
    }

    fn committed_seal(&self, segment: &SegmentRef, through: Lsn) -> ReadResult<BatchSeal> {
        if segment.genesis.writer != self.key
            || !self
                .owned
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains(&segment.id)
        {
            return Err(Refusal::NotWriter);
        }
        let world = self.lock();
        let state = world.segments.get(&segment.id).ok_or(Refusal::NotFound)?;
        if through < state.genesis.base || !state.batch_ends.contains_key(&through) {
            return Err(Refusal::NotFound);
        }
        Ok(state.seal_at(segment.id, through, state.end()))
    }

    /// HEADS-v1 H8: the seal of the batch holding `at`, in `segment` or in
    /// a sealed predecessor this handle wrote (`commit = E(P)`).
    fn committed_seal_holding(&self, segment: &SegmentRef, at: Lsn) -> ReadResult<BatchSeal> {
        if segment.genesis.writer != self.key
            || !self
                .owned
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains(&segment.id)
        {
            return Err(Refusal::NotWriter);
        }
        let world = self.lock();
        let state = world.segments.get(&segment.id).ok_or(Refusal::NotFound)?;
        if at >= state.genesis.base {
            let last = state.end_holding(at).ok_or(Refusal::NotFound)?;
            return Ok(state.seal_at(segment.id, last, state.end()));
        }
        let mut cursor = segment.genesis.clone();
        for _ in 0..64 {
            let Predecessor::Segment { id, end, .. } = &cursor.predecessor else {
                break;
            };
            let Some(pred) = world.segments.get(id) else {
                break;
            };
            if pred.genesis.base <= at && at <= *end {
                let authored = self
                    .authored
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .contains(id);
                if !authored {
                    return Err(Refusal::Needed { through: *end });
                }
                let last = pred
                    .end_holding(at)
                    .filter(|last| last <= end)
                    .ok_or(Refusal::NotFound)?;
                return Ok(pred.seal_at(*id, last, *end));
            }
            cursor = pred.genesis.clone();
        }
        Err(Refusal::NotFound)
    }

    fn checkpoint(
        &self,
        segment: &SegmentRef,
        through: Lsn,
        root: Digest32,
        last_masking: Lsn,
    ) -> ReadResult<Checkpoint> {
        if segment.genesis.writer != self.key
            || !self
                .owned
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains(&segment.id)
        {
            return Err(Refusal::NotWriter);
        }
        let world = self.lock();
        let state = world.segments.get(&segment.id).ok_or(Refusal::NotFound)?;
        if through < state.genesis.base {
            return self.checkpoint_predecessor(&world, segment, through, root, last_masking);
        }
        if !state.batch_ends.contains_key(&through) {
            return Err(Refusal::NotFound);
        }
        if last_masking < state.genesis.masking_base || last_masking > through {
            return Err(Refusal::InvalidBasis);
        }
        let chain = state.chain_at(segment.id, through);
        let commit = state.end();
        let seal = state.seal_at(segment.id, through, commit);
        Ok(Checkpoint::committed(
            segment,
            through,
            chain,
            root,
            last_masking,
            seal,
        ))
    }

    fn needs_reseal(&self, segment: SegmentId) -> bool {
        self.owned
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&segment)
            && {
                let world = self.lock();
                world.segments.get(&segment).is_none_or(|state| {
                    state.fenced
                        || state.dropped
                        || world.hooks.degraded(segment)
                        || world.hooks.compromised(segment)
                        || logkeeper_law::roll_due(
                            world
                                .hooks
                                .age(segment)
                                .unwrap_or_else(|| state.created_at.elapsed())
                                .as_nanos(),
                            state.encryptions,
                            world.segment_lifetime.as_nanos(),
                            world.max_segment_records,
                        )
                })
            }
    }
}

impl Writer for MemoryWriter {
    fn segment(&self) -> &SegmentRef {
        &self.segment
    }

    /// The reference pipeline (API-v1 §5.4) runs each send as its own
    /// task, after the previous send is decided: a sequential model of the
    /// ordered pipeline. A send made while the previous one is undecided
    /// waits for it, and fails as `WriteError::for_later_append` of its
    /// failure; one made after it was decided runs on its own. Like `Log`,
    /// it needs a Tokio runtime, and dropping the `Pending` does not withdraw
    /// the append. Every refusal, `Gap` included, arrives through the
    /// `Pending`; the reference never refuses `Busy`.
    fn send(&self, at: Lsn, records: Vec<Record>) -> WriteResult<Pending> {
        let last = Lsn(at.0.saturating_add(records.len() as u64).saturating_sub(1));
        let (decided, outcome) = tokio::sync::oneshot::channel();
        let earlier = {
            let mut tail = self.tail.lock().unwrap_or_else(|p| p.into_inner());
            let earlier = tail
                .take()
                .and_then(|mut earlier| match earlier.try_recv() {
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty) => Some(earlier),
                    _ => None,
                });
            *tail = Some(outcome);
            earlier
        };
        let (log, segment) = (self.log.clone(), self.segment.clone());
        let task = tokio::spawn(async move {
            let earlier = match earlier {
                Some(earlier) => earlier.await.ok().flatten(),
                None => None,
            };
            let result = match earlier {
                Some(error) => Err(error.for_later_append()),
                None => log.append(&segment, at, records).await,
            };
            let _ = decided.send(result.as_ref().err().cloned());
            result
        });
        Ok(Pending::new(
            at,
            last,
            Box::pin(async move {
                task.await
                    .unwrap_or_else(|_| Err(WriteError::unknown(UnknownCause::Append)))
            }),
        ))
    }

    fn checkpoint(
        &self,
        through: Lsn,
        root: Digest32,
        last_masking: Lsn,
    ) -> ReadResult<Checkpoint> {
        self.log
            .checkpoint(&self.segment, through, root, last_masking)
    }

    fn committed_seal(&self, through: Lsn) -> ReadResult<BatchSeal> {
        self.log.committed_seal(&self.segment, through)
    }

    fn committed_seal_holding(&self, at: Lsn) -> ReadResult<BatchSeal> {
        self.log.committed_seal_holding(&self.segment, at)
    }

    fn needs_reseal(&self) -> bool {
        self.log.needs_reseal(self.segment.id)
    }

    fn reseal(
        self: Box<Self>,
        checkpoint: Option<Checkpoint>,
    ) -> BoxFuture<'static, Result<Box<dyn Writer>, ResealFailed>> {
        Box::pin(async move {
            let log = self.log.clone();
            let db = self.segment.db().clone();
            let head = match log.head(&db).await {
                Ok(Some(head)) => head,
                Ok(None) => {
                    return Err(ResealFailed {
                        error: Refusal::NotFound.into(),
                        writer: Some(self as Box<dyn Writer>),
                    });
                }
                Err(refusal) => {
                    return Err(ResealFailed {
                        error: refusal.into(),
                        writer: Some(self as Box<dyn Writer>),
                    });
                }
            };
            match &head.value {
                // TERM-v1: an ended head is never resealed.
                Head::End { .. } => Err(ResealFailed {
                    error: Refusal::Ended {
                        current: Box::new(head.clone()),
                    }
                    .into(),
                    writer: None,
                }),
                Head::Hot { segment, .. } if *segment == self.segment.id => {
                    match log
                        .seal(&db, head.version, Some(&head), Next::Hot { checkpoint })
                        .await
                    {
                        Ok(Sealed::Hot { writer, .. }) => Ok(writer),
                        Ok(Sealed::Settled(_)) => Err(ResealFailed {
                            error: Refusal::Corrupted.into(),
                            writer: None,
                        }),
                        Err(error) => {
                            // The writer is returned only if no fence ran.
                            let fenced = log
                                .lock()
                                .segments
                                .get(&self.segment.id)
                                .is_some_and(|state| state.fenced);
                            let ended = matches!(error.definite(), Some(Refusal::Ended { .. }));
                            Err(ResealFailed {
                                error,
                                writer: (!fenced && !ended).then_some(self as Box<dyn Writer>),
                            })
                        }
                    }
                }
                _ => Err(ResealFailed {
                    error: Refusal::HeadMoved {
                        current: Box::new(head.clone()),
                    }
                    .into(),
                    writer: Some(self as Box<dyn Writer>),
                }),
            }
        })
    }
}

impl Drop for MemoryWriter {
    fn drop(&mut self) {
        // The capability is gone: nothing writes this segment any more.
        self.log
            .owned
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.segment.id);
    }
}
