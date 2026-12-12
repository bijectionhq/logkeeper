//! WAL and checkpoint work are delivered by independent owner lanes.

use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
};

use logkeeper_contract::{
    AdvanceStream, BoxFuture, IdentityVerifier, KeeperId, Scope, SourceIncarnation,
};
use logkeeper_keeper::{SegmentStore, SourceCut, wall_us};
use logkeeper_net::{Discovery, Family, Transport};
use logkeeper_proto::{LeaseDirectory, Objects};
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
mod demand;
mod dispatch;
mod pacing;
mod routes;
mod views;

pub(crate) use demand::PoolDemand;
use dispatch::BATCH;
use pacing::CONCURRENT;
pub(crate) use pacing::HANDOFF_GRACE;
use views::ActiveView;
pub(crate) use views::RoutingUpdate;

pub(crate) struct DirectoryDiscovery {
    objects: Arc<dyn Objects>,
    verifier: Arc<dyn IdentityVerifier>,
    leases: LeaseDirectory,
    members: std::sync::RwLock<Arc<[SourceIncarnation]>>,
    /// The family of this keeper's own `listen` address.
    prefer: Family,
}

impl DirectoryDiscovery {
    pub(crate) fn new(
        scope: Scope,
        objects: Arc<dyn Objects>,
        verifier: Arc<dyn IdentityVerifier>,
        prefer: Family,
    ) -> Self {
        Self {
            objects,
            verifier,
            leases: LeaseDirectory::new(scope),
            members: Default::default(),
            prefer,
        }
    }

    pub(crate) fn set_members(&self, members: &[SourceIncarnation]) {
        *self.members.write().expect("directory members") = Arc::from(members);
    }
}

impl Discovery for DirectoryDiscovery {
    /// Every address of the keeper's signed presence, IPv4 and IPv6.
    fn locate(&self, keeper: KeeperId) -> BoxFuture<'_, io::Result<Vec<String>>> {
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
            self.leases
                .endpoints(self.objects.as_ref(), self.verifier.as_ref(), member)
                .await
                .map_err(|error| {
                    io::Error::other(format!("keeper directory admission: {error:?}"))
                })?
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "keeper has no authenticated endpoint",
                    )
                })
        })
    }

    fn prefer(&self) -> Family {
        self.prefer
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use logkeeper_contract::{CellId, PoolId, Zone};
    use logkeeper_proto::{Condition, HintState, KeeperHint, KeeperPresence, hint_object_key};
    use logkeeper_testkit::{MemoryHints, TestIdentities};

    /// Every address of the signed presence resolves, a dual-stack keeper's
    /// IPv4 and IPv6 alike; an unsigned rewrite resolves nothing.
    #[tokio::test]
    async fn forwarding_resolves_only_the_endpoint_authenticated_by_keeper_presence() {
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
        let addresses = ["[::1]:5448", "127.0.0.1:5448"];
        let objects = Arc::new(MemoryHints::new());
        let directory = DirectoryDiscovery::new(
            scope.clone(),
            objects.clone(),
            identities.clone(),
            Family::Ipv6,
        );
        assert_eq!(directory.prefer(), Family::Ipv6);
        directory.set_members(&[member]);
        let mut hint = KeeperHint::of(
            keeper,
            Zone::new("a").unwrap(),
            addresses,
            HintState::Active,
            110,
            1,
        );
        let presence = KeeperPresence::publish(
            objects.as_ref(),
            &scope.cell,
            hint.clone(),
            1,
            1,
            10,
            1,
            &signer,
            identities.as_ref(),
        )
        .await
        .unwrap();
        LeaseDirectory::new(scope.clone())
            .admit(
                objects.as_ref(),
                &signer,
                identities.as_ref(),
                member,
                &presence,
                10,
            )
            .await
            .unwrap();
        assert_eq!(
            directory.locate(keeper).await.unwrap(),
            vec!["127.0.0.1:5448".to_owned(), "[::1]:5448".to_owned()]
        );

        let key = hint_object_key(scope.cell.as_str(), keeper);
        let (_, tag) = objects.get(&key).await.unwrap().unwrap();
        hint.addresses = vec!["127.0.0.1:5449".to_owned()];
        objects
            .put_if(&key, hint.bytes().unwrap().into(), Condition::Matches(tag))
            .await
            .unwrap();
        assert!(directory.locate(keeper).await.is_err());
    }
}

