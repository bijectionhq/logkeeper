//! In-process keepers for tests and simulation: real [`Segments`] state
//! machines behind a [`KeeperPort`], with scripted faults (a stopped keeper,
//! a cut link, dropped beacons). Time is `tokio::time`, so tests can run on
//! a paused clock.

use logkeeper_contract::Zone;
use logkeeper_proto::{OwnerRefusal, OwnerReply, OwnerRequest};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use logkeeper::{KeeperPort, PortError};
use logkeeper_contract::BoxFuture;
use logkeeper_contract::Caller;
use logkeeper_contract::{
    AdvanceStream, BatchSeal, CellId, DbId, HeldAdvance, IdentitySigner, KeeperId, KeyDigest, Lsn,
    Member, NodeId, OwnerCursor, OwnerReadError, PoolId, Scope, SegmentId, Signer, chain_step,
};
use logkeeper_keeper::{KeeperIdentity, Segments, WitnessSigner};
use logkeeper_proto::{Event, OwnerHold, SegRefusal, SegReply, SegRequest, SegState};
use parking_lot::Mutex;

use crate::{TestIdentities, advance_feeds::AdvanceFeeds};

struct Keeper {
    segments: Segments,
    witness: WitnessSigner,
    /// Every persisted event, replayed by [`MemoryKeepers::restart`].
    wal: Vec<Event>,
}

impl Keeper {
    fn new(
        identity: KeeperIdentity,
        quiet_ms: u64,
        expiry_ms: Option<u64>,
        last: Option<i64>,
    ) -> Result<Self, String> {
        let mut segments = Segments::new(identity.clone(), quiet_ms, usize::MAX);
        if let Some(expiry_ms) = expiry_ms {
            segments = segments.with_expiry(expiry_ms)?;
        }
        Ok(Self {
            segments,
            witness: WitnessSigner::new(identity, last),
            wal: Vec::new(),
        })
    }

    fn step(
        &mut self,
        caller: &Caller,
        now_ms: u64,
        wall_us: i64,
        request: SegRequest,
        feeds: &Mutex<AdvanceFeeds>,
    ) -> SegReply {
        if let SegRequest::Witness { cell, nonce } = request {
            return self.witness.witness(caller, &cell, &nonce, now_ms, wall_us);
        }
        let (reply, events) = self.segments.step(caller, now_ms, wall_us, request);
        for event in &events {
            if let Some((segment, genesis, seal)) = self.segments.event_advance(event) {
                feeds
                    .lock()
                    .record(self.segments.keeper(), segment, genesis, seal, wall_us);
            }
        }
        self.wal.extend(events);
        reply
    }
}

#[derive(Default)]
struct Faults {
    down: HashSet<KeeperId>,
    cut: HashSet<(KeyDigest, KeeperId)>,
    drop_beacons: u32,
    /// Per-keeper wall clock skew, µs.
    skew: HashMap<KeeperId, i64>,
    /// Per-keeper artificial response delay.
    delay: HashMap<KeeperId, std::time::Duration>,
    /// `forge_appends`: a second holder of the segment writer key, armed
    /// once per member.
    forge: HashMap<(SegmentId, KeeperId), Arc<Signer>>,
}

/// The simulated wall clock at the epoch, µs since the Unix epoch.
const WALL_BASE_US: i64 = 1_800_000_000_000_000;

struct Inner {
    keepers: HashMap<KeeperId, Mutex<Keeper>>,
    advances: Mutex<AdvanceFeeds>,
    members: Vec<Member>,
    faults: Mutex<Faults>,
    started_at: tokio::time::Instant,
    quiet_ms: u64,
    expiry_ms: Option<u64>,
    /// The keepers' test identities (stand-ins for CA-bound keys).
    identities: Arc<TestIdentities>,
    /// The cell the keepers' certificates name (`Witness` answers only it).
    cell: Option<CellId>,
}

impl Inner {
    /// A fresh state machine for `keeper`, as configured.
    fn keeper(&self, keeper: KeeperId, last: Option<i64>) -> Result<Keeper, String> {
        Keeper::new(
            KeeperIdentity::signed(
                zone_of(&self.members, keeper),
                self.cell.clone(),
                identity(&self.identities, keeper),
                self.identities.clone(),
            ),
            self.quiet_ms,
            self.expiry_ms,
            last,
        )
    }

    /// `self` with every keeper's state machine rebuilt (before any use).
    fn rebuilt(mut self) -> Result<Self, String> {
        let fresh = self
            .keepers
            .keys()
            .map(|keeper| Ok((*keeper, self.keeper(*keeper, None)?)))
            .collect::<Result<Vec<_>, String>>()?;
        for (keeper, fresh) in fresh {
            if let Some(k) = self.keepers.get_mut(&keeper) {
                *k.get_mut() = fresh;
            }
        }
        Ok(self)
    }
}

