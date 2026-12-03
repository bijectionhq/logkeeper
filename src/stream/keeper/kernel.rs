//! The deterministic transition for one keeper's copy of a segment.
//!
//! A segment is one piece of a virtual log (`docs/endgame/2-log-segments-and-keeper-pool.md`
//! §2.3, read through SPEC §16.2). Positions are virtual: the first record
//! of a segment is `genesis.base + 1`. Its terminal is `End` or
//! `Extend{next}`. Authorization comes from the transport's `Caller`
//! (OD-SP1): a Writer promise needs a node inside `writer_scope` whose key
//! is the ballot identity; writer requests are admitted only from that key.
//!
//! Claims have one kind of admission (OD-SP5, CONTRACT §10): a keeper
//! promises iff the fence holds, the caller's scope admits the tenure
//! (Writer: a node in `writer_scope`; Custody: a steward of the genesis
//! cell, OD-SP11), and the current tenure either committed a `Release`
//! addressed to the caller or to nobody, or has been quiet for the
//! genesis's `q_W` at this keeper. `Guard` and `expect` do not exist.

use journal_history::kernel::{
    Ballot, Caller, Entry, ForgetFacts, Genesis, IdentityId, Link, LinkKind, Member, NodeId, Role,
    Scope, StreamConfig, Tenure, Zone,
};
use journal_history::{KeeperId, LinkIndex, Lsn, StreamId};

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg(verus_keep_ghost)]
use journal_history::kernel::authority::{
    PrefixState, spec_genesis_ok, spec_prefix, spec_valid_next,
};

#[cfg(not(verus_keep_ghost))]
pub use transition::{LogEntry, LogView, forget_segment_admits, step_from_view as step};

/// A payload's masking class (CONTRACT §5a). The kernel compares a retried
/// record on its bytes and this bit. Raw byte payloads have none.
#[cfg(not(verus_keep_ghost))]
pub trait RecordClass {
    fn masking_bit(&self) -> bool {
        false
    }
}

#[cfg(not(verus_keep_ghost))]
impl RecordClass for crate::stream::Body {
    fn masking_bit(&self) -> bool {
        self.masking
    }
}

#[cfg(not(verus_keep_ghost))]
impl RecordClass for bytes::Bytes {}

#[cfg(not(verus_keep_ghost))]
impl RecordClass for Vec<u8> {}

#[cfg(not(verus_keep_ghost))]
impl RecordClass for &[u8] {}

/// Everything `step` reads besides `σ` and the request.
///
/// `caller` comes from the transport's authenticated peer, never from the
/// message: a ballot is admitted only when `b.identity == caller.key`, and
/// writer requests (`Accept`, `Trim`) only from the key of the promised
/// ballot (SPEC §10.3).
#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq))]
pub struct Ctx {
    pub caller: Caller,
    /// This segment's id, `SHA-256(genesis)[..16]`. `valid_next` checks an
    /// `Extend` against it (`extend_ok`).
    pub stream: StreamId,
    pub keeper: KeeperId,
    pub key: [u8; 32],
    pub idle_ms: u64,
    pub below_reserve: bool,
    /// Keeper-wide, monotone. `Join` of an absent segment with
    /// `genesis.roster_at < create_floor` answers `Expired`.
    pub create_floor: Lsn,
    /// `Q_cell`, the keeper's configured floor for every genesis's `q_W`
    /// (SPEC P1, `Q_cell ≥ Λ/(1−ρ)` is a deploy gate). `Join` of an absent
    /// segment whose `params.quiet_ms` is below it answers `QuietFloor`.
    pub q_cell_ms: u64,
    /// The keeper's reconciler asked this segment to move away (`Shed`),
    /// and the mark has not expired. Reported by `Observe` so the live
    /// writer's placement watch sees `Due::Overloaded` and extends itself.
    pub overloaded: bool,
    /// This copy's `last_masking` (CONTRACT §5a): the segment's
    /// `masking_base`, raised by every masking record this keeper accepted.
    /// A per-segment scalar the shell keeps beside the log, so trim and
    /// forget never lower it. Reported by `Promise` and `Observe` with the
    /// log they describe.
    pub last_masking: Lsn,
}

impl Ctx {
    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out.keeper == self.keeper && out.key@ == self.key@))]
    fn member(&self) -> Member {
        Member {
            keeper: self.keeper,
            key: self.key,
        }
    }
}

/// A keeper's durable metadata. The log lives behind `LogView`.
#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq))]
pub struct Sigma {
    pub genesis: Genesis,
    pub promised: Option<Ballot>,
    pub synced: Option<Ballot>,
    /// Entry count of the committed prefix (per segment).
    pub cut: u64,
    /// Virtual position of the first retained record body.
    pub floor: Lsn,
}

#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq))]
#[allow(clippy::large_enum_variant)] // plain data values, moved rarely; boxing would diverge from the Verus-mirrored shapes
pub enum Life {
    Absent,
    Live(Sigma),
    Gone,
}

/// At and above the transmitted floor a record carries its body. Below
/// that floor the keeper only needs the leaf for its durable history.
#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq))]
pub enum Record<P> {
    Payload(P),
    Leaf([u8; 32]),
}

#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq))]
#[allow(clippy::large_enum_variant)] // plain data values, moved rarely; boxing would diverge from the Verus-mirrored shapes
pub enum KRequest<P> {
    /// Create this keeper's copy. Admitted per `Genesis::admits_create`.
    Join {
        genesis: Genesis,
    },
    /// The one claim (OD-SP5). Admitted per `claim_admits`, needs
    /// `b.epoch >= genesis.epoch_floor()` and the fence, and either a
    /// release of the current tenure for this caller or `q_W` of quiet.
    Promise {
        b: Ballot,
    },
    Accept {
        b: Ballot,
        start: u64,
        entries: Vec<Entry<Record<P>>>,
        cut: u64,
        floor: Lsn,
    },
    Fetch {
        b: Ballot,
        from: u64,
        max: u64,
    },
    Trim {
        b: Ballot,
        through: Lsn,
    },
    Observe {
        b: Option<Ballot>,
        after_link: LinkIndex,
    },
}

#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq))]
pub enum KReply<P> {
    Joined,
    Promised {
        synced: Option<Ballot>,
        len: u64,
        cut: u64,
        floor: Lsn,
        /// `Ctx::last_masking` (CONTRACT §5a).
        last_masking: Lsn,
    },
    Accepted {
        len: u64,
    },
    Entries {
        from: u64,
        entries: Vec<Entry<Record<P>>>,
    },
    Trimmed {
        floor: Lsn,
    },
    Observed {
        len: u64,
        cut: u64,
        floor: Lsn,
        promised: Option<Ballot>,
        synced: Option<Ballot>,
        ended: bool,
        retained_bytes: u64,
        idle_ms: u64,
        /// The node that claimed `promised` (`promised.node`, the claimer's
        /// certificate node id). A redirect hint; it decides nothing.
        holder_node: Option<NodeId>,
        /// The tenure `promised` has a `Release` in this keeper's log.
        released: bool,
        /// That release's addressee, if it named one.
        released_to: Option<NodeId>,
        /// This keeper asks the segment's writer to move it (`Ctx::overloaded`).
        overloaded: bool,
        /// `Ctx::last_masking`: from the same step as `len` and `cut`
        /// (CONTRACT §5a, atomic with the head).
        last_masking: Lsn,
        /// Accepted links after `after_link`, in log order. `Extend` links
        /// carry the successor genesis (`named_segments`).
        links: Vec<Link>,
        /// How many of `links` lie in `log[..cut]`.
        committed_links: u64,
    },
    Fenced {
        promised: Option<Ballot>,
    },
    /// The current tenure is neither released for the caller nor quiet
    /// for `quiet_ms` (the genesis `q_W`). `holder_node` names its claimer.
    Active {
        quiet_ms: u64,
        holder_node: Option<NodeId>,
    },
    Unauthorized,
    NotMember,
    /// Definite: `Join` of an absent segment below this keeper's
    /// `create_floor`. The segment can never be created here.
    Expired,
    Gone,
    Conflict {
        cut: u64,
    },
    InvalidLink,
    Ended {
        size: Lsn,
    },
    Busy,
    /// Definite: `Join` of an absent segment whose `params.quiet_ms` is
    /// below this keeper's `Q_cell`.
    QuietFloor {
        q_cell_ms: u64,
    },
}

/// Outcomes of keeper services that use the wire refusal envelope.
#[cfg(not(verus_keep_ghost))]
pub(super) enum ServiceStatus {
    NotFound,
    Unauthorized,
    Unavailable,
    Trimmed(Lsn),
    AboveHead(Lsn),
}

#[cfg(not(verus_keep_ghost))]
pub(super) fn service_refusal(status: ServiceStatus) -> crate::stream::kwire::Refusal {
    use crate::stream::kwire::Refusal;

    match status {
        ServiceStatus::NotFound => Refusal::NotFound,
        ServiceStatus::Unauthorized => Refusal::Unauthorized,
        ServiceStatus::Unavailable => Refusal::Busy,
        ServiceStatus::Trimmed(floor) => Refusal::Trimmed { floor },
        ServiceStatus::AboveHead(head) => Refusal::AboveHead { head },
    }
}

/// Apply an `Accept` by retaining `log[..start]` and installing `entries`
/// after it. Trimming also changes what the shell stores.
#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq))]
#[allow(clippy::large_enum_variant)] // plain data values, moved rarely; boxing would diverge from the Verus-mirrored shapes
pub enum Delta<P> {
    None,
    Join(Sigma),
    /// Record the promise; `b.node` is the claimer's node id.
    Promise(Ballot),
    Accept {
        start: u64,
        entries: Vec<Entry<Record<P>>>,
        synced: Option<Ballot>,
        cut: u64,
        floor: Lsn,
    },
    Trim {
        floor: Lsn,
    },
}

type Step<P> = (Delta<P>, KReply<P>, bool);

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (Delta::<P>::None, reply, false),
))]
fn unchanged<P>(reply: KReply<P>) -> Step<P> {
    (Delta::None, reply, false)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (left@ == right@)))]
fn same_bytes(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut i: usize = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            left.len() == right.len(), i <= left.len(),
            forall|j: int| 0 <= j < i ==> left@[j] == right@[j],
        decreases left.len() - i,
    ))]
    while i < left.len() {
        if left[i] != right[i] {
            return false;
        }
        i += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! { assert(left@ =~= right@); }
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (left@ == right@)))]
fn same_identity(left: &IdentityId, right: &IdentityId) -> bool {
    same_bytes(left.as_slice(), right.as_slice())
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    exists|i: int| 0 <= i < ensemble@.len() &&
        (#[trigger] ensemble@[i]).0.keeper.0 == member.keeper.0 && ensemble@[i].0.key@ == member.key@
)))]
fn names(ensemble: &[(Member, Zone)], member: Member) -> bool {
    let mut i = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            i <= ensemble.len(),
            forall|j: int| 0 <= j < i ==>
                (#[trigger] ensemble@[j]).0.keeper.0 != member.keeper.0 || ensemble@[j].0.key@ != member.key@,
        decreases ensemble.len() - i,
    ))]
    while i < ensemble.len() {
        let candidate = ensemble[i].0;
        if candidate.keeper.0 == member.keeper.0 && same_identity(&candidate.key, &member.key) {
            return true;
        }
        i += 1;
    }
    false
}

// Scope membership compares certificate names (UTF-8 strings). Verus treats
// it as an uninterpreted fact about the transport's caller.
#[cfg(verus_keep_ghost)]
verus! {
    pub uninterp spec fn spec_in_scope(caller: Caller, scope: Scope) -> bool;
    pub uninterp spec fn spec_journal_steward(caller: Caller, genesis: Genesis) -> bool;
    pub uninterp spec fn spec_genesis_steward(caller: Caller, genesis: Genesis) -> bool;
    pub uninterp spec fn spec_same_node(left: NodeId, right: NodeId) -> bool;
}

#[cfg_attr(verus_keep_ghost, verifier::external_body)]
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_in_scope(*caller, *scope)))]
fn in_scope(caller: &Caller, scope: &Scope) -> bool {
    caller.scope == *scope
}

/// The caller is the steward serving this segment's journal (its
/// certificate names the journal). It writes and reads the journal's own log.
#[cfg_attr(verus_keep_ghost, verifier::external_body)]
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_journal_steward(*caller, *genesis)))]
fn journal_steward(caller: &Caller, genesis: &Genesis) -> bool {
    matches!(caller.role, Role::Steward) && caller.journal == Some(genesis.journal)
}

/// The caller is a steward of the genesis cell (OD-SP11): the cell its
/// writer scope names. Scope preservation keeps that cell under custody.
#[cfg_attr(verus_keep_ghost, verifier::external_body)]
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_genesis_steward(*caller, *genesis)))]
fn genesis_steward(caller: &Caller, genesis: &Genesis) -> bool {
    matches!(caller.role, Role::Steward) && caller.scope.cell == genesis.writer_scope.cell
}

#[cfg_attr(verus_keep_ghost, verifier::external_body)]
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_same_node(left, right)))]
fn same_node(left: NodeId, right: NodeId) -> bool {
    left == right
}

#[cfg(verus_keep_ghost)]
verus! {
    pub open spec fn spec_holder(promised: Option<Ballot>) -> Option<NodeId> {
        match promised {
            Some(p) => Some(p.node),
            None => None,
        }
    }
}

