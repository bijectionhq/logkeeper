//! The keeper binary's library (SPEC §2): what the `logkeeper keeper`
//! process wires together around a `logkeeper_keeper::SegmentStore`.
//!
//! - the keeper's [`Config`] (read from JSON, unknown fields refused; its
//!   [`HintConfig`]; IPv6 member addresses only, else [`AddressRefused`]),
//!   [`Config::bind`] (its IPv6-only listener) and [`Config::serve`]: the
//!   segment store, the identity reload, hint and metrics tasks, and the
//!   accept loop over `logkeeper-net`, which admits IPv6 peers only and
//!   reaches the store through `logkeeper_net::SegmentService`;
//! - `hints`: the keeper's advertising round;
//! - `metrics`: the Prometheus exporter.
//!
//! The modules are private; this root is the API: the binary runs
//! [`Config::bind`] and [`Config::serve`] and nothing else.
//!
//! Server side only: it never links `keyhome` or the `logkeeper` client
//! (CRATE-GRAPH R1, R2).

mod advance_forwarder;
mod config;
mod forwarding;
mod hints;
mod membership;
mod metrics;
mod range_policy;
mod serve;
mod service;

pub(crate) use advance_forwarder::{AdvanceDelivery, AdvanceForwarder};
pub use config::{AddressRefused, AdvanceDirectoryConfig, Config, HintConfig};
