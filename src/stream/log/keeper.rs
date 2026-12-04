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
//!   [`SignedFenced`] under the keeper's CA-bound identity (`SignKind::Fenced`).
//! - **Repair**: only on a fenced segment, continuing this keeper's prefix up
//!   to a verified writer `BatchSeal`.
//! - **Trim & Drop**: `Trim` reclaims a checkpoint-covered prefix up to
//!   `through`, advancing the lowest retained position `base`; `Drop` drops a
//!   fenced segment to a tombstone (the dropper deletes `K_S` first after
//!   verifying a covering `Checkpoint`).
//! - **Witness**: reads no segment and writes no event. A caller of this
//!   keeper's own cell, naming that cell, gets the keeper's time signed
//!   over `(cell, keeper, zone, at_us, nonce)` ([`SignedWitness`],
//!   `SignKind::Witness`); any other caller, or a keeper that knows no cell
//!   or has no identity, refuses (`NotInScope`, `NotFound`). The signed time
//!   is monotone per keeper: `max(wall clock, last signed)`
//!   ([`rules::witness_time`]); a wall clock more than [`MAX_WITNESS_STEP`]
//!   (plus the monotonic time since the last signature) past the last signed
//!   time refuses (`Unavailable`). The shell persists the last signed time
//!   ([`Segments::witness_last`]) before replying, and restores it on restart.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use logkeeper_contract::next::log::{
    BatchSeal, CellId, Digest32, IdentitySignature, IdentitySigner, IdentityVerifier, KeeperId,
    LOG_FORMAT, Lsn, Predecessor, Record, SegmentGenesis, SegmentId, SignKind,
    SignedFenced, SignedWitness, chain_base, chain_step, verify_signature,
};

use super::rules;

/// Whether `seal` is the segment writer's batch signature (`SignKind::Batch`)
/// for `segment`.
pub fn seal_verifies(genesis: &SegmentGenesis, segment: SegmentId, seal: &BatchSeal) -> bool {
    let payload = BatchSeal::payload(segment, seal.last, &seal.chain, seal.commit);
    verify_signature(
        &genesis.segment_key,
        SignKind::Batch,
        &payload,
        &seal.signature.0,
    )
}

/// Who is calling, from the authenticated peer: its key, its node and the
/// `{cell, pool}` its certificate names. The transport derives it.
pub use logkeeper_contract::next::Caller;

/// One request on the segment wire.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SegRequest {
    Genesis {
        genesis: SegmentGenesis,
    },
    Append {
        segment: SegmentId,
        at: Lsn,
        records: Vec<Record>,
        /// The writer's `SignKind::Batch` signature of the batch.
        seal: BatchSeal,
    },
    /// The writer's commit index alone, signed at its last position; also
    /// proves the writer is alive.
    Beacon {
        segment: SegmentId,
        seal: BatchSeal,
    },
    Fence {
        segment: SegmentId,
    },
    Repair {
        segment: SegmentId,
        at: Lsn,
        records: Vec<Record>,
        /// The writer's seals of the batches the records belong to.
        seals: Vec<BatchSeal>,
    },
    Query {
        segment: SegmentId,
    },
    Read {
        segment: SegmentId,
        from: Lsn,
        max: u32,
    },
    /// The segment's genesis, for walking predecessors.
    Describe {
        segment: SegmentId,
    },
    /// Keepers may release ciphertext bytes at or below `through` (local hygiene).
    Trim {
        segment: SegmentId,
        through: Lsn,
    },
    /// Drops a fenced segment's bytes to a tombstone (hygiene after `K_S` deletion).
    Drop {
        segment: SegmentId,
    },
    /// This keeper's signed wall clock for `cell` and the caller's `nonce`.
    /// Touches no segment.
    Witness {
        cell: CellId,
        nonce: [u8; 32],
    },
}

impl SegRequest {
    /// The segment a request names (its genesis's id for `Genesis`); `None`
    /// for `Witness`, which names none.
    pub fn segment(&self) -> Option<SegmentId> {
        Some(match self {
            SegRequest::Witness { .. } => return None,
            SegRequest::Genesis { genesis } => genesis.id(),
            SegRequest::Append { segment, .. }
            | SegRequest::Beacon { segment, .. }
            | SegRequest::Fence { segment }
            | SegRequest::Repair { segment, .. }
            | SegRequest::Query { segment }
            | SegRequest::Read { segment, .. }
            | SegRequest::Describe { segment }
            | SegRequest::Trim { segment, .. }
            | SegRequest::Drop { segment } => *segment,
        })
    }
}

/// A keeper's view of one segment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegState {
    pub fenced: bool,
    pub accepted: Lsn,
    pub commit: Lsn,
    pub last_masking: Lsn,
    /// Lowest retained position (`genesis.base` initially; advances on `Trim`).
    pub base: Lsn,
    /// The writer's seal of the batch ending at `accepted` (`None` while empty).
    pub tip: Option<BatchSeal>,
    /// The writer-signed seal with the highest commit index seen here.
    pub signed: Option<BatchSeal>,
    /// On a `Fenced` reply: this keeper's signed fence reply (`SignKind::Fenced`)
    /// over `accepted` and the chain digest there.
    pub fence: Option<SignedFenced>,
}

