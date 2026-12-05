//! A keeper's segments (`IDEAL.md` §0): the pure per-keeper state machine
//! behind the segment wire. Keepers store ciphertext records only, never see
//! plaintext, and hold no data keys. The keeper shell derives [`Caller`] from
//! the authenticated peer, reads its monotonic clock, persists every [`Event`]
//! before replying, and replays events on restart.
//!
//! Rules, each decided here and nowhere else:
//! - **Genesis**: in-scope caller, well-formed genesis (three members in three
//!   distinct zones), valid predecessor evidence, this keeper a member under
//!   its own zone. Tombstoned or fenced id refuses (`Fenced`).
//! - **Writer key**: authorizes only under a certificate of the genesis's
//!   own cell and pool (`in_scope`), else `NotInScope`.
//! - **Append**: only the genesis writer's key, never after `fenced`, at
//!   `accepted + 1` (retries of held positions must carry identical bytes),
//!   with a valid `BatchSeal` (`SignKind::Batch`). On `Append` and `Repair`
//!   every record's `masking` must be its sealed bytes' leading byte
//!   (`Malformed`), which the leaf digest and so the seal bind (K4).
//! - **Fence**: writer at any time; any in-scope caller once writer has been
//!   silent for `q` here, or once already fenced. Permanent. Signs
//!   [`SignedFenced`](logkeeper_contract::SignedFenced) under the keeper's CA-bound identity (`SignKind::Fenced`).
//! - **Repair**: only on a fenced segment, continuing this keeper's prefix up
//!   to a verified writer `BatchSeal`.
//! - **Trim & Drop**: `Trim` reclaims a checkpoint-covered prefix up to
//!   `through`, advancing the lowest retained position `base`; `Drop` drops a
//!   fenced segment to a tombstone (the dropper deletes `K_S` first after
//!   verifying a covering `Checkpoint`).
//! - **Witness**: reads no segment and writes no event. A caller of this
//!   keeper's own cell, naming that cell, gets the keeper's time signed
//!   over `(cell, keeper, zone, at_us, nonce)` ([`SignedWitness`](logkeeper_contract::SignedWitness),
//!   `SignKind::Witness`); any other caller, or a keeper that knows no cell
//!   or has no identity, refuses (`NotInScope`, `NotFound`). The signed time
//!   is monotone per keeper: `max(wall clock, last signed)`
//!   ([`law::witness_time`]); a wall clock more than [`MAX_WITNESS_STEP`]
//!   (plus the monotonic time since the last signature) past the last signed
//!   time refuses ([`SegRefusal::Unavailable`]). The shell persists the last signed time
//!   ([`Segments::witness_last`]) before replying, and restores it on restart.

mod advances;
mod append;
mod apply;
mod retention;
mod fence;
mod genesis;
mod live;
mod read;
mod trim;
mod witness;

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use logkeeper_contract::{
    CellId, Digest32, IdentitySigner, IdentityVerifier, KeeperId, Lsn, Predecessor,
    SegmentGenesis, SegmentId,
};

use logkeeper_law as law;

// Who is calling, from the authenticated peer: its key, its node and the
// `{cell, pool}` its certificate names. The transport derives it.
pub(crate) use logkeeper_contract::Caller;

use logkeeper_proto::{Event, SegRefusal, SegReply, SegRequest, SegState};

pub(crate) use advances::{ADVANCE_RETENTION, advance_seal};
pub use advances::AdvanceFeed;
pub(crate) use live::Live;

#[derive(Clone)]
pub(crate) enum Slot {
    Live(Box<Live>),
    /// A dropped segment, retained while its genesis could still be admitted.
    Tombstone {
        issued_ms: u64,
        accepted: Lsn,
        chain: Digest32,
        commit: Lsn,
        last_masking: Lsn,
    },
}

/// Every segment one keeper holds.
#[derive(Clone)]
pub struct Segments {
    keeper: KeeperId,
    zone: String,
    /// The cell this keeper's certificate names: the only cell it witnesses for.
    cell: Option<CellId>,
    quiet_ms: u64,
    capacity: usize,
    /// SCALE-v1.1 S7: takes no new segment (`Genesis` is refused
    /// `Draining`); the segments it holds are served as before. Not
    /// persisted: the shell sets it from configuration or a signal.
    draining: bool,
    expiry_ms: u64,
    young: BTreeSet<(u64, SegmentId)>,
    dropped: BTreeSet<(u64, SegmentId)>,
    live_count: usize,
    genesis_floor: u64,
    slots: HashMap<SegmentId, Slot>,
    identity: Option<Arc<dyn IdentitySigner>>,
    verifier: Option<Arc<dyn IdentityVerifier>>,
    /// The last witness time signed, µs (persisted by the shell).
    witness_last: Option<i64>,
    /// The monotonic `now_ms` of the last witness signed by this incarnation.
    witness_at_ms: Option<u64>,
    pub(crate) advances: AdvanceFeed,
}

