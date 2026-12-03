//! Logkeeper: virtual logs of segments, each replicated by a placed keeper ensemble over one shared write-ahead log per keeper.
//! Specification: `docs/endgame/SPEC.md`. Contract: `journal_contract::next` (`docs/endgame/CONTRACT.md`).

pub mod archive;
pub mod journal;
pub mod keeper;
pub mod kwire;
mod placement;
mod proposer;
pub mod repair;
mod stamp;
#[cfg(feature = "testing")]
pub mod testing;
#[cfg(feature = "stream")]
pub mod transport;
#[cfg(feature = "stream")]
pub mod writer;