impl SegState {
    /// The signed fence reply of `keeper`, if this state carries one for its own `accepted`.
    pub fn signed_fenced(&self, keeper: KeeperId) -> Option<SignedFenced> {
        self.fence
            .clone()
            .filter(|f| f.keeper == keeper && f.accepted == self.accepted)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SegReply {
    Created,
    Accepted {
        accepted: Lsn,
        /// This keeper's wall clock when it acknowledged, µs since Unix epoch.
        /// Witness only: it decides nothing.
        witnessed_us: i64,
    },
    /// The fence took (or had taken) effect here.
    Fenced(SegState),
    State(SegState),
    Records {
        state: SegState,
        /// The chain digest just below the first record.
        chain: Digest32,
        records: Vec<(Lsn, Record)>,
        /// The writer's seals of batches ending within the page.
        seals: Vec<BatchSeal>,
    },
    Described {
        genesis: SegmentGenesis,
    },
    /// This keeper's signed clock reading (`SignKind::Witness`).
    Witnessed(SignedWitness),
    Refused(SegRefusal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegRefusal {
    Fenced,
    NotWriter,
    NotSilent { remaining_ms: u64 },
    NotInScope,
    NotMember,
    Malformed,
    FormatUnsupported,
    Gap { accepted: Lsn },
    Conflict { at: Lsn },
    NotFenced,
    Full,
    NotFound,
    /// The requested read position is below the lowest retained position `base`.
    Trimmed { base: Lsn },
    Forged,
    Expired,
    /// The keeper's clock jumped more than [`MAX_WITNESS_STEP`] past its last
    /// signed witness time: it signs no witness.
    Unavailable,
}

/// A durable change. The shell persists it before replying.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Created {
        genesis: SegmentGenesis,
    },
    Accepted {
        segment: SegmentId,
        at: Lsn,
        records: Vec<Record>,
        /// The verified writer seals of batches ending within the records.
        seals: Vec<BatchSeal>,
        /// This keeper's wall clock when it stored them (witness only).
        witnessed_us: i64,
    },
    Fenced {
        segment: SegmentId,
    },
    Trimmed {
        segment: SegmentId,
        through: Lsn,
    },
    Dropped {
        segment: SegmentId,
    },
}

struct Live {
    id: SegmentId,
    genesis: SegmentGenesis,
    /// Ciphertext records `[base, accepted]`.
    records: VecDeque<Record>,
    /// The chain digest at each held position, beside `records`.
    chains: VecDeque<Digest32>,
    /// The chain digest at `base - 1`.
    base_chain: Digest32,
    /// Writer seals of batches ending in `[base, accepted]`.
    seals: BTreeMap<Lsn, BatchSeal>,
    tip: Option<BatchSeal>,
    signed: Option<BatchSeal>,
    /// Lowest retained position (initialized to `genesis.base`; advances on `Trim`).
    base: Lsn,
    accepted: Lsn,
    commit: Lsn,
    fenced: bool,
    last_masking: Lsn,
    last_heard: u64,
    created: u64,
}

impl Live {
    fn state(&self) -> SegState {
        SegState {
            fenced: self.fenced,
            accepted: self.accepted,
            commit: self.commit,
            last_masking: self.last_masking,
            base: self.base,
            tip: self.tip,
            signed: self.signed,
            fence: None,
        }
    }

    fn chain_at(&self, at: Lsn) -> Option<Digest32> {
        if at.0 + 1 == self.base.0 {
            return Some(self.base_chain);
        }
        if at < self.base || at > self.accepted {
            return None;
        }
        self.chains.get((at.0 - self.base.0) as usize).copied()
    }

    fn verifies(&self, seal: &BatchSeal) -> bool {
        seal_verifies(&self.genesis, self.id, seal)
    }

    fn note(&mut self, seal: &BatchSeal) {
        if seal.commit > self.commit || self.signed.is_none() {
            self.commit = Lsn(rules::commit_after(self.commit.0, seal.commit.0));
            self.signed = Some(*seal);
        }
    }

    fn chains_after(&self, records: &[Record]) -> Vec<Digest32> {
        let mut chain = self
            .chain_at(self.accepted)
            .expect("chain at accepted is always held");
        records
            .iter()
            .map(|record| {
                chain = chain_step(&chain, record);
                chain
            })
            .collect()
    }

    fn trim(&mut self, through: Lsn) {
        let rules::TrimOutcome::Advance(new_base) =
            rules::trim_base(self.base.0, self.accepted.0, through.0)
        else {
            return;
        };
        let new_base = Lsn(new_base);
        while self.base < new_base {
            self.records.pop_front().expect("a record per position");
            self.base_chain = self.chains.pop_front().expect("a chain per record");
            self.base = Lsn(self.base.0 + 1);
        }
        let base = self.base;
        self.seals.retain(|last, _| *last >= base);
    }

    fn held(&self, at: Lsn) -> Option<&Record> {
        if at < self.base || at > self.accepted {
            return None;
        }
        self.records.get((at.0 - self.base.0) as usize)
    }

    fn extension(&self, at: Lsn, records: &[Record]) -> Result<usize, SegRefusal> {
        let Some(held) = rules::held_prefix(self.accepted.0, at.0, records.len() as u64) else {
            return Err(SegRefusal::Gap {
                accepted: self.accepted,
            });
        };
        if at < self.genesis.base {
            return Err(SegRefusal::Malformed);
        }
        // Law K4 trusts each record's `masking` only as its sealed bytes'
        // leading byte, which the leaf digest (and so every seal) binds.
        if !records.iter().all(Record::masking_matches_sealed) {
            return Err(SegRefusal::Malformed);
        }
        let held = usize::try_from(held).expect("at most records.len()");
        for (i, record) in records.iter().take(held).enumerate() {
            let position = Lsn(at.0 + i as u64);
            if let Some(mine) = self.held(position)
                && mine != record
            {
                return Err(SegRefusal::Conflict { at: position });
            }
        }
        Ok(held)
    }

    fn extend(&mut self, records: Vec<Record>, seals: &[BatchSeal]) {
        let chains = self.chains_after(&records);
        for (record, chain) in records.into_iter().zip(chains) {
            self.last_masking = Lsn(rules::masking_step(
                self.last_masking.0,
                self.accepted.0,
                record.masking,
            ));
            self.accepted = Lsn(self.accepted.0 + 1);
            self.records.push_back(record);
            self.chains.push_back(chain);
        }
        for seal in seals {
            if seal.last >= self.base && seal.last <= self.accepted {
                self.seals.insert(seal.last, *seal);
            }
            self.note(seal);
        }
        self.tip = self.seals.get(&self.accepted).copied().or(self.tip);
    }
}

enum Slot {
    Live(Box<Live>),
    /// A dropped segment: kept so a late append or genesis refuses.
    Tombstone {
        accepted: Lsn,
        chain: Digest32,
        commit: Lsn,
        last_masking: Lsn,
    },
}

/// Every segment one keeper holds.
pub struct Segments {
    keeper: KeeperId,
    zone: String,
    /// The cell this keeper's certificate names: the only cell it witnesses for.
    cell: Option<CellId>,
    quiet_ms: u64,
    capacity: usize,
    expiry_ms: u64,
    young: VecDeque<(u64, SegmentId)>,
    slots: HashMap<SegmentId, Slot>,
    identity: Option<Arc<dyn IdentitySigner>>,
    verifier: Option<Arc<dyn IdentityVerifier>>,
    /// The last witness time signed, µs (persisted by the shell).
    witness_last: Option<i64>,
    /// The monotonic `now_ms` of the last witness signed by this incarnation.
    witness_at_ms: Option<u64>,
}

/// Trusts no identity: a keeper without a verifier takes no signed predecessor.
struct NoIdentities;

impl IdentityVerifier for NoIdentities {
    fn verify_identity(
        &self,
        _keeper: KeeperId,
        _at_ms: u64,
        _kind: SignKind,
        _message: &[u8],
        _signature: &IdentitySignature,
    ) -> bool {
        false
    }
}

/// Whether a genesis's predecessor evidence holds (verified by keepers at
/// genesis time without object-store access; root existence is verified by
/// nodes and proof verifiers via `Checkpoint::verify`).
pub fn predecessor_holds(genesis: &SegmentGenesis, verifier: &dyn IdentityVerifier) -> bool {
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
                    .admits_for(*id, Lsn(base.0 - 1), members, *end, chain, false, verifier)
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

/// How far past its last signed witness time a keeper's wall clock may be
/// (beyond the monotonic time elapsed since that signature) before it refuses
/// to sign a witness (`Unavailable`), and how far above the median a witness
/// answer may be and still count: ten minutes.
pub use logkeeper_contract::next::log::MAX_WITNESS_STEP;

/// The default keeper expiry: six hours.
pub const DEFAULT_EXPIRY_MS: u64 = 6 * 60 * 60 * 1000;

/// The least expiry allowed, in multiples of `q`: expiry must be >> `q`.
pub const MIN_EXPIRY_QUIETS: u64 = 60;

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
    rules::in_scope(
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
            expiry_ms: DEFAULT_EXPIRY_MS.max(quiet_ms.saturating_mul(MIN_EXPIRY_QUIETS)),
            young: VecDeque::new(),
            slots: HashMap::new(),
            identity: None,
            verifier: None,
            witness_last: None,
            witness_at_ms: None,
        }
    }

    pub fn with_verifier(mut self, verifier: Arc<dyn IdentityVerifier>) -> Self {
        self.verifier = Some(verifier);
        self
    }

    pub fn with_identity(mut self, identity: Arc<dyn IdentitySigner>) -> Self {
        self.identity = Some(identity);
        self
    }

    /// The cell this keeper's certificate names (`Witness` answers only it).
    pub fn with_cell(mut self, cell: CellId) -> Self {
        self.cell = Some(cell);
        self
    }

    /// The last witness time this keeper signed, µs: the shell persists it
    /// before a `Witnessed` reply leaves and restores it with
    /// [`Segments::with_witness_last`].
    pub fn witness_last(&self) -> Option<i64> {
        self.witness_last
    }

    /// Restores the persisted last signed witness time, so a restart never
    /// signs an earlier one.
    pub fn with_witness_last(mut self, last: Option<i64>) -> Self {
        self.witness_last = last;
        self
    }

    /// `Witness`: no segment state, no event. Refuses a caller or a named
    /// cell other than this keeper's own. Signs `max(wall_us, last)`
    /// ([`rules::witness_time`]); refuses `Unavailable` if `wall_us` is more
    /// than [`MAX_WITNESS_STEP`] plus the monotonic time since the last
    /// signature past `last`. The first signature of an incarnation is
    /// bounded below by `last` only (its downtime is unknown).
    fn witness(
        &mut self,
        caller: &Caller,
        cell: &CellId,
        nonce: &[u8; 32],
        now_ms: u64,
        wall_us: i64,
    ) -> SegReply {
        if caller.scope.cell != *cell || self.cell.as_ref() != Some(cell) {
            return SegReply::Refused(SegRefusal::NotInScope);
        }
        let Some(identity) = self.identity.as_deref() else {
            return SegReply::Refused(SegRefusal::NotFound);
        };
        let at_us = match self.witness_last {
            None => wall_us,
            Some(last) => {
                let max_step = match self.witness_at_ms {
                    Some(at_ms) => {
                        let elapsed_us = i64::try_from(now_ms.saturating_sub(at_ms))
                            .unwrap_or(i64::MAX)
                            .saturating_mul(1000);
                        i64::try_from(MAX_WITNESS_STEP.as_micros())
                            .unwrap_or(i64::MAX)
                            .saturating_add(elapsed_us)
                    }
                    None => i64::MAX,
                };
                match rules::witness_time(last, wall_us, max_step) {
                    Ok(at_us) => at_us,
                    Err(rules::ClockJump) => return SegReply::Refused(SegRefusal::Unavailable),
                }
            }
        };
        match SignedWitness::sign(identity, cell, &self.zone, at_us, nonce) {
            Ok(signed) => {
                self.witness_last = Some(at_us);
                self.witness_at_ms = Some(now_ms);
                SegReply::Witnessed(signed)
            }
            Err(_) => SegReply::Refused(SegRefusal::NotFound),
        }
    }

    fn fenced(
        identity: Option<&dyn IdentitySigner>,
        id: SegmentId,
        mut state: SegState,
        chain: Digest32,
        wall_us: i64,
    ) -> SegReply {
        if let Some(identity) = identity {
            let at_ms = u64::try_from(wall_us / 1000).unwrap_or(0);
            state.fence = SignedFenced::sign(identity, id, state.accepted, chain, at_ms).ok();
        }
        SegReply::Fenced(state)
    }

    pub fn with_expiry(mut self, expiry_ms: u64) -> Result<Self, String> {
        if expiry_ms < self.quiet_ms.saturating_mul(MIN_EXPIRY_QUIETS) || expiry_ms == 0 {
            return Err(format!(
                "segment expiry {expiry_ms} ms must be at least {MIN_EXPIRY_QUIETS} × q ({} ms)",
                self.quiet_ms
            ));
        }
        self.expiry_ms = expiry_ms;
        Ok(self)
    }

    pub fn expire(&mut self, now_ms: u64) -> Vec<Event> {
        let mut events = Vec::new();
        while let Some((created, id)) = self.young.front().copied() {
            if now_ms.saturating_sub(created) < self.expiry_ms {
                break;
            }
            self.young.pop_front();
            if let Some(Slot::Live(live)) = self.slots.get(&id)
                && rules::expires(
                    now_ms,
                    created,
                    self.expiry_ms,
                    live.created == created,
                    live.accepted.0,
                    live.genesis.predecessor_end().0,
                )
            {
                let accepted = live.accepted;
                let chain = live
                    .chain_at(accepted)
                    .expect("chain at accepted is held");
                let (commit, last_masking) = (live.commit, live.last_masking);
                self.slots.insert(
                    id,
                    Slot::Tombstone {
                        accepted,
                        chain,
                        commit,
                        last_masking,
                    },
                );
                events.push(Event::Dropped { segment: id });
            }
        }
        events
    }

    pub fn keeper(&self) -> KeeperId {
        self.keeper
    }

    pub fn quiet_ms(&self) -> u64 {
        self.quiet_ms
    }

    pub fn live(&self) -> usize {
        self.slots
            .values()
            .filter(|slot| matches!(slot, Slot::Live(_)))
            .count()
    }

    pub fn state(&self, segment: SegmentId) -> Option<SegState> {
        match self.slots.get(&segment)? {
            Slot::Live(live) => Some(live.state()),
            Slot::Tombstone {
                accepted,
                commit,
                last_masking,
                ..
            } => Some(tombstone(*accepted, *commit, *last_masking)),
        }
    }

    pub fn list(&self) -> Vec<(SegmentId, SegState)> {
        self.slots
            .keys()
            .filter_map(|id| Some((*id, self.state(*id)?)))
            .collect()
    }

    pub fn genesis_of(&self, segment: SegmentId) -> Option<&SegmentGenesis> {
        match self.slots.get(&segment)? {
            Slot::Live(live) => Some(&live.genesis),
            Slot::Tombstone { .. } => None,
        }
    }

    pub fn replay(&mut self, event: Event, now_ms: u64) {
        match event {
            Event::Created { genesis } => {
                let id = genesis.id();
                self.slots.entry(id).or_insert_with(|| {
                    let base = genesis.base;
                    let masking = genesis.masking_base;
                    Slot::Live(Box::new(Live {
                        id,
                        genesis,
                        records: VecDeque::new(),
                        chains: VecDeque::new(),
                        base_chain: chain_base(id),
                        seals: BTreeMap::new(),
                        tip: None,
                        signed: None,
                        base,
                        accepted: Lsn(base.0 - 1),
                        commit: Lsn(base.0 - 1),
                        fenced: false,
                        last_masking: masking,
                        last_heard: now_ms,
                        created: now_ms,
                    }))
                });
                if let Some(Slot::Live(live)) = self.slots.get(&id)
                    && live.created == now_ms
                    && live.accepted == live.genesis.predecessor_end()
                {
                    self.young.push_back((now_ms, id));
                }
            }
            Event::Accepted {
                segment,
                at,
                records,
                seals,
                ..
            } => {
                if let Some(Slot::Live(live)) = self.slots.get_mut(&segment)
                    && let Ok(skip) = live.extension(at, &records)
                {
                    let new: Vec<Record> = records.into_iter().skip(skip).collect();
                    live.extend(new, &seals);
                    live.last_heard = now_ms;
                }
            }
            Event::Fenced { segment } => {
                if let Some(Slot::Live(live)) = self.slots.get_mut(&segment) {
                    live.fenced = true;
                }
            }
            Event::Trimmed { segment, through } => {
                if let Some(Slot::Live(live)) = self.slots.get_mut(&segment) {
                    live.trim(through);
                }
            }
            Event::Dropped { segment } => {
                let tombstone = match self.slots.remove(&segment) {
                    Some(Slot::Live(live)) => Slot::Tombstone {
                        accepted: live.accepted,
                        chain: live.chain_at(live.accepted).expect("chain held"),
                        commit: live.commit,
                        last_masking: live.last_masking,
                    },
                    Some(tombstone @ Slot::Tombstone { .. }) => tombstone,
                    None => Slot::Tombstone {
                        accepted: Lsn(0),
                        chain: chain_base(segment),
                        commit: Lsn(0),
                        last_masking: Lsn(0),
                    },
                };
                self.slots.insert(segment, tombstone);
            }
        }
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
        if let SegRequest::Witness { cell, nonce } = &request {
            // Touches no segment state: not even expiry runs.
            return (self.witness(caller, cell, nonce, now_ms, wall_us), Vec::new());
        }
        let expired = self.expire(now_ms);
        let (reply, mut events) = self.decide(caller, now_ms, wall_us, request);
        if !expired.is_empty() {
            events.splice(0..0, expired);
        }
        (reply, events)
    }

    fn decide(
        &mut self,
        caller: &Caller,
        now_ms: u64,
        wall_us: i64,
        request: SegRequest,
    ) -> (SegReply, Vec<Event>) {
        let refused = |refusal| (SegReply::Refused(refusal), Vec::new());
        match request {
            SegRequest::Genesis { genesis } => return self.genesis(caller, now_ms, genesis),
            SegRequest::Witness { cell, nonce } => {
                return (self.witness(caller, &cell, &nonce, now_ms, wall_us), Vec::new());
            }
            _ => {}
        }
        let Some(id) = request.segment() else {
            return refused(SegRefusal::Malformed);
        };
        let live = match self.slots.get_mut(&id) {
            None => return refused(SegRefusal::NotFound),
            Some(Slot::Tombstone {
                accepted,
                chain,
                commit,
                last_masking,
            }) => {
                let chain = *chain;
                let state = tombstone(*accepted, *commit, *last_masking);
                return match request {
                    SegRequest::Fence { .. } => (
                        Self::fenced(self.identity.as_deref(), id, state, chain, wall_us),
                        Vec::new(),
                    ),
                    SegRequest::Query { .. } | SegRequest::Drop { .. } => {
                        (SegReply::Fenced(state), Vec::new())
                    }
                    SegRequest::Append { .. } | SegRequest::Beacon { .. } => {
                        refused(SegRefusal::Expired)
                    }
                    _ => refused(SegRefusal::Fenced),
                };
            }
            Some(Slot::Live(live)) => live,
        };
        let scoped = in_scope(caller, &live.genesis);
        // The writer key authorizes only under a certificate of the
        // segment's own cell and pool (IDEAL L7): a reissued or foreign
        // certificate carrying the same key is not the writer.
        let key = caller.key == live.genesis.writer;
        let writer = rules::writer_authorized(key, scoped);
        if key && !writer {
            return refused(SegRefusal::NotInScope);
        }
        match request {
            SegRequest::Genesis { .. } | SegRequest::Witness { .. } => {
                unreachable!("handled in decide")
            }
            SegRequest::Append {
                at, records, seal, ..
            } => {
                if !writer {
                    return refused(SegRefusal::NotWriter);
                }
                if !rules::may_store(false, live.fenced) {
                    return refused(SegRefusal::Fenced);
                }
                live.last_heard = now_ms;
                if records.is_empty() || seal.last.0 != at.0 + records.len() as u64 - 1 {
                    return refused(SegRefusal::Malformed);
                }
                let skip = match live.extension(at, &records) {
                    Ok(skip) => skip,
                    Err(refusal) => return refused(refusal),
                };
                if skip == records.len() {
                    if live.chain_at(seal.last) == Some(seal.chain) && live.verifies(&seal) {
                        live.note(&seal);
                    }
                    return (
                        SegReply::Accepted {
                            accepted: live.accepted,
                            witnessed_us: wall_us,
                        },
                        Vec::new(),
                    );
                }
                let new: Vec<Record> = records.into_iter().skip(skip).collect();
                let chains = live.chains_after(&new);
                let from = Lsn(at.0 + skip as u64);
                let chain_extends = chains.last() == Some(&seal.chain);
                let seal_valid = chain_extends && live.verifies(&seal);
                if !rules::admits_append(
                    writer,
                    live.fenced,
                    live.accepted.0,
                    from.0,
                    chain_extends,
                    seal_valid,
                ) {
                    return refused(SegRefusal::Forged);
                }
                live.extend(new.clone(), &[seal]);
                (
                    SegReply::Accepted {
                        accepted: live.accepted,
                        witnessed_us: wall_us,
                    },
                    vec![Event::Accepted {
                        segment: id,
                        at: from,
                        records: new,
                        seals: vec![seal],
                        witnessed_us: wall_us,
                    }],
                )
            }
            SegRequest::Beacon { seal, .. } => {
                if !writer {
                    return refused(SegRefusal::NotWriter);
                }
                if live.fenced {
                    return refused(SegRefusal::Fenced);
                }
                live.last_heard = now_ms;
                if !live.verifies(&seal) {
                    return refused(SegRefusal::Forged);
                }
                live.note(&seal);
                (SegReply::State(live.state()), Vec::new())
            }
            SegRequest::Fence { .. } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                let silent = now_ms.saturating_sub(live.last_heard);
                let wait = rules::fence_wait(writer, live.fenced, silent, self.quiet_ms);
                if wait > 0 {
                    return refused(SegRefusal::NotSilent { remaining_ms: wait });
                }
                let was = live.fenced;
                live.fenced = rules::fenced_after(was, true);
                let events = if was {
                    Vec::new()
                } else {
                    vec![Event::Fenced { segment: id }]
                };
                let state = live.state();
                let chain = live.chain_at(state.accepted).expect("chain held");
                (
                    Self::fenced(self.identity.as_deref(), id, state, chain, wall_us),
                    events,
                )
            }
            SegRequest::Repair {
                at, records, seals, ..
            } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                if !rules::may_store(true, live.fenced) {
                    return refused(SegRefusal::NotFenced);
                }
                let skip = match live.extension(at, &records) {
                    Ok(skip) => skip,
                    Err(refusal) => return refused(refusal),
                };
                if skip == records.len() {
                    return (SegReply::State(live.state()), Vec::new());
                }
                let mut new: Vec<Record> = records.into_iter().skip(skip).collect();
                let chains = live.chains_after(&new);
                let from = Lsn(at.0 + skip as u64);
                let len = new.len() as u64;
                let covered: Vec<BatchSeal> = seals
                    .into_iter()
                    .filter(|seal| {
                        let chain_matches = seal.last >= from
                            && chains.get((seal.last.0 - from.0) as usize) == Some(&seal.chain);
                        let seal_valid = chain_matches && live.verifies(seal);
                        rules::seal_covers(from.0, len, seal.last.0, chain_matches, seal_valid)
                    })
                    .collect();
                let top = covered.iter().map(|seal| seal.last.0).max();
                let Some(kept) = rules::repair_keeps(live.fenced, live.accepted.0, from.0, len, top)
                else {
                    return refused(SegRefusal::Forged);
                };
                new.truncate(kept as usize);
                live.extend(new.clone(), &covered);
                (
                    SegReply::State(live.state()),
                    vec![Event::Accepted {
                        segment: id,
                        at: from,
                        records: new,
                        seals: covered,
                        witnessed_us: wall_us,
                    }],
                )
            }
            SegRequest::Query { .. } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                (SegReply::State(live.state()), Vec::new())
            }
            SegRequest::Read { from, max, .. } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                if from < live.base {
                    return refused(SegRefusal::Trimmed { base: live.base });
                }
                let start = from.max(live.base);
                let mut records: Vec<(Lsn, Record)> = Vec::new();
                for at in
                    (start.0..=live.accepted.0).take(max.min(super::wire::MAX_RECORDS) as usize)
                {
                    if let Some(record) = live.held(Lsn(at)) {
                        records.push((Lsn(at), record.clone()));
                    } else {
                        break;
                    }
                }
                let chain = live
                    .chain_at(Lsn(start.0 - 1))
                    .unwrap_or_default();
                let end = records
                    .last()
                    .map_or(Lsn(live.base.0.saturating_sub(1)), |(at, _)| *at);
                let seals = if start <= end {
                    live.seals.range(start..=end).map(|(_, s)| *s).collect()
                } else {
                    Vec::new()
                };
                (
                    SegReply::Records {
                        state: live.state(),
                        chain,
                        records,
                        seals,
                    },
                    Vec::new(),
                )
            }
            SegRequest::Describe { .. } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                (
                    SegReply::Described {
                        genesis: live.genesis.clone(),
                    },
                    Vec::new(),
                )
            }
            SegRequest::Trim { through, .. } => {
                if !writer {
                    return refused(SegRefusal::NotWriter);
                }
                let new_base = match rules::trim_base(live.base.0, live.accepted.0, through.0) {
                    rules::TrimOutcome::Advance(to) => to,
                    rules::TrimOutcome::Unchanged => {
                        return (SegReply::State(live.state()), Vec::new());
                    }
                    rules::TrimOutcome::Overflow => {
                        return refused(SegRefusal::Malformed);
                    }
                };
                let covered = Lsn(new_base - 1);
                live.trim(covered);
                (
                    SegReply::State(live.state()),
                    vec![Event::Trimmed {
                        segment: id,
                        through: covered,
                    }],
                )
            }
            SegRequest::Drop { .. } => {
                if !writer && !scoped {
                    return refused(SegRefusal::NotInScope);
                }
                if !live.fenced {
                    return refused(SegRefusal::NotFenced);
                }
                let state = live.state();
                let chain = live.chain_at(state.accepted).expect("chain held");
                self.slots.insert(
                    id,
                    Slot::Tombstone {
                        accepted: state.accepted,
                        chain,
                        commit: state.commit,
                        last_masking: state.last_masking,
                    },
                );
                (
                    SegReply::Fenced(state),
                    vec![Event::Dropped { segment: id }],
                )
            }
        }
    }

    fn genesis(
        &mut self,
        caller: &Caller,
        now_ms: u64,
        genesis: SegmentGenesis,
    ) -> (SegReply, Vec<Event>) {
        let refused = |refusal| (SegReply::Refused(refusal), Vec::new());
        if !in_scope(caller, &genesis) {
            return refused(SegRefusal::NotInScope);
        }
        if genesis.format != LOG_FORMAT {
            return refused(SegRefusal::FormatUnsupported);
        }
        if !genesis.well_formed() {
            return refused(SegRefusal::Malformed);
        }
        let verifier: &dyn IdentityVerifier = match &self.verifier {
            Some(verifier) => verifier.as_ref(),
            None => &NoIdentities,
        };
        if !predecessor_holds(&genesis, verifier) {
            return refused(SegRefusal::Forged);
        }
        if !genesis
            .members
            .iter()
            .any(|m| m.keeper == self.keeper && m.zone == self.zone)
        {
            return refused(SegRefusal::NotMember);
        }
        let id = genesis.id();
        match self.slots.get(&id) {
            Some(Slot::Live(live)) if !live.fenced => return (SegReply::Created, Vec::new()),
            Some(_) => return refused(SegRefusal::Fenced),
            None => {}
        }
        if self.live() >= self.capacity {
            return refused(SegRefusal::Full);
        }
        let event = Event::Created { genesis };
        self.replay(event.clone(), now_ms);
        (SegReply::Created, vec![event])
    }
}

