//! History proofs for Logkeeper databases (`IDEAL.md` §0.2, `docs/endgame/CONTRACT.md`).
//!
//! A proof ([`proof::InclusionProof`]) shows a record is in a database's
//! history. Proofs anchor on the newest [`Checkpoint`] reachable from the head
//! (or on a hot segment for uncommitted-to-root hot records) and extend the
//! chain. Inherited records descend only across fork boundaries, bounded by
//! [`D_FORK`], and are proved directly through the parent checkpoint with
//! `p <= cap`.

pub mod kernel;
pub mod proof;

pub use logkeeper_contract::next::log::{SignKind, Signer, verify_signature};
pub use logkeeper_contract::{KeyDigest, Lsn};

pub use proof::{
    Anchor, D_FORK, FetchedRoot, InclusionProof, NoRoots, ProofError, RootFetch, Step, Verified,
    record_digest,
};

/// A keeper's identity. A wiped keeper always takes a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeeperId(pub u128);
