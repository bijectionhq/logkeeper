//! The reference log: one in-memory world of head registers and segments,
//! shared by handles that each act as one node key in one `{cell, pool}`.
//!
//! It has no keepers, so it has no partial fences, no lagging members and
//! no network: a segment is one record sequence, `target == commit`, and a
//! fence recovers exactly the records appended. It keeps every rule a
//! caller can observe: one CAS decides, the writer rule, `through == E` on
//! park, `End` is terminal, silence `q` before a non-writer fence.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use bytes::Bytes;

use super::{
    Appended, BoxFuture, CellId, DbRef, Digest32, EMPTY_CHAIN, FenceCertificate, Fresh, Head,
    HeadVersion, KeeperId, KeyDigest, LOG_FORMAT, LogApi, LogError, LogResult, Lsn, Member, Next,
    NodeId, Page, PoolId, Predecessor, Query, Record, RootBasis, SegmentGenesis, SegmentId,
    SegmentRef, SignedFenced, TimeWitness, Versioned, drop_admitted, root_digest,
    RootFetch,
    identity::{TestIdentities, TestIdentity},
};

struct Segment {
    genesis: SegmentGenesis,
    /// The segment key: its public half is `genesis.segment_key`.
    signer: super::Signer,
    records: Vec<Record>,
    /// The last position of every appended batch.
    batch_ends: Vec<Lsn>,
    fenced: bool,
    floor: Lsn,
    last_heard: Instant,
    /// Dropped by `drop_segment`: a tombstone (fenced, records gone).
    dropped: bool,
}

impl Segment {
    fn end(&self) -> Lsn {
        Lsn(self.genesis.base.0 - 1 + self.records.len() as u64)
    }

    /// The chain digest at the end.
    fn chain(&self, id: SegmentId) -> Digest32 {
        super::chain_fold(super::chain_base(id), &self.records)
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
    /// Recorded ends, by the seal that replaced a segment.
    ends: HashMap<SegmentId, Lsn>,
    quiet: Duration,
    nonce: u128,
    /// The keepers' identities (test stand-ins for CA-bound keys): members
    /// sign fence replies with them; every check uses `identities`.
    identities: Arc<TestIdentities>,
    signers: HashMap<KeeperId, TestIdentity>,
}

impl MemoryLogWorld {
    /// The verifier of this world's keeper identities.
    pub fn identities(&self) -> Arc<TestIdentities> {
        self.identities.clone()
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
    /// Segments this handle installed by its own winning CAS.
    owned: Arc<Mutex<HashSet<SegmentId>>>,
    /// This handle's parent-root hook ([`LogApi::set_root_fetch`]).
    roots: Arc<Mutex<Option<Arc<dyn RootFetch>>>>,
}

impl MemoryLog {
    /// A new world with writer silence `quiet` (`q`).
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
            nonce: 0,
            identities,
            signers,
        }))
    }

    /// A handle acting as `key` (node `node`) inside `{cell, pool}`.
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
            roots: Arc::default(),
        }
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

    /// Fence and recover under the world lock. Returns `(E, last_masking,
    /// chain at E, the fence certificate)`: two members sign.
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
                .take(super::QUORUM)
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

