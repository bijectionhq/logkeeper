//! The keeper binary's library (SPEC r4 §2): what the `logkeeper keeper`
//! process wires together around a `logkeeper_keeper::SegmentStore`.
//!
//! - the keeper's [`Config`] (read from JSON, unknown fields refused; its
//!   [`HintConfig`], and its `sync_mode`, a `logkeeper_keeper::SyncMode`) and
//!   [`Config::serve`]: the segment store, the identity reload, hint and
//!   metrics tasks, and the accept loop over `logkeeper-net`, which reaches
//!   the store through `logkeeper_net::SegmentService`;
//! - `hints`: the keeper's advertising round;
//! - `metrics`: the Prometheus exporter.
//!
//! The modules are private; this root is the API: the binary runs
//! [`Config::serve`] and nothing else.
//!
//! Server side only: it never links `keyhome` or the `logkeeper` client
//! (CRATE-GRAPH R1, R2).

mod advance_forwarder;
mod config;
mod forwarding;
mod hints;
mod membership;
mod range_policy;
mod metrics;
mod serve;
mod service;

pub use config::{AdvanceDirectoryConfig, Config, HintConfig};
pub use advance_forwarder::{AdvanceDelivery, AdvanceForwarder};