/// A test writer: a segment key and the chain it signs.
#[cfg(test)]
pub(crate) struct TestWriter {
    signer: logkeeper_contract::next::log::Signer,
    segment: SegmentId,
    chain: Digest32,
    last: Lsn,
}

#[cfg(test)]
#[allow(dead_code)]
impl TestWriter {
    pub(crate) fn key(seed: u8) -> [u8; 32] {
        logkeeper_contract::next::log::Signer::from_seed(&[seed; 32]).public_key()
    }

    pub(crate) fn new(seed: u8, genesis: &SegmentGenesis) -> Self {
        let segment = genesis.id();
        Self {
            signer: logkeeper_contract::next::log::Signer::from_seed(&[seed; 32]),
            segment,
            chain: chain_base(segment),
            last: genesis.predecessor_end(),
        }
    }

    pub(crate) fn seal(&self, last: Lsn, chain: Digest32, commit: Lsn) -> BatchSeal {
        BatchSeal::sign_batch(&self.signer, self.segment, last, chain, commit)
    }

    pub(crate) fn wrong_kind_seal(&self, last: Lsn, chain: Digest32) -> BatchSeal {
        use logkeeper_contract::next::log::{SignKind, Signature};
        let payload = BatchSeal::payload(self.segment, last, &chain, last);
        BatchSeal {
            last,
            chain,
            commit: last,
            signature: Signature(self.signer.sign(SignKind::Checkpoint, &payload)),
        }
    }

