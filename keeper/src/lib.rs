//! The keeper: the server side of Logkeeper's segment wire (SPEC r4 §2,
//! `IDEAL.md` §0). Keepers store ciphertext records only, never see
//! plaintext, and hold no keys.
//!
//! - [`core`]: the pure per-keeper segment state machine ([`Segments`]):
//!   every rule a keeper applies is decided there, with no I/O and no clock
//!   of its own; witness signing is one of its steps.
//! - [`store`]: [`SegmentStore`], the state machine behind a write-ahead
//!   file: every event a step produces is synced before the reply leaves,
//!   and replayed on open. [`store::durability`] holds the process's
//!   [`SyncMode`] and the file syncs.
//!
//! Serving a store over TLS (configuration, hints, metrics, the accept loop)
//! is `logkeeper-server`'s.

pub mod core;
pub mod store;

pub use crate::core::{
    Caller, DEFAULT_EXPIRY_MS, MAX_WITNESS_STEP, MIN_EXPIRY_QUIETS, Segments, predecessor_holds,
};
pub use store::durability::SyncMode;
pub use store::{MAGIC, SegmentStore, StoreSettings, WITNESS_MAGIC, WallClock, wall_us};
