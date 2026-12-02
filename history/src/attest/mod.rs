//! Authentication over the committed stream kernel.
pub mod merkle;

mod body;
mod encoding;
mod fields;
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
pub use roster::{Anchor, RosterEntry, RosterRecord};
pub use statement::{Certificate, Committed, Leaf, Round, sign_round, sign_round_with};
pub use verify::{
    Archive, Authority, CertifiedCut, CertifiedLink, Cut, DifferentialProof, Inclusion,
    JournalProof, VerifiedArchive, VerifiedChain, VerifiedCut, VerifiedLeaf, VerifiedPage,
    collect_certificate, differential_verdict, page_matches, pick_survivor,
    validate_roster_extension, verify_archive, verify_authority, verify_certificate, verify_cut,
    verify_inclusion, verify_link_certificate,
};

#[cfg(test)]
mod tests;
