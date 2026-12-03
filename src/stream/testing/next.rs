//! Fixtures over the next stream journal contract.

mod backend;
mod clock;
mod cluster;
mod conformance;
mod fault_journal;
mod faults;
mod media;
mod options;
mod proofs;
mod socket;

pub use cluster::{Cluster, HARNESS_REPAIRER, HARNESS_WRITER, StampWitness, SyncedCopy};
pub use fault_journal::{Call, Fault, FaultJournal};
pub use options::{Options, Principals};
pub use proofs::{Tamper, tamper};
pub use socket::connect_loopback;

#[cfg(test)]
pub(super) use fault_journal::assert_scripted_faults;
