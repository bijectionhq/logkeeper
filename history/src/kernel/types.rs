//! Shared kernel values for segments of a virtual log
//! (`docs/endgame/2-log-segments-and-keeper-pool.md` §2.1, read through
//! SPEC §16.2; `docs/endgame/IMPLEMENTATION.md` §1).

use crate::{KeeperId, Lsn, StreamId};

pub use journal_contract::next::{
    CellId, Durability, ForkBasis, JournalId, KeyDigest, NodeId, PoolId, Scope, ShareKey,
    StreamConfig, Tenure,
};

/// Fixed-width caller identity supplied by the transport: the SHA-256 of the
/// authenticated peer certificate's SubjectPublicKeyInfo.
pub type IdentityId = KeyDigest;

/// `Q_cell`: the floor on every genesis's `q_W` (`params.quiet_ms`), in
/// milliseconds (SPEC P1, OD-SP5). A cell constant. The deploy gate checks
/// `Q_CELL_MS ≥ Λ/(1−ρ)`, so no genesis can break the premise that closes a
/// displaced holder's Λ view (G16.5). Keepers refuse a genesis below it, and
/// every extend keeps `params`, so no later segment can lower it.
pub const Q_CELL_MS: u64 = 10_000;

/// Voters of a data journal's segments: one per zone (OD-SP4).
pub const DATA_VOTERS: u8 = 3;
/// Voters of the region anchor journal's segments, laid out 2/2/1 (OD-SP4).
pub const ANCHOR_VOTERS: u8 = 5;

/// A session's fence. Compare `epoch` for precedence and the whole ballot
/// for equality. Distinct ballots at an equal epoch fence each other.
///
/// `identity` is the tenure key: the key digest of the node that claimed.
/// A keeper admits a ballot only from a peer whose transport key digest
/// equals it, and admits writer requests for a promised ballot only from
/// that same key (SPEC §10.3).
///
/// `node` is `holder_node`: the node id from the claimer's certificate,
/// recorded by keepers at the promise next to the tenure key and reported by
/// `head_lin` (SPEC P1). A keeper admits a ballot only if it equals the
/// caller's certificate node. It decides nothing: it lets an activator
/// redirect to the true holder (R-BREAK-6).
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq, Hash))]
pub struct Ballot {
    pub epoch: u64,
    pub identity: IdentityId,
    pub node: NodeId,
    pub proposal: u128,
    pub tenure: Tenure,
}

/// The role a certificate names. Only the transport sets it, from the
/// authenticated certificate.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq, Hash))]
pub enum Role {
    /// A database node or worker: may claim Writer tenures in its scope and
    /// read in its scope.
    Node,
    /// The LK reconciler (SPEC OD-SP11, narrowed from the pool manager and
    /// custodian role): claims `Custody` tenures on any segment whose
    /// genesis lies in its cell; under them it may seal, extend onto new
    /// members with scopes, journal, params, durability and config kept, and
    /// release, never append data, change config or end. As its journal's
    /// `roster` class it also writes that journal's own log, raises keeper
    /// floors and requests forgetting.
    Steward,
    /// A repairer or archive peer: may read any segment and its history.
    Repairer,
    /// Another keeper: may read history for archive confirmation and
    /// chain observation.
    Keeper,
}

/// The authenticated peer of one request, derived from its mTLS session.
#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq, Hash))]
pub struct Caller {
    pub key: KeyDigest,
    /// The node id the certificate names (`urn:logkeeper:node:<uuid>`).
    pub node: NodeId,
    pub role: Role,
    /// The cell and pool the certificate names.
    pub scope: Scope,
    /// The journal a `Steward` certificate serves; `None` for other roles.
    pub journal: Option<JournalId>,
}

/// The immutable per-segment limits agreed by its members.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq, Hash))]
pub struct Params {
    pub n: u8,
    pub quiet_ms: u64,
    pub quota_bytes: u64,
    pub max_record_bytes: u32,
    pub max_batch_bytes: u32,
}

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq, Hash))]
pub struct Member {
    pub keeper: KeeperId,
    pub key: [u8; 32],
}

