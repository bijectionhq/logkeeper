#![feature(proc_macro_hygiene)]

#[path = "../../../history/src/attest/verify/rules.rs"]
mod production;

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
pub struct LinkIndex(pub u64);
#[derive(Clone, Copy)]
pub struct Lsn(pub u64);

#[path = "../../../history/src/kernel/types.rs"]
mod types;
use types::Entry;
#[path = "../../../history/src/kernel/authority.rs"]
mod authority;

mod laws;

fn main() {}
