#![allow(unexpected_cfgs)]

//! Shared kernel values for segments of a virtual log
//! (`docs/endgame/2-log-segments-and-keeper-pool.md` §2.1, read through
//! SPEC §16.2; `docs/endgame/IMPLEMENTATION.md` §1).

use crate::{KeeperId, Lsn, StreamId};

pub use journal_contract::next::{
    CellId, Durability, Guard, JournalId, KeyDigest, PoolId, Scope, Tenure,
};

/// Fixed-width caller identity supplied by the transport: the SHA-256 of the
/// authenticated peer certificate's SubjectPublicKeyInfo.
pub type IdentityId = KeyDigest;

/// Minimum custody quiet period, in milliseconds.
pub const QUIET_MIN_MS: u64 = 10_000;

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
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq, Hash))]
pub struct Ballot {
    pub epoch: u64,
    pub identity: IdentityId,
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
    /// A journal's pool manager and custodian: may claim Custody tenures on
    /// that journal's segments, raise keeper floors, and request forgetting.
    Pool,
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
    pub role: Role,
    /// The cell and pool the certificate names.
    pub scope: Scope,
    /// The journal a `Pool` certificate serves; `None` for other roles.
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
/// `nonce`, scopes, limits and durability are the log's root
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

    /// `epoch_floor(g)`: 0 for the first segment.
    pub fn epoch_floor(&self) -> u64 {
        self.prev.as_ref().map_or(0, |prev| prev.epoch_floor)
    }

    /// Whether `caller` is inside `scope`.
    pub fn in_scope(caller: &Caller, scope: &Scope) -> bool {
        caller.scope == *scope
    }

    /// Writer admission for a promise of `b` (SPEC §10.3, OD-SP1): a node in
    /// `writer_scope`, or the predecessor's mover at exactly `epoch_floor`;
    /// a Custody ballot from this journal's pool. Always `b.identity ==
    /// caller.key`.
    pub fn admits_claim(&self, caller: &Caller, b: &Ballot) -> bool {
        if b.identity != caller.key {
            return false;
        }
        match (b.tenure, caller.role) {
            (Tenure::Writer, Role::Node) => {
                Self::in_scope(caller, &self.writer_scope)
                    || self.prev.as_ref().is_some_and(|prev| {
                        b.epoch == prev.epoch_floor && Self::in_scope(caller, &prev.writer_scope)
                    })
            }
            // The journal's pool writes its own journal log (roster
            // records), whose writer scope is the pool's (the anchor's).
            (Tenure::Writer, Role::Pool) => {
                caller.journal == Some(self.journal) && Self::in_scope(caller, &self.writer_scope)
            }
            (Tenure::Custody, Role::Pool) => caller.journal == Some(self.journal),
            _ => false,
        }
    }

    /// Join admission: whoever may claim the first ballot on this segment.
    pub fn admits_create(&self, caller: &Caller) -> bool {
        match caller.role {
            Role::Node => {
                Self::in_scope(caller, &self.writer_scope)
                    || self
                        .prev
                        .as_ref()
                        .is_some_and(|prev| Self::in_scope(caller, &prev.writer_scope))
            }
            Role::Pool => caller.journal == Some(self.journal),
            Role::Repairer | Role::Keeper => false,
        }
    }

    /// Read admission: `writer_scope ∪ reader_scope`, or a repairer, keeper
    /// or this journal's pool.
    pub fn admits_read(&self, caller: &Caller) -> bool {
        match caller.role {
            Role::Node => {
                Self::in_scope(caller, &self.writer_scope)
                    || Self::in_scope(caller, &self.reader_scope)
            }
            Role::Pool => caller.journal == Some(self.journal),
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
    Seal {
        proposal: u128,
        tenure: Tenure,
    },
    /// Terminal: the virtual log continues on `next`, whose `prev` binds this
    /// segment, this link's `at` and `epoch`, and this segment's members.
    Extend {
        next: Box<Genesis>,
    },
    /// Terminal: the log is over.
    End,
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_epoch_does_not_identify_a_ballot() {
        let b = Ballot {
            epoch: 1,
            identity: [2; 32],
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
                tenure: Tenure::Custody,
                ..b
            }
        );
    }
}
