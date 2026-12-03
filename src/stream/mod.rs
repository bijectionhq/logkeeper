//! Logkeeper: database logs of segments under a head register (SPEC r4,
//! `docs/endgame/SPEC-r4-authority.md`). Contract: `journal_contract::next::log`
//! (`docs/endgame/CONTRACT.md`).

pub mod durability;
pub mod kwire;
pub mod log;
#[cfg(feature = "stream")]
pub mod metrics;
#[cfg(feature = "stream")]
pub mod transport;
