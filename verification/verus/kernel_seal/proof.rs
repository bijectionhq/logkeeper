#![feature(proc_macro_hygiene)]

extern crate self as journal_history;
extern crate self as journal_contract;

#[path = "../../../contract/src/next/tenure.rs"]
mod shared_tenure;

pub mod next {
    pub use crate::shared_tenure::Tenure;
    // Representation-only stand-ins for the contract's rev 3 values.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub struct NodeId(pub u128);
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub struct ShareKey(pub u128);
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub struct StreamConfig {
        pub share: ShareKey,
        pub read_fanout: u16,
    }
}

#[derive(Clone, Copy)]
pub struct JournalId(pub u128);
#[derive(Clone, Copy)]
pub struct KeeperId(pub u128);
#[derive(Clone, Copy)]
pub struct Lsn(pub u64);

#[path = "../../../history/src/kernel/types.rs"]
pub mod kernel;

#[path = "../../../src/stream/proposer/seal.rs"]
mod production;

mod laws;

fn main() {}
