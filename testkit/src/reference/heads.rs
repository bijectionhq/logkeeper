use std::time::Instant;

use bytes::Bytes;

use logkeeper_contract::{
    BoxFuture, Checkpoint, DbRef, Digest32, EMPTY_CHAIN, EndCause, Ending, FeedKey, Head, HeadVersion,
    Heads, Key32, KeyedHeads, LOG_FORMAT, Lsn, MAX_HEAD_ANNEX, NO_ROOT, Next, Predecessor, Refusal,
    RootBasis, Sealed, SegmentGenesis, SegmentId, SegmentKeys, SegmentRef, UnknownCause, Versioned,
    WriteError, WriteResult, root_digest,
};
use logkeeper_law as law;

use super::{MemoryLog, MemoryWriter, members, world::Segment};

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
                let current = observed.value.clone();
                let annex_only = observed.version > expected
                    && previous.is_some_and(|head| head.differs_only_by_annex(&observed));
                if observed.version != expected && !annex_only
                    && current.end_kind() != Some(law::EndKind::Split)
                {
                    return Err(Refusal::HeadMoved {
                        current: Box::new(observed),
                    }.into());
                }
                // The law over the unfenced head, then the inputs.
                let head_shape = current.shape();
                let next_shape = next.shape(&current);
                let fold = match (&current, &next) {
                    (Head::Cold { chain, .. }, Next::Reroot { leaves, .. }) => {
                        logkeeper_contract::chain_fold_leaves(*chain, leaves)
                    }
                    _ => EMPTY_CHAIN,
                };
                let mut transition = law::transition(head_shape, next_shape, law::Recovered::NotRun)
                    .map_err(|refusal| Refusal::from_law(refusal, &observed, fold))?;
                if let Next::End(ending) = &next {
                    ending.check_metadata(db)?;
                }
                let given = match &next {
                    Next::Hot {
                        checkpoint: Some(cp),
                    }
                    | Next::End(Ending::Moved {
                        checkpoint: Some(cp),
                        ..
                    })
                    | Next::End(Ending::Lost {
                        durable: Some(cp), ..
                    }) => Some(cp),
                    _ => None,
                };
                let mut fetched_root = None;
                if let Some(cp) = given {
                    if !cp.db.same_database(db) {
                        return Err(Refusal::InvalidBasis.into());
                    }
                    fetched_root = Some(cp.verify(verifier.as_ref(), roots.as_ref())?.bytes);
                }
                if let Head::Cold { .. } = &current {
                    current.check_basis(db, verifier.as_ref(), Some(roots.as_ref()))?;
                }
                // Fence a hot head, and the law again over what it recovered
                // (`NoQuorum` only under the `lose_quorum` test hook).
                let mut fenced = None;
                let mut lost = None;
                if let law::Transition::Fence = transition {
                    let Head::Hot { genesis, .. } = &current else {
                        return Err(Refusal::Corrupted.into());
                    };
                    let segment = SegmentRef::new(genesis.clone());
                    match self.seal_fence(&mut world, &segment)? {
                        Some((end, masking, chain, certificate)) => {
                            let recovered = law::Recovered::Fenced(law::Cut {
                                through: end.0,
                                chain,
                            });
                            transition = law::transition(head_shape, next_shape, recovered)
                                .map_err(|refusal| Refusal::from_law(refusal, &observed, chain))?;
                            fenced = Some((segment, end, masking, chain, certificate));
                        }
                        None => {
                            transition = law::transition(head_shape, next_shape, law::Recovered::NoQuorum)
                                .map_err(|refusal| Refusal::from_law(refusal, &observed, EMPTY_CHAIN))?;
                            lost = Some(segment);
                        }
                    }
                }
                let version = HeadVersion(observed.version.0.checked_add(1).ok_or(Refusal::Exhausted)?);
                // Carry out the transition.
                let value = match (transition, next) {
                    (law::Transition::Install { base }, Next::Hot { checkpoint }) => {
                        let (masking, previous) = match (&current, &fenced) {
                            (
                                Head::Cold {
                                    through,
                                    last_masking,
                                    root,
                                    chain,
                                    basis,
                                },
                                _,
                            ) => {
                                let predecessor = match basis {
                                    RootBasis::Empty => Predecessor::Empty,
                                    RootBasis::Checkpoint(cp) => Predecessor::Checkpoint(cp.clone()),
                                    _ => Predecessor::Root {
                                        digest: root_digest(root),
                                        through: *through,
                                        chain: *chain,
                                        basis: basis.clone(),
                                    },
                                };
                                (*last_masking, predecessor)
                            }
                            (Head::Hot { .. }, Some((segment, end, masking, chain, certificate))) => {
                                let seal = (*end >= segment.genesis.base).then(|| {
                                    let state = &world.segments[&segment.id];
                                    // HEADS-v1: the stored seal of the batch ending at `E`.
                                    state.seal_at(segment.id, *end, *end)
                                });
                                (
                                    *masking,
                                    Predecessor::Segment {
                                        id: segment.id,
                                        base: segment.genesis.base,
                                        end: *end,
                                        members: segment.genesis.members.clone(),
                                        chain: *chain,
                                        seal,
                                        fence: certificate.clone(),
                                        checkpoint: checkpoint.map(Box::new),
                                    },
                                )
                            }
                            _ => return Err(Refusal::Corrupted.into()),
                        };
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
                            base: Lsn(base),
                            predecessor: previous,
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
                    (
                        law::Transition::Park { through },
                        Next::Park {
                            root,
                            chain,
                            last_masking,
                            ..
                        },
                    ) => {
                        let Some((segment, end, masking, recovered, certificate)) = &fenced else {
                            return Err(Refusal::Corrupted.into());
                        };
                        let through = Lsn(through);
                        let effective_masking = last_masking.max(*masking).min(through);
                        Head::Cold {
                            root: root.clone(),
                            through,
                            chain,
                            basis: RootBasis::Checkpoint(Box::new(Checkpoint::sealed(
                                segment,
                                *end,
                                *recovered,
                                root_digest(&root),
                                effective_masking,
                                certificate.clone(),
                            ))),
                            last_masking: effective_masking,
                        }
                    }
                    (
                        law::Transition::Reroot { .. },
                        Next::Reroot {
                            root,
                            through,
                            chain,
                            leaves,
                            last_masking,
                        },
                    ) => {
                        let Head::Cold {
                            through: prev_through,
                            chain: prev_chain,
                            basis: prev_basis,
                            last_masking: prev_masking,
                            ..
                        } = &current
                        else {
                            return Err(Refusal::Corrupted.into());
                        };
                        let basis = RootBasis::fold(
                            *prev_through,
                            *prev_chain,
                            prev_basis,
                            through,
                            chain,
                            leaves,
                        )?;
                        Head::Cold {
                            root,
                            through,
                            chain,
                            basis,
                            last_masking: last_masking.max(*prev_masking).min(through),
                        }
                    }
                    (
                        law::Transition::End {
                            kind: law::EndKind::Moved,
                            ..
                        },
                        Next::End(Ending::Moved { to, checkpoint }),
                    ) => match (&current, checkpoint, &fenced) {
                        (
                            Head::Cold {
                                root,
                                through,
                                chain,
                                basis,
                                last_masking,
                            },
                            None,
                            _,
                        ) => Head::End {
                            end: *through,
                            root: Some(root.clone()),
                            chain: *chain,
                            basis: basis.clone(),
                            cause: EndCause::Moved { to },
                            last_masking: *last_masking,
                        },
                        (Head::Hot { .. }, Some(cp), Some((segment, end, masking, recovered, certificate))) => {
                            let masking = cp.last_masking.max(*masking).min(*end);
                            Head::End {
                                end: *end,
                                root: fetched_root.take(),
                                chain: *recovered,
                                basis: RootBasis::Checkpoint(Box::new(Checkpoint::sealed(
                                    segment,
                                    *end,
                                    *recovered,
                                    cp.root,
                                    masking,
                                    certificate.clone(),
                                ))),
                                cause: EndCause::Moved { to },
                                last_masking: masking,
                            }
                        }
                        _ => return Err(Refusal::Corrupted.into()),
                    },
                    (
                        law::Transition::End {
                            kind: law::EndKind::Terminal,
                            ..
                        },
                        Next::End(ending @ Ending::Terminal { .. }),
                    ) | (
                        law::Transition::End { kind: law::EndKind::Split, .. },
                        Next::End(ending @ Ending::Split { .. }),
                    ) => {
                        let cause = |last: Option<&SegmentRef>| match ending {
                            Ending::Terminal { memo, .. } => Ok(EndCause::Terminal {
                                last: last.map(|segment| Box::new(segment.genesis.clone())),
                                memo,
                            }),
                            Ending::Split { successors, .. } => Ok(EndCause::Split { successors }),
                            _ => Err(Refusal::Corrupted),
                        };
                        match (&current, &fenced) {
                            (
                                Head::Cold {
                                    root,
                                    through,
                                    chain,
                                    basis,
                                    last_masking,
                                },
                                _,
                            ) => Head::End {
                                end: *through,
                                root: Some(root.clone()),
                                chain: *chain,
                                basis: basis.clone(),
                                cause: cause(None)?,
                                last_masking: *last_masking,
                            },
                            (Head::Hot { .. }, Some((segment, end, masking, recovered, certificate))) => {
                                Head::End {
                                    end: *end,
                                    root: None,
                                    chain: *recovered,
                                    basis: RootBasis::Checkpoint(Box::new(Checkpoint::sealed(
                                        segment,
                                        *end,
                                        *recovered,
                                        NO_ROOT,
                                        *masking,
                                        certificate.clone(),
                                    ))),
                                    cause: cause(Some(segment))?,
                                    last_masking: *masking,
                                }
                            }
                            _ => return Err(Refusal::Corrupted.into()),
                        }
                    }
                    // A declared loss: no fence quorum (the `lose_quorum` test
                    // hook); else the law answered `NotLost` above.
                    (
                        law::Transition::DeclareLoss,
                        Next::End(Ending::Lost {
                            evidence,
                            durable,
                            successor,
                        }),
                    ) => {
                        let Some(segment) = &lost else {
                            return Err(Refusal::Corrupted.into());
                        };
                        MemoryLog::declared_loss(&world, segment, evidence, durable, successor, fetched_root.take())
                    }
                    _ => return Err(Refusal::Corrupted.into()),
                };
                // CAS.
                if let Some(segment) = &lost {
                    self.owned
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&segment.id);
                }
                if let Some((segment, end, ..)) = &fenced {
                    world.ends.insert(segment.id, *end);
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
