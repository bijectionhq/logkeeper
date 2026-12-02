//! Chained authority and signed history for the writer-driven journal.
//!
//! The crate is pure: it does no I/O beyond framing an archive or an anchor on
//! a caller's reader or writer. Verification walks anchor → journal chain →
//! genesis → stream chain → certified head. Design:
//! Logkeeper's `verification/writer-driven-endgame.md`, sections 4 and 10.2.

mod archive;
pub mod attest;
mod chain;
mod encoding;
mod genesis;
mod grant;
pub mod kernel;
mod opening;
pub mod merkle;
mod proof;
mod share;
pub mod stamp;

use std::fmt;

pub use journal_contract::{
    BoxFuture, Epoch, Genesis, Identity, JournalError, Lsn, Page, Result, StreamId, StreamKey, stream_id,
};

pub use attest::verify_authority;

pub use chain::{
    CertifiedLink, Chain, Checkpoint, JournalChain, Link, LinkIndex, LinkKind, next_link,
};
pub use genesis::{
    Anchor, Enrolled, Ensemble, Member, Roster, StreamGenesis, genesis, namespace_genesis, valid_ensemble,
};
pub use grant::{GrantChange, GrantTransition, ReleasedGrant, WriterGrant, grant_identity};
pub use opening::{FrozenRoot, OpeningClaim, OpeningLookup, OpeningOwner, OpeningRange, OpeningRecord, OpeningSplit, OpeningWitness, child_namespace_genesis, keyed_genesis, verify_opening};
pub use proof::{Archive, Authority, Consistency, Cut, Inclusion, Leaf, Timing};
pub use share::{
    CERTIFICATE_SIGNERS, Certificate, Share, Signer, Statement, TreeHead, sign_round,
    verify_signature,
};

/// A SHA-256 digest.
pub type Digest = [u8; 32];

/// A journal's identity, fixed by its anchor.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JournalId(pub u128);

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

/// A keeper holding a stream copy, opaque to consumers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeeperRef(KeeperId);

impl KeeperRef {
    pub fn new(keeper: KeeperId) -> Self {
        Self(keeper)
    }

    pub fn keeper(&self) -> KeeperId {
        self.0
    }
}

/// One keeper and its certified cut as observed during discovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Survivor {
    keeper: KeeperRef,
    cut: Cut,
    anchor: StreamId,
}

impl Survivor {
    pub fn verified(
        keeper: KeeperRef,
        cut: Cut,
        anchor: &Anchor,
    ) -> std::result::Result<Self, ProofError> {
        cut.verify(anchor)?;
        Ok(Self {
            keeper,
            cut,
            anchor: anchor.stream(),
        })
    }

    pub fn keeper(&self) -> KeeperRef {
        self.keeper
    }

    pub fn cut(&self) -> &Cut {
        &self.cut
    }

    pub fn verified_against(&self, anchor: &Anchor) -> bool {
        self.anchor == anchor.stream()
    }
}

/// The signed history of a journal. Every returned proof has been verified
/// against [`History::anchor`].
pub trait History: Send + Sync {
    fn anchor(&self) -> &Anchor;
    /// A cut at `size`, once some certified head covers it.
    fn cut(&self, stream: StreamId, size: Lsn) -> BoxFuture<'_, Result<Cut>>;
    fn inclusion(&self, stream: StreamId, at: Lsn, size: Lsn) -> BoxFuture<'_, Result<Inclusion>>;
    fn consistency(&self, earlier: Cut, later: Cut) -> BoxFuture<'_, Result<Consistency>>;
    fn archive(&self, stream: StreamId, size: Lsn) -> BoxFuture<'_, Result<Archive>>;
    /// Every keeper holding the stream, with its stored certified head. No quorum needed.
    fn survivors(&self, stream: StreamId) -> BoxFuture<'_, Result<Vec<Survivor>>>;
    /// Records from this survivor through the discovered cut. Compare the
    /// returned bytes with the leaves from `salvage_archive` before use.
    fn salvage_read<'a>(
        &'a self,
        survivor: &'a Survivor,
        from: Lsn,
        max: usize,
    ) -> BoxFuture<'a, Result<Page>>;
    /// Verified leaves through the same discovered cut as `salvage_read`.
    fn salvage_archive<'a>(&'a self, survivor: &'a Survivor) -> BoxFuture<'a, Result<Archive>>;
}

#[cfg(test)]
mod tests;