    pub(crate) fn trim(&self) -> SegRequest {
        SegRequest::Trim {
            segment: self.segment,
            through: self.last,
        }
    }

    pub(crate) fn append(&mut self, records: Vec<Record>, commit: Lsn) -> SegRequest {
        let at = Lsn(self.last.0 + 1);
        for record in &records {
            self.chain = chain_step(&self.chain, record);
            self.last = Lsn(self.last.0 + 1);
        }
        let seal = self.seal(self.last, self.chain, commit);
        SegRequest::Append {
            segment: self.segment,
            at,
            records,
            seal,
        }
    }

    pub(crate) fn beacon(&self, commit: Lsn) -> SegRequest {
        SegRequest::Beacon {
            segment: self.segment,
            seal: self.seal(self.last, self.chain, commit),
        }
    }
}

#[cfg(test)]
mod tests {
    use logkeeper_contract::next::log::{
        Checkpoint, DbId, DbRef, FenceCertificate, Member, NodeId, SegmentRef,
        identity::TestIdentities, root_digest,
    };
    use logkeeper_contract::next::{PoolId, Scope};

    use super::*;

    fn caller(key: u8, pool: &str) -> Caller {
        Caller {
            key: [key; 32],
            node: NodeId(u128::from(key)),
            scope: Scope {
                cell: CellId::new("c1").unwrap(),
                pool: PoolId::new(pool).unwrap(),
            },
        }
    }

