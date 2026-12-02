//! Faults the harness injects between a principal's journal and the keepers
//! (H3, H9), and the in-memory transport of [`Cluster::in_memory`](super::Cluster::in_memory).

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    mem::{Discriminant, discriminant},
    sync::Arc,
    time::Duration,
};

use journal_contract::{BoxFuture, Identity};
use parking_lot::Mutex;

use super::dst::{Effect, Io, Owner};
use crate::stream::{
    keeper::Keeper,
    wire::{KeeperId, LinkIndex, Lsn, Reply, Request, StreamId, Transport, TransportError},
};

/// The cluster's injected faults, shared by every journal it opened.
#[derive(Default)]
pub(super) struct Faults {
    packets: Mutex<HashMap<PacketRoute, u64>>,
    /// Principal and keeper pairs that cannot reach each other.
    pub partitions: Mutex<HashSet<(String, KeeperId)>>,
    /// Delay added to every call to a keeper.
    pub slow: Mutex<HashMap<KeeperId, Duration>>,
    pub held_publication: Mutex<HashMap<(String, KeeperId, StreamId), Lsn>>,
    pub held_authority: Mutex<HashMap<(String, KeeperId, StreamId), LinkIndex>>,
    /// Streams whose certified heads no request piggybacks.
    pub uncertified: Mutex<HashSet<StreamId>>,
}

#[derive(Eq, Hash, PartialEq)]
struct PacketRoute {
    principal: Identity,
    keeper: KeeperId,
    stream: StreamId,
    kind: Discriminant<Request>,
}

impl Faults {
    pub(super) fn heal(&self) {
        self.partitions.lock().clear();
        self.slow.lock().clear();
        self.uncertified.lock().clear();
        self.held_publication.lock().clear();
        self.held_authority.lock().clear();
    }

    fn packet_endpoint(&self, principal: &Identity, keeper: KeeperId, request: &Request) -> String {
        let stream = crate::stream::codec::stream(request);
        let kind = discriminant(request);
        let route = PacketRoute {
            principal: principal.clone(),
            keeper,
            stream,
            kind,
        };
        // Independent quorum calls can enter the queue in any poll order.
        // Number packets on their own route so poll order cannot rename them.
        let sequence = {
            let mut packets = self.packets.lock();
            let next = packets.entry(route).or_default();
            let sequence = *next;
            *next += 1;
            sequence
        };
        let principal = principal
            .as_str()
            .trim_start_matches("urn:logkeeper:client:");
        format!(
            "{:032x}/{principal}/{:032x}/{kind:?}/{sequence}",
            keeper.0, stream.0
        )
    }
}

/// A principal's transport through the cluster's faults.
pub(super) struct Faulty {
    pub inner: Arc<dyn Transport>,
    pub faults: Arc<Faults>,
    pub scheduled: Option<Io>,
}

impl Transport for Faulty {
    fn identity(&self) -> &Identity {
        self.inner.identity()
    }

    fn read_order(&self, ensemble: [KeeperId; 3]) -> [KeeperId; 3] {
        self.inner.read_order(ensemble)
    }

    fn call(
        &self,
        keeper: KeeperId,
        mut request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        Box::pin(async move {
            let endpoint = self.scheduled.as_ref().map(|_| {
                self.faults
                    .packet_endpoint(self.identity(), keeper, &request)
            });
            if let (Some(io), Some(endpoint)) = (&self.scheduled, &endpoint) {
                io.complete(Effect::new(Owner::Logkeeper, endpoint, "packet.request"))
                    .await
                    .map_err(|_| TransportError::TimedOut)?;
            }
            let principal = self.identity().as_str().to_owned();
            if self.faults.partitions.lock().contains(&(principal.clone(), keeper)) {
                return Err(TransportError::Unreachable);
            }
            if let Request::Append { stream, head, .. } = &request
                && self.faults.held_publication.lock().get(&(principal.clone(), keeper, *stream))
                    .is_some_and(|through| head > through)
            {
                return std::future::pending().await;
            }
            let authority = match &request {
                Request::Append { stream, chain_head, .. } => Some((*stream, *chain_head)),
                Request::FinishPublication { stream, published, .. } => published.statement.head().map(|head| (*stream, head.link)),
                _ => None,
            };
            if let Some((stream, link)) = authority
                && self.faults.held_authority.lock().get(&(principal, keeper, stream)).is_some_and(|through| link > *through)
            {
                return std::future::pending().await;
            }
            let delay = self.faults.slow.lock().get(&keeper).copied();
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            strip(&self.faults.uncertified.lock(), &mut request);
            let result = self.inner.call(keeper, request).await;
            if let (Some(io), Some(endpoint)) = (&self.scheduled, &endpoint) {
                io.complete(Effect::new(Owner::Logkeeper, endpoint, "packet.reply"))
                    .await
                    .map_err(|_| TransportError::TimedOut)?;
            }
            result
        })
    }
}

/// Drop the certified head and links a request piggybacks for a suppressed stream.
fn strip(uncertified: &HashSet<StreamId>, request: &mut Request) {
    match request {
        Request::Seal { stream, certified, .. }
        | Request::Prepare { stream, certified, .. }
        | Request::Sync {
            stream, certified, ..
        }
        | Request::Append {
            stream, certified, ..
        } if uncertified.contains(stream) => *certified = None,
        Request::Envelope(requests) => {
            for request in requests {
                strip(uncertified, request);
            }
        }
        _ => {}
    }
}

/// The in-process keepers of an in-memory cluster.
#[derive(Default)]
pub(super) struct Nodes {
    pub keepers: Mutex<BTreeMap<KeeperId, Node>>,
}

pub(super) struct Node {
    /// `None` while the keeper is stopped.
    pub keeper: Option<Keeper>,
    pub enrollment: Reply,
}

/// A principal's socketless transport to the in-memory keepers.
pub(super) struct Memory {
    pub nodes: Arc<Nodes>,
    pub identity: Identity,
}

impl Transport for Memory {
    fn identity(&self) -> &Identity {
        &self.identity
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        Box::pin(async move {
            let running = {
                let keepers = self.nodes.keepers.lock();
                let node = keepers.get(&keeper).ok_or(TransportError::Unreachable)?;
                if matches!(request, Request::Enrollment) && node.keeper.is_some() {
                    return Ok(node.enrollment.clone());
                }
                node.keeper.clone().ok_or(TransportError::Unreachable)?
            };
            running.call(&self.identity, request).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polling_quorum_routes_in_a_different_order_preserves_packet_identity() {
        let principal = Identity::from_static("urn:logkeeper:client:writer");
        let request = Request::HeadShare {
            stream: StreamId(3),
        };
        let before = Faults::default();
        let left = before.packet_endpoint(&principal, KeeperId(1), &request);
        let right = before.packet_endpoint(&principal, KeeperId(2), &request);

        let after = Faults::default();
        assert_eq!(
            after.packet_endpoint(&principal, KeeperId(2), &request),
            right
        );
        assert_eq!(
            after.packet_endpoint(&principal, KeeperId(1), &request),
            left
        );
        assert_ne!(
            after.packet_endpoint(&principal, KeeperId(1), &request),
            left
        );
    }
}
