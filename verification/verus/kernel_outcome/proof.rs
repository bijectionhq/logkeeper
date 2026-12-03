#![feature(proc_macro_hygiene)]

extern crate self as journal_contract;
extern crate self as journal_history;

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

// The scalar wrappers normally come from the Cargo crates. The standalone
// harness needs only their representation to load the production types.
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
pub mod authority;

pub mod kernel {
    pub use crate::{authority, types::*};
}
#[path = "../../../src/stream/keeper/kernel.rs"]
pub mod keeper_kernel;

pub mod stream {
    pub mod keeper {
        pub use crate::keeper_kernel as kernel;
    }
}

#[path = "../../../src/stream/proposer/outcome.rs"]
mod production;

mod laws;

fn main() {}
