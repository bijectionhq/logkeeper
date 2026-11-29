//! The stream journal: a writer-driven quorum per stream over one shared write-ahead log per keeper.
//! Specification: `verification/target-journal.md`. Contract: the `journal-contract` crate.

#[cfg(feature = "stream")]
pub mod codec;
#[cfg(feature = "stream")]
pub mod consensus;
pub mod journal;
pub mod keeper;
mod placement;
mod proposer;
pub mod repair;
#[cfg(feature = "testing")]
pub mod testing;
pub mod timed;
#[cfg(feature = "stream")]
pub mod transport;
pub mod wire;
pub mod writer;
