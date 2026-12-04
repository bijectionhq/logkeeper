//! The client side of the keeper wire: the [`Transport`] a node calls keepers
//! through, and how a call fails ([`TransportError`]). `connect` (feature
//! `tls`) gives the mutual-TLS implementation; tests and the test kit give
//! in-process ones.

#[cfg(feature = "tls")]
use std::io;

use logkeeper_contract::{BoxFuture, IdentityId, KeeperId, NodeId};
use logkeeper_proto::kwire::{Reply, Request};

/// A failed delivery may have taken effect.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TransportError {
    Unreachable,
    TimedOut,
    Protocol(String),
}

/// The client side of the keeper wire. Calls run on mTLS sessions opened
/// with the node's certificate; the keeper derives the caller from them.
pub trait Transport: Send + Sync {
    /// This node's key digest.
    fn identity_id(&self) -> IdentityId;

    /// The node UUID this node's certificate names.
    fn node_id(&self) -> NodeId;

    /// SPEC P6: swap this node's certificate chain for a renewed one over
    /// the same key. `identity` must name the same caller (key digest,
    /// node, cell, pool), so `identity_id` and `node_id` never change.
    /// Calls in flight drain on their connections; new connections use the
    /// new chain. Transports without a certificate refuse it.
    #[cfg(feature = "tls")]
    fn renew(&self, identity: crate::certificate::NodeIdentity) -> io::Result<()> {
        let _ = identity;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this transport has no renewable certificate",
        ))
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>>;
}
