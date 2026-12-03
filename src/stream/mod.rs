//! Logkeeper: database logs of segments under a head register (SPEC r4,
//! Logkeeper (`IDEAL.md` §0). Contract: `logkeeper_contract::next::log`
//! (`docs/endgame/CONTRACT.md`).

pub mod durability;
pub mod kwire;
pub mod log;
#[cfg(feature = "stream")]
pub mod metrics;
#[cfg(feature = "stream")]
pub mod transport;
