//! Test support for consumers of Logkeeper. Enable the `testing` feature.
//!
//! - [`dst`]: the deterministic-simulation I/O schedule the keeper's WAL and
//!   checkpoint paths consult under this feature.
//!
//! The in-process cluster harness of the fixed-slot design (`Cluster`,
//! `move_stream`, `repair_now`, timed originals, `logkeeper dev`) was built
//! on the deleted writer, repairer and credential paths and is removed with
//! them. Its successor over `Keepers`, the pool manager and the archive is
//! part of the final verification pass (IMPLEMENTATION.md, Status).

pub mod dst;
