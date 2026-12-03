//! The authenticated caller of a keeper request, as the transport derives
//! it from an mTLS session.

pub use logkeeper_contract::next::{CellId, KeyDigest, NodeId, PoolId, Scope};

/// Fixed-width caller identity supplied by the transport: the SHA-256 of the
/// authenticated peer certificate's SubjectPublicKeyInfo.
pub type IdentityId = KeyDigest;

/// The authenticated peer of one request, derived from its mTLS session.
/// A certificate names who is speaking (`{cell, pool, node}`), never what
/// it may do: what a caller may do follows from its cell and pool.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct Caller {
    pub key: KeyDigest,
    /// The node id the certificate names (`urn:logkeeper:node:<uuid>`).
    pub node: NodeId,
    /// The cell and pool the certificate names.
    pub scope: Scope,
}
