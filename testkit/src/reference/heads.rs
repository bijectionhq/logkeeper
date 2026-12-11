use std::time::Instant;

use bytes::Bytes;

use logkeeper::seal_plan::{
    BirthLoss, BirthStep, FenceOutcome, Planned, Recovered, check_planned, check_seal_inputs, successor,
};
use logkeeper_contract::{
    Birth, BoxFuture, DbRef, DurablePoint, EMPTY_CHAIN, Ending, Head,
    HeadRecord, HeadSlot, HeadVersion, Heads, Key32, LOG_FORMAT, MAX_HEAD_ANNEX, Next,
    Refusal, RetireUnborn, RetireUnbornOutcome, Sealed, SegmentGenesis, SegmentId, SegmentKeys, SegmentRef,
    UnknownCause, Versioned, WriteError, WriteResult,
};
use logkeeper_law as law;

use super::{MemoryLog, MemoryWriter, members, world::{MemoryLogWorld, Segment}};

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
            self.scoped_own(db)?;
            let roots = self.roots();
            let (segment_keys, verifier) = {
                let w = self.lock();
                (w.segment_keys.clone(), w.identities.clone())
            };
            let mut created_key: Option<(SegmentId, Key32)> = None;
            let result: WriteResult<Versioned<Head>> = {
                let mut world = self.lock();
                let record = world.head_record(db)?.cloned().ok_or(Refusal::NotFound)?;
                let feed_key = record.feed_key.clone();
                // R88 live move (`Moved` without a checkpoint from Hot) goes
                // only into another pool, by its adopter (`Log::take_over`);
                // the reference world seals its own pool only, so it is
                // `InvalidBasis` here, as `Log::seal` answers its own pool.
                if matches!(record.head, Head::Hot { .. })
                    && matches!(next, Next::End(Ending::Moved { checkpoint: None, .. }))
                {
                    return Err(Refusal::InvalidBasis.into());
                }
                let observed = Versioned::from(record);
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
                            FenceOutcome::Fenced(recovered) => Some(recovered.cut.through),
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
                    Planned::FindBirth { segment, loss } => loss.finish(
                        db,
                        birth_durable_point(&world, &segment),
                        verifier.as_ref(),
                        roots.as_ref(),
                    ),
                    Planned::Install { base, predecessor, masking } => {
                        let writer = self.key;
                        world.nonce += 1;
                        let mut seed = [0; 32];
                        seed[..16].copy_from_slice(&world.nonce.to_be_bytes());
                        seed[16..].copy_from_slice(&writer[..16]);
                        let signer = logkeeper_contract::Signer::from_seed(&seed);
                        let genesis = SegmentGenesis {
                            domain: crate::test_domain(),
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
                                bytes: 0,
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
                // A head that fails its own basis check is refused, never
                // committed (as `Log::seal`). An `Install`'s `Hot` head passes.
                check_planned(db, &value, verifier.as_ref())?;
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
                world.heads.insert(db.clone(), HeadSlot::Head(HeadRecord {
                    db: db.clone(), feed_key, version, nonce: u128::from(version.0),
                    head: head.value.clone(), annex: head.annex.clone(),
                }));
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
                        writer: Box::new(MemoryWriter::new(self.clone(), segment)),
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
    fn birth<'a>(&'a self, db: &'a DbRef, birth: Birth) -> BoxFuture<'a, WriteResult<Versioned<Head>>> {
        Box::pin(async move {
            self.scoped_own(db)?;
            let (head, feed_key) = birth.initial_head()?;
            let verifier = self.lock().identities.clone();
            let roots = self.roots();
            head.value.check_basis(db, verifier.as_ref(), Some(roots.as_ref()))?;
            let mut world = self.lock();
            if world.head_record(db)?.is_some() {
                return Err(Refusal::Exists.into());
            }
            world.heads.insert(db.clone(), HeadSlot::Head(HeadRecord {
                db: db.clone(), feed_key, version: head.version, nonce: u128::from(head.version.0),
                head: head.value.clone(), annex: head.annex.clone(),
            }));
            Ok(head)
        })
    }

    fn retire_unborn(&self, order: RetireUnborn) -> BoxFuture<'_, WriteResult<RetireUnbornOutcome>> {
        Box::pin(async move {
            self.scoped_own(&order.child)?;
            let receipt = order.receipt();
            let mut world = self.lock();
            match world.heads.entry(order.child) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(HeadSlot::RetiredUnborn(receipt.clone()));
                    Ok(RetireUnbornOutcome::RetiredUnborn(receipt))
                }
                std::collections::hash_map::Entry::Occupied(slot) => match slot.get() {
                    HeadSlot::Head(record) => Ok(RetireUnbornOutcome::Occupied(record.clone())),
                    HeadSlot::RetiredUnborn(prior) if prior == &receipt => Ok(RetireUnbornOutcome::RetiredUnborn(prior.clone())),
                    HeadSlot::RetiredUnborn(_) => Err(Refusal::RetireUnbornConflict.into()),
                },
            }
        })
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
            self.scoped_own(db)?;
            let mut world = self.lock();
            let record = match world.heads.get_mut(db).ok_or(Refusal::NotFound)? {
                HeadSlot::Head(record) => record,
                HeadSlot::RetiredUnborn(receipt) => return Err(Refusal::RetiredUnborn { receipt: Box::new(receipt.clone()) }.into()),
            };
            let current = Versioned::from(record.clone());
            match law::transition(current.value.shape(), law::NextShape::SetAnnex, law::Recovered::NotRun) {
                Ok(law::Transition::KeepHead) => {}
                Err(refusal) => return Err(Refusal::from_law(refusal, &current, EMPTY_CHAIN).into()),
                _ => return Err(Refusal::Corrupted.into()),
            }
            if current.version != expected {
                return Err(Refusal::HeadMoved { current: Box::new(current.clone()) }.into());
            }
            if annex.len() > MAX_HEAD_ANNEX {
                return Err(Refusal::TooLarge { max: MAX_HEAD_ANNEX }.into());
            }
            record.version = HeadVersion(expected.0.checked_add(1).ok_or(Refusal::Exhausted)?);
            record.annex = annex;
            Ok(record.clone().into())
        })
    }
}
