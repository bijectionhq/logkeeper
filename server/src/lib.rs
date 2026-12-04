//! The keeper binary's library (SPEC r4 §2): what the `logkeeper keeper`
//! process wires together around a `logkeeper_keeper::SegmentStore`.
//!
//! - [`config`]: the keeper's [`Config`] (read from JSON, unknown fields
//!   refused) and [`Config::serve`]: the segment store, the identity reload,
//!   hint and metrics tasks, and the accept loop over `logkeeper-net`.
//! - [`hints`]: the keeper's advertising round.
//! - [`metrics`]: the Prometheus exporter.
//!
//! Server side only: it never links `keyhome` or the `logkeeper` client
//! (CRATE-GRAPH R1, R2).

pub mod config;
pub mod hints;
pub mod metrics;

pub use config::{Config, HintConfig, KeeperService, SyncMode};
