//! History proofs for r4 Logkeeper databases.
//!
//! A proof ([`proof::InclusionProof`]) shows a record is in a database's
//! history. Its trust anchor is the database's head register, read by a
//! strongly consistent GET: the hot segment's genesis, or the parked root's
//! chain digest. The verifier walks predecessor links from the head, checks
//! each link's fence certificate, and checks the writer's batch seal over
//! the record's chain digest (`docs/endgame/CONTRACT.md` §8).

pub mod kernel;
pub mod proof;

pub use journal_contract::next::log::{Signer, verify_signature};
pub use journal_contract::{KeyDigest, Lsn};

pub use proof::{
    Anchor, D_FORK, FetchedRoot, InclusionProof, NoRoots, ProofError, RootFetch, Step, Verified,
    record_digest,
};

/// A keeper's identity. A wiped keeper always takes a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeeperId(pub u128);
