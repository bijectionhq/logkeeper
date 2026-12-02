//! Fixtures over the next stream journal contract.

mod fault_journal;

pub use fault_journal::{Call, Fault, FaultJournal};

#[cfg(test)]
pub(super) use fault_journal::assert_scripted_faults;