/// An in-process keeper's identity, as its fence-reply signer.
fn identity(identities: &TestIdentities, keeper: KeeperId) -> Arc<dyn IdentitySigner> {
    Arc::new(identities.issue(keeper))
}

/// A set of in-process keepers, one per `(keeper, zone)` given.
#[derive(Clone)]
pub struct MemoryKeepers(Arc<Inner>);

impl MemoryKeepers {
    /// Keepers `1..=n` spread over zones `z0..z{zones-1}`, with writer
    /// silence `quiet_ms`.
    pub fn new(n: u128, zones: u128, quiet_ms: u64) -> Self {
        let members: Vec<Member> = (1..=n)
            .map(|k| Member {
                keeper: KeeperId(k),
                zone: Zone::new(format!("z{}", (k - 1) % zones)).unwrap(),
            })
            .collect();
        let identities = Arc::new(TestIdentities::new());
        let keepers = members
            .iter()
            .map(|m| {
                (
                    m.keeper,
                    Mutex::new(
                        Keeper::new(
                            KeeperIdentity::signed(
                                m.zone.clone(),
                                None,
                                identity(&identities, m.keeper),
                                identities.clone(),
                            ),
                            quiet_ms,
                            None,
                            None,
                        )
                        .expect("default expiry"),
                    ),
                )
            })
            .collect();
        Self(Arc::new(Inner {
            keepers,
            advances: Mutex::default(),
            members,
            faults: Mutex::default(),
            started_at: tokio::time::Instant::now(),
            quiet_ms,
            expiry_ms: None,
            identities,
            cell: None,
        }))
    }

    /// The same keepers with keeper expiry `expiry_ms` (call before use).
    pub fn with_expiry(self, expiry_ms: u64) -> Result<Self, String> {
        let mut inner = Arc::try_unwrap(self.0).map_err(|_| "keepers already shared".to_owned())?;
        inner.expiry_ms = Some(expiry_ms);
        Ok(Self(Arc::new(inner.rebuilt()?)))
    }

    /// The same keepers with certificates naming `cell`: they answer
    /// `Witness` for it alone (call before use).
    pub fn in_cell(self, cell: CellId) -> Result<Self, String> {
        let mut inner = Arc::try_unwrap(self.0).map_err(|_| "keepers already shared".to_owned())?;
        inner.cell = Some(cell);
        Ok(Self(Arc::new(inner.rebuilt()?)))
    }

    /// The verifier of these keepers' identities.
    pub fn identities(&self) -> Arc<TestIdentities> {
        self.0.identities.clone()
    }

    /// Every keeper with its zone.
    pub fn members(&self) -> Vec<Member> {
        self.0.members.clone()
    }

    pub fn quiet_ms(&self) -> u64 {
        self.0.quiet_ms
    }

    /// A port acting as `key` (node `node`) inside `{cell, pool}`, in the
    /// fixtures' storage domain [`crate::TEST_DOMAIN`] (none for a reserved
    /// pool).
    pub fn port(
        &self,
        key: KeyDigest,
        node: NodeId,
        cell: CellId,
        pool: PoolId,
    ) -> Arc<MemoryPort> {
        let domain = (!pool.is_reserved()).then(crate::test_domain);
        self.port_in(key, node, cell, domain, pool)
    }

