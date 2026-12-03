#![feature(proc_macro_hygiene)]

extern crate self as journal_history;
extern crate self as journal_contract;

#[path = "../kernel_seal/representations.rs"]
mod representations;
pub use representations::{KeeperId, Lsn, StreamId, next};

#[path = "../../../history/src/kernel/types.rs"]
pub mod kernel;

#[path = "../../../src/stream/proposer/holder.rs"]
mod production;

mod laws;

fn main() {}
