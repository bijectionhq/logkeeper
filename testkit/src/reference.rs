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
    D_SEG, Key32, MAX_SEGMENT_RECORDS, SegmentKeyError, SegmentKeys, open_record_payload,
    roll_due, seal_record_payload,
};

use logkeeper_contract::{
    Appended, BatchSeal, BoxFuture, CellId, Checkpoint, DbRef, Digest32, EMPTY_CHAIN, EndCause,
    Ending, FenceCertificate, Fresh, Head, HeadVersion, KeeperId, KeyDigest, LOG_FORMAT,
    Lsn, MAX_TERMINAL_MEMO, Member, NO_ROOT, Next, NodeId, Page, PoolId, Predecessor, Query,
    ReadResult, Record, Refusal, ResealFailed, RootBasis, RootFetch, Scope, Sealed,
    SegmentGenesis, SegmentId, SegmentRef, SignedFenced, SignedWitness, TimeWitness,
    UnknownCause, Versioned, Witnessed, WriteError, WriteResult, Writer, admit_drop, root_digest,
    Clock, Heads, Maintenance, Reads,
};

use logkeeper_law as law;

use crate::{MemorySegmentKeys, TestIdentities, TestIdentity};

struct Segment {
    genesis: SegmentGenesis,
    /// The segment writer key: its public half is `genesis.segment_key`.
    signer: logkeeper_contract::Signer,
    /// Ciphertext records sealed under `K_S`.
    records: Vec<Record>,
    /// The last position of every appended batch.
    batch_ends: Vec<Lsn>,
    fenced: bool,
    /// Lowest retained position (initialized to `genesis.base`; advances on `trim`).
    base: Lsn,
    last_heard: Instant,
    created_at: Instant,
    /// Total AES-256-GCM record encryptions performed under `K_S`.
    encryptions: u64,
    /// Dropped by `drop_segment`: a tombstone (fenced, records gone).
    dropped: bool,
}

impl Segment {
    fn end(&self) -> Lsn {
        Lsn(self.genesis.base.0 - 1 + self.records.len() as u64)
    }

    fn chain(&self, id: SegmentId) -> Digest32 {
        logkeeper_contract::chain_fold(logkeeper_contract::chain_base(id), &self.records)
    }

    fn chain_at(&self, id: SegmentId, through: Lsn) -> Digest32 {
        if through < self.genesis.base {
            return logkeeper_contract::chain_base(id);
        }
        let count = (through.0 + 1 - self.genesis.base.0) as usize;
        logkeeper_contract::chain_fold(logkeeper_contract::chain_base(id), &self.records[..count.min(self.records.len())])
    }

    fn last_masking(&self, through: Lsn) -> Lsn {
        self.records
            .iter()
            .enumerate()
            .rev()
            .map(|(i, r)| (Lsn(self.genesis.base.0 + i as u64), r))
            .find(|(at, r)| r.masking && *at <= through)
            .map_or(self.genesis.masking_base, |(at, _)| at)
    }
}

/// The shared state behind every handle.
pub struct MemoryLogWorld {
    heads: HashMap<DbRef, (Head, u64)>,
    segments: HashMap<SegmentId, Segment>,
    ends: HashMap<SegmentId, Lsn>,
    quiet: Duration,
    segment_lifetime: Duration,
    max_segment_records: u64,
    nonce: u128,
    identities: Arc<TestIdentities>,
    signers: HashMap<KeeperId, TestIdentity>,
    segment_keys: Arc<MemorySegmentKeys>,
}

impl MemoryLogWorld {
    pub fn identities(&self) -> Arc<TestIdentities> {
        self.identities.clone()
    }

    pub fn segment_keys(&self) -> Arc<MemorySegmentKeys> {
        self.segment_keys.clone()
    }

    pub fn set_segment_lifetime(&mut self, lifetime: Duration) {
        self.segment_lifetime = lifetime;
    }