    fn genesis(predecessor: Predecessor, base: u64, writer_seed: u8) -> SegmentGenesis {
        SegmentGenesis {
            format: LOG_FORMAT,
            db: DbRef {
                cell: CellId::new("c1").unwrap(),
                pool: PoolId::new("p1").unwrap(),
                db: DbId(1),
            },
            writer: [writer_seed; 32],
            writer_node: NodeId(u128::from(writer_seed)),
            segment_key: TestWriter::key(writer_seed),
            base: Lsn(base),
            predecessor,
            members: ["a", "b", "c"]
                .into_iter()
                .zip(1u128..)
                .map(|(z, k)| Member {
                    keeper: KeeperId(k),
                    zone: z.to_owned(),
                })
                .collect(),
            masking_base: Lsn(0),
            nonce: u128::from(writer_seed),
        }
    }

    #[test]
    fn append_fence_repair_trim_drop_and_checkpoint_predecessor() {
        let ids = Arc::new(TestIdentities::new());
        let id1 = Arc::new(ids.issue(KeeperId(1)));
        let id2 = Arc::new(ids.issue(KeeperId(2)));
        let mut k1 = Segments::new(KeeperId(1), "a", 1_000, 16)
            .with_identity(id1)
            .with_verifier(ids.clone());
        let mut k2 = Segments::new(KeeperId(2), "b", 1_000, 16)
            .with_identity(id2)
            .with_verifier(ids.clone());

        let g1 = genesis(Predecessor::Empty, 1, 1);
        let w = caller(1, "p1");
        let other = caller(2, "p1");
        // L8: unknown genesis format is refused FormatUnsupported.
        let mut bad_fmt = g1.clone();
        bad_fmt.format = LOG_FORMAT + 1;
        assert_eq!(
            k1.step(&w, 0, SegRequest::Genesis { genesis: bad_fmt }).0,
            SegReply::Refused(SegRefusal::FormatUnsupported)
        );
        assert_eq!(k1.step(&w, 0, SegRequest::Genesis { genesis: g1.clone() }).0, SegReply::Created);
        assert_eq!(k2.step(&w, 0, SegRequest::Genesis { genesis: g1.clone() }).0, SegReply::Created);

        let mut tw = TestWriter::new(1, &g1);
        let req = tw.append(vec![crate::stream::log::sealed_fixture(false, b"ct1")], Lsn(0));
        assert!(matches!(k1.step(&w, 10, req.clone()).0, SegReply::Accepted { accepted: Lsn(1), .. }));
        // Non-writer refused
        assert_eq!(k1.step(&other, 10, req.clone()).0, SegReply::Refused(SegRefusal::NotWriter));
        // The writer's key under a certificate of another pool or cell is
        // not the writer: Append, Fence and Repair refuse `NotInScope`.
        let mut other_cell = caller(1, "p1");
        other_cell.scope.cell = CellId::new("c2").unwrap();
        for foreign in [caller(1, "p2"), other_cell] {
            let SegRequest::Append { records, seal, .. } = req.clone() else {
                unreachable!()
            };
            for request in [
                req.clone(),
                SegRequest::Fence { segment: g1.id() },
                SegRequest::Repair { segment: g1.id(), at: Lsn(1), records, seals: vec![seal] },
            ] {
                assert_eq!(k2.step(&foreign, 10, request).0, SegReply::Refused(SegRefusal::NotInScope));
            }
        }
        assert_eq!(k2.state(g1.id()).unwrap().accepted, Lsn(0));
        assert!(!k2.state(g1.id()).unwrap().fenced);
        // The same key in the segment's cell and pool is the writer.
        assert!(matches!(k1.step(&w, 10, req.clone()).0, SegReply::Accepted { accepted: Lsn(1), .. }));
        // Trim at u64::MAX refuses Malformed (no saturation) and leaves base unchanged.
        assert_eq!(
            k1.step(
                &w,
                10,
                SegRequest::Trim {
                    segment: g1.id(),
                    through: Lsn(u64::MAX),
                }
            )
            .0,
            SegReply::Refused(SegRefusal::Malformed)
        );
        assert_eq!(k1.state(g1.id()).unwrap().base, Lsn(1));
        // Forged checkpoint seal refused on append (SignKind::Checkpoint != SignKind::Batch)
        let bad_append = SegRequest::Append {
            segment: g1.id(),
            at: Lsn(2),
            records: vec![crate::stream::log::sealed_fixture(false, b"ct2")],
            seal: tw.wrong_kind_seal(Lsn(2), chain_step(&tw.chain, &crate::stream::log::sealed_fixture(false, b"ct2"))),
        };
        assert_eq!(k1.step(&w, 10, bad_append).0, SegReply::Refused(SegRefusal::Forged));

        // Fence after silence
        assert!(matches!(
            k1.step(&other, 500, SegRequest::Fence { segment: g1.id() }).0,
            SegReply::Refused(SegRefusal::NotSilent { .. })
        ));
        let SegReply::Fenced(s1) = k1.step_witnessed(&other, 2_000, 10_000, SegRequest::Fence { segment: g1.id() }).0 else {
            panic!("expected fenced");
        };
        let SegReply::Fenced(s2) = k2.step_witnessed(&other, 2_000, 10_000, SegRequest::Fence { segment: g1.id() }).0 else {
            panic!("expected fenced");
        };
        // A repair of k2 (which never got ct1) with ct1's masking bit
        // flipped is refused: the bit must be the sealed bytes' leading byte.
        let SegRequest::Append { records: written, seal: ct1_seal, .. } = req.clone() else {
            unreachable!()
        };
        let repair = |records: Vec<Record>| SegRequest::Repair {
            segment: g1.id(),
            at: Lsn(1),
            records,
            seals: vec![ct1_seal],
        };
        let mut flipped = written[0].clone();
        flipped.masking = !flipped.masking;
        assert_eq!(k2.step(&other, 2_000, repair(vec![flipped])).0, SegReply::Refused(SegRefusal::Malformed));
        // Flipped with its leading byte too, the leaf no longer meets the seal.
        let relabelled = crate::stream::log::sealed_fixture(true, &written[0].bytes[1..]);
        assert_eq!(k2.step(&other, 2_000, repair(vec![relabelled])).0, SegReply::Refused(SegRefusal::Forged));
        assert_eq!(k2.state(g1.id()).unwrap().accepted, Lsn(0));
        let SegReply::State(repaired) = k2.step(&other, 2_000, repair(written)).0 else {
            panic!("the genuine repair is accepted");
        };
        assert_eq!((repaired.accepted, repaired.last_masking), (Lsn(1), Lsn(0)));

        let fence = FenceCertificate {
            replies: vec![s1.fence.unwrap(), s2.fence.unwrap()],
        };
        let cp = Checkpoint::sealed(
            &SegmentRef::new(g1.clone()),
            Lsn(1),
            tw.chain,
            root_digest(b"root-1"),
            Lsn(0),
            fence,
        );
        // Successor woken from Predecessor::Checkpoint(cp) accepted
        let g2 = genesis(Predecessor::Checkpoint(Box::new(cp.clone())), 2, 2);
        assert_eq!(k1.step(&other, 2_000, SegRequest::Genesis { genesis: g2 }).0, SegReply::Created);

        // Forged checkpoint predecessor refused
        let mut bad_cp = cp;
        bad_cp.chain[0] ^= 1;
        let g_bad = genesis(Predecessor::Checkpoint(Box::new(bad_cp)), 2, 3);
        assert_eq!(k1.step(&other, 2_000, SegRequest::Genesis { genesis: g_bad }).0, SegReply::Refused(SegRefusal::Forged));

        // Drop fenced segment
        assert!(matches!(k1.step(&other, 2_000, SegRequest::Drop { segment: g1.id() }).0, SegReply::Fenced(_)));
        // Late append refuses Expired
        assert_eq!(k1.step(&w, 2_000, req).0, SegReply::Refused(SegRefusal::Expired));
    }

