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
//!   ([`law::witness_time`]); a wall clock more than [`MAX_WITNESS_STEP`]
//!   (plus the monotonic time since the last signature) past the last signed
//!   time refuses (`Unavailable`). The shell persists the last signed time
//!   ([`Segments::witness_last`]) before replying, and restores it on restart.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use logkeeper_contract::{
    BatchSeal, CellId, Digest32, IdentitySignature, IdentitySigner, IdentityVerifier, KeeperId,
    LOG_FORMAT, Lsn, Predecessor, Record, SegmentGenesis, SegmentId, SignKind,
    SignedFenced, SignedWitness, chain_base, chain_step,
};

use logkeeper_law as law;

// Who is calling, from the authenticated peer: its key, its node and the
// `{cell, pool}` its certificate names. The transport derives it.
pub(crate) use logkeeper_contract::Caller;

use logkeeper_proto::{Event, SegRefusal, SegReply, SegRequest, SegState, seal_verifies};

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
            self.commit = Lsn(law::commit_after(self.commit.0, seal.commit.0));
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
        let law::TrimOutcome::Advance(new_base) =
            law::trim_base(self.base.0, self.accepted.0, through.0)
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
        let Some(held) = law::held_prefix(self.accepted.0, at.0, records.len() as u64) else {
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
            self.last_masking = Lsn(law::masking_step(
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

// How far past its last signed witness time a keeper's wall clock may be
// (beyond the monotonic time elapsed since that signature) before it refuses
// to sign a witness (`Unavailable`), and how far above the median a witness
// answer may be and still count: ten minutes.
pub(crate) use logkeeper_contract::MAX_WITNESS_STEP;

/// The default keeper expiry: six hours.
pub const DEFAULT_EXPIRY_MS: u64 = 6 * 60 * 60 * 1000;

/// The least expiry allowed, in multiples of `q`: expiry must be >> `q`.
pub(crate) const MIN_EXPIRY_QUIETS: u64 = 60;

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
    /// ([`law::witness_time`]); refuses `Unavailable` if `wall_us` is more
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
                match law::witness_time(last, wall_us, max_step) {
                    Ok(at_us) => at_us,
                    Err(law::ClockJump) => return SegReply::Refused(SegRefusal::Unavailable),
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
                && law::expires(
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
        let writer = law::writer_authorized(key, scoped);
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
                if !law::may_store(false, live.fenced) {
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
                if !law::admits_append(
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
                let wait = law::fence_wait(writer, live.fenced, silent, self.quiet_ms);
                if wait > 0 {
                    return refused(SegRefusal::NotSilent { remaining_ms: wait });
                }
                let was = live.fenced;
                live.fenced = law::fenced_after(was, true);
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
                if !law::may_store(true, live.fenced) {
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
                        law::seal_covers(from.0, len, seal.last.0, chain_matches, seal_valid)
                    })
                    .collect();
                let top = covered.iter().map(|seal| seal.last.0).max();
                let Some(kept) = law::repair_keeps(live.fenced, live.accepted.0, from.0, len, top)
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
                    (start.0..=live.accepted.0).take(max.min(logkeeper_proto::MAX_RECORDS) as usize)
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
                let new_base = match law::trim_base(live.base.0, live.accepted.0, through.0) {
                    law::TrimOutcome::Advance(to) => to,
                    law::TrimOutcome::Unchanged => {
                        return (SegReply::State(live.state()), Vec::new());
                    }
                    law::TrimOutcome::Overflow => {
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

#[cfg(test)]
mod law_tests;
#[cfg(test)]
mod test_writer;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use test_writer::TestWriter;
#[cfg(test)]
mod law_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use tests::TestWriter;