/// Whether a genesis's predecessor evidence holds (verified by keepers at
/// genesis time without object-store access; root existence is verified by
/// nodes and proof verifiers via `Checkpoint::verify`).
pub(crate) fn predecessor_holds(genesis: &SegmentGenesis, verifier: &dyn IdentityVerifier) -> bool {
    match &genesis.predecessor {
        Predecessor::Empty => true,
        Predecessor::Checkpoint(cp) => {
            cp.db.same_database(&genesis.db)
                && cp.through == genesis.predecessor_end()
                && cp.last_masking == genesis.masking_base
                && cp.verify_evidence(verifier).is_ok()
        }
        Predecessor::Segment {
            id,
            base,
            end,
            members,
            chain,
            fence,
            checkpoint,
            ..
        } => {
            base.0 >= 1
                && base.0 - 1 <= end.0
                && fence
                    .admits_for(*id, Lsn(base.0 - 1), members, *end, chain, logkeeper_contract::Admit::Fenced, verifier)
                    .is_ok()
                && checkpoint.as_ref().is_none_or(|cp| {
                    cp.db.same_database(&genesis.db)
                        && cp.through <= *end
                        && cp.verify_evidence(verifier).is_ok()
                })
        }
        Predecessor::Root {
            through,
            chain,
            basis,
            ..
        } => basis
            .check(
                &genesis.db,
                *through,
                chain,
                genesis.masking_base,
                None,
                verifier,
                None,
            )
            .is_ok(),
    }
}

// How far past its last signed witness time a keeper's wall clock may be
// (beyond the monotonic time elapsed since that signature) before it refuses
// to sign a witness (`SegRefusal::Unavailable`), and how far above the median a witness
// answer may be and still count: ten minutes.
pub(crate) use logkeeper_contract::MAX_WITNESS_STEP;

/// The default keeper expiry: six hours.
pub const DEFAULT_EXPIRY_MS: u64 = 6 * 60 * 60 * 1000;

/// The least expiry allowed, in multiples of `q`: expiry must be >> `q`.
pub(crate) const MIN_EXPIRY_QUIETS: u64 = 60;

type Decision = (SegReply, Vec<Event>);

fn refused(refusal: SegRefusal) -> Decision {
    (SegReply::Refused(refusal), Vec::new())
}

fn tombstone(accepted: Lsn, commit: Lsn, last_masking: Lsn) -> SegState {
    SegState {
        fenced: true,
        accepted,
        commit,
        last_masking,
        base: Lsn(accepted.0.saturating_add(1)),
        tip: None,
        signed: None,
        fence: None,
    }
}

/// Whether `caller` may act on a segment of `genesis` without being its
/// writer: same cell and same pool (IDEAL L7). A reserved pool (`keepers`,
/// `control`) names no database, so no segment is in its scope.
fn in_scope(caller: &Caller, genesis: &SegmentGenesis) -> bool {
    law::in_scope(
        caller.scope.cell == genesis.db.cell,
        caller.scope.pool == genesis.db.pool,
        genesis.db.pool.is_reserved(),
    )
}

impl Segments {
    pub fn new(keeper: KeeperId, zone: impl Into<String>, quiet_ms: u64, capacity: usize) -> Self {
        Self {
            keeper,
            zone: zone.into(),
            cell: None,
            quiet_ms,
            capacity,
            draining: false,
            expiry_ms: DEFAULT_EXPIRY_MS.max(quiet_ms.saturating_mul(MIN_EXPIRY_QUIETS)),
            young: BTreeSet::new(),
            dropped: BTreeSet::new(),
            live_count: 0,
            genesis_floor: 0,
            slots: HashMap::new(),
            identity: None,
            verifier: None,
            witness_last: None,
            witness_at_ms: None,
            advances: AdvanceFeed::memory(),
        }
    }

    pub fn with_identity(mut self, identity: Arc<dyn IdentitySigner>) -> Self {
        self.identity = Some(identity);
        self
    }

    pub(crate) fn with_advance_feed(mut self, advances: AdvanceFeed) -> Self {
        self.advances = advances;
        self
    }

    /// Set the count of advances retained, up to the keeper limit.
    pub fn set_advance_retention(&mut self, limit: usize) {
        self.advances.set_retention(limit);
    }

    pub fn keeper(&self) -> KeeperId {
        self.keeper
    }

    pub fn quiet_ms(&self) -> u64 {
        self.quiet_ms
    }

    /// S7: enters (or leaves) draining: while draining, a genesis of a
    /// segment not already held is refused `Draining`, definitely.
    pub fn set_draining(&mut self, draining: bool) {
        self.draining = draining;
    }

    pub fn draining(&self) -> bool {
        self.draining
    }

    pub fn step(
        &mut self,
        caller: &Caller,
        now_ms: u64,
        request: SegRequest,
    ) -> (SegReply, Vec<Event>) {
        self.step_witnessed(caller, now_ms, 0, request)
    }

