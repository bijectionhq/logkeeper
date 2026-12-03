//! History proofs for r4 Logkeeper databases, and the Ed25519 keys that
//! sign batch seals.
//!
//! A proof ([`proof::InclusionProof`]) shows a record is in a database's
//! history. Its trust anchor is the database's head register, read by a
//! strongly consistent GET: the hot segment's genesis, or the parked root's
//! chain digest. The verifier walks predecessor links from the head and
//! checks the writer's batch seal over the record's chain digest
//! (`docs/endgame/CONTRACT.md` §8).

pub mod kernel;
pub mod proof;
mod share;

pub use journal_contract::{KeyDigest, Lsn};

pub use proof::{Anchor, InclusionProof, ProofError, Step, Verified, record_digest};
pub use share::{Signer, verify_signature};

/// A keeper's identity. A wiped keeper always takes a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeeperId(pub u128);