/// The node that claimed the promised tenure: the ballot's node id, which
/// claim admission bound to the claimer's certificate.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_holder(promised)))]
#[allow(clippy::manual_map)] // Verus verifies the match; `Option::map` takes a closure
fn holder(promised: Option<Ballot>) -> Option<NodeId> {
    match promised {
        Some(p) => Some(p.node),
        None => None,
    }
}

#[cfg(verus_keep_ghost)]
verus! {
    pub open spec fn spec_same_ballot(left: Ballot, right: Ballot) -> bool {
        left.epoch == right.epoch && left.identity@ == right.identity@
            && spec_same_node(left.node, right.node)
            && left.proposal == right.proposal && left.tenure == right.tenure
    }

    pub open spec fn spec_promised_matches(promised: Option<Ballot>, b: Ballot) -> bool {
        match promised {
            Some(p) => spec_same_ballot(p, b),
            None => false,
        }
    }

    /// The transport peer holds the ballot's key.
    pub open spec fn spec_holds(ctx: Ctx, b: Ballot) -> bool {
        b.identity@ == ctx.caller.key@
    }

    pub open spec fn spec_epoch_floor(genesis: Genesis) -> u64 {
        match genesis.prev {
            Some(prev) => prev.epoch_floor,
            None => 0,
        }
    }

    /// OD-SP1, I4: who may claim `b` on this segment.
    pub open spec fn spec_claim_admits(genesis: Genesis, caller: Caller, b: Ballot) -> bool {
        b.identity@ == caller.key@ && spec_same_node(b.node, caller.node) && match (b.tenure, caller.role) {
            (Tenure::Writer, Role::Node) => spec_in_scope(caller, genesis.writer_scope)
                || match genesis.prev {
                    Some(prev) => b.epoch == prev.epoch_floor && spec_in_scope(caller, prev.writer_scope),
                    None => false,
                },
            (Tenure::Writer, Role::Steward) => spec_journal_steward(caller, genesis)
                && spec_in_scope(caller, genesis.writer_scope),
            (Tenure::Custody, Role::Steward) => spec_genesis_steward(caller, genesis),
            _ => false,
        }
    }

    pub open spec fn spec_create_admits_caller(genesis: Genesis, caller: Caller) -> bool {
        match caller.role {
            Role::Node => spec_in_scope(caller, genesis.writer_scope) || match genesis.prev {
                Some(prev) => spec_in_scope(caller, prev.writer_scope),
                None => false,
            },
            Role::Steward => spec_genesis_steward(caller, genesis)
                || (spec_journal_steward(caller, genesis) && spec_in_scope(caller, genesis.writer_scope)),
            _ => false,
        }
    }

    pub open spec fn spec_read_admits(genesis: Genesis, caller: Caller) -> bool {
        match caller.role {
            Role::Node => spec_in_scope(caller, genesis.writer_scope) || spec_in_scope(caller, genesis.reader_scope),
            Role::Steward => spec_genesis_steward(caller, genesis) || spec_journal_steward(caller, genesis),
            Role::Repairer | Role::Keeper => true,
        }
    }

    pub open spec fn spec_fence_admits(promised: Option<Ballot>, b: Ballot) -> bool {
        match promised {
            None => true,
            Some(p) => p.epoch < b.epoch || spec_same_ballot(p, b),
        }
    }

    /// The current tenure released to `node`, or to nobody (OD-SP5).
    /// `release` is the `Release` of the promised tenure in the keeper's
    /// log: `Some(to)` when there is one.
    pub open spec fn spec_released_for(release: Option<Option<NodeId>>, node: NodeId) -> bool {
        match release {
            Some(None) => true,
            Some(Some(to)) => spec_same_node(to, node),
            None => false,
        }
    }

    /// The release-or-quiet half of the one claim rule: no tenure yet, a
    /// retry of the promised ballot, a release for this caller, or `q_W`
    /// of quiet at this keeper.
    pub open spec fn spec_quiet_admits(promised: Option<Ballot>, b: Ballot, release: Option<Option<NodeId>>,
        node: NodeId, idle_ms: u64, quiet_ms: u64) -> bool
    {
        promised.is_none() || spec_promised_matches(promised, b)
            || spec_released_for(release, node) || idle_ms >= quiet_ms
    }

    pub open spec fn spec_promise_admits(genesis: Genesis, promised: Option<Ballot>, b: Ballot,
        release: Option<Option<NodeId>>, ctx: Ctx) -> bool
    {
        spec_claim_admits(genesis, ctx.caller, b) && b.epoch >= spec_epoch_floor(genesis)
            && spec_fence_admits(promised, b)
            && spec_quiet_admits(promised, b, release, ctx.caller.node, ctx.idle_ms, genesis.params.quiet_ms)
    }

    /// `Accept`, `Fetch` and `Trim`: the peer holds the promised ballot.
    pub open spec fn spec_fetch_admits(promised: Option<Ballot>, b: Ballot, ctx: Ctx) -> bool {
        spec_holds(ctx, b) && spec_promised_matches(promised, b)
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_same_ballot(left, right)))]
fn same_ballot(left: Ballot, right: Ballot) -> bool {
    left.epoch == right.epoch
        && same_identity(&left.identity, &right.identity)
        && same_node(left.node, right.node)
        && left.proposal == right.proposal
        && matches!(
            (left.tenure, right.tenure),
            (Tenure::Writer, Tenure::Writer) | (Tenure::Custody, Tenure::Custody)
        )
}

/// The transport peer holds `b`'s key: `b.identity == caller.key`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_holds(*ctx, b)))]
pub fn holds(ctx: &Ctx, b: Ballot) -> bool {
    same_identity(&b.identity, &ctx.caller.key)
}

/// OD-SP1, I4 and OD-SP11: a Writer ballot from a node in `writer_scope`, or
/// from the predecessor's writer scope at exactly `epoch_floor` (the mover
/// of a cross-scope extend); a Custody ballot from a steward of the genesis
/// cell. The journal's steward also writes its own journal log (roster
/// records): a Writer ballot from it is admitted on a segment of its
/// journal whose `writer_scope` is the steward's scope (the anchor's scope).
/// The ballot identity is always the peer's key and its node the peer's
/// certificate node id.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_claim_admits(*genesis, *caller, b)))]
pub fn claim_admits(genesis: &Genesis, caller: &Caller, b: Ballot) -> bool {
    if !same_identity(&b.identity, &caller.key) || !same_node(b.node, caller.node) {
        return false;
    }
    match (b.tenure, caller.role) {
        (Tenure::Writer, Role::Node) => {
            in_scope(caller, &genesis.writer_scope)
                || match &genesis.prev {
                    Some(prev) => b.epoch == prev.epoch_floor && in_scope(caller, &prev.writer_scope),
                    None => false,
                }
        }
        (Tenure::Writer, Role::Steward) => {
            journal_steward(caller, genesis) && in_scope(caller, &genesis.writer_scope)
        }
        (Tenure::Custody, Role::Steward) => genesis_steward(caller, genesis),
        _ => false,
    }
}

/// Join admission: whoever may claim the first ballot on this segment.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_create_admits_caller(*genesis, *caller)))]
pub fn create_admits_caller(genesis: &Genesis, caller: &Caller) -> bool {
    match caller.role {
        Role::Node => {
            in_scope(caller, &genesis.writer_scope)
                || match &genesis.prev {
                    Some(prev) => in_scope(caller, &prev.writer_scope),
                    None => false,
                }
        }
        Role::Steward => {
            genesis_steward(caller, genesis)
                || (journal_steward(caller, genesis) && in_scope(caller, &genesis.writer_scope))
        }
        Role::Repairer | Role::Keeper => false,
    }
}

/// Read admission: `writer_scope ∪ reader_scope`, a steward of the genesis
/// cell or of this journal, a repairer or another keeper.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_read_admits(*genesis, *caller)))]
pub fn read_admits(genesis: &Genesis, caller: &Caller) -> bool {
    match caller.role {
        Role::Node => {
            in_scope(caller, &genesis.writer_scope) || in_scope(caller, &genesis.reader_scope)
        }
        Role::Steward => genesis_steward(caller, genesis) || journal_steward(caller, genesis),
        Role::Repairer | Role::Keeper => true,
    }
}

/// `FloorAdmits`: every promise on a successor is at or above the epoch of
/// its predecessor's `Extend`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (b.epoch >= spec_epoch_floor(*g))))]
pub fn floor_admits(g: &Genesis, b: &Ballot) -> bool {
    let floor = match &g.prev {
        Some(prev) => prev.epoch_floor,
        None => 0,
    };
    b.epoch >= floor
}

/// Whether an absent copy may be created: not below the keeper's
/// `create_floor`, this keeper is a voter, the genesis is well formed, and
/// its `q_W` is at least the keeper's `Q_cell`.
#[cfg(not(verus_keep_ghost))]
pub fn create_admits(g: &Genesis, ctx: &Ctx) -> bool {
    g.roster_at >= ctx.create_floor
        && names(&g.members, ctx.member())
        && journal_history::kernel::authority::genesis_ok(g)
        && g.base.0 < u64::MAX
        && g.params.quiet_ms >= ctx.q_cell_ms
}

/// `raise_create_floor(x)`: monotone, always safe.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out.0 == if old.0 >= to.0 { old.0 } else { to.0 }))]
pub fn raised_create_floor(old: Lsn, to: Lsn) -> Lsn {
    if old.0 >= to.0 { old } else { to }
}

/// `forget_leaves(s, c)`: the leaves of records at or below `c` may be
/// replaced by the segment tree's frontier once every such record is
/// trimmed (`c < floor`) and confirmed in the archive by byte comparison
/// (`c <= archived`, EA3′).
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (through.0 < s.floor.0 && through.0 <= facts.archived.0 && through.0 >= s.genesis.base.0)))]
pub fn forget_leaves_admits(s: &Sigma, facts: &ForgetFacts, through: Lsn) -> bool {
    through.0 < s.floor.0 && through.0 <= facts.archived.0 && through.0 >= s.genesis.base.0
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (promised.is_some() && spec_same_ballot(promised.unwrap(), b))))]
fn promised_matches(promised: Option<Ballot>, b: Ballot) -> bool {
    match promised {
        Some(p) => same_ballot(p, b),
        None => false,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    spec_fence_admits(promised, b)
)))]
fn fence_admits(promised: Option<Ballot>, b: Ballot) -> bool {
    match promised {
        None => true,
        Some(p) => p.epoch < b.epoch || same_ballot(p, b),
    }
}

/// OD-SP5: the release of the current tenure names this caller's node, or
/// nobody.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_released_for(release, node)))]
pub fn released_for(release: Option<Option<NodeId>>, node: NodeId) -> bool {
    match release {
        Some(None) => true,
        Some(Some(to)) => same_node(to, node),
        None => false,
    }
}

/// OD-SP5, the release-or-quiet half of the one claim rule, decided by this
/// keeper atomically with its promise: no tenure yet, a retry of the
/// promised ballot, a release of the current tenure for this caller in this
/// keeper's log at the promised epoch (accepted suffices: SPEC P1, release
/// order), or `quiet_ms` (the genesis `q_W`) of quiet at this keeper.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_quiet_admits(promised, b, release, node, idle_ms, quiet_ms)))]
pub fn quiet_admits(
    promised: Option<Ballot>,
    b: Ballot,
    release: Option<Option<NodeId>>,
    node: NodeId,
    idle_ms: u64,
    quiet_ms: u64,
) -> bool {
    promised.is_none()
        || promised_matches(promised, b)
        || released_for(release, node)
        || idle_ms >= quiet_ms
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    match b {
        Some(b) => spec_promised_matches(promised, b) && b.identity@ == ctx.caller.key@,
        None => false,
    }
)))]
fn observe_activity(b: Option<Ballot>, promised: Option<Ballot>, ctx: &Ctx) -> bool {
    match b {
        Some(b) => promised_matches(promised, b) && holds(ctx, b),
        None => false,
    }
}

/// KK8 restated (OD-SP11): under Custody, every entry after the ballot's own
/// `Seal` is an `Extend` or its `Release`.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (!custody || !sealed || extend_or_release)))]
fn custody_admits(custody: bool, sealed: bool, extend_or_release: bool) -> bool {
    !custody || !sealed || extend_or_release
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (tenure == Tenure::Writer)))]
fn trim_tenure_allows(tenure: Tenure) -> bool {
    matches!(tenure, Tenure::Writer)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (start <= stable && (installed || end >= stable))))]
fn accepts_span(start: u64, end: u64, stable: u64, installed: bool) -> bool {
    start <= stable && (installed || end >= stable)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires cut <= len, start <= end,
    ensures match out {
        Some((keep, overlap, next_len)) =>
            cut <= keep <= len && keep <= next_len && start <= keep && overlap <= end - start &&
            (installed ==> keep == len) && (!installed ==> keep == cut && end >= cut) &&
            overlap as int == (if keep - start < end - start { keep as int - start } else { end as int - start }) &&
            next_len as int == keep as int + (end as int - start as int - overlap as int),
        None => if installed { len < start } else { cut < start || end < cut },
    },
))]
pub(super) fn accept_plan(
    installed: bool,
    len: u64,
    cut: u64,
    start: u64,
    end: u64,
) -> Option<(u64, u64, u64)> {
    let keep = if installed { len } else { cut };
    if !accepts_span(start, end, keep, installed) {
        return None;
    }
    Some((keep, (keep - start).min(end - start), keep.max(end)))
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (!adds_record || !below_reserve)))]
fn reserve_admits(adds_record: bool, below_reserve: bool) -> bool {
    !adds_record || !below_reserve
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == if old >= requested { old } else { requested }))]
pub(super) fn accepted_floor(old: u64, requested: u64) -> u64 {
    if old >= requested { old } else { requested }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out.is_none() == spec_fetch_admits(promised, b, *ctx),
    out == (
    if !spec_holds(*ctx, b) { Some(KReply::<P>::Unauthorized) }
    else if !spec_promised_matches(promised, b) { Some(KReply::<P>::Fenced { promised }) }
    else { None }
    ),
))]
fn ballot_refusal<P>(promised: Option<Ballot>, b: Ballot, ctx: &Ctx) -> Option<KReply<P>> {
    if !holds(ctx, b) {
        Some(KReply::Unauthorized)
    } else if !promised_matches(promised, b) {
        Some(KReply::Fenced { promised })
    } else {
        None
    }
}