    pub fn set_max_segment_records(&mut self, max_records: u64) {
        self.max_segment_records = max_records;
    }
}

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
    fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, ReadResult<Option<Versioned<Head>>>> {
        Box::pin(async move {
            self.scoped(db)?;
            Ok(self.lock().heads.get(db).map(|(value, version)| Versioned {
                value: value.clone(),
                version: HeadVersion(*version),
            }))
        })
    }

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
            world.heads.insert(db.clone(), (value.clone(), version));
            Ok(Versioned {
                value,
                version: HeadVersion(version),
            })
        })
    }

    fn seal<'a>(
        &'a self,
        db: &'a DbRef,
        expected: HeadVersion,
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
            let mut created_key: Option<(PoolId, SegmentId, Key32)> = None;
            let result: WriteResult<Versioned<Head>> = {
                let mut world = self.lock();
                let (current, version) = world.heads.get(db).cloned().ok_or(Refusal::NotFound)?;
                let observed = Versioned {
                    value: current.clone(),
                    version: HeadVersion(version),
                };
                if version != expected.0 {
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
                if let Next::End(Ending::Terminal { memo, .. }) = &next
                    && memo.len() > MAX_TERMINAL_MEMO
                {
                    return Err(Refusal::MemoTooLarge { len: memo.len() }.into());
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
                // Fence a hot head (the reference world always reaches a
                // quorum), and the law again over what it recovered.
                let mut fenced = None;
                if let law::Transition::Fence = transition {
                    let Head::Hot { genesis, .. } = &current else {
                        return Err(Refusal::Corrupted.into());
                    };
                    let segment = SegmentRef::new(genesis.clone());
                    let (end, masking, chain, certificate) = self.fence_locked(&mut world, segment.id)?;
                    let recovered = law::Recovered::Fenced(law::Cut {
                        through: end.0,
                        chain,
                    });
                    transition = law::transition(head_shape, next_shape, recovered)
                        .map_err(|refusal| Refusal::from_law(refusal, &observed, chain))?;
                    fenced = Some((segment, end, masking, chain, certificate));
                }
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
                                    let signer = &world.segments[&segment.id].signer;
                                    BatchSeal::sign_batch(signer, segment.id, *end, *chain, *end)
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
                        created_key = Some((db.pool.clone(), segment.id, data_key));
                        let now = Instant::now();
                        let base = genesis.base;
                        world.segments.insert(
                            segment.id,
                            Segment {
                                genesis,
                                signer,
                                records: Vec::new(),
                                batch_ends: Vec::new(),
                                fenced: false,
                                base,
                                last_heard: now,
                                created_at: now,
                                encryptions: 0,
                                dropped: false,
                            },
                        );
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
                        Next::End(Ending::Terminal { memo, .. }),
                    ) => match (&current, &fenced) {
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
                            cause: EndCause::Terminal { last: None, memo },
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
                                cause: EndCause::Terminal {
                                    last: Some(Box::new(segment.genesis.clone())),
                                    memo,
                                },
                                last_masking: *masking,
                            }
                        }
                        _ => return Err(Refusal::Corrupted.into()),
                    },
                    // The reference world's fence always reaches a quorum, so
                    // it never declares a loss (`NotLost` above).
                    _ => return Err(Refusal::Corrupted.into()),
                };
                // CAS.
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
                world.heads.insert(db.clone(), (value.clone(), version + 1));
                Ok(Versioned {
                    value,
                    version: HeadVersion(version + 1),
                })
            };
            let head = result?;
            if let Some((pool, seg_id, key)) = created_key {
                // The reference world installed the head already: a failed
                // key create leaves the outcome unknown.
                segment_keys
                    .create(&pool, seg_id, &key)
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

    fn query<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, ReadResult<Query>> {
        Box::pin(async move {
            self.scoped(segment.db())?;
            let world = self.lock();
            let state = world.segments.get(&segment.id).ok_or(Refusal::NotFound)?;
            let end = state.end();
            Ok(Query {
                fenced: state.fenced,
                target: end,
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
                if from < state.base {
                    return Err(Refusal::Trimmed { base: state.base });
                }
                let base = state.genesis.base.0;
                let start = from.0.max(base);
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
                .get(&segment.genesis.db.pool, segment.id)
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
        MemoryLog::seal(self, db, expected, next)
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