    pub fn step_witnessed(
        &mut self,
        caller: &Caller,
        now_ms: u64,
        wall_us: i64,
        request: SegRequest,
    ) -> (SegReply, Vec<Event>) {
        if matches!(request, SegRequest::Witness { .. } | SegRequest::Advances { .. }) {
            // Touches no segment state: not even expiry runs.
            return self.decide(caller, now_ms, wall_us, request);
        }
        let expired = self.expire(now_ms);
        let (reply, mut events) = self.decide(caller, now_ms, wall_us, request);
        if !expired.is_empty() {
            events.splice(0..0, expired);
        }
        for event in &events {
            if let Some((segment, genesis, seal)) = self.event_advance(event) {
                self.advances.record(segment, genesis, seal);
            }
        }
        (reply, events)
    }

    fn decide(
        &mut self,
        caller: &Caller,
        now_ms: u64,
        wall_us: i64,
        request: SegRequest,
    ) -> Decision {
        match request {
            SegRequest::Genesis { genesis } => return self.genesis(caller, now_ms, genesis),
            SegRequest::Witness { cell, nonce } => {
                return (self.witness(caller, &cell, &nonce, now_ms, wall_us), Vec::new());
            }
            SegRequest::Advances { scope, intervals, limit } => {
                return (self.read_advances(caller, &scope, &intervals, limit), Vec::new());
            }
            _ => {}
        }
        let Some(id) = request.segment() else {
            return refused(SegRefusal::Malformed);
        };
        let (live, writer, scoped) = match Self::live_request(
            &mut self.slots, self.identity.as_deref(), caller, id, &request, wall_us,
        ) {
            Ok(live) => live,
            Err(decision) => return decision,
        };
        let decision = match request {
            SegRequest::Genesis { .. } | SegRequest::Witness { .. } | SegRequest::Advances { .. } => {
                unreachable!("handled in decide")
            }
            SegRequest::Append {
                at, records, seal, ..
            } => Self::append(live, writer, now_ms, wall_us, at, records, seal),
            SegRequest::Beacon { seal, .. } => Self::beacon(live, writer, now_ms, seal),
            SegRequest::Fence { .. } => Self::fence(
                live, writer, scoped, now_ms, wall_us, self.quiet_ms, self.identity.as_deref(),
            ),
            SegRequest::Repair {
                at, records, seals, ..
            } => Self::repair(live, writer, scoped, wall_us, at, records, seals),
            SegRequest::Query { .. } => Self::query(live, writer, scoped),
            SegRequest::Read { from, max, .. } => Self::read(live, writer, scoped, from, max),
            SegRequest::Describe { .. } => Self::describe(live, writer, scoped),
            SegRequest::PlainBatch { at, .. } => Self::plain_batch(live, writer, scoped, at),
            SegRequest::Trim { through, .. } => Self::trim(live, writer, through),
            SegRequest::Drop { .. } => self.drop_segment(id, writer, scoped),
        };
        if matches!(decision.1.as_slice(), [Event::Accepted { .. }]) {
            self.untrack_populated(id);
        }
        decision
    }

    // Resolve missing and tombstoned slots before checking live-segment authority.
    fn live_request<'a>(
        slots: &'a mut HashMap<SegmentId, Slot>,
        identity: Option<&dyn IdentitySigner>,
        caller: &Caller,
        id: SegmentId,
        request: &SegRequest,
        wall_us: i64,
    ) -> Result<(&'a mut Live, bool, bool), Decision> {
        let live = match slots.get_mut(&id) {
            None => return Err(refused(SegRefusal::NotFound)),
            Some(Slot::Tombstone {
                accepted,
                chain,
                commit,
                last_masking,
                ..
            }) => {
                let chain = *chain;
                let state = tombstone(*accepted, *commit, *last_masking);
                return Err(match request {
                    SegRequest::Fence { .. } => (
                        Self::fenced(identity, id, state, chain, wall_us),
                        Vec::new(),
                    ),
                    SegRequest::Query { .. } | SegRequest::Drop { .. } => {
                        (SegReply::Fenced(state), Vec::new())
                    }
                    SegRequest::Append { .. } | SegRequest::Beacon { .. } => {
                        refused(SegRefusal::Expired)
                    }
                    _ => refused(SegRefusal::Fenced),
                });
            }
            Some(Slot::Live(live)) => live,
        };
        let scoped = in_scope(caller, &live.genesis);
        // The writer key authorizes only under a certificate of the
        // segment's own cell and pool (IDEAL L7): a reissued or foreign
        // certificate carrying the same key is not the writer.
        let key = caller.key == live.genesis.writer;
        let writer = law::writer_authorized(key, scoped);
        if key && !writer {
            return Err(refused(SegRefusal::NotInScope));
        }
        Ok((live, writer, scoped))
    }
}

#[cfg(test)]
mod law_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use tests::TestWriter;