/// Refusal order: Unauthorized > Fenced (epoch floor, then fence) > Active.
/// `release` is the promised tenure's `Release` in this keeper's log.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out.is_none() == spec_promise_admits(*genesis, promised, b, release, *ctx),
    out == (
    if !spec_claim_admits(*genesis, ctx.caller, b) { Some(KReply::<P>::Unauthorized) }
    else if !(b.epoch >= spec_epoch_floor(*genesis)) || !spec_fence_admits(promised, b) { Some(KReply::<P>::Fenced { promised }) }
    else if !spec_quiet_admits(promised, b, release, ctx.caller.node, ctx.idle_ms, genesis.params.quiet_ms) {
        Some(KReply::<P>::Active { quiet_ms: genesis.params.quiet_ms, holder_node: spec_holder(promised) })
    }
    else { None }
    ),
))]
fn promise_refusal<P>(
    genesis: &Genesis,
    promised: Option<Ballot>,
    b: Ballot,
    release: Option<Option<NodeId>>,
    ctx: &Ctx,
) -> Option<KReply<P>> {
    if !claim_admits(genesis, &ctx.caller, b) {
        Some(KReply::Unauthorized)
    } else if !floor_admits(genesis, &b) || !fence_admits(promised, b) {
        Some(KReply::Fenced { promised })
    } else if !quiet_admits(
        promised,
        b,
        release,
        ctx.caller.node,
        ctx.idle_ms,
        genesis.params.quiet_ms,
    ) {
        Some(KReply::Active {
            quiet_ms: genesis.params.quiet_ms,
            holder_node: holder(promised),
        })
    } else {
        None
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires old <= len,
    ensures
        old <= out <= len,
        out == if old >= requested { old } else if requested <= len { requested } else { len },
))]
pub(super) fn accepted_cut(old: u64, requested: u64, len: u64) -> u64 {
    let bounded = if requested <= len { requested } else { len };
    if old >= bounded { old } else { bounded }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out as int == if len as int <= from as int + max as int { len as int } else { from as int + max as int }
))]
fn fetch_end(from: u64, max: u64, len: u64) -> u64 {
    from.saturating_add(max).min(len)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    through <= head && synced && tenure == Tenure::Writer
)))]
fn trim_admits(through: u64, head: u64, synced: bool, tenure: Tenure) -> bool {
    through <= head && synced && trim_tenure_allows(tenure)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures
        out.is_some() == (through.0 <= head.0 && through.0 < u64::MAX &&
            spec_promised_matches(synced, b) && b.tenure == Tenure::Writer),
        out.is_some() ==> old.0 <= out.unwrap().0 &&
            out.unwrap().0 == if old.0 > through.0 { old.0 as int } else { through.0 as int + 1 },
        out.is_some() && old.0 as int <= head.0 as int + 1
            ==> out.unwrap().0 as int <= head.0 as int + 1,
))]
fn trimmed_floor(
    old: Lsn,
    through: Lsn,
    head: Lsn,
    synced: Option<Ballot>,
    b: Ballot,
) -> Option<Lsn> {
    if !trim_admits(through.0, head.0, promised_matches(synced, b), b.tenure) {
        return None;
    }
    let next = through.0.checked_add(1)?;
    Some(Lsn(accepted_floor(old.0, next)))
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (requested.0 > 0 && floor.0 > 0 && floor.0 as int <= head.0 as int + 1 &&
        (!installed || tenure == Tenure::Writer || floor.0 <= old.0)),
))]
fn accept_floor_admits(
    requested: Lsn,
    floor: Lsn,
    old: Lsn,
    head: Lsn,
    installed: bool,
    tenure: Tenure,
) -> bool {
    requested.0 > 0
        && floor.0 > 0
        && floor.0 - 1 <= head.0
        && (!installed || trim_tenure_allows(tenure) || floor.0 <= old.0)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures
        out.is_some() == (sealed || old.is_none()),
        out.is_some() ==> out.unwrap() == if sealed { Some(b) } else { None },
))]
fn accepted_vote(old: Option<Ballot>, b: Ballot, sealed: bool) -> Option<Option<Ballot>> {
    if sealed {
        Some(Some(b))
    } else if old.is_some() {
        None
    } else {
        Some(None)
    }
}

mod rules {
    use super::*;

    /// Facts obtained by reading a prefix in the caller's log representation.
    pub(super) struct PrefixView {
        /// Virtual head.
        pub(super) head: Lsn,
        /// An `End` lies in the prefix.
        pub(super) ended: bool,
        pub(super) retained_bytes: u64,
    }

    /// The validated suffix of an Accept. The view reader checks overlap, link
    /// interpretation, record representation and byte lengths while it has access
    /// to the original payload representation.
    pub(super) struct SuffixView {
        pub(super) cut_head: Lsn,
        pub(super) sealed: bool,
        pub(super) adds_record: bool,
        pub(super) oversized: bool,
        pub(super) retained_bytes: u128,
    }

    #[cfg(not(verus_keep_ghost))]
    pub(super) trait StepLog<P>: Sized {
        fn len(&self) -> u64;
        fn genesis_valid(&self, genesis: &Genesis) -> bool;
        fn committed_end(&self, cut: u64) -> Option<Lsn>;
        fn prefix(&self, state: &Sigma, self_id: StreamId, end: u64, floor: Lsn) -> Option<PrefixView>;
        fn entries(&self, from: u64, end: u64) -> Option<Vec<Entry<Record<P>>>>;
        /// Accepted links after `after_link`, and how many links lie in `log[..cut]`.
        fn links(&self, cut: u64, after_link: LinkIndex) -> Option<(Vec<Link>, u64)>;
        /// The `Release` the tenure at `epoch` accepted, anywhere in the log:
        /// `Some(to)` with its addressee.
        fn release_of(&self, epoch: u64) -> Option<Option<NodeId>>;
        #[allow(clippy::too_many_arguments)] // each argument is a distinct fact of the rule
        #[allow(clippy::result_large_err)] // a refusal is the kernel reply itself, returned by value
        fn check_suffix(
            &self,
            state: &Sigma,
            self_id: StreamId,
            b: Ballot,
            start: u64,
            stable: u64,
            overlap: u64,
            entries: &[Entry<Record<P>>],
            cut: u64,
            requested_floor: Lsn,
            floor: Lsn,
        ) -> Result<SuffixView, KReply<P>>;
    }

