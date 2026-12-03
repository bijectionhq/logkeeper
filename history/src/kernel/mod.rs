//! Shared values and rules for the stream kernel.

#[allow(unexpected_cfgs)]
pub mod authority;
pub mod types;

pub use types::{
    ANCHOR_VOTERS, Ballot, Caller, CellId, DATA_VOTERS, Durability, Ensemble, Entry, ForgetFacts,
    ForkBasis, Genesis, IdentityId, JournalId, KeyDigest, Link, LinkKind, Maintenance, Member, NodeId, Params,
    PoolId, Prev, Q_CELL_MS, Role, Scope, ShareKey, StreamConfig, Tenure, Zone,
};