    /// A port acting as `key` (node `node`) inside `{cell, pool}`, whose
    /// certificate names `domain` (R88: another domain is out of scope).
    pub fn port_in(
        &self,
        key: KeyDigest,
        node: NodeId,
        cell: CellId,
        domain: Option<logkeeper_contract::DomainId>,
        pool: PoolId,
    ) -> Arc<MemoryPort> {
        Arc::new(MemoryPort {
            keepers: self.clone(),
            caller: Caller {
                key,
                node,
                scope: logkeeper_contract::Scope { cell, pool },
                domain,
            },
        })
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.0.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Stops a keeper: it answers nothing and keeps its state.
    pub fn stop(&self, keeper: KeeperId) {
        self.0.faults.lock().down.insert(keeper);
    }

    /// Restarts a stopped keeper from its persisted events and last signed
    /// witness time. The durable advance feed survives and silence starts afresh.
    pub fn restart(&self, keeper: KeeperId) {
        self.0.faults.lock().down.remove(&keeper);
        let now = self.now_ms();
        if let Some(cell) = self.0.keepers.get(&keeper) {
            let mut k = cell.lock();
            // The last signed witness time is persisted (the store's `witness` file).
            let mut fresh = self
                .0
                .keeper(keeper, k.witness.last())
                .expect("checked by with_expiry");
            for event in &k.wal {
                fresh
                    .segments
                    .replay(event.clone(), now)
                    .expect("valid replay event");
            }
            fresh.wal = std::mem::take(&mut k.wal);
            *k = fresh;
        }
    }

    /// Restarts a keeper with its segment WAL wiped (simulating single-keeper
    /// WAL loss); the persisted witness watermark is retained.
    pub fn restart_without_wal(&self, keeper: KeeperId) {
        self.0.faults.lock().down.remove(&keeper);
        if let Some(cell) = self.0.keepers.get(&keeper) {
            let mut k = cell.lock();
            *k = self
                .0
                .keeper(keeper, k.witness.last())
                .expect("checked by with_expiry");
        }
    }

    /// SCALE-v1.1 S7: puts `keeper` into (or out of) draining: it refuses
    /// a new segment's genesis `SegRefusal::Draining` and serves the
    /// segments it holds. A restart keeps the flag only if set again.
    pub fn drain(&self, keeper: KeeperId, draining: bool) {
        if let Some(cell) = self.0.keepers.get(&keeper) {
            cell.lock().segments.set_draining(draining);
        }
    }

    /// Cuts (or heals) the link between a caller key and a keeper.
    pub fn cut(&self, key: KeyDigest, keeper: KeeperId, cut: bool) {
        let mut faults = self.0.faults.lock();
        if cut {
            faults.cut.insert((key, keeper));
        } else {
            faults.cut.remove(&(key, keeper));
        }
    }

    /// Sets an artificial response delay on `keeper` (`Duration::ZERO` clears it).
    pub fn delay(&self, keeper: KeeperId, delay: std::time::Duration) {
        let mut faults = self.0.faults.lock();
        if delay.is_zero() {
            faults.delay.remove(&keeper);
        } else {
            faults.delay.insert(keeper, delay);
        }
    }

    /// Skews `keeper`'s wall clock by `us` (the append witness only).
    pub fn skew(&self, keeper: KeeperId, us: i64) {
        self.0.faults.lock().skew.insert(keeper, us);
    }

    /// HEADS-v1, "Equivocation reaches the writer": a second holder of
    /// `segment`'s test-owned signer forges seals on each of `keepers`. The next Append
    /// of at least two records that reaches such a keeper is preceded there,
    /// once, by the same records under the impostor's seals, split after the
    /// first record: `(at - 1, at]` and `(at, last]`. The keeper then holds
    /// the batch's records with a seal at `last` whose `previous_last` is
    /// `at`, so it refuses the writer's own seal (`previous_last = at - 1`)
    /// `Equivocated { held: Some(impostor's seal at last) }` and stores
    /// nothing of that request. A one-record Append leaves the hook armed.
    /// Recovery tests can give the split chain to a quorum or a minority by
    /// choosing `keepers`. Reads still go through the real keeper state.
    pub fn forge_appends(&self, segment: SegmentId, signer: Arc<Signer>, keepers: &[KeeperId]) {
        let mut faults = self.0.faults.lock();
        for keeper in keepers {
            faults.forge.insert((segment, *keeper), signer.clone());
        }
    }

    /// Drops the next `n` beacons on every link.
    pub fn drop_beacons(&self, n: u32) {
        self.0.faults.lock().drop_beacons = n;
    }

    /// One keeper's view of a segment.
    pub fn state(&self, keeper: KeeperId, segment: SegmentId) -> Option<SegState> {
        self.0.keepers.get(&keeper)?.lock().segments.state(segment)
    }

    /// Every `(keeper, segment, state)` held.
    pub fn all(&self) -> Vec<(KeeperId, SegmentId, SegState)> {
        let mut out = Vec::new();
        for (keeper, cell) in &self.0.keepers {
            for (segment, state) in cell.lock().segments.list() {
                out.push((*keeper, segment, state));
            }
        }
        out.sort_by_key(|(k, s, _)| (*k, *s));
        out
    }

    /// Raw persisted events of `keeper` (for asserting keepers hold ciphertext only).
    pub fn wal(&self, keeper: KeeperId) -> Vec<Event> {
        self.0
            .keepers
            .get(&keeper)
            .map(|cell| cell.lock().wal.clone())
            .unwrap_or_default()
    }

    /// The database a segment belongs to, from any member's genesis.
    pub fn db_of(&self, segment: SegmentId) -> Option<DbId> {
        self.0
            .keepers
            .values()
            .find_map(|cell| cell.lock().segments.genesis_of(segment).map(|g| g.db.db))
    }

    /// Calls a keeper as `caller`, bypassing faults on the caller's side
    /// only if the keeper is up and the link is not cut.
    fn deliver(
        &self,
        caller: &Caller,
        keeper: KeeperId,
        request: SegRequest,
    ) -> Result<SegReply, PortError> {
        {
            let mut faults = self.0.faults.lock();
            if faults.down.contains(&keeper) || faults.cut.contains(&(caller.key, keeper)) {
                return Err(PortError::Unreachable);
            }
            if matches!(request, SegRequest::Beacon { .. }) && faults.drop_beacons > 0 {
                faults.drop_beacons -= 1;
                return Err(PortError::Unreachable);
            }
        }
        let cell = self.0.keepers.get(&keeper).ok_or(PortError::Unreachable)?;
        let request = match request {
            SegRequest::Owner(OwnerRequest::Read {
                stream,
                cursor,
                interval,
                limit,
                ..
            }) => {
                if !self.admits_advance(caller, &stream.scope) {
                    return Ok(SegReply::Refused(SegRefusal::NotInScope));
                }
                let page = self.0.advances.lock().page(
                    &stream,
                    keeper,
                    cursor.as_ref(),
                    &interval,
                    limit as usize,
                );
                return Ok(page.map_or_else(feed_refusal, |value| {
                    SegReply::Owner(OwnerReply::Page(value))
                }));
            }
            // The fixture serves no replay or routing; out of scope it
            // refuses them as a keeper owner does, before any state.
            SegRequest::Owner(
                OwnerRequest::Replay { ref stream, .. }
                | OwnerRequest::ReplayCursor {
                    cursor: OwnerCursor { ref stream, .. },
                },
            ) if !self.admits_advance(caller, &stream.scope) => {
                return Ok(SegReply::Refused(SegRefusal::NotInScope));
            }
            SegRequest::Owner(OwnerRequest::Routes { ref scope, .. })
                if !self.admits_advance(caller, scope) =>
            {
                return Ok(SegReply::Refused(SegRefusal::NotInScope));
            }
            SegRequest::Owner(OwnerRequest::Tail { stream, .. }) => {
                if !self.admits_advance(caller, &stream.scope) {
                    return Ok(SegReply::Refused(SegRefusal::NotInScope));
                }
                let position = self.0.advances.lock().position(&stream, keeper);
                return Ok(position.map_or_else(feed_refusal, |value| {
                    SegReply::Owner(OwnerReply::Tail(value))
                }));
            }
            request => request,
        };
        let now = self.now_ms();
        let mut k = cell.lock();
        let skew = self.0.faults.lock().skew.get(&keeper).copied().unwrap_or(0);
        let wall = WALL_BASE_US
            + i64::try_from(self.0.started_at.elapsed().as_micros()).unwrap_or(i64::MAX / 2)
            + skew;
        let forger = match &request {
            SegRequest::Append {
                segment, records, ..
            } if records.len() >= 2 => self.0.faults.lock().forge.remove(&(*segment, keeper)),
            _ => None,
        };
        if let Some(signer) = forger {
            for forged in forged_split(&signer, &request) {
                k.step(caller, now, wall, forged, &self.0.advances);
            }
        }
        Ok(k.step(caller, now, wall, request, &self.0.advances))
    }

    /// A held tail read, as a keeper owner holds it: answered once the
    /// owner's tail passes the held position, or `AdvanceElapsed` at the
    /// bound. Woken by each recorded observation; dropping the call drops
    /// the wait.
    async fn hold_position(
        &self,
        caller: &Caller,
        keeper: KeeperId,
        stream: &AdvanceStream,
        hold: OwnerHold,
    ) -> Result<SegReply, PortError> {
        {
            let faults = self.0.faults.lock();
            if faults.down.contains(&keeper) || faults.cut.contains(&(caller.key, keeper)) {
                return Err(PortError::Unreachable);
            }
        }
        if !self.0.keepers.contains_key(&keeper) {
            return Err(PortError::Unreachable);
        }
        if !self.admits_advance(caller, &stream.scope) {
            return Ok(SegReply::Refused(SegRefusal::NotInScope));
        }
        if !hold.bounded() {
            return Ok(SegReply::Refused(SegRefusal::Malformed));
        }
        let cursor = OwnerCursor {
            stream: stream.clone(),
            owner: keeper,
            generation: hold.generation,
            seq: hold.seq,
        };
        let changed = self.0.advances.lock().changed();
        let bound = std::time::Duration::from_millis(u64::from(hold.bound_ms));
        let held = crate::advance_feeds::hold(changed, &cursor, bound, || {
            self.0.advances.lock().position(stream, keeper)
        })
        .await;
        Ok(match held {
            Ok(HeldAdvance::Advanced { tail }) => SegReply::Owner(OwnerReply::Tail(tail)),
            Ok(HeldAdvance::Elapsed) => SegReply::Owner(OwnerReply::Elapsed),
            Err(error) => feed_refusal(error),
        })
    }

    /// R88 `Domain`, as a keeper owner decides it: this cell's data pool,
    /// read by its own pool, or by another data pool of the cell whose
    /// certificate names the stream pool's domain, which the owner knows
    /// only from geneses forwarded into the pool's feed (fail closed before).
    fn admits_advance(&self, caller: &Caller, scope: &Scope) -> bool {
        if scope.pool.is_reserved()
            || caller.scope.cell != scope.cell
            || !self.0.cell.as_ref().is_none_or(|cell| *cell == scope.cell)
        {
            return false;
        }
        if caller.scope == *scope {
            return true;
        }
        match &caller.domain {
            Some(domain) if !caller.scope.pool.is_reserved() => {
                self.0.advances.lock().pool_domain(scope).as_ref() == Some(domain)
            }
            _ => false,
        }
    }
}

fn feed_refusal(error: OwnerReadError) -> SegReply {
    SegReply::Refused(match error {
        OwnerReadError::CursorExpired { floor } => {
            SegRefusal::Owner(OwnerRefusal::CursorExpired { floor })
        }
        OwnerReadError::Invalid => SegRefusal::Malformed,
        _ => SegRefusal::Busy,
    })
}

/// `forge_appends`: `request`'s records under a second key holder's seals,
/// as two Appends split after the first record. Each seal keeps the honest
/// seal's `commit`; the second ends at its `last` and `chain` but starts at
/// `at`, so it equivocates with the honest seal at that end.
fn forged_split(signer: &Signer, request: &SegRequest) -> Vec<SegRequest> {
    let SegRequest::Append {
        segment,
        at,
        records,
        seal,
    } = request
    else {
        return Vec::new();
    };
    let first = chain_step(&seal.previous, &records[0]);
    let head = BatchSeal::sign_batch(
        signer,
        *segment,
        *at,
        Lsn(at.0 - 1),
        seal.previous,
        first,
        logkeeper_contract::plain_root(*at, std::iter::once(records[0].plain_commit))
            .expect("one record"),
        seal.commit,
    );
    let root =
        logkeeper_contract::plain_root(Lsn(at.0 + 1), records[1..].iter().map(|r| r.plain_commit))
            .expect("bounded batch");
    let tail = BatchSeal::sign_batch(
        signer,
        *segment,
        seal.last,
        *at,
        first,
        seal.chain,
        root,
        seal.commit,
    );
    vec![
        SegRequest::Append {
            segment: *segment,
            at: *at,
            records: records[..1].to_vec(),
            seal: head,
        },
        SegRequest::Append {
            segment: *segment,
            at: Lsn(at.0 + 1),
            records: records[1..].to_vec(),
            seal: tail,
        },
    ]
}

fn zone_of(members: &[Member], keeper: KeeperId) -> Zone {
    members
        .iter()
        .find(|m| m.keeper == keeper)
        .map(|m| m.zone.clone())
        .expect("configured keeper has a zone")
}

/// One caller's port onto [`MemoryKeepers`].
pub struct MemoryPort {
    keepers: MemoryKeepers,
    caller: Caller,
}

impl KeeperPort for MemoryPort {
    fn key(&self) -> KeyDigest {
        self.caller.key
    }

    fn node(&self) -> NodeId {
        self.caller.node
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: SegRequest,
    ) -> BoxFuture<'_, Result<SegReply, PortError>> {
        Box::pin(async move {
            let delay = self
                .keepers
                .0
                .faults
                .lock()
                .delay
                .get(&keeper)
                .copied()
                .unwrap_or(std::time::Duration::ZERO);
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            // One scheduling point each way, so concurrent callers interleave.
            tokio::task::yield_now().await;
            let reply = match request {
                SegRequest::Owner(OwnerRequest::Tail {
                    stream,
                    hold: Some(hold),
                    ..
                }) => {
                    self.keepers
                        .hold_position(&self.caller, keeper, &stream, hold)
                        .await
                }
                request => self.keepers.deliver(&self.caller, keeper, request),
            };
            tokio::task::yield_now().await;
            reply
        })
    }
}