pub type Zone = String;

/// Slot order is part of the ensemble. Each slot carries its bound zone.
pub type Ensemble = Vec<(Member, Zone)>;

/// A successor segment's binding to its predecessor. Checked syntactically
/// by `extend_ok` against the predecessor's `Extend` link.
#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq, Hash))]
pub struct Prev {
    /// The virtual log's id (the root genesis digest, `Genesis::log_id`).
    pub log: StreamId,
    /// The predecessor segment.
    pub stream: StreamId,
    /// The predecessor's virtual end: this segment's `base`.
    pub base: Lsn,
    /// The epoch of the predecessor's `Extend` link. Every promise on this
    /// segment needs `b.epoch >= epoch_floor`.
    pub epoch_floor: u64,
    /// The virtual log's `last_masking` at this segment's `base` (CONTRACT
    /// §5a): the highest position `<= base` whose record has the masking
    /// bit, as the extending holder knew it. A keeper of this segment starts
    /// its own `last_masking` from it, so trim and forget never lower it.
    /// At most `base`.
    pub masking_base: Lsn,
    /// The predecessor's members with zones, for backward navigation.
    pub ensemble: Ensemble,
    /// The predecessor's writer scope. A cross-scope extend's mover lies in
    /// it, so this segment's keepers admit its `Join` and its promise at
    /// exactly `epoch_floor` (CONTRACT §4: extend, release, then the target
    /// claims).
    pub writer_scope: Scope,
}

/// A segment's genesis. `StreamId(segment) = SHA-256(bytes)[..16]`.
///
/// The first segment has `prev = None` and `base = 0`; its `journal`,
/// `nonce`, scopes, limits, durability, config and fork are the log's root
/// (`journal_contract::Genesis`), whose digest is the log id.
#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq, Hash))]
pub struct Genesis {
    /// The journal whose roster binds `members`.
    pub journal: JournalId,
    /// Unique per segment. The first segment's nonce is the log's.
    pub nonce: u128,
    pub roster_at: Lsn,
    pub params: Params,
    pub members: Ensemble,
    /// Virtual position of the segment's first record minus one.
    pub base: Lsn,
    pub prev: Option<Prev>,
    /// Who may claim Writer tenures (and so append, trim, extend and end).
    pub writer_scope: Scope,
    /// Who may read, in addition to `writer_scope`.
    pub reader_scope: Scope,
    pub durability: Durability,
    /// `{share, read_fanout}` in force at the segment's start: the root's
    /// for the first segment, else the config in force at the
    /// predecessor's `Extend` (genesis config folded with its `Config`
    /// links). Install never reads the table for it (R-COMPLETENESS-12).
    pub config: StreamConfig,
    /// The log's fork basis (SPEC §5.7): the root's for the first segment,
    /// and the predecessor's, unchanged, for every later one (`extend_ok`).
    /// Keepers check only its shape (`authority::fork_ok`).
    pub fork: Option<ForkBasis>,
}

#[cfg(not(verus_keep_ghost))]
impl Genesis {
    /// The log's root genesis, for the first segment only.
    pub fn root(&self) -> Option<journal_contract::Genesis> {
        self.prev.is_none().then(|| {
            journal_contract::Genesis::new(
                self.journal,
                journal_contract::GenesisSpec {
                    nonce: self.nonce,
                    writer_scope: self.writer_scope.clone(),
                    reader_scope: self.reader_scope.clone(),
                    quota_bytes: self.params.quota_bytes,
                    quiet_ms: self.params.quiet_ms,
                    max_record_bytes: self.params.max_record_bytes,
                    max_batch_bytes: self.params.max_batch_bytes,
                    durability: self.durability,
                    config: self.config,
                    fork: self.fork,
                },
            )
        })
    }

