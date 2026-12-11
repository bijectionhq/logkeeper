//! The keeper: the server side of Logkeeper's segment wire (SPEC r4 §2,
//! `IDEAL.md` §0). Keepers store ciphertext records only, never see
//! plaintext, and hold no keys.
//!
//! - `core`: the pure per-keeper segment state machine ([`Segments`]):
//!   every rule a keeper applies is decided there, with no I/O and no clock
//!   of its own.
//! - `store`: [`SegmentStore`], the state machine behind a write-ahead
//!   file: every event a step produces is synced before the reply leaves,
//!   and replayed on open. The store also owns signed source leases, source
//!   and owner journals, and checkpoint and feed replay.
//! - `advances`: ordered source observations, retained owner pages,
//!   checkpoint vectors and certified feeds.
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

pub use crate::core::{DEFAULT_EXPIRY_MS, Segments};
pub use advances::{OutboxAdvance, OutboxPosition, OutboxRead, OwnerStream};
pub use identity::KeeperIdentity;
pub use store::{
    AdvanceStoreError, AdvanceWake, Held, MAX_HELD_ADVANCES, OwnerCatchup, OwnerJournal,
    SegmentStore, SourceBackfill, SourceCut, SourcePage, SourcePosition, SourceWatermark,
    StoreSettings, WallClock, wall_us,
};
pub use witness::WitnessSigner;

#[cfg(fuzzing)]
pub use store::fuzz_disk_decoders;
