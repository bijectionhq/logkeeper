//! The reference log: one in-memory world of head registers, segments, and
//! per-segment keys, shared by handles that each act as one node key in one
//! `{cell, pool}`.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use bytes::Bytes;

use logkeeper_contract::{
    Appended, BatchSeal, BoxFuture, CellId, Checkpoint, Clock, D_SEG, DbRef, Digest32,
    FenceCertificate, Head, KeeperId, KeyDigest, Lsn, MAX_SEGMENT_RECORDS, Maintenance, Member,
    Next, NodeId, PoolId, Predecessor, ReadResult, Record, Refusal, ResealFailed, RootFetch,
    Scope, Sealed, SegmentId, SegmentKeyError, SegmentKeys, SegmentRef, SignedFenced, SignedWitness,
    TimeWitness, UnknownCause, Witnessed, WriteError, WriteResult, Writer, admit_drop, roll_due,
    seal_record_payload,
};

use crate::{MemorySegmentKeys, TestIdentities};

mod heads;
mod reads;
mod world;

pub use world::MemoryLogWorld;

/// A reference handle: one node key in one scope.
#[derive(Clone)]
pub struct MemoryLog {
    world: Arc<Mutex<MemoryLogWorld>>,
    key: KeyDigest,
    node: NodeId,
    cell: CellId,
    pool: PoolId,
    owned: Arc<Mutex<HashSet<SegmentId>>>,
    /// Every segment this handle installed as writer (kept after it is sealed).
    authored: Arc<Mutex<HashSet<SegmentId>>>,
    /// Fixed at construction (`NoRoots` fails closed).
    roots: Arc<dyn RootFetch>,
}

impl MemoryLog {
    pub fn world(quiet: Duration) -> Arc<Mutex<MemoryLogWorld>> {
        let identities = Arc::new(TestIdentities::new());
        let signers = members()
            .into_iter()
            .map(|m| (m.keeper, identities.issue(m.keeper)))
            .collect();
        Arc::new(Mutex::new(MemoryLogWorld {
            heads: HashMap::new(),
            segments: HashMap::new(),
            ends: HashMap::new(),
            quiet,
            segment_lifetime: D_SEG,
            max_segment_records: MAX_SEGMENT_RECORDS,
            nonce: 0,
            identities,
            signers,
            segment_keys: Arc::new(MemorySegmentKeys::new()),
        }))
    }

    pub fn handle(
        world: &Arc<Mutex<MemoryLogWorld>>,
        key: KeyDigest,
        node: NodeId,
        cell: CellId,
        pool: PoolId,
        roots: Arc<dyn RootFetch>,
    ) -> Self {
        Self {
            world: world.clone(),
            key,
            node,
            cell,
            pool,
            owned: Arc::default(),
            authored: Arc::default(),
            roots,
        }
    }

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
                if !pred.batch_ends.contains(&through) {
                    return Err(Refusal::NotFound);
                }
                let at = pred.chain_at(*id, through);
                let seal = BatchSeal::sign_batch(&pred.signer, *id, through, at, *end);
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

