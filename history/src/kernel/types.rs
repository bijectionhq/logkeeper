#![allow(unexpected_cfgs)]

use crate::{JournalId, KeeperId, Lsn};

pub use journal_contract::next::{Guard, Tenure};

/// Fixed-width caller identity supplied by the transport.
pub type IdentityId = [u8; 32];

/// Minimum custody quiet period, in milliseconds.
pub const QUIET_MIN_MS: u64 = 10_000;

/// A session's fence. Compare `epoch` for precedence and the whole ballot
/// for equality. Distinct ballots at an equal epoch fence each other.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq, Hash))]
pub struct Ballot {
    pub epoch: u64,
    pub identity: IdentityId,
    pub proposal: u128,
    pub tenure: Tenure,
}

/// The immutable per-stream limits agreed by its members.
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

#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq, Hash))]
pub struct Genesis {
    pub journal: JournalId,
    pub creator: IdentityId,
    pub nonce: u128,
    pub roster_at: Lsn,
    pub params: Params,
    pub members: Ensemble,
}

/// An authority entry at the record head. The history envelope supplies the
/// stream, link index, and previous digest when encoding the chain.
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
    Reconfigure {
        slot: u8,
        member: Member,
        zone: Zone,
        roster_at: Lsn,
    },
    End,
}

/// One position in the keeper log. Only records consume a record position.
#[cfg_attr(not(verus_keep_ghost), derive(Clone, Debug, Eq, PartialEq, Hash))]
pub enum Entry<Payload> {
    Record(Payload),
    Link(Link),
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
