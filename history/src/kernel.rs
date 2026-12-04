//! The authenticated caller of a keeper request, as the transport derives
//! it from an mTLS session. The types live in the contract; this module
//! re-exports them under their earlier path.

pub use logkeeper_contract::next::{Caller, CellId, IdentityId, KeyDigest, NodeId, PoolId, Scope};
