//! The keeper wire: framed messages over mutually authenticated TLS
//! (`docs/endgame/IMPLEMENTATION.md` §3). Every request and reply carries
//! one segment-wire body (`stream::log::wire`, SPEC r4 §2).
//!
//! No message carries the caller's identity as proof. The keeper takes the
//! caller (key digest, cell, pool, node) from the authenticated mTLS peer.

use bytes::Bytes;
use logkeeper_contract::BoxFuture;
use logkeeper_contract::next::log::KeeperId;
use logkeeper_contract::next::{IdentityId, NodeId};

pub mod codec;
mod frame;
mod layout;

#[cfg(test)]
mod tests;

/// TLS protocol for the keeper wire.
pub const ALPN: &[u8] = b"logkeeper/kernel/2";

/// Maximum size of a physical frame, including its envelope.
pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Request {
    /// One request of the segment wire (SPEC r4 §2), in `log::wire` bytes.
    /// Admitted by the segment rules, from the peer's key and
    /// `{cell, pool}`.
    Segment { body: Bytes },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Reply {
    /// The answer to `Segment`, in `log::wire` bytes.
    Segment { body: Bytes },
}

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
    #[cfg(feature = "stream")]
    fn renew(&self, identity: crate::stream::certificate::NodeIdentity) -> std::io::Result<()> {
        let _ = identity;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "this transport has no renewable certificate",
        ))
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>>;
}
