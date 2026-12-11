//! The reference log: one in-memory world of head registers, segments, and
//! per-segment keys, shared by handles that each act as one node key in one
//! `{cell, pool}`.

use logkeeper_contract::Zone;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use logkeeper_contract::{
    CellId, D_SEG, DbRef, Digest32, FenceCertificate, KeeperId, KeyDigest, Lsn, MAX_SEGMENT_RECORDS,
    Member, NodeId, PoolId, ReadResult, Refusal, RootFetch, SegmentId, SegmentRef, SignedFenced,
};

use crate::{MemorySegmentKeys, TestIdentities};

mod advances;
mod clock;
mod fault_state;
mod faults;
mod heads;
mod hooks;
mod maintenance;
mod reads;
mod world;
mod writer;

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
            advances: Default::default(),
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
            hooks: Default::default(),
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

    /// R88 `Own`: births, annexes, unborn retirements, prefix trims, seals
    /// and writers act on this pool's databases only.
    fn scoped_own(&self, db: &DbRef) -> ReadResult<()> {
        if db.cell == self.cell && db.pool == self.pool {
            Ok(())
        } else {
            Err(Refusal::NotInScope)
        }
    }

    /// R88 `Domain`: reads, fences and drops act on any data pool of this
    /// cell. The reference world is one storage domain (`TEST_DOMAIN`): every
    /// genesis it creates names it.
    fn scoped_domain(&self, db: &DbRef) -> ReadResult<()> {
        if db.cell == self.cell && !db.pool.is_reserved() {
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
        let hooks = &mut world.hooks;
        let segment = world.segments.get_mut(&id).ok_or(Refusal::NotFound)?;
        // `lose_quorum`: the surviving member fences; no quorum answers.
        if hooks.lost_quorum(id) {
            segment.fenced = true;
            return Err(Refusal::Unreachable);
        }
        if segment.genesis.writer != self.key && !segment.fenced && !hooks.silent(&segment.genesis.writer) {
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
        // `accept_on_minority`: the fence adopts the minority's records.
        let adopted = hooks.take_minority(id);
        if !adopted.is_empty() {
            segment.append_batch(adopted.into_iter());
        }
        let end = segment.end();
        if end >= segment.genesis.base {
            segment.checked_plain_batch(id, end)?;
        }
        segment.fenced = true;
        let chain = segment.chain(id);
        let hooks = &*hooks;
        let certificate = FenceCertificate {
            replies: segment
                .genesis
                .members
                .iter()
                .take(hooks.fence_replies(id))
                .map(|m| {
                    let signer = signers.get(&m.keeper).ok_or(Refusal::Unreachable)?;
                    SignedFenced::sign(signer, id, end, chain, hooks.keeper_ms(m.keeper))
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
            zone: Zone::new(zone).unwrap(),
        })
        .collect()
}

/// The reference writer: the capability to write one segment of the
/// reference world, returned only by `seal(Next::Hot)` and `reseal`.
struct MemoryWriter {
    log: MemoryLog,
    segment: SegmentRef,
    /// The outcome of the latest send (`Some(error)` if it failed), which
    /// the next send waits on while it is undecided (API-v1 §5.4).
    tail: Mutex<Option<tokio::sync::oneshot::Receiver<Option<logkeeper_contract::WriteError>>>>,
}

impl MemoryWriter {
    fn new(log: MemoryLog, segment: SegmentRef) -> Self {
        Self {
            log,
            segment,
            tail: Mutex::new(None),
        }
    }
}