    /// The virtual log this segment belongs to.
    pub fn log_id(&self) -> StreamId {
        match &self.prev {
            Some(prev) => prev.log,
            None => self
                .root()
                .expect("a first segment has a root")
                .stream_id(),
        }
    }

    /// The log's `last_masking` at this segment's base (CONTRACT §5a): 0
    /// for the first segment.
    pub fn masking_base(&self) -> Lsn {
        self.prev.as_ref().map_or(Lsn(0), |prev| prev.masking_base)
    }

    /// `epoch_floor(g)`: 0 for the first segment.
    pub fn epoch_floor(&self) -> u64 {
        self.prev.as_ref().map_or(0, |prev| prev.epoch_floor)
    }

    /// Whether `caller` is inside `scope`.
    pub fn in_scope(caller: &Caller, scope: &Scope) -> bool {
        caller.scope == *scope
    }

    /// Whether `caller` is a steward of `scope`'s cell.
    pub fn in_cell(caller: &Caller, scope: &Scope) -> bool {
        matches!(caller.role, Role::Steward) && caller.scope.cell == scope.cell
    }

    /// Whether `caller` is the steward of this segment's journal, writing
    /// that journal's own log, whose writer scope is the anchor's.
    fn journal_steward(&self, caller: &Caller) -> bool {
        matches!(caller.role, Role::Steward)
            && caller.journal == Some(self.journal)
            && Self::in_scope(caller, &self.writer_scope)
    }

    /// Scope admission for a promise of `b` (SPEC P1 L1, OD-SP1, OD-SP11).
    /// Always `b.identity == caller.key` and `b.node == caller.node`.
    /// - Writer: a node in `writer_scope`, or the predecessor's mover at
    ///   exactly `epoch_floor`; or the journal's steward on its own log.
    /// - Custody: a steward of the genesis cell.
    ///
    /// The tenure part of claim admission (released, or quiet for `q_W`)
    /// is [`crate::kernel::authority::tenure_admits`].
    pub fn admits_claim(&self, caller: &Caller, b: &Ballot) -> bool {
        if b.identity != caller.key || b.node != caller.node {
            return false;
        }
        match (b.tenure, caller.role) {
            (Tenure::Writer, Role::Node) => {
                Self::in_scope(caller, &self.writer_scope)
                    || self.prev.as_ref().is_some_and(|prev| {
                        b.epoch == prev.epoch_floor && Self::in_scope(caller, &prev.writer_scope)
                    })
            }
            (Tenure::Writer, Role::Steward) => self.journal_steward(caller),
            (Tenure::Custody, Role::Steward) => Self::in_cell(caller, &self.writer_scope),
            _ => false,
        }
    }

    /// Join admission: whoever may claim the first ballot on this segment.
    /// A custody extend keeps scopes, so its successor lies in the steward's
    /// cell.
    pub fn admits_create(&self, caller: &Caller) -> bool {
        match caller.role {
            Role::Node => {
                Self::in_scope(caller, &self.writer_scope)
                    || self
                        .prev
                        .as_ref()
                        .is_some_and(|prev| Self::in_scope(caller, &prev.writer_scope))
            }
            Role::Steward => {
                Self::in_cell(caller, &self.writer_scope) || self.journal_steward(caller)
            }
            Role::Repairer | Role::Keeper => false,
        }
    }

    /// Read admission: `writer_scope ∪ reader_scope`, a steward of the
    /// genesis cell or of this journal, a repairer or a keeper.
    pub fn admits_read(&self, caller: &Caller) -> bool {
        match caller.role {
            Role::Node => {
                Self::in_scope(caller, &self.writer_scope)
                    || Self::in_scope(caller, &self.reader_scope)
            }
            Role::Steward => {
                Self::in_cell(caller, &self.writer_scope) || caller.journal == Some(self.journal)
            }
            Role::Repairer | Role::Keeper => true,
        }
    }
}

