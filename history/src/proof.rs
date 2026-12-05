//! History proofs (`IDEAL.md` §0.2, Design Partner Ruling 1): a record is in a
//! database's history, checked against its current head.
//!
//! - **Anchor:** the newest [`Checkpoint`] reachable from the head (for
//!   [`Anchor::Root`]), or a segment reachable along the head's predecessor
//!   walk (for [`Anchor::Segment`]).
//! - **Own records (`segment.db.same_database(db)`: same cell and database
//!   id; the pool is placement, so a moved database's records stay its
//!   own):** the chain steps extend from `position` through `seal` to the
//!   anchor's `(through, chain)` (crossing segments of `db` via
//!   [`Step::Genesis`]).
//! - **Inherited records (another database id, Ruling 1):** a fork child starts
//!   a fresh chain seeded by `fork_chain(parent, cap)`. The cap is only a read
//!   filter, so inherited records are proved directly through the parent
//!   checkpoint with `position <= cap`. The head can supply the first fork
//!   boundary, and deeper boundaries are backed by the proof's walk.

use logkeeper_contract::{
    BatchSeal, Digest32, FenceCertificate, Lsn, Record, SegmentGenesis, SegmentId, leaf_digest,
};

mod anchor;
mod codec;
mod verify;

/// The tag of [`InclusionProof::bytes`] (bumped when the record's masking
/// bit moved into its sealed bytes, v13, and when the seal gained
/// `previous_last` and `previous`, HEADS-v1 v14).
pub const PROOF_TAG: &[u8] = b"logkeeper/proof/v18\0";

/// Most chain steps or walk entries one proof may carry.
pub const MAX_PROOF_ITEMS: usize = 1 << 20;

/// A record's leaf digest: plain `SHA-256` over the sealed record bytes
/// `masking u8 ‖ nonce ‖ ct ‖ tag` (`ciphertext_leaf(&record.bytes)`).
pub fn record_digest(record: &Record) -> Digest32 {
    leaf_digest(record)
}

/// One step of a chain after the proven record (within one database).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Step {
    /// The next record's leaf digest: `chain(q) = SHA-256(chain(q - 1) ‖ leaf)`.
    Leaf(Digest32),
    /// The next segment of the same database, whose predecessor ends at the
    /// current position with the current chain digest. The chain continues at
    /// `chain_base(id)`.
    Genesis(Box<SegmentGenesis>),
}

/// What makes the record's segment part of the current history.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Anchor {
    /// The walk from a Hot head reaches the record's segment.
    Segment,
    /// Anchored on the newest verified checkpoint / root reachable from the head.
    Root,
}

/// A record's inclusion proof (format `logkeeper/proof/v18`).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct InclusionProof {
    pub position: Lsn,
    /// Ciphertext record as stored on keepers (leaf = SHA-256 over ciphertext).
    /// For multi-record batches, authenticate its plaintext commitment
    /// separately with `BatchSeal::verifies_plain_commitment`.
    pub record: Record,
    /// Genesis of the segment `S` holding the record.
    pub segment: SegmentGenesis,
    /// `S`'s chain digest at `position - 1`.
    pub before: Digest32,
    /// Chain steps from `position` to `seal.last` and (for `Anchor::Root`) on
    /// to the anchor's `(through, chain)`.
    pub steps: Vec<Step>,
    /// `S`'s writer's batch seal (`SignKind::Batch`) covering `position`.
    pub seal: BatchSeal,
    /// Geneses walked from the head, or from a verified checkpoint's
    /// `SegmentHeader` down to the next fork boundary.
    pub walk: Vec<SegmentGenesis>,
    pub anchor: Anchor,
    /// Optional quorum fence certificate of `S` for a record of the head's own
    /// segment above `seal.commit` once `S` is fenced.
    pub fence: Option<FenceCertificate>,
}

/// Why a proof was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProofError {
    Encoding,
    Genesis,
    Seal,
    Chain,
    Unreachable,
    BeyondEnd,
    Uncommitted,
    Basis,
    Fence,
    NoAnchor,
    ForkParent,
    RootFetchBudget,
    RootUnavailable,
    HistoryWindow,
    Masking,
}

impl std::fmt::Display for ProofError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Encoding => "malformed proof encoding",
            Self::Genesis => "a genesis of another database, or malformed",
            Self::Seal => "the batch seal does not verify under the segment's key",
            Self::Chain => "the chain does not reach the anchor's digest",
            Self::Unreachable => "the segment is not reachable from the head",
            Self::BeyondEnd => "the record is past its segment's recorded end or fork cap",
            Self::Uncommitted => "the record is not shown committed",
            Self::Basis => "a root's basis or checkpoint does not hold",
            Self::Fence => "a recorded end's fence certificate does not hold",
            Self::NoAnchor => "the head has no anchor for this proof",
            Self::ForkParent => "a fork's parent checkpoint does not match",
            Self::RootFetchBudget => "verification exceeded the proof's root-fetch budget",
            Self::RootUnavailable => "a checkpoint's root object is unavailable",
            Self::HistoryWindow => "the record is below the caller's minimum position",
            Self::Masking => "the record's masking bit is not its sealed bytes' leading byte",
        })
    }
}

impl std::error::Error for ProofError {}

/// What a valid proof established.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Verified {
    pub position: Lsn,
    pub segment: SegmentId,
    pub anchor: Anchor,
}

/// The leaf steps of `records`, in order.
pub fn leaf_steps<'a>(records: impl IntoIterator<Item = &'a Record>) -> Vec<Step> {
    records
        .into_iter()
        .map(|record| Step::Leaf(leaf_digest(record)))
        .collect()
}

#[cfg(test)]
mod tests;