struct Drain {
    scope: Scope,
    epoch: u64,
    cut: SourceCut,
    done: oneshot::Sender<()>,
}

enum RoutingChange {
    Install(RoutingUpdate),
    Idle(Scope),
}

pub(crate) struct RoutingPublisher {
    pub(crate) metrics: Arc<ForwardingMetrics>,
    updates: mpsc::Sender<(RoutingChange, oneshot::Sender<()>)>,
    proposals: Arc<Mutex<HashMap<Scope, RangeProposal>>>,
    drains: mpsc::Sender<Drain>,
}

impl RoutingPublisher {
    pub(crate) async fn publish(&self, update: RoutingUpdate) -> bool {
        self.update(RoutingChange::Install(update)).await
    }

    pub(crate) async fn retire(&self, demand: &PoolDemand, scope: &Scope) -> bool {
        let Ok(permit) = self.updates.reserve().await else {
            self.metrics.lane_failed(ForwardingLane::Dispatch);
            return demand.retire(&scope.pool, || {});
        };
        demand.retire(&scope.pool, || {
            self.take_proposal(scope);
            let (installed, _) = oneshot::channel();
            permit.send((RoutingChange::Idle(scope.clone()), installed));
        })
    }

    async fn update(&self, change: RoutingChange) -> bool {
        let (installed, result) = oneshot::channel();
        let applied = self.updates.send((change, installed)).await.is_ok() && result.await.is_ok();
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

    pub(crate) fn take_proposal(&self, scope: &Scope) -> Option<RangeProposal> {
        self.proposals.lock().expect("range proposals").remove(scope)
    }
}

pub(crate) fn start(
    store: Arc<SegmentStore>,
    metrics: Arc<ForwardingMetrics>,
    demand: Arc<PoolDemand>,
    stop: CancellationToken,
    background: &mut JoinSet<io::Result<()>>,
) -> RoutingPublisher {
    // Each follower waits for its own installation, preserving the order
    // of predecessor handoffs within a scope.
    let (updates, receive) = mpsc::channel(1);
    let proposals = Arc::new(Mutex::new(HashMap::new()));
    let proposals_read = proposals.clone();
    let metrics_read = metrics.clone();
    let (drains, drain_requests) = mpsc::channel(BATCH);
    background.spawn(async move {
        let _ = stop
            .run_until_cancelled(run(
                store,
                metrics,
                demand,
                receive,
                proposals,
                drain_requests,
            ))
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
    demand: Arc<PoolDemand>,
    mut updates: mpsc::Receiver<(RoutingChange, oneshot::Sender<()>)>,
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
                let Some((change, installed)) = update else {
                    return;
                };
                match change {
                    RoutingChange::Install(update) => {
                        if let Some(view) = views::install(
                            &mut views,
                            update,
                            &store,
                            &metrics,
                            &capacity,
                        ) {
                            let now = wall_us();
                            for route in view.streams.values().filter(|route| route.local_owner) {
                                rate_work.at(route.stream.clone(), now);
                            }
                        }
                    }
                    RoutingChange::Idle(scope) => {
                        views.remove(&scope);
                        rate_work.remove_scope(&scope);
                    }
                }
                let _ = installed.send(());
            }
            Some(drain) = drains.recv() => {
                if let Some(view) = views
                    .get(&drain.scope)
                    .filter(|view| view.epoch == drain.epoch)
                {
                    view.drain(drain.cut, capacity.clone(), drain.done);
                }
            }
            Some((epoch, stream)) = retries.recv() => {
                if views
                    .get(&stream.scope)
                    .is_some_and(|view| view.epoch == epoch)
                {
                    rate_work.at(stream, wall_us().saturating_add(5_000_000));
                }
            }
            () = dispatch::due(&store, deadline) => {
                dispatch::run_turn(
                    &store,
                    &mut views,
                    &metrics,
                    &demand,
                    &mut rate_work,
                    &proposals,
                    &retry,
                    &capacity,
                );
            }
        }
    }
}
