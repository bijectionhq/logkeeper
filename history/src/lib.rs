//! Segment geneses, chained authority and signed history for virtual logs.
//!
//! The crate is pure: it does no I/O beyond framing an archive or an anchor on
//! a caller's reader or writer. Verification walks anchor → journal chain →
//! segment genesis → segment chain → certified head, and joins segments by
//! their signed `Extend` links (`chain_link_ok`). Design:
//! `docs/endgame/SPEC.md` §5 and annex 2.

pub mod attest;
mod encoding;
pub mod kernel;
pub mod merkle;
mod share;

use std::fmt;

pub use journal_contract::{
    BoxFuture, CellId, Durability, Epoch, ForkBasis, Genesis, GenesisSpec, JournalId, KeyDigest,
    Lsn, NodeId, PoolId, Scope, ShareKey, StreamConfig, StreamId, stream_id,
};

pub use attest::{AnchorSet, chain_link_ok, frontier_root, verify_authority};
pub use share::{CERTIFICATE_SIGNERS, Share, Signer, verify_signature};

/// A link's position in its segment's chain. The genesis is link 0. Link
/// indices are per segment; positions (`Lsn`) are virtual.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct LinkIndex(pub u64);

/// A page of committed records, as a reader returns it: verified against
/// an archived history by `attest::page_matches`.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub floor: Lsn,
    pub head: Lsn,
    pub ended: bool,
    pub records: Vec<(Lsn, bytes::Bytes)>,
}

/// A SHA-256 digest.
pub type Digest = [u8; 32];

/// A keeper's identity. A wiped keeper always takes a new one.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeeperId(pub u128);

/// Why a proof, a link or an encoding was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProofError {
    /// Malformed canonical bytes.
    Encoding,
    /// The anchor is malformed.
    Anchor,
    /// The genesis does not match its stream ID, journal or roster.
    Genesis,
    /// A link breaks its chain's rules.
    Link,
    /// A share's path or signature does not verify.
    Share,
    /// Too few, duplicate or outsider shares.
    Certificate,
    /// A tree head does not fit its chain.
    Head,
    /// A leaf is malformed or belongs to another writer.
    Leaf,
    /// A position or size outside the tree.
    Position,
    /// A Merkle path does not verify.
    Path,
}

impl fmt::Display for ProofError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self {
            Self::Encoding => "malformed history encoding",
            Self::Anchor => "invalid journal anchor",
            Self::Genesis => "invalid stream genesis",
            Self::Link => "invalid chain link",
            Self::Share => "invalid share",
            Self::Certificate => "invalid certificate",
            Self::Head => "invalid tree head",
            Self::Leaf => "invalid history leaf",
            Self::Position => "invalid history position or size",
            Self::Path => "invalid Merkle path",
        };
        f.write_str(what)
    }
}

impl std::error::Error for ProofError {}
