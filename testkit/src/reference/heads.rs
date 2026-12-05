use std::time::Instant;

use bytes::Bytes;

use logkeeper_contract::{
    BirthLoss, BirthStep, BoxFuture, DbRef, Digest32, DurablePoint, EMPTY_CHAIN, FeedKey, FenceOutcome, Head,
    HeadVersion, Heads, Key32, KeyedHeads, LOG_FORMAT, Lsn, MAX_HEAD_ANNEX, Next, Planned,
    Recovered, Refusal, RootBasis, Sealed, SegmentGenesis, SegmentId, SegmentKeys, SegmentRef,
    UnknownCause, Versioned, WriteError, WriteResult, check_seal_inputs, successor,
};
use logkeeper_law as law;

use super::{MemoryLog, MemoryWriter, members, world::{MemoryLogWorld, Segment}};

impl MemoryLog {
    fn create<'a>(
        &'a self,
        db: &'a DbRef,
        root: Bytes,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>> {
        self.adopt(db, root, Lsn(0), EMPTY_CHAIN, RootBasis::Empty, Lsn(0), HeadVersion(0))
    }

    fn adopt<'a>(
        &'a self,
        db: &'a DbRef,
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
        last_masking: Lsn,
        after: HeadVersion,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>> {
        self.adopt_with_feed_key(db, FeedKey::for_database(db.db), root, through, chain, basis, last_masking, after)
    }
}

impl KeyedHeads for MemoryLog {
    fn adopt_with_feed_key<'a>(
        &'a self,
        db: &'a DbRef,
        feed_key: FeedKey,
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
        last_masking: Lsn,
        after: HeadVersion,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>> {
        Box::pin(async move {
            self.scoped(db)?;
            let version = after.0.checked_add(1).ok_or(Refusal::Corrupted)?;
            let value = Head::Cold {
                root,
                through,
                chain,
                basis,
                last_masking: last_masking.min(through),
            };
            let verifier = self.lock().identities.clone();
            let roots = self.roots();
            value.check_basis(db, verifier.as_ref(), Some(roots.as_ref()))?;
            let mut world = self.lock();
            if world.heads.contains_key(db) {
                return Err(Refusal::Exists.into());
            }
            let head = Versioned {
                value,
                version: HeadVersion(version),
                annex: Bytes::new(),
            };
            world.heads.insert(db.clone(), (head.clone(), feed_key));
            Ok(head)
        })
    }

}

impl MemoryLog {
    pub(super) fn seal<'a>(
        &'a self,
        db: &'a DbRef,
        expected: HeadVersion,
        previous: Option<&'a Versioned<Head>>,
        next: Next,
    ) -> BoxFuture<'a, WriteResult<Sealed>> {
        // API-v1 §4.1, in `Log::seal`'s order; `law::transition` decides.
        Box::pin(async move {
            self.scoped(db)?;
            let roots = self.roots();
            let (segment_keys, verifier) = {
                let w = self.lock();
                (w.segment_keys.clone(), w.identities.clone())
            };
            let mut created_key: Option<(SegmentId, Key32)> = None;
            let result: WriteResult<Versioned<Head>> = {
                let mut world = self.lock();
                let (observed, feed_key) = world.heads.get(db).cloned().ok_or(Refusal::NotFound)?;
                let annex_only = observed.version > expected
                    && previous.is_some_and(|head| head.differs_only_by_annex(&observed));
                if observed.version != expected && !annex_only
                    && observed.value.end_kind() != Some(law::EndKind::Split)
                {
                    return Err(Refusal::HeadMoved {
                        current: Box::new(observed),
                    }.into());
                }
                let fetched_root = check_seal_inputs(db, &observed, &next, verifier.as_ref(), roots.as_ref())?;
                let initial = successor(&observed, next.clone(), Recovered::NotRun, fetched_root.clone())?;
                let (plan, hot, fenced_end) = match initial {
                    Planned::Fence(segment) => {
                        let outcome = self.seal_fence(&mut world, &segment)?;
                        let end = match &outcome {
                            FenceOutcome::Fenced(recovered) => Some(recovered.end),
                            FenceOutcome::NoQuorum => None,
                        };
                        let plan = successor(&observed, next, Recovered::Ran(outcome), fetched_root)?;
                        (plan, Some(segment), end)
                    }
                    plan => (plan, None, None),
                };
                let version = HeadVersion(observed.version.0.checked_add(1).ok_or(Refusal::Exhausted)?);
                let value = match plan {
                    Planned::Commit(head) => head,
                    Planned::FindBirth { segment, loss } => loss.finish(birth_durable_point(&world, &segment)),
                    Planned::Install { base, predecessor, masking } => {
                        let writer = self.key;
                        world.nonce += 1;
                        let mut seed = [0; 32];
                        seed[..16].copy_from_slice(&world.nonce.to_be_bytes());
                        seed[16..].copy_from_slice(&writer[..16]);
                        let signer = logkeeper_contract::Signer::from_seed(&seed);
                        let genesis = SegmentGenesis {
                            format: LOG_FORMAT,
                            db: db.clone(),
                            feed_key: feed_key.clone(),
                            writer,
                            writer_node: self.node,
                            segment_key: signer.public_key(),
                            base,
                            predecessor: *predecessor,
                            members: members(),
                            masking_base: masking,
                            nonce: world.nonce,
                        };
                        let segment = SegmentRef::new(genesis.clone());
                        let data_key = Key32::random().map_err(|_| Refusal::Unreachable)?;
                        created_key = Some((segment.id, data_key));
                        let now = Instant::now();
                        let base = genesis.base;
                        world.segments.insert(
                            segment.id,
                            Segment {
                                genesis,
                                signer,
                                records: Vec::new(),
                                batch_ends: Default::default(),
                                fenced: false,
                                base,
                                last_heard: now,
                                created_at: now,
                                encryptions: 0,
                                dropped: false,
                            },
                        );
                        world.hooks.born(segment.id);
                        Head::hot(segment.genesis.clone())
                    }
                    Planned::Fence(_) => return Err(Refusal::Corrupted.into()),
                };
                // CAS.
                if let Some(segment) = &hot {
                    if let Some(end) = fenced_end {
                        world.ends.insert(segment.id, end);
                    }
                    self.owned
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&segment.id);
                }
                if let Head::Hot { genesis, .. } = &value {
                    let segment = SegmentRef::new(genesis.clone());
                    self.owned
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(segment.id);
                    self.authored
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(segment.id);
                }
                let head = Versioned {
                    value,
                    version,
                    annex: observed.annex,
                };
                world.heads.insert(db.clone(), (head.clone(), feed_key));
                Ok(head)
            };
            let head = result?;
            if let Some((seg_id, key)) = created_key {
                // The reference world installed the head already: a failed
                // key create leaves the outcome unknown. The key records the
                // version its CAS expected (KS-ORPHAN-v1).
                let expected = HeadVersion(head.version.0 - 1);
                segment_keys
                    .create(db, seg_id, expected, &key)
                    .await
                    .map_err(|_| WriteError::unknown(UnknownCause::Keepers))?;
            }
            Ok(match &head.value {
                Head::Hot { genesis, .. } => {
                    let segment = SegmentRef::new(genesis.clone());
                    Sealed::Hot {
                        head,
                        writer: Box::new(MemoryWriter {
                            log: self.clone(),
                            segment,
                        }),
                    }
                }
                _ => Sealed::Settled(head),
            })
        })
    }
}

