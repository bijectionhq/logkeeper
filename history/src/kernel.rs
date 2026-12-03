//! The authenticated caller of a keeper request, as the transport derives
//! it from an mTLS session.

pub use journal_contract::next::{CellId, JournalId, KeyDigest, NodeId, PoolId, Scope};

/// Fixed-width caller identity supplied by the transport: the SHA-256 of the
/// authenticated peer certificate's SubjectPublicKeyInfo.
pub type IdentityId = KeyDigest;

/// The role a certificate names. Only the transport sets it, from the
/// authenticated certificate.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Role {
    /// A database node or worker: writes and reads in its scope.
    Node,
    /// The cell's operator service (a `steward` certificate).
    Steward,
    /// A repairer: may read any segment in its scope.
    Repairer,
    /// Another keeper.
    Keeper,
}

/// The authenticated peer of one request, derived from its mTLS session.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct Caller {
    pub key: KeyDigest,
    /// The node id the certificate names (`urn:logkeeper:node:<uuid>`).
    pub node: NodeId,
    pub role: Role,
    /// The cell and pool the certificate names.
    pub scope: Scope,
    /// The journal a `Steward` certificate names; `None` for other roles.
    pub journal: Option<JournalId>,
}
