//! History proofs for Logkeeper databases (`IDEAL.md` §0.2, `docs/endgame/CONTRACT.md`).
//!
//! A proof ([`InclusionProof`]) shows a record is in a database's
//! history. Proofs anchor on the newest `logkeeper_contract::Checkpoint` reachable from the head
//! (or on a hot segment for uncommitted-to-root hot records) and extend the
//! chain. Inherited records descend only across fork boundaries, bounded by
//! [`D_FORK`], and are proved directly through the parent checkpoint with
//! `p <= cap`.
//!
//! It names the contract's vocabulary (`logkeeper_contract::{Checkpoint, KeeperId,
//! Lsn, RootFetch, ..}`) and re-exports none of it: one owner per concept.

mod proof;

pub use proof::{
    Anchor, D_FORK, InclusionProof, MAX_PROOF_ITEMS, PROOF_TAG, ProofError, Step, Verified,
    leaf_steps, record_digest,
};