    #[test]
    fn a_witness_is_signed_for_the_keepers_own_cell_only_and_touches_nothing() {
        let ids = Arc::new(TestIdentities::new());
        let c1 = CellId::new("c1").unwrap();
        let witness = |cell: &CellId, nonce: u8| SegRequest::Witness {
            cell: cell.clone(),
            nonce: [nonce; 32],
        };
        // A keeper that knows no cell, or has no identity, answers nothing.
        let mut bare = Segments::new(KeeperId(1), "a", 1_000, 16).with_identity(Arc::new(ids.issue(KeeperId(1))));
        assert_eq!(
            bare.step_witnessed(&caller(1, "p1"), 0, 5, witness(&c1, 1)).0,
            SegReply::Refused(SegRefusal::NotInScope)
        );
        let mut anonymous = Segments::new(KeeperId(1), "a", 1_000, 16).with_cell(c1.clone());
        assert_eq!(
            anonymous.step_witnessed(&caller(1, "p1"), 0, 5, witness(&c1, 1)).0,
            SegReply::Refused(SegRefusal::NotFound)
        );

        let mut k = Segments::new(KeeperId(1), "a", 1_000, 16)
            .with_identity(Arc::new(ids.issue(KeeperId(1))))
            .with_cell(c1.clone());
        let (reply, events) = k.step_witnessed(&caller(1, "control"), 0, 1_234_567, witness(&c1, 1));
        assert!(events.is_empty());
        let SegReply::Witnessed(answer) = reply else {
            panic!("expected a witness, got {reply:?}");
        };
        assert_eq!((answer.keeper, answer.zone.as_str(), answer.at_us), (KeeperId(1), "a", 1_234_567));
        assert!(answer.verifies(&c1, &[1; 32], ids.as_ref()));
        assert!(!answer.verifies(&c1, &[2; 32], ids.as_ref()));
        assert!(k.list().is_empty());

        // A caller of another cell, or naming another cell, is refused.
        let c2 = CellId::new("c2").unwrap();
        let mut foreign = caller(1, "p1");
        foreign.scope.cell = c2.clone();
        for (who, cell) in [(&foreign, &c2), (&foreign, &c1), (&caller(1, "p1"), &c2)] {
            assert_eq!(
                k.step_witnessed(who, 0, 5, witness(cell, 1)),
                (SegReply::Refused(SegRefusal::NotInScope), Vec::new())
            );
        }
    }

