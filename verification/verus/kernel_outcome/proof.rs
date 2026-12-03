#![feature(proc_macro_hygiene)]

extern crate self as journal_contract;
extern crate self as journal_history;

#[path = "../kernel_seal/representations.rs"]
mod representations;
pub use representations::{KeeperId, LinkIndex, Lsn, StreamId, next};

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
