//! Representations used to load shared production types in standalone Verus runs.

#[path = "../../../contract/src/next/tenure.rs"]
mod shared_tenure;

pub mod next {
    pub use super::shared_tenure::Tenure;

    #[derive(Clone, Copy, PartialEq)]
    pub struct JournalId(pub u128);
    #[derive(Clone, Copy, PartialEq)]
    pub struct NodeId(pub u128);
    #[derive(Clone, Copy, PartialEq)]
    pub struct ShareKey(pub u128);
    pub type KeyDigest = [u8; 32];

    #[derive(Clone, PartialEq)]
    pub struct CellId(pub String);
    #[derive(Clone, PartialEq)]
    pub struct PoolId(pub String);
    #[derive(Clone, PartialEq)]
    pub struct Scope {
        pub cell: CellId,
        pub pool: PoolId,
    }
    #[derive(Clone, Copy)]
    #[cfg_attr(not(verus_keep_ghost), derive(PartialEq))]
    pub enum Durability {
        Quorum,
        Archived,
    }
    #[derive(Clone, Copy, PartialEq)]
    pub struct ForkBasis {
        pub parent: crate::StreamId,
        pub at: crate::Lsn,
        pub image: [u8; 32],
    }
    #[derive(Clone, Copy, PartialEq)]
    pub struct StreamConfig {
        pub share: ShareKey,
        pub read_fanout: u16,
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct StreamId(pub u128);
#[derive(Clone, Copy, PartialEq)]
pub struct KeeperId(pub u128);
#[derive(Clone, Copy, PartialEq)]
pub struct LinkIndex(pub u64);
#[derive(Clone, Copy, PartialEq)]
pub struct Lsn(pub u64);
