//! WAL and checkpoint work are delivered by independent owner lanes.

use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
};

use logkeeper_contract::{
    AdvanceStream, BoxFuture, CellId, IdentityVerifier, KeeperId, Scope, SourceIncarnation,
    root_digest,
};
use logkeeper_keeper::{SegmentStore, SourceCut, wall_us};
use logkeeper_net::{Discovery, Transport};
use logkeeper_proto::{KeeperHint, LeaseDirectory, Objects, hint_object_key};
use tokio::{
    sync::{Semaphore, mpsc, oneshot},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

use crate::{
    metrics::{ForwardingLane, ForwardingMetrics},
    range_policy::{RangeProposal, RateWork},
};

// Forwarding turns make ordinary calls. A reader's held call may last longer.
mod dispatch;
mod pacing;
mod routes;
mod views;

use dispatch::BATCH;
use pacing::CONCURRENT;
use views::ActiveView;
pub(crate) use views::RoutingUpdate;

pub(crate) struct DirectoryDiscovery {
    objects: Arc<dyn Objects>,
    verifier: Arc<dyn IdentityVerifier>,
    leases: LeaseDirectory,
    cell: CellId,
    members: std::sync::RwLock<Arc<[SourceIncarnation]>>,
}

impl DirectoryDiscovery {
    pub(crate) fn new(
        scope: Scope,
        objects: Arc<dyn Objects>,
        verifier: Arc<dyn IdentityVerifier>,
    ) -> Self {
        Self {
            objects,
            verifier,
            cell: scope.cell.clone(),
            leases: LeaseDirectory::new(scope),
            members: Default::default(),
        }
    }

    pub(crate) fn set_members(&self, members: &[SourceIncarnation]) {
        *self.members.write().expect("directory members") = Arc::from(members);
    }
}

impl Discovery for DirectoryDiscovery {
    fn locate(&self, keeper: KeeperId) -> BoxFuture<'_, io::Result<String>> {
        Box::pin(async move {
            let member = {
                let members = self.members.read().expect("directory members");
                let at = members
                    .binary_search_by_key(&keeper, |member| member.keeper)
                    .map_err(|_| {
                        io::Error::new(io::ErrorKind::NotFound, "keeper has left the directory")
                    })?;
                members[at]
            };
            let lease = self
                .leases
                .read(self.objects.as_ref(), self.verifier.as_ref(), member)
                .await
                .map_err(|error| io::Error::other(format!("keeper directory lease: {error:?}")))?;
            let Some((lease, None)) = lease else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "keeper has no source assignment",
                ));
            };
            let hint = self
                .objects
                .get(&hint_object_key(self.cell.as_str(), keeper))
                .await
                .map_err(|error| io::Error::other(format!("keeper endpoint: {error:?}")))?;
            hint.and_then(|(bytes, _)| KeeperHint::decode(&bytes))
                .filter(|hint| {
                    hint.keeper == keeper
                        && root_digest(hint.address.as_bytes()) == lease.endpoint_digest
                })
                .map(|hint| hint.address)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "keeper has no authenticated endpoint",
                    )
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use logkeeper_contract::{PoolId, Zone};
    use logkeeper_proto::{HintState, KeeperLease, publish_hint};
    use logkeeper_testkit::{MemoryHints, TestIdentities};

    #[tokio::test]
    async fn forwarding_resolves_only_the_endpoint_authenticated_by_the_lease() {
        let scope = Scope {
            cell: CellId::new("cell").unwrap(),
            pool: PoolId::new("pool").unwrap(),
        };
        let keeper = KeeperId(1);
        let member = SourceIncarnation {
            keeper,
            incarnation: 1,
        };
        let identities = Arc::new(TestIdentities::new());
        let signer = identities.issue_node(
            keeper,
            scope.cell.clone(),
            PoolId::new(PoolId::KEEPERS).unwrap(),
        );
        let address = "127.0.0.1:5448";
        let objects = Arc::new(MemoryHints::new());
        let directory = DirectoryDiscovery::new(scope.clone(), objects.clone(), identities.clone());
        directory.set_members(&[member]);
        LeaseDirectory::new(scope.clone())
            .renew(
                objects.as_ref(),
                &signer,
                identities.as_ref(),
                KeeperLease {
                    member,
                    store_generation: 1,
                    renewed_ms: 10,
                    ttl_ms: 100,
                    drift_ms: 1,
                    endpoint_digest: root_digest(address.as_bytes()),
                },
            )
            .await
            .unwrap();
        let mut hint = KeeperHint::of(
            keeper,
            Zone::new("a").unwrap(),
            "127.0.0.1:5449",
            HintState::Active,
            110,
            1,
        );
        publish_hint(objects.as_ref(), scope.cell.as_str(), &hint, 10, &mut 0)
            .await
            .unwrap();
        assert_eq!(
            directory.locate(keeper).await.unwrap_err().kind(),
            io::ErrorKind::NotFound
        );

        hint.address = address.to_owned();
        hint.expires_at_ms = 111;
        publish_hint(objects.as_ref(), scope.cell.as_str(), &hint, 11, &mut 0)
            .await
            .unwrap();
        assert_eq!(directory.locate(keeper).await.unwrap(), address);
    }
}

