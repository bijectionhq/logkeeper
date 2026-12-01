//! Faults the harness injects between a principal's journal and the keepers
//! (H3, H9), and the in-memory transport of [`Cluster::in_memory`](super::Cluster::in_memory).

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use journal_contract::{BoxFuture, Identity};
use parking_lot::Mutex;

use super::dst::{Effect, Io, Owner};
use crate::stream::{
    keeper::Keeper,
    wire::{KeeperId, Reply, Request, StreamId, Transport, TransportError},
};

/// The cluster's injected faults, shared by every journal it opened.
#[derive(Default)]
pub(super) struct Faults {
    packets: AtomicU64,
    /// Principal and keeper pairs that cannot reach each other.
    pub partitions: Mutex<HashSet<(String, KeeperId)>>,
    /// Delay added to every call to a keeper.
    pub slow: Mutex<HashMap<KeeperId, Duration>>,
    /// Streams whose certified heads no request piggybacks.
    pub uncertified: Mutex<HashSet<StreamId>>,
}

impl Faults {
    pub(super) fn heal(&self) {
        self.partitions.lock().clear();
        self.slow.lock().clear();
        self.uncertified.lock().clear();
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
                let serial = self.faults.packets.fetch_add(1, Ordering::Relaxed);
                let stream = crate::stream::codec::stream(&request);
                format!(
                    "{:032x}/{serial}/{:032x}/{:?}",
                    keeper.0,
                    stream.0,
                    std::mem::discriminant(&request),
                )
            });
            if let (Some(io), Some(endpoint)) = (&self.scheduled, &endpoint) {
                io.complete(Effect::new(Owner::Logkeeper, endpoint, "packet.request"))
                    .await
                    .map_err(|_| TransportError::TimedOut)?;
            }
            let principal = self.identity().as_str().to_owned();
            if self.faults.partitions.lock().contains(&(principal, keeper)) {
                return Err(TransportError::Unreachable);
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
        Request::Seal {
            stream, certified, ..
        }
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
