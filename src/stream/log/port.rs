//! The client side of the segment wire: how a [`super::Log`] reaches one
//! keeper. The caller's identity (key, `{cell, pool}`) is the port's, taken
//! by the keeper from the authenticated peer; no request carries it.

use logkeeper_contract::BoxFuture;
use logkeeper_contract::next::log::{KeeperId, KeyDigest, NodeId};

use logkeeper_proto::{SegReply, SegRequest};

/// A failed delivery. It may have taken effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortError {
    Unreachable,
    TimedOut,
}

pub trait KeeperPort: Send + Sync {
    /// This node's key digest: the writer key of every genesis it creates.
    fn key(&self) -> KeyDigest;
    /// This node's id: a redirect hint carried in geneses.
    fn node(&self) -> NodeId;
    fn call(
        &self,
        keeper: KeeperId,
        request: SegRequest,
    ) -> BoxFuture<'_, Result<SegReply, PortError>>;
}
