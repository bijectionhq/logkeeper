//! The keeper: the server side of Logkeeper's segment wire (SPEC r4 §2,
//! `IDEAL.md` §0). Keepers store ciphertext records only, never see
//! plaintext, and hold no keys.
//!
//! - `core`: the pure per-keeper segment state machine ([`Segments`]):
//!   every rule a keeper applies is decided there, with no I/O and no clock
//!   of its own.
//! - `store`: [`SegmentStore`], the state machine behind a write-ahead
//!   file: every event a step produces is synced before the reply leaves,
//!   and replayed on open. `store::durability` holds the process's
//!   [`SyncMode`] and the file syncs.
//!
//! The modules are private; this root is the API. The caller of a step is
//! the contract's `logkeeper_contract::Caller`.
//!
//! Serving a store over TLS (configuration, hints, metrics, the accept loop)
//! is `logkeeper-server`'s.

mod advances;
mod core;
mod identity;
mod store;
mod witness;

pub use advances::{
    AdvanceFeed, OutboxAdvance, OutboxPosition, OutboxRead, OwnerAdvance, OwnerCheckpoint,
    OwnerCursor, OwnerPage, OwnerReadError, OwnerStream, SourceAdvance, SourceIncarnation,
};
pub use crate::core::{DEFAULT_EXPIRY_MS, Segments};
pub use identity::KeeperIdentity;
pub use witness::WitnessSigner;
pub use store::durability::SyncMode;
pub use store::{
    OwnerJournal, SegmentStore, SourcePage, SourcePosition, SourceWatermark, StoreSettings, WallClock, wall_us,
};