    #[cfg(verus_keep_ghost)]
    verus! {
        pub(super) trait StepLog<P>: Sized {
            spec fn history(&self) -> Seq<Entry<Record<P>>>;
            spec fn payload_measure(&self) -> spec_fn(P) -> nat;
            spec fn end_at(&self, cut: u64) -> Option<Lsn>;
            spec fn prefix_at(&self, state: Sigma, end: u64, floor: Lsn) -> Option<(PrefixState, int)>;
            spec fn links_after(&self, cut: u64, after_link: LinkIndex) -> Option<(Seq<Link>, int)>;
            spec fn release_in(&self, epoch: u64) -> Option<Option<NodeId>>;

            fn release_of(&self, epoch: u64) -> (out: Option<Option<NodeId>>)
                ensures out == self.release_in(epoch);
            fn len(&self) -> (out: u64)
                ensures out == self.history().len();
            fn genesis_valid(&self, genesis: &Genesis) -> (out: bool)
                ensures out == spec_genesis_ok(*genesis);
            fn committed_end(&self, cut: u64) -> (out: Option<Lsn>)
                ensures out == self.end_at(cut);
            fn prefix(&self, state: &Sigma, self_id: StreamId, end: u64, floor: Lsn) -> (out: Option<PrefixView>)
                ensures match (out, self.prefix_at(*state, end, floor)) {
                    (Some(view), Some((prefix, bytes))) => view.head.0 == prefix.head
                        && view.ended == (self.end_at(end) is Some)
                        && view.retained_bytes as int == if bytes <= u64::MAX { bytes } else { u64::MAX as int },
                    (None, None) => true,
                    _ => false,
                };
            fn entries(&self, from: u64, end: u64) -> (out: Option<Vec<Entry<Record<P>>>>)
                requires end <= self.history().len(),
                ensures out.is_some() ==> out.unwrap()@ ==
                    if from >= end { Seq::empty() } else { self.history().subrange(from as int, end as int) };
            fn links(&self, cut: u64, after_link: LinkIndex) -> (out: Option<(Vec<Link>, u64)>)
                ensures match (out, self.links_after(cut, after_link)) {
                    (Some((links, committed)), Some((expected, total))) => links@ == expected && committed == total,
                    (None, None) => true,
                    _ => false,
                };
            #[allow(clippy::too_many_arguments)] // each argument is a distinct fact of the rule
            #[allow(clippy::result_large_err)] // a refusal is the kernel reply itself, returned by value
            fn check_suffix(
                &self, state: &Sigma, self_id: StreamId, b: Ballot, start: u64, stable: u64, overlap: u64,
                entries: &[Entry<Record<P>>], cut: u64, requested_floor: Lsn, floor: Lsn,
            ) -> (out: Result<SuffixView, KReply<P>>)
                requires overlap <= entries@.len(), start <= stable <= self.history().len(),
                    start as int + overlap <= stable, stable as int + entries@.len() - overlap <= u64::MAX,
                    cut <= stable as int + entries@.len() - overlap,
                ensures
                    out matches Ok(suffix) ==> suffix.cut_head.0 == spec_prefix(state.genesis,
                        (self.history().take(stable as int) + entries@.skip(overlap as int)).take(cut as int)).head,
                    out matches Ok(suffix) ==> suffix.sealed == (spec_prefix(state.genesis,
                        self.history().take(stable as int) + entries@.skip(overlap as int)).epoch == Some(b.epoch)),
                    out matches Ok(suffix) ==> suffix.adds_record ==
                        (exists|i: int| overlap <= i < entries@.len() && (#[trigger] entries@[i]) is Record),
                    out is Ok ==> suffix_rules(state.genesis, self.history(), b, stable, entries@.skip(overlap as int), requested_floor),
                    out matches Ok(suffix) ==> suffix.retained_bytes == retained_in(state.genesis,
                        self.history().take(stable as int) + entries@.skip(overlap as int), floor,
                        self.payload_measure()),
                    out matches Ok(suffix) && !suffix.oversized ==> suffix_sizes_ok(state.genesis,
                        self.history().take(stable as int), entries@.skip(overlap as int), floor,
                        self.payload_measure()),
                    out matches Err(reply) ==> reply is Conflict || reply is InvalidLink || reply is Ended || reply is Trimmed;
        }
    }

    #[cfg(verus_keep_ghost)]
    verus! {
        spec fn spec_member(ctx: Ctx, ensemble: Seq<(Member, Zone)>) -> bool {
            exists|i: int| 0 <= i < ensemble.len()
                && (#[trigger] ensemble[i]).0.keeper.0 == ctx.keeper.0
                && ensemble[i].0.key@ == ctx.key@
        }

        spec fn spec_unchanged<P>(reply: KReply<P>) -> Step<P> {
            (Delta::None, reply, false)
        }

        // Annex 2 §2.3 Join, in order: unauthorized caller; Gone; End
        // committed; live; below the create floor (Expired); not a voter;
        // invalid genesis; `q_W` below `Q_cell`; create with the floor at
        // `base + 1`.
        spec fn spec_join<P, L: StepLog<P>>(life: Life, log: &L, genesis: Genesis, ctx: Ctx) -> Step<P> {
            if !spec_create_admits_caller(genesis, ctx.caller) { spec_unchanged(KReply::Unauthorized) }
            else {
                match life {
                    Life::Gone => spec_unchanged(KReply::Gone),
                    Life::Live(state) => {
                        match log.end_at(state.cut) {
                            Some(size) => spec_unchanged(KReply::Ended { size }),
                            None => spec_unchanged(KReply::Joined),
                        }
                    },
                    Life::Absent => {
                        if genesis.roster_at.0 < ctx.create_floor.0 {
                            spec_unchanged(KReply::Expired)
                        } else if !spec_member(ctx, genesis.members@) {
                            spec_unchanged(KReply::NotMember)
                        } else if !spec_genesis_ok(genesis) || genesis.base.0 == u64::MAX {
                            spec_unchanged(KReply::InvalidLink)
                        } else if genesis.params.quiet_ms < ctx.q_cell_ms {
                            spec_unchanged(KReply::QuietFloor { q_cell_ms: ctx.q_cell_ms })
                        } else {
                            (Delta::Join(Sigma { genesis, promised: None, synced: None, cut: 0,
                                floor: Lsn((genesis.base.0 + 1) as u64) }),
                             KReply::Joined, false)
                        }
                    },
                }
            }
        }

        // KK6, KK8, KK20. The view reader establishes interpretation and storage
        // facts for each entry, in the order in which the delta installs them.
        #[verifier::opaque]
        pub(super) open spec fn suffix_entry_ok<P>(
            prefix: journal_history::kernel::authority::PrefixState, b: Ballot, entry: Entry<Record<P>>, floor: Lsn,
        ) -> bool {
            match entry {
                Entry::Record(record) =>
                    prefix.terminal.is_none()
                    && (b.tenure == Tenure::Custody ==> prefix.epoch != Some(b.epoch))
                    && (prefix.head + 1 < floor.0 ==> record is Leaf),
                Entry::Link(link) => spec_valid_next(prefix, link)
                    && link.epoch <= b.epoch
                    && (b.tenure == Tenure::Custody && prefix.epoch == Some(b.epoch)
                        ==> link.kind is Extend || link.kind is Release),
            }
        }

        pub(super) open spec fn suffix_rules<P>(
            genesis: Genesis, history: Seq<Entry<Record<P>>>, b: Ballot, stable: u64,
            suffix: Seq<Entry<Record<P>>>, floor: Lsn,
        ) -> bool {
            forall|i: int| 0 <= i < suffix.len() ==>
                suffix_entry_ok(spec_prefix(genesis, history.take(stable as int) + suffix.take(i)), b,
                    #[trigger] suffix[i], floor)
        }

        #[verifier::opaque]
        pub(super) open spec fn retained_in<P>(genesis: Genesis, prior: Seq<Entry<Record<P>>>, floor: Lsn,
            size: spec_fn(P) -> nat) -> int
            decreases prior.len(),
        {
            if prior.len() == 0 { 0 }
            else {
                retained_in(genesis, prior.drop_last(), floor, size) + match prior.last() {
                    Entry::Record(Record::Payload(p)) if spec_prefix(genesis, prior).head >= floor.0 => size(p) as int,
                    _ => 0,
                }
            }
        }

        pub(super) proof fn retained_after<P>(genesis: Genesis, prior: Seq<Entry<Record<P>>>,
            entry: Entry<Record<P>>, floor: Lsn, size: spec_fn(P) -> nat)
            ensures retained_in(genesis, prior.push(entry), floor, size) == retained_in(genesis, prior, floor, size)
                + match entry {
                    Entry::Record(Record::Payload(p)) if spec_prefix(genesis, prior.push(entry)).head >= floor.0 => size(p) as int,
                    _ => 0,
                },
        {
            reveal_with_fuel(retained_in, 2);
            assert(prior.push(entry).drop_last() =~= prior);
        }

        pub(super) open spec fn admits_record_size<P>(prefix: PrefixState, entry: Entry<Record<P>>,
            floor: Lsn, max: u32, size: spec_fn(P) -> nat) -> bool
        {
            match entry {
                Entry::Record(Record::Payload(p)) if prefix.head + 1 >= floor.0 => size(p) <= max,
                _ => true,
            }
        }

        #[verifier::opaque]
        pub(super) open spec fn suffix_sizes_ok<P>(genesis: Genesis, prior: Seq<Entry<Record<P>>>,
            suffix: Seq<Entry<Record<P>>>, floor: Lsn, size: spec_fn(P) -> nat) -> bool
        {
            forall|i: int| 0 <= i < suffix.len() ==> admits_record_size(
                spec_prefix(genesis, prior + suffix.take(i)), #[trigger] suffix[i], floor, genesis.params.max_record_bytes, size)
        }

        // KK4, KK5, KK6, KK8, KK11, KK15, KK19 and KK20. A delta retains the exact
        // prefix selected by start, so it cannot change anything below the old cut.
        spec fn spec_accept_step<P, L: StepLog<P>>(
            state: Sigma, log: &L, b: Ballot, start: u64, supplied: Seq<Entry<Record<P>>>,
            requested_cut: u64, requested_floor: Lsn, below_reserve: bool, out: Step<P>,
        ) -> bool {
            match out.0 {
                Delta::Accept { start: keep, entries, synced, cut, floor } => {
                    let installed = spec_promised_matches(state.synced, b);
                    let overlap = supplied.len() - entries@.len();
                    let next_len = keep as int + entries@.len();
                    let history = log.history().take(keep as int) + entries@;
                    let sealed = spec_prefix(state.genesis, history).epoch == Some(b.epoch);
                    state.cut <= keep <= log.history().len() && start <= keep
                        && state.cut <= cut <= next_len
                        && cut as int == (if requested_cut <= state.cut { state.cut as int }
                                         else if requested_cut <= next_len { requested_cut as int }
                                         else { next_len })
                        && (installed ==> keep == log.history().len())
                        && entries@.len() <= supplied.len()
                        && entries@ == supplied.skip(overlap)
                        && suffix_rules(state.genesis, log.history(), b, keep, entries@, requested_floor)
                        && floor.0 == (if state.floor.0 >= requested_floor.0 { state.floor.0 } else { requested_floor.0 })
                        && 0 < requested_floor.0 && 0 < floor.0
                        && (installed && b.tenure == Tenure::Custody ==> floor.0 == state.floor.0)
                        && floor.0 as int <= spec_prefix(state.genesis, history.take(cut as int)).head + 1
                        && (sealed ==> synced == Some(b))
                        && (!sealed ==> synced.is_none() && state.synced.is_none())
                        && ((exists|i: int| 0 <= i < entries@.len() && (#[trigger] entries@[i]) is Record) ==>
                            !below_reserve && retained_in(state.genesis, history, floor, log.payload_measure())
                                <= state.genesis.params.quota_bytes
                            && suffix_sizes_ok(state.genesis, log.history().take(keep as int), entries@, floor,
                                log.payload_measure()))
                        && (out.1 matches KReply::Accepted { len } && len == next_len)
                        && out.2 == (entries@.len() != 0)
                },
                Delta::None => !out.2 && (out.1 is Conflict || out.1 is InvalidLink || out.1 is Ended || out.1 is Trimmed
                    || (out.1 is Busy && exists|i: int| 0 <= i < supplied.len() && (#[trigger] supplied[i]) is Record)),
                _ => false,
            }
        }

        spec fn spec_observe_confirmation(ctx: Ctx, promised: Option<Ballot>, b: Option<Ballot>) -> bool {
            match b {
                Some(ballot) => spec_promised_matches(promised, ballot) && ballot.identity@ == ctx.caller.key@,
                None => false,
            }
        }

        spec fn spec_observe_admits(state: Sigma, ctx: Ctx, b: Option<Ballot>) -> bool {
            spec_read_admits(state.genesis, ctx.caller) || spec_observe_confirmation(ctx, state.promised, b)
        }

        spec fn spec_ballot_refusal<P>(state: Sigma, b: Ballot, ctx: Ctx) -> Step<P> {
            if !spec_holds(ctx, b) { spec_unchanged(KReply::Unauthorized) }
            else { spec_unchanged(KReply::Fenced { promised: state.promised }) }
        }

        // KK1, KK2, KK11, KK12, KK13, FloorAdmits, OD-SP5. The release-or-quiet
        // check can only replace an admitted Promise with an unchanged refusal.
        spec fn spec_promise<P>(state: Sigma, b: Ballot, release: Option<Option<NodeId>>, ctx: Ctx, len: u64) -> Step<P> {
            if !spec_claim_admits(state.genesis, ctx.caller, b) { spec_unchanged(KReply::Unauthorized) }
            else if !(b.epoch >= spec_epoch_floor(state.genesis)) || !spec_fence_admits(state.promised, b) {
                spec_unchanged(KReply::Fenced { promised: state.promised })
            }
            else if !spec_quiet_admits(state.promised, b, release, ctx.caller.node, ctx.idle_ms, state.genesis.params.quiet_ms) {
                spec_unchanged(KReply::Active { quiet_ms: state.genesis.params.quiet_ms, holder_node: spec_holder(state.promised) })
            } else {
                (Delta::Promise(b),
                 KReply::Promised { synced: state.synced, len, cut: state.cut, floor: state.floor, last_masking: ctx.last_masking }, true)
            }
        }

        spec fn fenced_promise<P>(state: Sigma, b: Ballot, ctx: Ctx, len: u64) -> Step<P> {
            if !spec_claim_admits(state.genesis, ctx.caller, b) { spec_unchanged(KReply::Unauthorized) }
            else if !(b.epoch >= spec_epoch_floor(state.genesis)) || !spec_fence_admits(state.promised, b) {
                spec_unchanged(KReply::Fenced { promised: state.promised })
            }
            else {
                (Delta::Promise(b),
                 KReply::Promised { synced: state.synced, len, cut: state.cut, floor: state.floor, last_masking: ctx.last_masking }, true)
            }
        }

        // KK13. Dropping the release-or-quiet check changes only a refusal
        // that leaves the copy untouched.
        spec fn quiet_erases<P>(state: Sigma, b: Ballot, ctx: Ctx, len: u64, out: Step<P>) -> bool {
            out == fenced_promise(state, b, ctx, len)
                || out == spec_unchanged(KReply::Active {
                    quiet_ms: state.genesis.params.quiet_ms, holder_node: spec_holder(state.promised),
                })
        }

        spec fn spec_live_step<P, L: StepLog<P>>(state: Sigma, log: &L, req: KRequest<P>, ctx: Ctx, out: Step<P>) -> bool {
            match req {
                KRequest::Join { genesis } => out == spec_join(Life::Live(state), log, genesis, ctx),
                KRequest::Promise { b } => {
                    let release = match state.promised { Some(p) => log.release_in(p.epoch), None => None };
                    out == spec_promise(state, b, release, ctx, log.history().len() as u64)
                        && quiet_erases(state, b, ctx, log.history().len() as u64, out)
                        && (out.0 is Promise && state.promised.is_some() ==> state.promised.unwrap().epoch <= b.epoch)
                        && (out.0 is Promise && state.promised.is_some() && state.promised.unwrap().epoch == b.epoch
                            ==> spec_same_ballot(state.promised.unwrap(), b))
                },
                KRequest::Accept { b, start, entries, cut, floor } => {
                    if spec_fetch_admits(state.promised, b, ctx) {
                        spec_accept_step(state, log, b, start, entries@, cut, floor, ctx.below_reserve, out)
                    } else { out == spec_ballot_refusal(state, b, ctx) }
                },
                // KK9. An inconsistent physical view can fail closed with InvalidLink.
                KRequest::Fetch { b, from, max } => {
                    if !spec_fetch_admits(state.promised, b, ctx) { out == spec_ballot_refusal(state, b, ctx) }
                    else {
                        let end = if log.history().len() <= from as int + max as int {
                            log.history().len() as int
                        } else { from as int + max as int };
                        out.0 is None && !out.2 && match out.1 {
                            KReply::Entries { from: actual, entries } => actual == from && entries@ ==
                                if from >= end { Seq::empty() } else { log.history().subrange(from as int, end) },
                            KReply::InvalidLink => true,
                            _ => false,
                        }
                    }
                },
                // KK8, KK10, KK17, KK19.
                KRequest::Trim { b, through } => {
                    if b.tenure != Tenure::Writer { out == spec_unchanged(KReply::Unauthorized) }
                    else if !spec_fetch_admits(state.promised, b, ctx) { out == spec_ballot_refusal(state, b, ctx) }
                    else {
                        match log.prefix_at(state, state.cut, state.floor) {
                            None => out == spec_unchanged(KReply::InvalidLink),
                            Some((prefix, _)) => {
                                if !spec_promised_matches(state.synced, b) || through.0 > prefix.head || through.0 == u64::MAX {
                                    out == spec_unchanged(KReply::Conflict { cut: state.cut })
                                } else {
                                    match out.0 {
                                        Delta::Trim { floor } => out.1 == (KReply::Trimmed { floor }) && !out.2
                                            && floor.0 as int == (if through.0 >= state.floor.0 { through.0 as int + 1 } else { state.floor.0 as int })
                                            && (state.floor.0 as int <= prefix.head + 1 ==> floor.0 as int <= prefix.head + 1),
                                        _ => false,
                                    }
                                }
                            },
                        }
                    }
                },
                KRequest::Observe { b, after_link } => {
                    if !spec_observe_admits(state, ctx, b) { out == spec_unchanged(KReply::Unauthorized) }
                    else {
                        match (log.prefix_at(state, state.cut, state.floor), log.links_after(state.cut, after_link)) {
                            (Some((prefix, bytes)), Some((links, _))) => out.0 is None
                                && out.2 == spec_observe_confirmation(ctx, state.promised, b)
                                && match out.1 {
                                    KReply::Observed { len, cut, floor, promised, synced, ended, retained_bytes, idle_ms,
                                        holder_node, released, released_to, overloaded, last_masking, links: observed, .. } =>
                                        len == log.history().len() && cut == state.cut && floor == state.floor
                                        && promised == state.promised && synced == state.synced
                                        && ended == (log.end_at(state.cut) is Some)
                                        && retained_bytes as int == (if bytes <= u64::MAX { bytes } else { u64::MAX as int })
                                        && idle_ms == ctx.idle_ms && observed@ == links
                                        && holder_node == spec_holder(state.promised) && overloaded == ctx.overloaded
                                        && last_masking == ctx.last_masking
                                        && {
                                            let release = match state.promised { Some(p) => log.release_in(p.epoch), None => None };
                                            released == (release is Some)
                                                && released_to == match release { Some(to) => to, None => None }
                                        },
                                    _ => false,
                                },
                            _ => out == spec_unchanged(KReply::InvalidLink),
                        }
                    }
                },
            }
        }

        pub open spec fn spec_step<R>(join: bool, live: bool, on_join: R, on_live: R, on_gone: R) -> R {
            if join { on_join } else if live { on_live } else { on_gone }
        }

        pub(super) closed spec fn spec_keeper_step<P, L: StepLog<P>>(life: Life, log: &L, req: KRequest<P>, ctx: Ctx, out: Step<P>) -> bool {
            let join = match req {
                KRequest::Join { genesis } => out == spec_join(life, log, genesis, ctx),
                _ => false,
            };
            let live = match life {
                Life::Live(state) => spec_live_step(state, log, req, ctx, out),
                _ => false,
            };
            // KK7 and KK16. Join has precedence over all life-state refusals.
            spec_step(req is Join, life is Live, join, live, out == spec_unchanged(KReply::Gone))
        }
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        requires count <= entries@.len(),
        ensures out@ == entries@.skip(count as int),
    ))]
    fn drop_overlap<T>(mut entries: Vec<T>, count: u64) -> Vec<T> {
        if count == 0 {
            #[cfg(verus_keep_ghost)]
            proof! { assert(entries@.skip(0) =~= entries@); }
            entries
        } else {
            #[cfg(verus_keep_ghost)]
            let len = entries.len();
            #[cfg(verus_keep_ghost)]
            proof_decl! { let ghost original = entries@; }
            #[cfg(verus_keep_ghost)]
            proof! { assert(count <= len); }
            let suffix = entries.split_off(count as usize);
            #[cfg(verus_keep_ghost)]
            proof! { assert(suffix@ =~= original.skip(count as int)); }
            suffix
        }
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        ensures
            out == spec_promise(*state, b, release, *ctx, len) && quiet_erases(*state, b, *ctx, len, out),
            out.2 == spec_promise_admits(state.genesis, state.promised, b, release, *ctx),
            out.2 ==> out.0 == Delta::<P>::Promise(b) && out.1 == (KReply::<P>::Promised {
                synced: state.synced, len, cut: state.cut, floor: state.floor,
            }),
            !out.2 ==> out.0 == Delta::<P>::None,
            out.2 && state.promised.is_some() ==> state.promised.unwrap().epoch <= b.epoch,
            out.2 && state.promised.is_some() && state.promised.unwrap().epoch == b.epoch
                ==> spec_same_ballot(state.promised.unwrap(), b),
    ))]
    fn promise_effect<P>(
        state: &Sigma,
        b: Ballot,
        release: Option<Option<NodeId>>,
        ctx: &Ctx,
        len: u64,
    ) -> Step<P> {
        if let Some(reply) =
            promise_refusal(&state.genesis, state.promised, b, release, ctx)
        {
            return unchanged(reply);
        }
        (
            Delta::Promise(b),
            KReply::Promised {
                synced: state.synced,
                len,
                cut: state.cut,
                floor: state.floor,
                last_masking: ctx.last_masking,
            },
            true,
        )
    }

    /// The `Release` of the tenure `promised` in this keeper's log.
    fn promised_release<P>(state: &Sigma, log: &impl StepLog<P>) -> Option<Option<NodeId>> {
        match state.promised {
            Some(p) => log.release_of(p.epoch),
            None => None,
        }
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
        spec_keeper_step(*life, log, req, ctx, out),
        *life is Gone && !(req is Join) ==> out == (Delta::None, KReply::Gone, false),
    ))]
    pub(super) fn step<P>(
        life: &Life,
        log: &impl StepLog<P>,
        req: KRequest<P>,
        ctx: Ctx,
    ) -> Step<P> {
        let req = match req {
            KRequest::Join { genesis } => return join_case(life, log, genesis, &ctx),
            other => other,
        };
        let Life::Live(state) = life else {
            return unchanged(KReply::Gone);
        };

        match req {
            KRequest::Join { genesis } => join_case(life, log, genesis, &ctx),
            KRequest::Promise { b } => {
                let release = promised_release(state, log);
                promise_effect(state, b, release, &ctx, log.len())
            }
            KRequest::Accept {
                b,
                start,
                entries,
                cut,
                floor,
            } => {
                if let Some(reply) = ballot_refusal(state.promised, b, &ctx) {
                    return unchanged(reply);
                }
                accept(
                    state,
                    log,
                    ctx.stream,
                    b,
                    start,
                    entries,
                    cut,
                    floor,
                    ctx.below_reserve,
                )
            }
            KRequest::Fetch { b, from, max } => {
                if let Some(reply) = ballot_refusal(state.promised, b, &ctx) {
                    return unchanged(reply);
                }
                let end = fetch_end(from, max, log.len());
                let Some(entries) = log.entries(from, end) else {
                    return unchanged(KReply::InvalidLink);
                };
                unchanged(KReply::Entries { from, entries })
            }
            KRequest::Trim { b, through } => {
                if !trim_tenure_allows(b.tenure) {
                    return unchanged(KReply::Unauthorized);
                }
                if let Some(reply) = ballot_refusal(state.promised, b, &ctx) {
                    return unchanged(reply);
                }
                let Some(committed) = log.prefix(state, ctx.stream, state.cut, state.floor) else {
                    return unchanged(KReply::InvalidLink);
                };
                let Some(floor) =
                    trimmed_floor(state.floor, through, committed.head, state.synced, b)
                else {
                    return unchanged(KReply::Conflict { cut: state.cut });
                };
                (Delta::Trim { floor }, KReply::Trimmed { floor }, false)
            }
            KRequest::Observe { b, after_link } => {
                let confirms = observe_activity(b, state.promised, &ctx);
                if !read_admits(&state.genesis, &ctx.caller) && !confirms {
                    return unchanged(KReply::Unauthorized);
                }
                let Some(committed) = log.prefix(state, ctx.stream, state.cut, state.floor) else {
                    return unchanged(KReply::InvalidLink);
                };
                let Some((links, committed_total)) = log.links(state.cut, after_link) else {
                    return unchanged(KReply::InvalidLink);
                };
                let committed_links = committed_total
                    .saturating_sub(after_link.0)
                    .min(links.len() as u64);
                let release = promised_release(state, log);
                (
                    Delta::None,
                    KReply::Observed {
                        len: log.len(),
                        cut: state.cut,
                        floor: state.floor,
                        promised: state.promised,
                        synced: state.synced,
                        ended: committed.ended,
                        retained_bytes: committed.retained_bytes,
                        idle_ms: ctx.idle_ms,
                        holder_node: holder(state.promised),
                        released: release.is_some(),
                        released_to: release.flatten(),
                        overloaded: ctx.overloaded,
                        last_masking: ctx.last_masking,
                        links,
                        committed_links,
                    },
                    confirms,
                )
            }
        }
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == spec_join(*life, log, genesis, *ctx)))]
    fn join_case<P>(
        life: &Life,
        log: &impl StepLog<P>,
        genesis: Genesis,
        ctx: &Ctx,
    ) -> Step<P> {
        if !create_admits_caller(&genesis, &ctx.caller) {
            return unchanged(KReply::Unauthorized);
        }
        match life {
            Life::Gone => unchanged(KReply::Gone),
            Life::Live(state) => match log.committed_end(state.cut) {
                // An `End`ed copy refuses; an `Extend`ed copy answers
                // `Joined` and the caller follows `Observe`'s links.
                Some(size) => unchanged(KReply::Ended { size }),
                None => unchanged(KReply::Joined),
            },
            Life::Absent => {
                if genesis.roster_at.0 < ctx.create_floor.0 {
                    return unchanged(KReply::Expired);
                }
                if !names(&genesis.members, ctx.member()) {
                    return unchanged(KReply::NotMember);
                }
                if !log.genesis_valid(&genesis) || genesis.base.0 == u64::MAX {
                    return unchanged(KReply::InvalidLink);
                }
                // SPEC P1: every genesis has `q_W ≥ Q_cell`, so no genesis can
                // break the premise that closes a displaced holder's Λ view.
                if genesis.params.quiet_ms < ctx.q_cell_ms {
                    return unchanged(KReply::QuietFloor {
                        q_cell_ms: ctx.q_cell_ms,
                    });
                }
                let floor = Lsn(genesis.base.0 + 1);
                (
                    Delta::Join(Sigma {
                        genesis,
                        promised: None,
                        synced: None,
                        cut: 0,
                        floor,
                    }),
                    KReply::Joined,
                    false,
                )
            }
        }
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
        spec_accept_step(*state, log, b, start, entries@, requested_cut, requested_floor, below_reserve, out),
    ))]
    #[allow(clippy::too_many_arguments)] // each argument is a distinct fact of the rule
    fn accept<P>(
        state: &Sigma,
        log: &impl StepLog<P>,
        self_id: StreamId,
        b: Ballot,
        start: u64,
        entries: Vec<Entry<Record<P>>>,
        requested_cut: u64,
        requested_floor: Lsn,
        below_reserve: bool,
    ) -> Step<P> {
        if state.cut > log.len() {
            return unchanged(KReply::InvalidLink);
        }
        let installed = promised_matches(state.synced, b);

        let Some(end) = start.checked_add(entries.len() as u64) else {
            return unchanged(KReply::Conflict { cut: state.cut });
        };
        let Some((stable, overlap_len, new_len)) =
            accept_plan(installed, log.len(), state.cut, start, end)
        else {
            return unchanged(KReply::Conflict { cut: state.cut });
        };
        let floor = Lsn(accepted_floor(state.floor.0, requested_floor.0));
        let cut = accepted_cut(state.cut, requested_cut, new_len);
        let suffix = match log.check_suffix(
            state,
            self_id,
            b,
            start,
            stable,
            overlap_len,
            &entries,
            cut,
            requested_floor,
            floor,
        ) {
            Ok(suffix) => suffix,
            Err(reply) => return unchanged(reply),
        };
        // A learner can import the chosen floor before it installs the ballot.
        // Only an installed Writer can advance the floor on its own ballot.
        if !accept_floor_admits(
            requested_floor,
            floor,
            state.floor,
            suffix.cut_head,
            installed,
            b.tenure,
        ) {
            return unchanged(KReply::InvalidLink);
        }
        let Some(synced) = accepted_vote(state.synced, b, suffix.sealed) else {
            return unchanged(KReply::Conflict { cut: state.cut });
        };
        if !reserve_admits(suffix.adds_record, below_reserve)
            || (suffix.adds_record
                && (suffix.oversized
                    || suffix.retained_bytes > state.genesis.params.quota_bytes as u128))
        {
            return unchanged(KReply::Busy);
        }
        let entries = drop_overlap(entries, overlap_len);
        let activity = !entries.is_empty();
        (
            Delta::Accept {
                start: stable,
                entries,
                synced,
                cut,
                floor,
            },
            KReply::Accepted { len: new_len },
            activity,
        )
    }
}