    fn scoped(&self, db: &DbRef) -> ReadResult<()> {
        if db.cell == self.cell && db.pool == self.pool {
            Ok(())
        } else {
            Err(Refusal::NotInScope)
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemoryLogWorld> {
        self.world
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn roots(&self) -> Arc<dyn RootFetch> {
        self.roots.clone()
    }

    fn fence_locked(
        &self,
        world: &mut MemoryLogWorld,
        id: SegmentId,
    ) -> ReadResult<(Lsn, Lsn, Digest32, FenceCertificate)> {
        let quiet = world.quiet;
        let signers = &world.signers;
        let segment = world.segments.get_mut(&id).ok_or(Refusal::NotFound)?;
        if segment.genesis.writer != self.key && !segment.fenced {
            let silent = segment.last_heard.elapsed();
            if silent < quiet {
                let remaining = quiet - silent;
                return Err(Refusal::NotSilent {
                    remaining_ms: u64::try_from(remaining.as_millis())
                        .unwrap_or(u64::MAX)
                        .max(1),
                });
            }
        }
        segment.fenced = true;
        let end = segment.end();
        let chain = segment.chain(id);
        let certificate = FenceCertificate {
            replies: segment
                .genesis
                .members
                .iter()
                .take(logkeeper_contract::QUORUM)
                .map(|m| {
                    let signer = signers.get(&m.keeper).ok_or(Refusal::Unreachable)?;
                    SignedFenced::sign(signer, id, end, chain, now_ms())
                        .map_err(|_| Refusal::Unreachable)
                })
                .collect::<ReadResult<_>>()?,
        };
        Ok((end, segment.last_masking(end), chain, certificate))
    }
}

fn members() -> Vec<Member> {
    ["a", "b", "c"]
        .into_iter()
        .zip(1..)
        .map(|(zone, keeper)| Member {
            keeper: KeeperId(keeper),
            zone: zone.to_owned(),
        })
        .collect()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The reference log's operations; the role-trait impls below delegate here.
impl MemoryLog {
    fn append<'a>(
        &'a self,
        segment: &'a SegmentRef,
        at: Lsn,
        records: Vec<Record>,
    ) -> BoxFuture<'a, WriteResult<Appended>> {
        Box::pin(async move {
            // A seal over a held writer fences its segment: its appends are
            // definitely `Fenced`, before anything else.
            if segment.genesis.writer == self.key
                && self.lock().segments.get(&segment.id).is_some_and(|state| state.fenced)
            {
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
            let seg_key = segment_keys
                .get(&segment.genesis.db.pool, segment.id)
                .await
                .map_err(|e| match e {
                    SegmentKeyError::Punctured => Refusal::Punctured,
                    _ => Refusal::Unreachable,
                })?;
            let mut world = self.lock();
            let lifetime = world.segment_lifetime;
            let max_records = world.max_segment_records;
            let state = world
                .segments
                .get_mut(&segment.id)
                .ok_or(Refusal::NotFound)?;
            if state.dropped
                || roll_due(
                    state.created_at.elapsed(),
                    state.encryptions,
                    lifetime,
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
                }.into());
            }
            if records.is_empty() {
                return Ok(Appended {
                    end: state.end(),
                    chain: state.chain(segment.id),
                    witnessed: TimeWitness::default(),
                });
            }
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
                });
            }
            state.records.extend(sealed);
            let end = state.end();
            let chain = state.chain(segment.id);
            state.batch_ends.push(end);
            state.last_heard = Instant::now();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX));
            Ok(Appended {
                end,
                chain,
                witnessed: TimeWitness::of(vec![(KeeperId(1), now), (KeeperId(2), now)]),
            })
        })
    }

    fn fence<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, WriteResult<FenceCertificate>> {
        Box::pin(async move {
            self.scoped(segment.db())?;
            let mut world = self.lock();
            Ok(self.fence_locked(&mut world, segment.id)?.3)
        })
    }

    fn trim<'a>(
        &'a self,
        segment: &'a SegmentRef,
        coverage: &'a Checkpoint,
    ) -> BoxFuture<'a, WriteResult<()>> {
        Box::pin(async move {
            self.scoped(segment.db())?;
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
        if through < state.genesis.base || !state.batch_ends.contains(&through) {
            return Err(Refusal::NotFound);
        }
        let chain = state.chain_at(segment.id, through);
        Ok(BatchSeal::sign_batch(
            &state.signer,
            segment.id,
            through,
            chain,
            state.end(),
        ))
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
        if !state.batch_ends.contains(&through) {
            return Err(Refusal::NotFound);
        }
        if last_masking < state.genesis.masking_base || last_masking > through {
            return Err(Refusal::InvalidBasis);
        }
        let chain = state.chain_at(segment.id, through);
        let commit = state.end();
        let seal = BatchSeal::sign_batch(&state.signer, segment.id, through, chain, commit);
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
                        || roll_due(
                            state.created_at.elapsed(),
                            state.encryptions,
                            world.segment_lifetime,
                            world.max_segment_records,
                        )
                })
            }
    }

    fn drop_segment<'a>(
        &'a self,
        segment: &'a SegmentRef,
        coverage: &'a Checkpoint,
    ) -> BoxFuture<'a, WriteResult<()>> {
        Box::pin(async move {
            self.scoped(segment.db())?;
            let (verifier, segment_keys) = {
                let w = self.lock();
                (w.identities.clone(), w.segment_keys.clone())
            };
            let roots = self.roots();
            admit_drop(self, segment, coverage, verifier.as_ref(), roots.as_ref()).await?;
            // Delete K_S first, then drop keeper bytes (IDEAL §0.1).
            segment_keys
                .delete(segment.id)
                .await
                .map_err(|_| WriteError::unknown(UnknownCause::Keepers))?;
            if let Some(state) = self.lock().segments.get_mut(&segment.id) {
                state.dropped = true;
            }
            Ok(())
        })
    }

    fn witness<'a>(
        &'a self,
        scope: &'a Scope,
        nonce: [u8; 32],
    ) -> BoxFuture<'a, ReadResult<Witnessed>> {
        Box::pin(async move {
            if scope.cell != self.cell {
                return Err(Refusal::NotInScope);
            }
            let world = self.lock();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX));
            let answers = members()
                .iter()
                .map(|m| {
                    let signer = world.signers.get(&m.keeper).ok_or(Refusal::Unreachable)?;
                    SignedWitness::sign(signer, &scope.cell, &m.zone, now, &nonce)
                        .map_err(|_| Refusal::Unreachable)
                })
                .collect::<ReadResult<Vec<_>>>()?;
            Ok(Witnessed::of(answers))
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

impl Clock for MemoryLog {
    fn witness<'a>(&'a self, scope: &'a Scope, nonce: [u8; 32]) -> BoxFuture<'a, ReadResult<Witnessed>> {
        MemoryLog::witness(self, scope, nonce)
    }
}

/// The reference writer: the capability to write one segment of the
/// reference world, returned only by `seal(Next::Hot)` and `reseal`.
struct MemoryWriter {
    log: MemoryLog,
    segment: SegmentRef,
}

impl Writer for MemoryWriter {
    fn segment(&self) -> &SegmentRef {
        &self.segment
    }

    fn append<'a>(&'a self, at: Lsn, records: Vec<Record>) -> BoxFuture<'a, WriteResult<Appended>> {
        self.log.append(&self.segment, at, records)
    }

    fn checkpoint(&self, through: Lsn, root: Digest32, last_masking: Lsn) -> ReadResult<Checkpoint> {
        self.log.checkpoint(&self.segment, through, root, last_masking)
    }

    fn committed_seal(&self, through: Lsn) -> ReadResult<BatchSeal> {
        self.log.committed_seal(&self.segment, through)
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
                    match log.seal(&db, head.version, Next::Hot { checkpoint }).await {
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
                            Err(ResealFailed {
                                error,
                                writer: (!fenced).then_some(self as Box<dyn Writer>),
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
