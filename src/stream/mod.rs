//! The stream journal: a writer-driven quorum per stream over one shared write-ahead log per keeper.
//! Specification: `verification/target-journal.md`. Contract: the `journal-contract` crate.

pub mod clock;
#[cfg(feature = "stream")]
pub mod codec;
pub mod journal;
pub mod keeper;
pub mod kwire;
mod placement;
mod proposer;
pub mod repair;
mod stamp;
#[cfg(feature = "testing")]
pub mod testing;
pub mod timed;
mod traffic;
#[cfg(feature = "stream")]
pub mod transport;
pub mod wire;
pub mod writer;