fn birth_durable_point(world: &MemoryLogWorld, segment: &SegmentRef) -> DurablePoint {
    let mut cursor = &segment.genesis;
    for _ in 0..BirthLoss::MAX_LOOKUPS {
        match BirthLoss::step(&cursor.predecessor) {
            BirthStep::Found(point) => return point,
            BirthStep::Fetch { id, .. } => match world.segments.get(&id) {
                Some(older) => cursor = &older.genesis,
                None => break,
            },
        }
    }
    DurablePoint::Empty
}

impl Heads for MemoryLog {
    fn create<'a>(&'a self, db: &'a DbRef, root: Bytes) -> BoxFuture<'a, WriteResult<Versioned<Head>>> {
        MemoryLog::create(self, db, root)
    }

    fn adopt<'a>(
        &'a self,
        db: &'a DbRef,
        root: Bytes,
        through: Lsn,
        chain: Digest32,
        basis: RootBasis,
        last_masking: Lsn,
        after: HeadVersion,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>> {
        MemoryLog::adopt(self, db, root, through, chain, basis, last_masking, after)
    }

    fn seal<'a>(
        &'a self,
        db: &'a DbRef,
        expected: HeadVersion,
        next: Next,
    ) -> BoxFuture<'a, WriteResult<Sealed>> {
        MemoryLog::seal(self, db, expected, None, next)
    }

    fn set_annex<'a>(
        &'a self,
        db: &'a DbRef,
        expected: HeadVersion,
        annex: Bytes,
    ) -> BoxFuture<'a, WriteResult<Versioned<Head>>> {
        Box::pin(async move {
            self.scoped(db)?;
            let mut world = self.lock();
            let (current, _) = world.heads.get_mut(db).ok_or(Refusal::NotFound)?;
            match law::transition(current.value.shape(), law::NextShape::SetAnnex, law::Recovered::NotRun) {
                Ok(law::Transition::KeepHead) => {}
                Err(refusal) => return Err(Refusal::from_law(refusal, current, EMPTY_CHAIN).into()),
                _ => return Err(Refusal::Corrupted.into()),
            }
            if current.version != expected {
                return Err(Refusal::HeadMoved { current: Box::new(current.clone()) }.into());
            }
            if annex.len() > MAX_HEAD_ANNEX {
                return Err(Refusal::TooLarge { max: MAX_HEAD_ANNEX }.into());
            }
            current.version = HeadVersion(expected.0.checked_add(1).ok_or(Refusal::Exhausted)?);
            current.annex = annex;
            Ok(current.clone())
        })
    }
}
