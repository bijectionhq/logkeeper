//! Authentication over the committed stream kernel.
pub mod merkle;

mod body;
mod encoding;
mod fields;
mod gather;
pub(crate) mod framing;
mod messages;
mod paths;
mod roster;
mod statement;
mod transport;
mod verify;
mod wire;

pub use crate::{Share, stamp};
pub use encoding::Link;
pub use gather::{Gatherer, envelopes};
pub use roster::{Anchor, RosterEntry, RosterRecord, journal_config};
pub use statement::{
    Certificate, Committed, Leaf, Round, record_digest, sign_round, sign_round_with,
};
pub use verify::{
    AnchorSet, Archive, Authority, CertifiedCut, CertifiedLink, Cut, DifferentialProof,
    Inclusion, JournalProof, VerifiedArchive, VerifiedChain, VerifiedCut, VerifiedLeaf,
    VerifiedPage, chain_link_ok, collect_certificate, differential_verdict, frontier,
    frontier_root, page_matches, pick_survivor, validate_roster_extension, verify_archive,
    verify_authority, verify_certificate, verify_cut, verify_inclusion, verify_link_certificate,
    verify_successor,
};

#[cfg(test)]
mod tests;