impl MemoryLog {
    fn roots(&self) -> Option<Arc<dyn RootFetch>> {
        self.roots.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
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
            value.check_basis(&*self.lock().identities.clone())?;
            // Fail early: a fork child's parent root is fetched and checked
            // before the child exists.
            if let Head::Cold { basis, .. } = &value {
                super::check_fork_parent(basis, self.roots().as_deref())?;
            }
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
            // A checkpoint names a flush root of the Hot segment being
            // sealed, checked before anything is fenced.
            let checkpoint = match (&next, &current) {
                (Next::Hot { checkpoint: Some(root), .. }, Head::Hot { genesis, .. }) => {
                    root.check(genesis)?;
                    Some(Box::new(super::Checkpoint::of(*root, genesis)))
                }
                (Next::Hot { checkpoint: Some(_), .. }, _) => return Err(LogError::InvalidBasis),
                _ => None,
            };
            // 1. Fence and recover.
            let (end, masking, recovered, basis, previous) = match &current {
                Head::End { .. } => return Err(LogError::Ended),
                Head::Cold {
                    through,
                    last_masking,
                    root,
                    chain,
                    basis,
                } => (
                    *through,
                    *last_masking,
                    *chain,
                    {
                        // A cold head's basis must hold before anything
                        // continues from it.
                        current.check_basis(&*world.identities.clone())?;
                        // A fork child's first move off `Cold` checks its
                        // parent root (fail closed without a hook).
                        super::check_fork_parent(basis, self.roots().as_deref())?;
                        if matches!(&next, Next::End { lost: true, .. }) {
                            // A loss is declared of a segment only.
                            return Err(LogError::UnprovenLoss);
                        }
                        basis.clone()
                    },
                    Predecessor::Root {
                        digest: root_digest(root),
                        through: *through,
                        chain: *chain,
                        basis: basis.clone(),
                    },
                ),
                Head::Hot { genesis, .. } => {
                    let segment = &SegmentRef::new(genesis.clone());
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
                        // A durable root comes only with a declared loss;
                        // refused before anything is fenced.
                        if durable.is_some() && !lost {
                            return Err(LogError::InvalidBasis);
                        }
                    }
                    let (end, masking, chain, certificate) =
                        self.fence_locked(&mut world, segment.id)?;
                    if checkpoint.as_ref().is_some_and(|c| c.root.through > end) {
                        return Err(LogError::InvalidBasis);
                    }
                    // The old writer's seal of its last batch (none for an
                    // empty segment), signed with the segment key the
                    // reference holds.
                    let seal = (end >= segment.genesis.base).then(|| {
                        let signer = &world.segments[&segment.id].signer;
                        super::BatchSeal {
                            last: end,
                            chain,
                            commit: end,
                            signature: super::Signature(
                                signer.sign(&super::BatchSeal::message(segment.id, end, &chain, end)),
                            ),
                        }
                    });
                    (
                        end,
                        masking,
                        chain,
                        RootBasis::sealed(segment, end, certificate.clone()),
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
                    let signer = super::Signer::from_seed(&seed);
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
                    world.segments.insert(
                        segment.id,
                        Segment {
                            genesis,
                            signer,
                            records: Vec::new(),
                            batch_ends: Vec::new(),
                            fenced: false,
                            floor: Lsn(0),
                            last_heard: Instant::now(),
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
                    let basis = match &current {
                        Head::Cold { root: prev, .. } => {
                            RootBasis::fold(prev, end, recovered, basis, through, chain, leaves)?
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
                            // From Hot: the fenced segment and its certificate.
                            basis
                        }
                    };
                    Head::Cold {
                        root,
                        through,
                        chain,
                        basis,
                        last_masking: last_masking.max(masking).min(through),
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
                    // A durable root comes only with a declared loss.
                    if durable.is_some() && !lost {
                        return Err(LogError::InvalidBasis);
                    }
                    // The reference's fence always reaches a quorum, so a
                    // declared loss loses nothing: it is refused and
                    // nothing is written (the segment stays fenced).
                    if lost {
                        return Err(LogError::NotLost);
                    }
                    Head::End {
                        end,
                        root: given.or_else(|| match &current {
                            Head::Cold { root, .. } => Some(root.clone()),
                            _ => None,
                        }),
                        chain: recovered,
                        basis,
                        successor,
                        lost,
                        last_masking: masking,
                    }
                }
            };
            // 3. CAS (atomic under the world lock).
            if let Head::Hot { genesis, .. } = &current {
                let segment = &SegmentRef::new(genesis.clone());
                world.ends.insert(segment.id, end);
                self.owned
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&segment.id);
            }
            if let Head::Hot { genesis, .. } = &value {
                let segment = &SegmentRef::new(genesis.clone());
                self.owned
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(segment.id);
            }
            world.heads.insert(db.clone(), (value.clone(), version + 1));
            Ok(Versioned {
                value,
                version: HeadVersion(version + 1),
            })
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
            let mut world = self.lock();
            let state = world
                .segments
                .get_mut(&segment.id)
                .ok_or(LogError::NotFound)?;
            if state.dropped {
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
                    witnessed: TimeWitness::default(),
                });
            }
            state.records.extend(records);
            let end = state.end();
            state.batch_ends.push(end);
            state.last_heard = Instant::now();
            // The reference's two acking members witness its own clock.
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX));
            Ok(Appended {
                end: state.end(),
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
            let world = self.lock();
            let state = world
                .segments
                .get(&segment.id)
                .filter(|state| !state.dropped)
                .ok_or(LogError::NotFound)?;
            let recorded = world.ends.get(&segment.id).copied();
            let committed = recorded.unwrap_or_else(|| state.end());
            if from <= state.floor {
                return Err(LogError::Trimmed { floor: state.floor });
            }
            let base = state.genesis.base.0;
            let records = (from.0.max(base)..=committed.0)
                .take(max)
                .map(|at| (Lsn(at), state.records[(at - base) as usize].clone()))
                .collect();
            Ok(Page {
                records,
                committed,
                sealed: recorded.is_some(),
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

    fn trim<'a>(&'a self, segment: &'a SegmentRef, through: Lsn) -> BoxFuture<'a, LogResult<()>> {
        Box::pin(async move {
            if segment.genesis.writer != self.key {
                return Err(LogError::NotWriter);
            }
            let mut world = self.lock();
            let state = world
                .segments
                .get_mut(&segment.id)
                .ok_or(LogError::NotFound)?;
            state.floor = state.floor.max(through.min(state.end()));
            Ok(())
        })
    }

    fn fresh<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, LogResult<Fresh>> {
        Box::pin(async move {
            // One world: a fenced segment means the head already moved, so
            // a re-read settles it.
            loop {
                let head = self.head(db).await?.ok_or(LogError::NotFound)?;
                let Some(segment) = head.value.segment() else {
                    return Ok(Fresh::Settled(head));
                };
                let query = self.query(&segment).await?;
                if !query.fenced {
                    return Ok(Fresh::Hot {
                        head,
                        segment,
                        query,
                    });
                }
                if self.head(db).await?.map(|h| h.version) == Some(head.version) {
                    // Fenced by a seal still in flight: report it as such.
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

    fn reseal<'a>(&'a self, db: &'a DbRef) -> BoxFuture<'a, LogResult<Versioned<Head>>> {
        Box::pin(async move {
            let head = self.head(db).await?.ok_or(LogError::NotFound)?;
            match &head.value {
                Head::Hot { writer, .. } if *writer == self.key => {
                    self.seal(db, head.version, Next::Hot { writer: self.key, checkpoint: None })
                        .await
                }
                _ => Err(LogError::NotWriter),
            }
        })
    }

    fn durable_seal(&self, segment: &SegmentRef, through: Lsn) -> LogResult<super::BatchSeal> {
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
        if !state.batch_ends.contains(&through) {
            return Err(LogError::NotFound);
        }
        // Every appended record is committed in the reference.
        let n = usize::try_from(through.0 + 1 - state.genesis.base.0).map_err(|_| LogError::NotFound)?;
        let chain = super::chain_fold(super::chain_base(segment.id), &state.records[..n]);
        let commit = state.end();
        Ok(super::BatchSeal {
            last: through,
            chain,
            commit,
            signature: super::Signature(
                state
                    .signer
                    .sign(&super::BatchSeal::durable_message(segment.id, through, &chain, commit)),
            ),
        })
    }

    fn needs_reseal(&self, segment: SegmentId) -> bool {
        self.owned
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&segment)
            && self
                .lock()
                .segments
                .get(&segment)
                .is_none_or(|state| state.fenced || state.dropped)
    }

    fn drop_segment<'a>(&'a self, segment: &'a SegmentRef) -> BoxFuture<'a, LogResult<()>> {
        Box::pin(async move {
            self.scoped(segment.db())?;
            drop_admitted(self, segment).await?;
            if let Some(state) = self.lock().segments.get_mut(&segment.id) {
                state.dropped = true;
            }
            Ok(())
        })
    }
}
