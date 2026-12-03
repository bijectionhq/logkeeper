//! A node's handle on Logkeeper: `journal_contract::Journal` over virtual
//! logs of segments (CONTRACT.md, SPEC §5).
//!
//! `Keepers::connect(journal, NodeIdentity)` opens one node's handle. Every
//! verb takes virtual positions; segment boundaries, chain seals, hints,
//! backward navigation and extends away from lost or retiring keepers stay
//! inside the session.

mod hints;
mod network;
mod roster;
pub mod session;

pub use network::Network;
pub use roster::Roster;
pub use session::{Keepers, Sealed, successor_genesis};
