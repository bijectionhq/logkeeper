#![feature(proc_macro_hygiene)]

#[path = "../../../history/src/attest/framing.rs"]
mod framing;

#[path = "../../../history/src/attest/body.rs"]
mod body;

type Digest = [u8; 32];

#[derive(Clone, Copy)]
pub struct KeeperId(pub u128);
#[derive(Clone, Copy)]
pub struct StreamId(pub u128);
#[derive(Clone, Copy)]
pub struct LinkIndex(pub u64);

#[path = "../../../history/src/attest/messages.rs"]
mod messages;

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
pub struct Lsn(pub u64);

#[path = "../../../history/src/attest/fields.rs"]
mod fields;
#[path = "../../../history/src/kernel/types.rs"]
mod kernel;

#[path = "../../../history/src/attest/paths.rs"]
mod paths;

pub struct Share {
    keeper: KeeperId,
    round_size: u32,
    index: u32,
    path: Vec<Digest>,
    signature: [u8; 64],
}

#[path = "../../../history/src/attest/transport.rs"]
mod transport;

mod laws;

fn main() {}