/// An authority entry at the record head. The history envelope supplies the
/// stream, link index, and previous digest when encoding the chain.
/// `at` is virtual; link indices are per segment.
#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq, Hash))]
pub struct Link {
    pub epoch: u64,
    pub at: Lsn,
    pub kind: LinkKind,
}

#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq, Hash))]
pub enum LinkKind {
    /// Opens a tenure: raises the epoch and clears any release.
    Seal {
        proposal: u128,
        tenure: Tenure,
    },
    /// The tenure's own end (SPEC P1, OD-SP5), under either tenure kind.
    /// Irrevocable: nothing but a `Seal` at a higher epoch follows it. Once
    /// a keeper holds it, a claim addressed to `to` (or to anyone, when
    /// `to` is `None`) is admitted without waiting for `q_W`.
    Release {
        to: Option<NodeId>,
    },
    /// A holder-committed change of `{share, read_fanout}` (SPEC P4,
    /// R-COMPLETENESS-12). Writer tenures only.
    Config {
        config: StreamConfig,
    },
    /// Terminal: the virtual log continues on `next`, whose `prev` binds this
    /// segment, this link's `at` and `epoch`, and this segment's members.
    /// `next` carries the config in force. Under a Custody tenure `next`
    /// also keeps the journal and both scopes: only members change.
    Extend {
        next: Box<Genesis>,
    },
    /// Terminal: the log is over. Writer tenures only. `dispose` is the
    /// final tenure's deletion grant for the incarnation (SPEC 5.8,
    /// OD-SP15).
    End {
        dispose: bool,
    },
}

/// One position in the keeper log. Only records consume a record position.
#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq, Hash))]
pub enum Entry<Payload> {
    Record(Payload),
    Link(Link),
}

/// Keeper-local actions outside `step`. Each is a durable WAL entry, never a
/// `lose` (annex 2 §2.3, README §B.4).
#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq, Hash))]
pub enum Maintenance {
    /// Replace leaves below `through` by the segment tree's frontier at
    /// `through`. Needs `through <= min(floor, confirmed archive cut)`.
    ForgetLeaves { stream: StreamId, through: Lsn },
    /// `Life := Absent` for a whole segment; see [`ForgetFacts`].
    ForgetSegment { stream: StreamId },
    /// `create_floor := max(create_floor, to)`. Always safe: it only refuses
    /// later creates.
    RaiseCreateFloor { to: Lsn },
}

/// Evidence the keeper shell gathers before a forget. The kernel decides
/// admissibility from these facts and its own `σ` alone.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq, Hash))]
pub struct ForgetFacts {
    /// The highest virtual position this keeper confirmed in the archive by
    /// comparing archived bytes with its own committed bytes (EA3′).
    pub archived: Lsn,
    /// The archive also holds the segment's links, leaves and terminal.
    pub archived_terminal: bool,
    /// The successor named by the committed `Extend` is `on_chain`.
    pub successor_on_chain: bool,
    /// Some witnessed hint object under the log's prefix has
    /// `base > base(s) + size(s)`.
    pub hint_above: bool,
    /// `orphaned` holds on the predecessor's committed links.
    pub orphaned: bool,
    /// The segment's committed terminal is `End{dispose: true}` and the
    /// archive collector has deleted every object of the log (SPEC §5.8):
    /// nothing is left for this keeper's copy to back.
    pub disposed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_epoch_does_not_identify_a_ballot() {
        let b = Ballot {
            epoch: 1,
            identity: [2; 32],
            node: NodeId(5),
            proposal: 3,
            tenure: Tenure::Writer,
        };
        assert_ne!(
            b,
            Ballot {
                identity: [4; 32],
                ..b
            }
        );
        assert_ne!(b, Ballot { proposal: 4, ..b });
        assert_ne!(
            b,
            Ballot {
                node: NodeId(6),
                ..b
            }
        );
        assert_ne!(
            b,
            Ballot {
                tenure: Tenure::Custody,
                ..b
            }
        );
    }
}