struct Drain {
    scope: Scope,
    epoch: u64,
    cut: SourceCut,
    done: oneshot::Sender<()>,
}

pub(crate) struct RoutingPublisher {
    pub(crate) metrics: Arc<ForwardingMetrics>,
    updates: mpsc::Sender<(RoutingUpdate, oneshot::Sender<()>)>,
    proposals: Arc<Mutex<HashMap<Scope, RangeProposal>>>,
    drains: mpsc::Sender<Drain>,
}

impl RoutingPublisher {
    pub(crate) async fn publish(&self, update: RoutingUpdate) -> bool {
        let (installed, result) = oneshot::channel();
        let applied = self.updates.send((update, installed)).await.is_ok() && result.await.is_ok();
        if !applied {
            self.metrics.lane_failed(ForwardingLane::Dispatch);
        }
        applied
    }

    pub(crate) async fn drain(
        &self,
        scope: Scope,
        epoch: u64,
        cut: SourceCut,
    ) -> oneshot::Receiver<()> {
        let (done, receiver) = oneshot::channel();
        if self
            .drains
            .send(Drain {
                scope,
                epoch,
                cut,
                done,
            })
            .await
            .is_err()
        {
            self.metrics.lane_failed(ForwardingLane::Dispatch);
            eprintln!("logkeeper keeper: forwarding stopped before source drain submission");
        }
        receiver
    }

    pub(crate) fn proposals(&mut self) -> Vec<RangeProposal> {
        std::mem::take(&mut *self.proposals.lock().expect("range proposals"))
            .into_values()
            .collect()
    }
}

pub(crate) fn start(
    store: Arc<SegmentStore>,
    metrics: Arc<ForwardingMetrics>,
    stop: CancellationToken,
    background: &mut JoinSet<io::Result<()>>,
) -> RoutingPublisher {
    // Membership submits the next update only after forwarding installs this
    // one. Each preceding view's handoff is installed in order.
    let (updates, receive) = mpsc::channel(1);
    let proposals = Arc::new(Mutex::new(HashMap::new()));
    let proposals_read = proposals.clone();
    let metrics_read = metrics.clone();
    let (drains, drain_requests) = mpsc::channel(BATCH);
    background.spawn(async move {
        let _ = stop
            .run_until_cancelled(run(store, metrics, receive, proposals, drain_requests))
            .await;
        Ok(())
    });
    RoutingPublisher {
        metrics: metrics_read,
        updates,
        proposals: proposals_read,
        drains,
    }
}

async fn run(
    store: Arc<SegmentStore>,
    metrics: Arc<ForwardingMetrics>,
    mut updates: mpsc::Receiver<(RoutingUpdate, oneshot::Sender<()>)>,
    proposals: Arc<Mutex<HashMap<Scope, RangeProposal>>>,
    mut drains: mpsc::Receiver<Drain>,
) {
    let mut views = HashMap::<Scope, ActiveView>::new();
    let (retry, mut retries) = mpsc::channel::<(u64, AdvanceStream)>(BATCH);
    let mut rate_work = RateWork::default();
    let capacity = Arc::new(Semaphore::new(CONCURRENT));
    loop {
        let deadline = rate_work.deadline();
        tokio::select! {
            update = updates.recv() => {
                let Some((update, installed)) = update else { return };
                if let Some(view) = views::install(&mut views, update, &store, &metrics, &capacity) {
                    let now = wall_us();
                    for route in view.streams.values().filter(|route| route.local_owner) {
                        rate_work.at(route.stream.clone(), now);
                    }
                }
                let _ = installed.send(());
            }
            Some(drain) = drains.recv() => {
                if let Some(view) = views.get(&drain.scope).filter(|view| view.epoch == drain.epoch) {
                    view.drain(drain.cut, capacity.clone(), drain.done);
                }
            }
            Some((epoch, stream)) = retries.recv() => {
                if views.get(&stream.scope).is_some_and(|view| view.epoch == epoch) {
                    rate_work.at(stream, wall_us().saturating_add(5_000_000));
                }
            }
            () = dispatch::due(&store, deadline) => {
                dispatch::run_turn(
                    &store, &mut views, &metrics, &mut rate_work, &proposals, &retry, &capacity,
                );
            }
        }
    }
}