mod transition {
    use super::rules::{PrefixView, StepLog, SuffixView};
    #[cfg(verus_keep_ghost)]
    use super::rules::{
        admits_record_size, retained_after, retained_in, suffix_entry_ok, suffix_rules,
        suffix_sizes_ok,
    };
    use super::*;
    use journal_history::kernel::authority::{Prefix, genesis_ok};
    #[cfg(verus_keep_ghost)]
    use journal_history::kernel::authority::{prefix_after, spec_extend_prefix};

    pub enum LogEntry<'a, P> {
        Record(&'a Record<P>),
        Link(&'a Link),
    }

    /// Entries are contiguous at zero-based indices. Records at or above the
    /// keeper's floor have a body and are compared on their bytes and their
    /// masking class (CONTRACT §5a). Records below the keeper's floor are
    /// exposed as leaves, whose digest binds both.
    #[cfg(not(verus_keep_ghost))]
    pub trait LogView {
        type Payload: AsRef<[u8]> + Clone + RecordClass;

        fn len(&self) -> u64;
        fn entry_at(&self, index: u64) -> Option<LogEntry<'_, Self::Payload>>;

        fn is_empty(&self) -> bool {
            self.len() == 0
        }

        fn same_payload(&self, index: u64, bytes: &[u8], masking: bool) -> bool {
            matches!(self.entry_at(index), Some(LogEntry::Record(Record::Payload(p)))
                if p.masking_bit() == masking && same_bytes(p.as_ref(), bytes))
        }

        /// Entries below this index are committed records whose leaves were
        /// forgotten after archive confirmation (`forget_leaves`). The view
        /// exposes them as placeholder leaves and links as stored; overlap
        /// below it is committed and never compared.
        fn forgotten(&self) -> u64 {
            0
        }
    }

    #[cfg(verus_keep_ghost)]
    verus! {
        // Payload materialization is supplied by the storage representation.
        pub trait ViewPayload: Sized {
            spec fn bytes(&self) -> Seq<u8>;
            spec fn masking(&self) -> bool;

            fn byte_slice(&self) -> (out: &[u8])
                ensures out@ == self.bytes();
            fn masking_bit(&self) -> (out: bool)
                ensures out == self.masking();
            fn copy_value(&self) -> (out: Self)
                ensures out == *self;
        }

        impl ViewPayload for &[u8] {
            open spec fn bytes(&self) -> Seq<u8> { (*self)@ }
            open spec fn masking(&self) -> bool { false }
            fn byte_slice(&self) -> &[u8] { *self }
            fn masking_bit(&self) -> bool { false }
            fn copy_value(&self) -> Self { *self }
        }

        pub trait LogView {
            type Payload: ViewPayload;

            spec fn history(&self) -> Seq<Entry<Record<Self::Payload>>>;
            spec fn payload_matches(&self, index: u64, bytes: Seq<u8>, masking: bool) -> bool;

            fn len(&self) -> (out: u64)
                ensures out == self.history().len();
            fn entry_at(&self, index: u64) -> (out: Option<LogEntry<'_, Self::Payload>>)
                ensures match out {
                    Some(LogEntry::Record(record)) => index < self.history().len()
                        && self.history()[index as int] == Entry::Record(*record),
                    Some(LogEntry::Link(link)) => index < self.history().len()
                        && self.history()[index as int] == Entry::Link(*link),
                    None => index >= self.history().len(),
                };
            fn same_payload(&self, index: u64, bytes: &[u8], masking: bool) -> (out: bool)
                ensures out == self.payload_matches(index, bytes@, masking);
            fn forgotten(&self) -> (out: u64);
        }
    }

    #[cfg(not(verus_keep_ghost))]
    trait ViewPayload: AsRef<[u8]> + Clone + RecordClass {
        fn byte_slice(&self) -> &[u8] {
            self.as_ref()
        }

        fn copy_value(&self) -> Self {
            self.clone()
        }
    }

    #[cfg(not(verus_keep_ghost))]
    impl<P: AsRef<[u8]> + Clone + RecordClass> ViewPayload for P {}

    #[cfg(verus_keep_ghost)]
    verus! {
        spec fn minimum(a: int, b: int) -> int {
            if a <= b { a } else { b }
        }

        spec fn clipped(n: u64, len: nat) -> int {
            minimum(n as int, len as int)
        }

        spec fn record_size<P: ViewPayload>(entry: Entry<Record<P>>) -> int {
            match entry {
                Entry::Record(Record::Payload(p)) => p.bytes().len() as int,
                _ => 0,
            }
        }

        spec fn prefix_model<P: ViewPayload>(genesis: Genesis, prior: Seq<Entry<Record<P>>>, floor: Lsn)
            -> Option<(PrefixState, int)>
            decreases prior.len(),
        {
            if prior.len() == 0 { Some((spec_prefix(genesis, prior), 0)) }
            else {
                match prefix_model(genesis, prior.drop_last(), floor) {
                    None => None,
                    Some((before, bytes)) => {
                        let entry = prior.last();
                        let next = spec_extend_prefix(before, entry);
                        match entry {
                            Entry::Link(link) => if spec_valid_next(before, link) { Some((next, bytes)) } else { None },
                            Entry::Record(record) => {
                                if before.terminal.is_some() || before.head >= u64::MAX || (next.head >= floor.0 && record is Leaf) {
                                    None
                                } else { Some((next, bytes + if next.head >= floor.0 { record_size(entry) } else { 0 })) }
                            },
                        }
                    },
                }
            }
        }

        proof fn extend_take<T>(log: Seq<T>, i: int)
            requires 0 <= i < log.len(),
            ensures
                log.take(i + 1).drop_last() == log.take(i), log.take(i + 1).last() == log[i],
                log.take(i + 1) == log.take(i).push(log[i]),
        {
            assert(log.take(i + 1).drop_last() =~= log.take(i));
            assert(log.take(i + 1) =~= log.take(i).push(log[i]));
        }

        proof fn prefix_head_fits<P>(genesis: Genesis, prior: Seq<Entry<P>>)
            ensures genesis.base.0 <= spec_prefix(genesis, prior).head <= genesis.base.0 + prior.len(),
            decreases prior.len(),
        {
            reveal_with_fuel(spec_prefix, 2);
            if prior.len() > 0 { prefix_head_fits(genesis, prior.drop_last()); }
        }

        proof fn no_valid_extension<P: ViewPayload>(genesis: Genesis, log: Seq<Entry<Record<P>>>, floor: Lsn, i: int, end: int)
            requires 0 <= i <= end <= log.len(), prefix_model(genesis, log.take(i), floor).is_none(),
            ensures prefix_model(genesis, log.take(end), floor).is_none(),
            decreases end - i,
        {
            if i < end {
                no_valid_extension(genesis, log, floor, i, end - 1);
                extend_take(log, end - 1);
                reveal_with_fuel(prefix_model, 2);
            }
        }

        spec fn end_of<P>(log: Seq<Entry<Record<P>>>) -> Option<Lsn>
            decreases log.len(),
        {
            if log.len() == 0 { None }
            else {
                match end_of(log.drop_last()) {
                    Some(size) => Some(size),
                    None => match log.last() {
                        Entry::Link(link) if link.kind is End => Some(link.at),
                        _ => None,
                    },
                }
            }
        }

        proof fn first_end_persists<P>(log: Seq<Entry<Record<P>>>, i: int, end: int)
            requires 0 <= i <= end <= log.len(), end_of(log.take(i)).is_some(),
            ensures end_of(log.take(end)) == end_of(log.take(i)),
            decreases end - i,
        {
            if i < end {
                first_end_persists(log, i, end - 1);
                extend_take(log, end - 1);
                reveal_with_fuel(end_of, 2);
            }
        }

        spec fn link_entries<P>(log: Seq<Entry<Record<P>>>) -> Seq<Link>
            decreases log.len(),
        {
            if log.len() == 0 { Seq::empty() }
            else {
                let links = link_entries(log.drop_last());
                match log.last() { Entry::Link(link) => links.push(link), _ => links }
            }
        }

        spec fn bounded_u64(value: int) -> u64 {
            if value <= u64::MAX { value as u64 } else { u64::MAX }
        }

        /// The `Release` at `epoch` in `log`, if any.
        pub(super) uninterp spec fn release_model<P>(log: Seq<Entry<Record<P>>>, epoch: u64) -> Option<Option<NodeId>>;
    }

    struct KeeperView<'a, L: ?Sized>(&'a L);

    #[cfg(not(verus_keep_ghost))]
    macro_rules! rust_items {
        ($($item:item)*) => { $($item)* };
    }

    // Keep the executable methods shared while Verus erases the trait specs.
    macro_rules! impl_views {
        ($items:ident, {$($slice_spec:tt)*}, {$($adapter_spec:tt)*}) => {
            $items! {
                impl<P: ViewPayload> LogView for [Entry<Record<P>>] {
                    type Payload = P;

                    $($slice_spec)*

                    fn len(&self) -> u64 {
                        <[Entry<Record<P>>]>::len(self) as u64
                    }

                    fn entry_at(&self, index: u64) -> Option<LogEntry<'_, P>> {
                        if index >= <Self as LogView>::len(self) {
                            return None;
                        }
                        match &self[index as usize] {
                            Entry::Record(record) => Some(LogEntry::Record(record)),
                            Entry::Link(link) => Some(LogEntry::Link(link)),
                        }
                    }

                    fn same_payload(&self, index: u64, bytes: &[u8], masking: bool) -> bool {
                        matches!(self.entry_at(index), Some(LogEntry::Record(Record::Payload(p)))
                            if p.masking_bit() == masking && same_bytes(p.byte_slice(), bytes))
                    }

                    fn forgotten(&self) -> u64 {
                        0
                    }
                }

                impl<L: LogView + ?Sized> StepLog<L::Payload> for KeeperView<'_, L> {
                    $($adapter_spec)*

                    fn len(&self) -> u64 {
                        self.0.len()
                    }

                    fn genesis_valid(&self, genesis: &Genesis) -> bool {
                        genesis_ok(genesis)
                    }

                    fn committed_end(&self, cut: u64) -> Option<Lsn> {
                        committed_end(self.0, cut)
                    }

                    fn prefix(&self, state: &Sigma, self_id: StreamId, end: u64, floor: Lsn) -> Option<PrefixView> {
                        let read = scan(state, self_id, self.0, end, floor)?;
                        Some(PrefixView {
                            head: read.prefix.head,
                            ended: committed_end(self.0, end).is_some(),
                            retained_bytes: cap_bytes(read.bytes),
                        })
                    }

                    fn entries(&self, from: u64, end: u64) -> Option<Vec<Entry<Record<L::Payload>>>> {
                        read_entries(self.0, from, end)
                    }

                    fn links(&self, cut: u64, after_link: LinkIndex) -> Option<(Vec<Link>, u64)> {
                        accepted_links(self.0, cut, after_link)
                    }

                    fn release_of(&self, epoch: u64) -> Option<Option<NodeId>> {
                        release_of(self.0, epoch)
                    }

                    #[allow(clippy::too_many_arguments)] // each argument is a distinct fact of the rule
                    #[allow(clippy::result_large_err)] // a refusal is the kernel reply itself, returned by value
                    fn check_suffix(
                        &self,
                        state: &Sigma,
                        self_id: StreamId,
                        b: Ballot,
                        start: u64,
                        stable: u64,
                        overlap: u64,
                        entries: &[Entry<Record<L::Payload>>],
                        cut: u64,
                        requested_floor: Lsn,
                        floor: Lsn,
                    ) -> Result<SuffixView, KReply<L::Payload>> {
                        check_suffix(
                            state,
                            self_id,
                            self.0,
                            b,
                            start,
                            stable,
                            overlap,
                            entries,
                            cut,
                            requested_floor,
                            floor,
                        )
                    }
                }
            }
        };
    }

    #[cfg(not(verus_keep_ghost))]
    impl_views!(rust_items, {}, {});

    #[cfg(verus_keep_ghost)]
    impl_views!(verus, {
            open spec fn history(&self) -> Seq<Entry<Record<P>>> { self@ }
            open spec fn payload_matches(&self, index: u64, bytes: Seq<u8>, masking: bool) -> bool {
                index < self@.len() && match self@[index as int] {
                    Entry::Record(Record::Payload(p)) => p.bytes() == bytes && p.masking() == masking,
                    _ => false,
                }
            }
    }, {
            closed spec fn history(&self) -> Seq<Entry<Record<L::Payload>>> { self.0.history() }
            closed spec fn payload_measure(&self) -> spec_fn(L::Payload) -> nat { |p: L::Payload| p.bytes().len() }
            closed spec fn end_at(&self, cut: u64) -> Option<Lsn> { end_of(self.0.history().take(clipped(cut, self.0.history().len()))) }
            closed spec fn prefix_at(&self, state: Sigma, end: u64, floor: Lsn) -> Option<(PrefixState, int)> {
                if end > self.0.history().len() { None }
                else { prefix_model(state.genesis, self.0.history().take(end as int), floor) }
            }
            closed spec fn release_in(&self, epoch: u64) -> Option<Option<NodeId>> {
                release_model(self.0.history(), epoch)
            }
            closed spec fn links_after(&self, cut: u64, after_link: LinkIndex) -> Option<(Seq<Link>, int)> {
                let links = link_entries(self.0.history());
                Some((links.skip(if after_link.0 <= links.len() { after_link.0 as int } else { links.len() as int }),
                    link_entries(self.0.history().take(clipped(cut, self.0.history().len()))).len() as int))
            }
    });

    fn links_equal(left: &Link, right: &Link) -> bool {
        left.epoch == right.epoch
            && left.at.0 == right.at.0
            && match (&left.kind, &right.kind) {
                (
                    LinkKind::Seal {
                        proposal: a,
                        tenure: a_tenure,
                    },
                    LinkKind::Seal {
                        proposal: b,
                        tenure: b_tenure,
                    },
                ) => a == b && same_tenure(*a_tenure, *b_tenure),
                (LinkKind::Extend { next: a }, LinkKind::Extend { next: b }) => same_genesis(a, b),
                (LinkKind::End { dispose: a }, LinkKind::End { dispose: b }) => a == b,
                (LinkKind::Release { to: a }, LinkKind::Release { to: b }) => match (a, b) {
                    (None, None) => true,
                    (Some(a), Some(b)) => same_node(*a, *b),
                    _ => false,
                },
                (LinkKind::Config { config: a }, LinkKind::Config { config: b }) => {
                    same_config(a, b)
                }
                _ => false,
            }
    }

    #[cfg_attr(verus_keep_ghost, verifier::external_body)]
    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (*left == *right)))]
    fn same_config(left: &StreamConfig, right: &StreamConfig) -> bool {
        left == right
    }

    #[cfg_attr(verus_keep_ghost, verifier::external_body)]
    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == *config))]
    fn copy_config(config: &StreamConfig) -> StreamConfig {
        *config
    }

    /// Structural genesis equality (successor geneses are compared whole).
    #[cfg_attr(verus_keep_ghost, verifier::external_body)]
    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (*left == *right)))]
    fn same_genesis(left: &Genesis, right: &Genesis) -> bool {
        left == right
    }

    #[cfg_attr(verus_keep_ghost, verifier::external_body)]
    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == *genesis))]
    fn copy_genesis(genesis: &Genesis) -> Genesis {
        genesis.clone()
    }

    fn same_tenure(left: Tenure, right: Tenure) -> bool {
        matches!(
            (left, right),
            (Tenure::Writer, Tenure::Writer) | (Tenure::Custody, Tenure::Custody)
        )
    }

    fn own_seal(link: &Link, b: Ballot) -> bool {
        link.epoch == b.epoch
            && matches!(link.kind, LinkKind::Seal { proposal, tenure } if proposal == b.proposal && same_tenure(tenure, b.tenure))
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
        *life is Gone && !(req is Join) ==> out == (Delta::None, KReply::Gone, false),
    ))]
    pub fn step_from_view<L: LogView + ?Sized>(
        life: &Life,
        log: &L,
        req: KRequest<L::Payload>,
        ctx: Ctx,
    ) -> Step<L::Payload> {
        rules::step(life, &KeeperView(log), req, ctx)
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == end_of(log.history().take(clipped(cut, log.history().len())))))]
    #[allow(clippy::collapsible_if)] // Verus verifies the loop body without let-chains
    fn committed_end(log: &(impl LogView + ?Sized), cut: u64) -> Option<Lsn> {
        let len = log.len();
        let end = cut.min(len);
        let mut i = 0;
        #[cfg_attr(verus_keep_ghost, verus_spec(
            invariant i <= end <= log.history().len(), end == clipped(cut, log.history().len()),
                end_of(log.history().take(i as int)).is_none(),
            decreases end - i,
        ))]
        while i < end {
            #[cfg(verus_keep_ghost)]
            proof! { extend_take(log.history(), i as int); }
            if let Some(LogEntry::Link(link)) = log.entry_at(i) {
                if matches!(link.kind, LinkKind::End { .. }) {
                    #[cfg(verus_keep_ghost)]
                    proof! { first_end_persists(log.history(), i as int + 1, end as int); }
                    return Some(link.at);
                }
            }
            i += 1;
        }
        None
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == *link))]
    fn copy_link(link: &Link) -> Link {
        let kind = match &link.kind {
            LinkKind::Seal { proposal, tenure } => LinkKind::Seal {
                proposal: *proposal,
                tenure: *tenure,
            },
            LinkKind::Extend { next } => LinkKind::Extend {
                next: Box::new(copy_genesis(next)),
            },
            LinkKind::End { dispose } => LinkKind::End { dispose: *dispose },
            LinkKind::Release { to } => LinkKind::Release { to: *to },
            LinkKind::Config { config } => LinkKind::Config {
                config: copy_config(config),
            },
        };
        Link {
            epoch: link.epoch,
            at: link.at,
            kind,
        }
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == *record))]
    fn copy_record<P: ViewPayload>(record: &Record<P>) -> Record<P> {
        match record {
            Record::Payload(payload) => Record::Payload(payload.copy_value()),
            Record::Leaf(leaf) => Record::Leaf(*leaf),
        }
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        requires end <= log.history().len(),
        ensures out is Some, out.unwrap()@ ==
            if from >= end { Seq::empty() } else { log.history().subrange(from as int, end as int) },
    ))]
    fn read_entries<L: LogView + ?Sized>(
        log: &L,
        from: u64,
        end: u64,
    ) -> Option<Vec<Entry<Record<L::Payload>>>> {
        let mut entries = Vec::new();
        let mut i = from;
        #[cfg_attr(verus_keep_ghost, verus_spec(
            invariant end <= log.history().len(), from <= i <= (if from <= end { end } else { from }),
                entries@ == if from >= i { Seq::empty() } else { log.history().subrange(from as int, i as int) },
            decreases end as int - i as int,
        ))]
        while i < end {
            entries.push(match log.entry_at(i)? {
                LogEntry::Record(record) => Entry::Record(copy_record(record)),
                LogEntry::Link(link) => Entry::Link(copy_link(link)),
            });
            i += 1;
            #[cfg(verus_keep_ghost)]
            proof! { assert(entries@ =~= log.history().subrange(from as int, i as int)); }
        }
        Some(entries)
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
        out is Some,
        out.unwrap().0@ == link_entries(log.history()).skip(clipped(after_link.0, link_entries(log.history()).len())),
        out.unwrap().1 == link_entries(log.history().take(clipped(cut, log.history().len()))).len(),
    ))]
    fn accepted_links(
        log: &(impl LogView + ?Sized),
        cut: u64,
        after_link: LinkIndex,
    ) -> Option<(Vec<Link>, u64)> {
        let len = log.len();
        let committed_cut = cut.min(len);
        let mut links = Vec::new();
        let mut link_count = 0;
        let mut committed_links = 0;
        let mut i = 0;
        #[cfg_attr(verus_keep_ghost, verus_spec(
            invariant len == log.history().len(), i <= len, committed_cut == minimum(cut as int, len as int),
                link_count == link_entries(log.history().take(i as int)).len(), link_count <= i,
                committed_links == link_entries(log.history().take(minimum(i as int, committed_cut as int))).len(),
                committed_links <= i,
                links@ == link_entries(log.history().take(i as int)).skip(minimum(after_link.0 as int, link_count as int)),
            decreases len - i,
        ))]
        while i < len {
            #[cfg(verus_keep_ghost)]
            proof! { extend_take(log.history(), i as int); }
            if let LogEntry::Link(link) = log.entry_at(i)? {
                if link_count >= after_link.0 {
                    links.push(copy_link(link));
                }
                link_count += 1;
                if i < committed_cut {
                    committed_links += 1;
                }
            }
            i += 1;
            #[cfg(verus_keep_ghost)]
            proof! {
                let all = link_entries(log.history().take(i as int));
                assert(links@ =~= all.skip(minimum(after_link.0 as int, link_count as int)));
            }
        }
        #[cfg(verus_keep_ghost)]
        proof! {
            assert(log.history().take(i as int) =~= log.history());
            assert(log.history().take(committed_cut as int) =~= log.history().take(clipped(cut, log.history().len())));
        }
        Some((links, committed_links))
    }

    /// The `Release` link the tenure at `epoch` accepted, if any. Links at
    /// `epoch` are accepted only under the ballot promised at `epoch` (a
    /// keeper's promise grows, and equal epochs mean the same ballot), so a
    /// release at the promised epoch is that tenure's own. It counts once
    /// accepted: its sender stopped serving before sending it (R-BREAK-7),
    /// so a claim it admits never overlaps a serving holder.
    #[cfg_attr(verus_keep_ghost, verifier::external_body)]
    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == release_model(log.history(), epoch)))]
    fn release_of(log: &(impl LogView + ?Sized), epoch: u64) -> Option<Option<NodeId>> {
        let len = log.len();
        let mut i = len;
        while i > 0 {
            i -= 1;
            if let Some(LogEntry::Link(link)) = log.entry_at(i) {
                if link.epoch < epoch {
                    return None;
                }
                if let LinkKind::Release { to } = &link.kind
                    && link.epoch == epoch
                {
                    return Some(*to);
                }
            }
        }
        None
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == bounded_u64(bytes as int)))]
    fn cap_bytes(bytes: u128) -> u64 {
        if bytes <= u64::MAX as u128 {
            bytes as u64
        } else {
            u64::MAX
        }
    }

    struct Scan {
        prefix: Prefix,
        bytes: u128,
        tenure: TenureState,
    }

    /// What the tenure in force at the end of a prefix may still append
    /// (OD-SP5, OD-SP11, CONTRACT §10). Every entry is checked against the
    /// tenure of the newest `Seal` before it, so entries a later claimer
    /// adopts are judged by the tenure that wrote them:
    ///
    /// - after a `Release`, nothing until the next `Seal`: a sent release is
    ///   irrevocable;
    /// - a `Custody` tenure appends no record, `Config` or `End`; its
    ///   `Extend` keeps `writer_scope`, `reader_scope`, `params` and
    ///   `durability`, changing only members (and the roster binding);
    /// - only a `Writer` tenure commits `Config` and `End`;
    /// - every `Extend` carries the config in force to its successor, so a
    ///   holder-committed `Config` is the only way the config changes.
    struct TenureState {
        tenure: Option<Tenure>,
        released: bool,
        config: StreamConfig,
    }

    impl TenureState {
        #[cfg_attr(verus_keep_ghost, verifier::external_body)]
        fn from_genesis(genesis: &Genesis) -> Self {
            Self {
                tenure: None,
                released: false,
                config: copy_config(&genesis.config),
            }
        }

        #[cfg_attr(verus_keep_ghost, verifier::external_body)]
        fn push_link(&mut self, link: &Link) {
            match &link.kind {
                LinkKind::Seal { tenure, .. } => {
                    self.tenure = Some(*tenure);
                    self.released = false;
                }
                LinkKind::Release { .. } => self.released = true,
                LinkKind::Config { config } => self.config = copy_config(config),
                LinkKind::Extend { .. } | LinkKind::End { .. } => {}
            }
        }

        fn custody(&self) -> bool {
            matches!(self.tenure, Some(Tenure::Custody))
        }

        fn writer(&self) -> bool {
            matches!(self.tenure, Some(Tenure::Writer))
        }

        #[cfg_attr(verus_keep_ghost, verifier::external_body)]
        fn admits_record(&self) -> bool {
            !self.released && !self.custody()
        }

        #[cfg_attr(verus_keep_ghost, verifier::external_body)]
        fn admits_link(&self, genesis: &Genesis, link: &Link) -> bool {
            match &link.kind {
                LinkKind::Seal { .. } => true,
                LinkKind::Release { .. } => !self.released && self.tenure.is_some(),
                LinkKind::Config { .. } | LinkKind::End { .. } => !self.released && self.writer(),
                LinkKind::Extend { next } => {
                    !self.released
                        && same_config(&next.config, &self.config)
                        && (!self.custody() || keeps_scopes(genesis, next))
                }
            }
        }
    }

    /// A `Custody` extend changes only the members (R-BREAK-4) and their
    /// roster binding: a steward can move a parked log between keepers of
    /// its journal, never hand it to another pool, journal or cell, or
    /// loosen its limits.
    #[cfg_attr(verus_keep_ghost, verifier::external_body)]
    fn keeps_scopes(genesis: &Genesis, next: &Genesis) -> bool {
        next.journal == genesis.journal
            && next.writer_scope == genesis.writer_scope
            && next.reader_scope == genesis.reader_scope
            && next.params == genesis.params
            && next.durability == genesis.durability
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
        match out {
            Some(read) => end <= log.history().len() && read.prefix@ == spec_prefix(state.genesis, log.history().take(end as int))
                && prefix_model(state.genesis, log.history().take(end as int), floor) == Some((read.prefix@, read.bytes as int))
                && read.bytes as int == retained_in(state.genesis, log.history().take(end as int), floor,
                    |p: L::Payload| p.bytes().len())
                && read.prefix.head.0 <= state.genesis.base.0 + end && read.bytes as int <= end as int * 0x1_0000_0000_0000_0000int,
            None => end > log.history().len() || prefix_model(state.genesis, log.history().take(end as int), floor).is_none(),
        },
    ))]
    fn scan<L: LogView + ?Sized>(
        state: &Sigma,
        self_id: StreamId,
        log: &L,
        end: u64,
        floor: Lsn,
    ) -> Option<Scan> {
        if end > log.len() {
            return None;
        }
        // The prefix starts at the segment's base: positions are virtual.
        let mut scan = Scan {
            prefix: Prefix::from_genesis(&state.genesis, self_id),
            bytes: 0,
            tenure: TenureState::from_genesis(&state.genesis),
        };
        let mut i = 0;
        #[cfg(verus_keep_ghost)]
        proof! {
            reveal_with_fuel(retained_in, 2);
            reveal_with_fuel(spec_prefix, 2);
        }
        #[cfg_attr(verus_keep_ghost, verus_spec(
            invariant i <= end <= log.history().len(),
                scan.prefix@ == spec_prefix(state.genesis, log.history().take(i as int)),
                prefix_model(state.genesis, log.history().take(i as int), floor) == Some((scan.prefix@, scan.bytes as int)),
                scan.bytes as int == retained_in(state.genesis, log.history().take(i as int), floor, |p: L::Payload| p.bytes().len()),
                scan.bytes as int <= i as int * 0x1_0000_0000_0000_0000int,
            decreases end - i,
        ))]
        while i < end {
            #[cfg(verus_keep_ghost)]
            proof! {
                extend_take(log.history(), i as int);
                prefix_after(state.genesis, log.history().take(i as int), log.history()[i as int]);
                retained_after(state.genesis, log.history().take(i as int), log.history()[i as int],
                    floor, |p: L::Payload| p.bytes().len());
            }
            #[cfg(verus_keep_ghost)]
            proof_decl! { let ghost prior = log.history().take(i as int + 1); }
            let good = match log.entry_at(i)? {
                LogEntry::Record(record) => {
                    if !scan.prefix.push_record() {
                        false
                    } else if scan.prefix.head.0 >= floor.0 {
                        match record {
                            Record::Payload(bytes) => {
                                scan.bytes += bytes.byte_slice().len() as u128;
                                true
                            }
                            Record::Leaf(_) => false,
                        }
                    } else {
                        true
                    }
                }
                LogEntry::Link(link) => {
                    scan.tenure.push_link(link);
                    scan.prefix.push_link(link)
                }
            };
            if !good {
                #[cfg(verus_keep_ghost)]
                proof! {
                    assert(prefix_model(state.genesis, prior, floor).is_none());
                    no_valid_extension(state.genesis, log.history(), floor, i as int + 1, end as int);
                }
                return None;
            }
            i += 1;
        }
        #[cfg(verus_keep_ghost)]
        proof! { prefix_head_fits(state.genesis, log.history().take(end as int)); }
        Some(scan)
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        requires old(history).bytes as int + u64::MAX <= u128::MAX,
        ensures match out {
            Ok((record, oversized)) => suffix_entry_ok(old(history).prefix@, b, *entry, requested_floor)
                && final(history).prefix@ == spec_extend_prefix(old(history).prefix@, *entry)
                && record == (entry is Record)
                && oversized == !admits_record_size(old(history).prefix@, *entry, floor,
                    state.genesis.params.max_record_bytes, |p: L::Payload| p.bytes().len())
                && final(history).bytes as int == old(history).bytes as int
                    + (if final(history).prefix.head.0 >= floor.0 { record_size(*entry) } else { 0 })
                && final(history).bytes as int <= old(history).bytes as int + u64::MAX,
            Err(reply) => reply is InvalidLink || reply is Ended,
        },
    ))]
    #[allow(clippy::result_large_err)] // a refusal is the kernel reply itself, returned by value
    fn append_entry<L: LogView + ?Sized>(
        history: &mut Scan,
        log: &L,
        state: &Sigma,
        b: Ballot,
        entry: &Entry<Record<L::Payload>>,
        requested_floor: Lsn,
        floor: Lsn,
    ) -> Result<(bool, bool), KReply<L::Payload>> {
        #[cfg(verus_keep_ghost)]
        proof! { reveal(suffix_entry_ok); }
        if !custody_admits(
            matches!(b.tenure, Tenure::Custody),
            history.prefix.epoch == Some(b.epoch),
            matches!(
                entry,
                Entry::Link(Link {
                    kind: LinkKind::Extend { .. } | LinkKind::Release { .. },
                    ..
                })
            ),
        ) {
            return Err(KReply::InvalidLink);
        }
        let admitted = match entry {
            Entry::Record(_) => history.tenure.admits_record(),
            Entry::Link(link) => history.tenure.admits_link(&state.genesis, link),
        };
        if !admitted {
            return Err(KReply::InvalidLink);
        }
        match entry {
            Entry::Record(record) => {
                if !history.prefix.push_record() {
                    return Err(match committed_end(log, state.cut) {
                        Some(size) => KReply::Ended { size },
                        None => KReply::InvalidLink,
                    });
                }
                match record {
                    Record::Leaf(_) if history.prefix.head.0 < requested_floor.0 => {
                        Ok((true, false))
                    }
                    Record::Payload(payload) if history.prefix.head.0 >= requested_floor.0 => {
                        if history.prefix.head.0 >= floor.0 {
                            let bytes = payload.byte_slice().len() as u64;
                            history.bytes += u128::from(bytes);
                            Ok((
                                true,
                                bytes > u64::from(state.genesis.params.max_record_bytes),
                            ))
                        } else {
                            Ok((true, false))
                        }
                    }
                    _ => Err(KReply::InvalidLink),
                }
            }
            Entry::Link(link) => {
                let wrong_seal = link.epoch == b.epoch
                    && matches!(link.kind, LinkKind::Seal { .. })
                    && !own_seal(link, b);
                if link.epoch > b.epoch || wrong_seal || !history.prefix.push_link(link) {
                    return Err(KReply::InvalidLink);
                }
                history.tenure.push_link(link);
                Ok((false, false))
            }
        }
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        requires overlap_len <= entries@.len(), start <= stable <= log.history().len(),
            start as int + overlap_len <= stable, stable as int + entries@.len() - overlap_len <= u64::MAX,
            cut <= stable as int + entries@.len() - overlap_len,
        ensures
            out matches Ok(suffix) ==> suffix.cut_head.0 == spec_prefix(state.genesis,
                (log.history().take(stable as int) + entries@.skip(overlap_len as int)).take(cut as int)).head,
            out matches Ok(suffix) ==> suffix.sealed == (spec_prefix(state.genesis,
                log.history().take(stable as int) + entries@.skip(overlap_len as int)).epoch == Some(b.epoch)),
            out matches Ok(suffix) ==> suffix.adds_record ==
                (exists|i: int| overlap_len <= i < entries@.len() && (#[trigger] entries@[i]) is Record),
            out is Ok ==> suffix_rules(state.genesis, log.history(), b, stable, entries@.skip(overlap_len as int), requested_floor),
            out matches Ok(suffix) ==> suffix.retained_bytes == retained_in(state.genesis,
                log.history().take(stable as int) + entries@.skip(overlap_len as int), floor, |p: L::Payload| p.bytes().len()),
            out matches Ok(suffix) && !suffix.oversized ==> suffix_sizes_ok(state.genesis,
                log.history().take(stable as int), entries@.skip(overlap_len as int), floor, |p: L::Payload| p.bytes().len()),
            out matches Err(reply) ==> reply is Conflict || reply is InvalidLink || reply is Ended || reply is Trimmed,
    ))]
    #[allow(clippy::too_many_arguments)] // each argument is a distinct fact of the rule
    #[allow(clippy::result_large_err)] // a refusal is the kernel reply itself, returned by value
    fn check_suffix<L: LogView + ?Sized>(
        state: &Sigma,
        self_id: StreamId,
        log: &L,
        b: Ballot,
        start: u64,
        stable: u64,
        overlap_len: u64,
        entries: &[Entry<Record<L::Payload>>],
        cut: u64,
        requested_floor: Lsn,
        floor: Lsn,
    ) -> Result<SuffixView, KReply<L::Payload>> {
        let Some(mut history) = scan(state, self_id, log, stable, floor) else {
            return Err(KReply::InvalidLink);
        };
        let Some(overlap_prefix) = scan(state, self_id, log, start, floor) else {
            return Err(KReply::InvalidLink);
        };
        let mut overlap = overlap_prefix.prefix.head;
        let entry_count = entries.len();
        let overlap_len = overlap_len as usize;
        let forgotten = log.forgotten();
        let mut offset = 0;
        #[cfg_attr(verus_keep_ghost, verus_spec(
            invariant offset <= overlap_len <= entries@.len(), start as int + overlap_len <= stable,
                overlap.0 as int <= state.genesis.base.0 as int + start as int + offset,
            decreases overlap_len - offset,
        ))]
        while offset < overlap_len {
            let entry = &entries[offset];
            let i = start + offset as u64;
            match (entry, log.entry_at(i)) {
                (Entry::Link(next), Some(LogEntry::Link(old))) if links_equal(next, old) => {}
                (Entry::Record(record), Some(LogEntry::Record(old))) => {
                    overlap.0 += 1;
                    match record {
                        Record::Leaf(next) if overlap.0 < requested_floor.0 => {
                            // A forgotten leaf is committed and archived:
                            // there is nothing left to compare.
                            if let (Record::Leaf(old), false) = (old, i < forgotten)
                                && !same_identity(next, old)
                            {
                                return Err(KReply::Conflict { cut: state.cut });
                            }
                        }
                        Record::Payload(next) if overlap.0 >= requested_floor.0 => {
                            if overlap.0 < state.floor.0 {
                                return Err(KReply::Trimmed { floor: state.floor });
                            }
                            // A retry must carry the same bytes and the same
                            // masking class (CONTRACT §5a); either differing
                            // is a conflict, as in the spec model.
                            if !log.same_payload(i, next.byte_slice(), next.masking_bit()) {
                                return Err(KReply::Conflict { cut: state.cut });
                            }
                        }
                        _ => return Err(KReply::InvalidLink),
                    }
                }
                _ => return Err(KReply::Conflict { cut: state.cut }),
            }
            offset += 1;
        }

        let mut cut_head = if cut < stable {
            let Some(committed) = scan(state, self_id, log, cut, floor) else {
                return Err(KReply::InvalidLink);
            };
            committed.prefix.head
        } else {
            history.prefix.head
        };
        let mut adds_record = false;
        let mut oversized = false;
        #[cfg(verus_keep_ghost)]
        proof_decl! {
            let ghost kept = log.history().take(stable as int);
            let ghost supplied = entries@.skip(overlap_len as int);
            let ghost next_log = kept + supplied;
        }
        #[cfg(verus_keep_ghost)]
        proof! {
            assert(supplied.len() == entries@.len() - overlap_len);
            assert(next_log.take(stable as int) =~= kept);
            if cut < stable {
                assert(next_log.take(cut as int) =~= log.history().take(cut as int));
            }
        }
        #[cfg_attr(verus_keep_ghost, verus_spec(
            invariant overlap_len <= offset <= entry_count, entry_count == entries@.len(),
                supplied == entries@.skip(overlap_len as int), next_log == kept + supplied,
                supplied.len() == entries@.len() - overlap_len, kept.len() == stable,
                next_log.len() == stable as int + supplied.len(), next_log.len() <= u64::MAX,
                cut <= next_log.len(),
                history.prefix@ == spec_prefix(state.genesis, next_log.take(stable as int + offset - overlap_len)),
                history.bytes as int <= (stable as int + offset - overlap_len) * 0x1_0000_0000_0000_0000int,
                history.bytes as int == retained_in(state.genesis, next_log.take(stable as int + offset - overlap_len),
                    floor, |p: L::Payload| p.bytes().len()),
                !oversized ==> forall|i: int| 0 <= i < offset - overlap_len ==>
                    admits_record_size(spec_prefix(state.genesis, next_log.take(stable as int + i)),
                        #[trigger] supplied[i], floor, state.genesis.params.max_record_bytes, |p: L::Payload| p.bytes().len()),
                cut_head.0 == spec_prefix(state.genesis, next_log.take(minimum(stable as int + offset - overlap_len, cut as int))).head,
                adds_record == (exists|i: int| overlap_len <= i < offset && (#[trigger] entries@[i]) is Record),
                forall|i: int| 0 <= i < offset - overlap_len ==>
                    suffix_entry_ok(spec_prefix(state.genesis, next_log.take(stable as int + i)), b, #[trigger] supplied[i], requested_floor),
            decreases entries@.len() - offset,
        ))]
        while offset < entry_count {
            let entry = &entries[offset];
            let index = stable + (offset - overlap_len) as u64;
            #[cfg(verus_keep_ghost)]
            proof! {
                let i = offset as int - overlap_len as int;
                assert(0 <= i < supplied.len());
                assert(index as int == stable as int + i);
                assert(supplied[i] == *entry);
                assert(next_log[index as int] == *entry);
                extend_take(next_log, index as int);
                prefix_after(state.genesis, next_log.take(index as int), *entry);
                retained_after(state.genesis, next_log.take(index as int), *entry,
                    floor, |p: L::Payload| p.bytes().len());
            }
            let (record, too_large) =
                append_entry(&mut history, log, state, b, entry, requested_floor, floor)?;
            adds_record |= record;
            oversized |= too_large;
            if index < cut {
                cut_head = history.prefix.head;
            }
            offset += 1;
        }
        #[cfg(verus_keep_ghost)]
        proof! {
            assert(next_log.take(next_log.len() as int) =~= next_log);
            assert forall|i: int| 0 <= i < supplied.len() implies
                suffix_entry_ok(spec_prefix(state.genesis, kept + supplied.take(i)), b, #[trigger] supplied[i], requested_floor) by {
                assert(next_log.take(stable as int + i) =~= kept + supplied.take(i));
            }
            if !oversized {
                reveal(suffix_sizes_ok);
                assert forall|i: int| 0 <= i < supplied.len() implies
                    admits_record_size(spec_prefix(state.genesis, kept + supplied.take(i)), #[trigger] supplied[i],
                        floor, state.genesis.params.max_record_bytes, |p: L::Payload| p.bytes().len()) by {
                    assert(next_log.take(stable as int + i) =~= kept + supplied.take(i));
                }
            }
        }

        Ok(SuffixView {
            cut_head,
            sealed: history.prefix.epoch == Some(b.epoch),
            adds_record,
            oversized,
            retained_bytes: history.bytes,
        })
    }

    /// The committed terminal in `log[..cut]`: its virtual position and
    /// whether it is `End`.
    #[cfg(not(verus_keep_ghost))]
    fn committed_terminal<L: LogView + ?Sized>(log: &L, cut: u64) -> Option<(Lsn, bool)> {
        let end = cut.min(log.len());
        let mut i = 0;
        while i < end {
            if let Some(LogEntry::Link(link)) = log.entry_at(i) {
                match link.kind {
                    LinkKind::End { .. } => return Some((link.at, true)),
                    LinkKind::Extend { .. } => return Some((link.at, false)),
                    LinkKind::Seal { .. } | LinkKind::Release { .. } | LinkKind::Config { .. } => {}
                }
            }
            i += 1;
        }
        None
    }

    /// `forget_segment(s)` (annex 2 §2.3, README §B.4, IMPLEMENTATION §4.2):
    /// `roster_at < create_floor` and either the orphan rule, or an ended
    /// segment that is fully trimmed (`floor > base + size`), whose links,
    /// leaves and terminal are confirmed in the archive, whose successor is
    /// on the chain (unless it `End`s the log), and above which a witnessed
    /// hint exists. The facts are gathered by the keeper shell itself (I8).
    #[cfg(not(verus_keep_ghost))]
    pub fn forget_segment_admits<L: LogView + ?Sized>(
        s: &Sigma,
        log: &L,
        create_floor: Lsn,
        facts: &ForgetFacts,
    ) -> bool {
        if s.genesis.roster_at >= create_floor {
            return false;
        }
        if facts.orphaned {
            return true;
        }
        let Some((end, ended)) = committed_terminal(log, s.cut) else {
            return false;
        };
        // A disposed log has no archive left to confirm against: its
        // `End{dispose: true}` grant has matured and every object is gone.
        if ended && facts.disposed {
            return true;
        }
        s.floor.0 > end.0
            && facts.archived_terminal
            && facts.archived >= end
            && (ended || facts.successor_on_chain)
            && facts.hint_above
    }
}