    /// The signed witness time is monotone per keeper: a clock that goes
    /// backwards signs the last value; one that jumps more than
    /// `MAX_WITNESS_STEP` past it (beyond the monotonic time elapsed)
    /// refuses `Unavailable`; the restored last value bounds a restart.
    #[test]
    fn witness_time_never_goes_backwards_and_refuses_a_wild_jump() {
        let ids = Arc::new(TestIdentities::new());
        let c1 = CellId::new("c1").unwrap();
        let keeper = || {
            Segments::new(KeeperId(1), "a", 1_000, 16)
                .with_identity(Arc::new(ids.issue(KeeperId(1))))
                .with_cell(c1.clone())
        };
        let step_us = i64::try_from(MAX_WITNESS_STEP.as_micros()).unwrap();
        let ask = |k: &mut Segments, now_ms: u64, wall_us: i64| {
            let request = SegRequest::Witness {
                cell: c1.clone(),
                nonce: [1; 32],
            };
            match k.step_witnessed(&caller(1, "control"), now_ms, wall_us, request) {
                (SegReply::Witnessed(answer), events) => {
                    assert!(events.is_empty());
                    Ok(answer.at_us)
                }
                (SegReply::Refused(refusal), _) => Err(refusal),
                (other, _) => panic!("unexpected {other:?}"),
            }
        };
        let base = 1_800_000_000_000_000;
        let mut k = keeper();
        assert_eq!(ask(&mut k, 0, base), Ok(base));
        // A clock that went backwards signs the last value.
        assert_eq!(ask(&mut k, 1, base - 60_000_000), Ok(base));
        assert_eq!(k.witness_last(), Some(base));
        // Forward within the step bound signs the clock.
        assert_eq!(ask(&mut k, 2, base + step_us), Ok(base + step_us));
        // A jump beyond it refuses and changes nothing.
        let wild = base + step_us + 2 * step_us;
        assert_eq!(ask(&mut k, 3, wild), Err(SegRefusal::Unavailable));
        assert_eq!(k.witness_last(), Some(base + step_us));
        // Monotonic time elapsed widens the bound: an idle keeper is not stuck.
        let idle_ms = u64::try_from(2 * step_us / 1000).unwrap();
        assert_eq!(ask(&mut k, 3 + idle_ms, wild), Ok(wild));

        // A restart restores the last signed time: a clock behind it signs it.
        let mut restarted = keeper().with_witness_last(k.witness_last());
        assert_eq!(ask(&mut restarted, 0, base), Ok(wild));
        // The bound then applies from the restarted keeper's first signature.
        assert_eq!(
            ask(&mut restarted, 1, wild + 2 * step_us),
            Err(SegRefusal::Unavailable)
        );
    }
}
