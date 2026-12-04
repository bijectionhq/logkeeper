//! The reference log: one in-memory world of head registers, segments, and
//! per-segment keys, shared by handles that each act as one node key in one
//! `{cell, pool}`.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use bytes::Bytes;

use logkeeper_contract::segment_keys::{
    D_SEG, Key32, MAX_SEGMENT_RECORDS, SegmentKeyError, SegmentKeys, open_record_payload,
    roll_due, seal_record_payload,
};

use logkeeper_contract::next::log::{
    Appended, BatchSeal, BoxFuture, CellId, Checkpoint, DbRef, Digest32, EMPTY_CHAIN,
    FenceCertificate, Fresh, Head, HeadVersion, KeeperId, KeyDigest, LOG_FORMAT, LogApi, LogError,
    LogResult, Lsn, Member, Next, NodeId, NoRoots, Page, PoolId, Predecessor, Query, Record,
    RootBasis, RootFetch, Scope, SegmentGenesis, SegmentId, SegmentRef, SignedFenced,
    SignedWitness, TimeWitness, Versioned, Witnessed, admit_drop, root_digest,
};

use crate::{MemorySegmentKeys, TestIdentities, TestIdentity};

struct Segment {
    genesis: SegmentGenesis,
    /// The segment writer key: its public half is `genesis.segment_key`.
    signer: logkeeper_contract::next::log::Signer,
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
        logkeeper_contract::next::log::chain_fold(logkeeper_contract::next::log::chain_base(id), &self.records)
    }

    fn chain_at(&self, id: SegmentId, through: Lsn) -> Digest32 {
        if through < self.genesis.base {
            return logkeeper_contract::next::log::chain_base(id);
        }
        let count = (through.0 + 1 - self.genesis.base.0) as usize;
        logkeeper_contract::next::log::chain_fold(logkeeper_contract::next::log::chain_base(id), &self.records[..count.min(self.records.len())])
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
    roots: Arc<Mutex<Option<Arc<dyn RootFetch>>>>,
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
    ) -> Self {
        Self {
            world: world.clone(),
            key,
            node,
            cell,
            pool,
            owned: Arc::default(),
            authored: Arc::default(),
            roots: Arc::default(),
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
    ) -> LogResult<Checkpoint> {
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
                    return Err(LogError::InvalidBasis);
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
                    return Err(LogError::Needed { through: *end });
                }
                if !pred.batch_ends.contains(&through) {
                    return Err(LogError::NotFound);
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
        Err(LogError::NotFound)
    }

    fn scoped(&self, db: &DbRef) -> LogResult<()> {
        if db.cell == self.cell && db.pool == self.pool {
            Ok(())
        } else {
            Err(LogError::NotInScope)
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemoryLogWorld> {
        self.world
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn roots(&self) -> Arc<dyn RootFetch> {
        self.roots
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .unwrap_or_else(|| Arc::new(NoRoots))
    }

    fn fence_locked(
        &self,
        world: &mut MemoryLogWorld,
        id: SegmentId,
    ) -> LogResult<(Lsn, Lsn, Digest32, FenceCertificate)> {
        let quiet = world.quiet;
        let signers = &world.signers;
        let segment = world.segments.get_mut(&id).ok_or(LogError::NotFound)?;
        if segment.genesis.writer != self.key && !segment.fenced {
            let silent = segment.last_heard.elapsed();
            if silent < quiet {
                let remaining = quiet - silent;
                return Err(LogError::NotSilent {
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
                .take(logkeeper_contract::next::log::QUORUM)
                .map(|m| {
                    let signer = signers.get(&m.keeper).ok_or(LogError::Unavailable)?;
                    SignedFenced::sign(signer, id, end, chain, now_ms())
                        .map_err(|_| LogError::Unavailable)
                })
                .collect::<LogResult<_>>()?,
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

impl LogApi for MemoryLog {
    fn set_root_fetch(&self, roots: Arc<dyn RootFetch>) {
        *self.roots.lock().unwrap_or_else(|p| p.into_inner()) = Some(roots);
    }

    fn head<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, LogResult<Option<Versioned<Head>>>> {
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
    ) -> BoxFuture<'a, LogResult<Versioned<Head>>> {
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
    ) -> BoxFuture<'a, LogResult<Versioned<Head>>> {
        Box::pin(async move {
            self.scoped(db)?;
            let version = after.0.checked_add(1).ok_or(LogError::Corrupted)?;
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
                return Err(LogError::Exists);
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
    ) -> BoxFuture<'a, LogResult<Versioned<Head>>> {
        Box::pin(async move {
            self.scoped(db)?;
            let roots = self.roots();
            let (segment_keys, verifier) = {
                let w = self.lock();
                (w.segment_keys.clone(), w.identities.clone())
            };
            let mut created_key: Option<(PoolId, SegmentId, Key32)> = None;
            let result = {
                let mut world = self.lock();
                let (current, version) = world.heads.get(db).cloned().ok_or(LogError::NotFound)?;
                if version != expected.0 {
                    return Err(LogError::Moved {
                        current: Box::new(Versioned {
                            value: current,
                            version: HeadVersion(version),
                        }),
                    });
                }
                let checkpoint = match (&next, &current) {
                    (
                        Next::Hot {
                            checkpoint: Some(cp),
                            ..
                        },
                        Head::Hot { .. },
                    ) => {
                        if !cp.db.same_database(db) {
                            return Err(LogError::InvalidBasis);
                        }
                        cp.verify(verifier.as_ref(), roots.as_ref())?;
                        Some(Box::new(cp.clone()))
                    }
                    (
                        Next::Hot {
                            checkpoint: Some(_),
                            ..
                        },
                        _,
                    ) => return Err(LogError::InvalidBasis),
                    _ => None,
                };
                // 1. Fence and recover.
                let (end, masking, recovered, old_seg_cert, previous) = match &current {
                    Head::End { .. } => return Err(LogError::Ended),
                    Head::Cold {
                        through,
                        last_masking,
                        root,
                        chain,
                        basis,
                    } => {
                        current.check_basis(db, verifier.as_ref(), Some(roots.as_ref()))?;
                        if matches!(&next, Next::End { lost: true, .. }) {
                            return Err(LogError::UnprovenLoss);
                        }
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
                        (*through, *last_masking, *chain, None, predecessor)
                    }
                    Head::Hot { genesis, .. } => {
                        let segment = SegmentRef::new(genesis.clone());
                        if let Next::End {
                            lost,
                            evidence,
                            durable,
                            ..
                        } = &next
                        {
                            match (lost, evidence) {
                                (false, None) => {}
                                (true, Some(e)) if e.covers(&segment.genesis.members) => {}
                                _ => return Err(LogError::UnprovenLoss),
                            }
                            if durable.is_some() && !lost {
                                return Err(LogError::InvalidBasis);
                            }
                        }
                        let (end, masking, chain, certificate) =
                            self.fence_locked(&mut world, segment.id)?;
                        if checkpoint.as_ref().is_some_and(|c| c.through > end) {
                            return Err(LogError::InvalidBasis);
                        }
                        let seal = (end >= segment.genesis.base).then(|| {
                            let signer = &world.segments[&segment.id].signer;
                            BatchSeal::sign_batch(signer, segment.id, end, chain, end)
                        });
                        (
                            end,
                            masking,
                            chain,
                            Some((segment.clone(), certificate.clone())),
                            Predecessor::Segment {
                                id: segment.id,
                                base: segment.genesis.base,
                                end,
                                members: segment.genesis.members.clone(),
                                chain,
                                seal,
                                fence: certificate,
                                checkpoint,
                            },
                        )
                    }
                };
                // 2. Prepare.
                let value = match next {
                    Next::Hot { writer, .. } => {
                        if writer != self.key {
                            return Err(LogError::NotWriter);
                        }
                        world.nonce += 1;
                        let mut seed = [0; 32];
                        seed[..16].copy_from_slice(&world.nonce.to_be_bytes());
                        seed[16..].copy_from_slice(&writer[..16]);
                        let signer = logkeeper_contract::next::log::Signer::from_seed(&seed);
                        let genesis = SegmentGenesis {
                            format: LOG_FORMAT,
                            db: db.clone(),
                            writer,
                            writer_node: self.node,
                            segment_key: signer.public_key(),
                            base: Lsn(end.0 + 1),
                            predecessor: previous,
                            members: members(),
                            masking_base: masking,
                            nonce: world.nonce,
                        };
                        let segment = SegmentRef::new(genesis.clone());
                        let data_key = Key32::random().map_err(|_| LogError::Unavailable)?;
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
                        Head::Hot {
                            segment: segment.id,
                            writer,
                            genesis: segment.genesis.clone(),
                        }
                    }
                    Next::Cold {
                        root,
                        through,
                        chain,
                        leaves,
                        last_masking,
                    } => {
                        let effective_masking = last_masking.max(masking).min(through);
                        let basis = match &current {
                            Head::Cold { basis, .. } => {
                                RootBasis::fold(end, recovered, basis, through, chain, leaves)?
                            }
                            _ => {
                                if through < end {
                                    return Err(LogError::TailBeyondRoot { end });
                                }
                                if through > end {
                                    return Err(LogError::RootBeyondTail { end });
                                }
                                if chain != recovered {
                                    return Err(LogError::ChainMismatch { chain: recovered });
                                }
                                if !leaves.is_empty() {
                                    return Err(LogError::InvalidBasis);
                                }
                                let (seg, cert) = old_seg_cert.expect("Hot head was fenced");
                                RootBasis::Checkpoint(Box::new(Checkpoint::sealed(
                                    &seg,
                                    end,
                                    chain,
                                    root_digest(&root),
                                    effective_masking,
                                    cert,
                                )))
                            }
                        };
                        Head::Cold {
                            root,
                            through,
                            chain,
                            basis,
                            last_masking: effective_masking,
                        }
                    }
                    Next::End {
                        root: given,
                        successor,
                        lost,
                        evidence,
                        durable,
                    } => {
                        if lost != evidence.is_some() {
                            return Err(LogError::UnprovenLoss);
                        }
                        if durable.is_some() && !lost {
                            return Err(LogError::InvalidBasis);
                        }
                        if lost {
                            return Err(LogError::NotLost);
                        }
                        let root_out = given.or_else(|| match &current {
                            Head::Cold { root, .. } => Some(root.clone()),
                            _ => None,
                        });
                        let basis = match &current {
                            Head::Cold { basis, .. } => basis.clone(),
                            Head::Hot { .. } => {
                                let (seg, cert) = old_seg_cert.expect("Hot head was fenced");
                                let digest = root_out.as_deref().map_or([0; 32], root_digest);
                                RootBasis::Checkpoint(Box::new(Checkpoint::sealed(
                                    &seg,
                                    end,
                                    recovered,
                                    digest,
                                    masking,
                                    cert,
                                )))
                            }
                            Head::End { .. } => unreachable!(),
                        };
                        Head::End {
                            end,
                            root: root_out,
                            chain: recovered,
                            basis,
                            successor,
                            lost: false,
                            last_masking: masking,
                        }
                    }
                };
                // 3. CAS.
                if let Head::Hot { genesis, .. } = &current {
                    let segment = SegmentRef::new(genesis.clone());
                    world.ends.insert(segment.id, end);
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
            if let Some((pool, seg_id, key)) = created_key {
                segment_keys
                    .create(&pool, seg_id, &key)
                    .await
                    .map_err(|_| LogError::Unavailable)?;
            }
            result
        })
    }

    fn append<'a>(
        &'a self,
        segment: &'a SegmentRef,
        at: Lsn,
        records: Vec<Record>,
    ) -> BoxFuture<'a, LogResult<Appended>> {
        Box::pin(async move {
            if segment.genesis.writer != self.key
                || !self
                    .owned
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .contains(&segment.id)
            {
                return Err(LogError::NotWriter);
            }
            let segment_keys = self.lock().segment_keys.clone();
            let seg_key = segment_keys
                .get(&segment.genesis.db.pool, segment.id)
                .await
                .map_err(|e| match e {
                    SegmentKeyError::Punctured => LogError::Punctured,
                    _ => LogError::Unavailable,
                })?;
            let mut world = self.lock();
            let lifetime = world.segment_lifetime;
            let max_records = world.max_segment_records;
            let state = world
                .segments
                .get_mut(&segment.id)
                .ok_or(LogError::NotFound)?;
            if state.dropped
                || roll_due(
                    state.created_at.elapsed(),
                    state.encryptions,
                    lifetime,
                    max_records,
                )
                || state.encryptions.saturating_add(records.len() as u64) > max_records
            {
                return Err(LogError::Expired);
            }
            if state.fenced {
                return Err(LogError::Fenced);
            }
            let next = Lsn(state.end().0 + 1);
            if at != next {
                return Err(LogError::Gap {
                    accepted: state.end(),
                });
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
                .map_err(|_| LogError::Unavailable)?;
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

    fn query<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, LogResult<Query>> {
        Box::pin(async move {
            self.scoped(segment.db())?;
            let world = self.lock();
            let state = world.segments.get(&segment.id).ok_or(LogError::NotFound)?;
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
    ) -> BoxFuture<'a, LogResult<Option<SegmentRef>>> {
        Box::pin(async move {
            self.scoped(segment.db())?;
            let Predecessor::Segment { id, .. } = &segment.genesis.predecessor else {
                return Ok(None);
            };
            let world = self.lock();
            let state = world.segments.get(id).ok_or(LogError::NotFound)?;
            Ok(Some(SegmentRef::new(state.genesis.clone())))
        })
    }

    fn read<'a>(
        &'a self,
        segment: &'a SegmentRef,
        from: Lsn,
        max: usize,
    ) -> BoxFuture<'a, LogResult<Page>> {
        Box::pin(async move {
            self.scoped(segment.db())?;
            let segment_keys = self.lock().segment_keys.clone();
            let (raw_records, committed, sealed, chain) = {
                let world = self.lock();
                let state = world
                    .segments
                    .get(&segment.id)
                    .filter(|state| !state.dropped)
                    .ok_or(LogError::NotFound)?;
                let recorded = world.ends.get(&segment.id).copied();
                let committed = recorded.unwrap_or_else(|| state.end());
                if from < state.base {
                    return Err(LogError::Trimmed { base: state.base });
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
                    SegmentKeyError::Punctured => LogError::Punctured,
                    SegmentKeyError::NotFound => LogError::NotFound,
                    _ => LogError::Unavailable,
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
                .map_err(|_| LogError::Corrupted)?;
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

    fn fence<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, LogResult<FenceCertificate>> {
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
    ) -> BoxFuture<'a, LogResult<()>> {
        Box::pin(async move {
            self.scoped(segment.db())?;
            if segment.genesis.writer != self.key {
                return Err(LogError::NotWriter);
            }
            if coverage.db != *segment.db() || coverage.through.0.checked_add(1).is_none() {
                return Err(LogError::InvalidBasis);
            }
            let verifier = self.lock().identities.clone();
            let roots = self.roots();
            coverage.verify(verifier.as_ref(), roots.as_ref())?;
            let mut world = self.lock();
            let state = world
                .segments
                .get_mut(&segment.id)
                .ok_or(LogError::NotFound)?;
            let new_base = coverage
                .through
                .min(state.end())
                .0
                .checked_add(1)
                .ok_or(LogError::InvalidBasis)?;
            state.base = state.base.max(Lsn(new_base));
            Ok(())
        })
    }

    fn fresh<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, LogResult<Fresh>> {
        Box::pin(async move {
            loop {
                let head = self.head(db).await?.ok_or(LogError::NotFound)?;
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
                    return Err(LogError::Unavailable);
                }
            }
        })
    }

    fn genesis<'a>(
        &'a self,
        segment: SegmentId,
        _members: &'a [Member],
    ) -> BoxFuture<'a, LogResult<SegmentRef>> {
        Box::pin(async move {
            let world = self.lock();
            let state = world
                .segments
                .get(&segment)
                .filter(|state| !state.dropped)
                .ok_or(LogError::NotFound)?;
            self.scoped(&state.genesis.db)?;
            Ok(SegmentRef::new(state.genesis.clone()))
        })
    }

    fn reseal<'a>(
        &'a self,
        db: &'a DbRef,
        checkpoint: Option<Checkpoint>,
    ) -> BoxFuture<'a, LogResult<Versioned<Head>>> {
        Box::pin(async move {
            let head = self.head(db).await?.ok_or(LogError::NotFound)?;
            match &head.value {
                Head::Hot { writer, .. } if *writer == self.key => {
                    self.seal(
                        db,
                        head.version,
                        Next::Hot {
                            writer: self.key,
                            checkpoint,
                        },
                    )
                    .await
                }
                _ => Err(LogError::NotWriter),
            }
        })
    }

    fn committed_seal(&self, segment: &SegmentRef, through: Lsn) -> LogResult<BatchSeal> {
        if segment.genesis.writer != self.key
            || !self
                .owned
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains(&segment.id)
        {
            return Err(LogError::NotWriter);
        }
        let world = self.lock();
        let state = world.segments.get(&segment.id).ok_or(LogError::NotFound)?;
        if through < state.genesis.base || !state.batch_ends.contains(&through) {
            return Err(LogError::NotFound);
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
    ) -> LogResult<Checkpoint> {
        if segment.genesis.writer != self.key
            || !self
                .owned
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains(&segment.id)
        {
            return Err(LogError::NotWriter);
        }
        let world = self.lock();
        let state = world.segments.get(&segment.id).ok_or(LogError::NotFound)?;
        if through < state.genesis.base {
            return self.checkpoint_predecessor(&world, segment, through, root, last_masking);
        }
        if !state.batch_ends.contains(&through) {
            return Err(LogError::NotFound);
        }
        if last_masking < state.genesis.masking_base || last_masking > through {
            return Err(LogError::InvalidBasis);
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
    ) -> BoxFuture<'a, LogResult<()>> {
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
                .map_err(|_| LogError::Unavailable)?;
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
    ) -> BoxFuture<'a, LogResult<Witnessed>> {
        Box::pin(async move {
            if scope.cell != self.cell {
                return Err(LogError::NotInScope);
            }
            let world = self.lock();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX));
            let answers = members()
                .iter()
                .map(|m| {
                    let signer = world.signers.get(&m.keeper).ok_or(LogError::Unavailable)?;
                    SignedWitness::sign(signer, &scope.cell, &m.zone, now, &nonce)
                        .map_err(|_| LogError::Unavailable)
                })
                .collect::<LogResult<Vec<_>>>()?;
            Ok(Witnessed::of(answers))
        })
    }
}
