//! WAL and checkpoint work are delivered by independent owner lanes.

use std::sync::Mutex;
use std::{
    collections::{BTreeMap, HashMap},
    io,
    sync::Arc,
    time::Duration,
};

use logkeeper_contract::{
    AdvanceStream, BoxFuture, CellId, FeedKey, IdentityVerifier, KeeperId, Scope, SourceIncarnation,
    root_digest,
};
use logkeeper_keeper::{OwnerCatchup, SegmentStore, SourceCut};
use logkeeper_net::{Discovery, Transport};
use logkeeper_proto::{KeeperHint, LeaseDirectory, Objects, ViewSnapshot, hint_object_key};
use tokio::{
    sync::{Semaphore, mpsc, oneshot},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

use crate::{
    AdvanceForwarder,
    metrics::{ForwardingLane, ForwardingMetrics},
    range_policy::{self, RangeProposal, RateWork},
};

// Forwarding turns make ordinary calls. A reader's held call may last longer.
mod pacing;
mod routes;
use pacing::{BoundaryWakeups, CONCURRENT};
use routes::{Route, drain_routes};

const BATCH: usize = 128;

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
                    io::Error::new(io::ErrorKind::NotFound, "keeper has no authenticated endpoint")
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

pub(crate) struct RoutingUpdate {
    pub scope: Scope,
    pub epoch: u64,
    pub transport_revision: u64,
    pub view: ViewSnapshot,
    pub predecessor: Option<(u64, ViewSnapshot)>,
    pub transport: Arc<dyn Transport>,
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
        let applied = self.updates.send((update, installed)).await.is_ok()
            && result.await.is_ok();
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

struct ActiveView {
    epoch: u64,
    transport_revision: u64,
    streams: BTreeMap<FeedKey, Route>,
    closed: HashMap<AdvanceStream, Route>,
    siblings: HashMap<AdvanceStream, AdvanceStream>,
    boundaries: BoundaryWakeups,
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
                if views.get(&update.scope).is_some_and(|prior| {
                    (update.epoch, update.transport_revision) <= (prior.epoch, prior.transport_revision)
                }) {
                    let _ = installed.send(());
                    continue;
                }
                if let Some((epoch, before)) = &update.predecessor {
                    store.install_owner_view(update.scope.clone(), *epoch, before);
                }
                // This worker cannot drain the store's wakes until the
                // matching routes have been installed below.
                store.install_owner_view(update.scope.clone(), update.epoch, &update.view);
                let members: Arc<[KeeperId]> = update.view.members.iter().map(|member| member.keeper).collect();
                let streams: BTreeMap<_, _> = update.view.ranges.into_iter().map(|range| {
                    let stream = AdvanceStream { scope: update.scope.clone(), range: range.bounds, birth: range.birth };
                    let previous = update.predecessor.as_ref().and_then(|(epoch, before)| {
                        let ranges = &before.ranges;
                        let at = ranges.binary_search_by(|range| range.bounds.start.cmp(&stream.range.start)).ok()?;
                        let prior = &ranges[at];
                        (prior.birth == stream.birth && prior.bounds == stream.range).then(|| {
                            let members: Vec<_> = before.members.iter().map(|member| member.keeper).collect();
                            (*epoch, stream.owners(&members))
                        })
                    });
                    let previous = previous.as_ref().map(|(epoch, owners)| (*epoch, owners.as_slice()));
                    let route = Route::start(store.clone(), metrics.clone(), update.transport.clone(), stream, update.epoch, members.clone(), previous, true, capacity.clone());
                    (route.stream.range.start.clone(), route)
                }).collect();
                let local = KeeperId(update.transport.node_id().0);
                let local_source = update.view.members.binary_search_by_key(&local, |member| member.keeper)
                    .ok().map(|index| update.view.members[index]);
                let mut closed = HashMap::new();
                let mut siblings = HashMap::new();
                let mut boundaries = BoundaryWakeups::new();
                for change in &update.view.transitions {
                    let change = change.scoped(&update.scope);
                    if let [left, right] = change.successors.as_slice()
                        && [left, right].into_iter().all(|stream| streams.get(&stream.range.start).is_some_and(|route| route.stream == *stream))
                    {
                        siblings.insert(left.clone(), right.clone());
                        siblings.insert(right.clone(), left.clone());
                    }
                    let source_marks = local_source.is_some_and(|source| source.incarnation >> 64 <= u128::from(change.view));
                    let successors: Arc<[_]> = change.successors.iter().map(|stream| {
                        AdvanceForwarder::new(store.clone(), metrics.clone(), update.transport.clone(), stream.clone(), update.epoch, &members)
                    }).collect::<Vec<_>>().into();
                    for stream in change.predecessors {
                        let previous = update.predecessor.as_ref().map(|(epoch, before)| {
                            let members: Vec<_> = before.members.iter().map(|member| member.keeper).collect();
                            (*epoch, stream.owners(&members))
                        });
                        let previous = previous.as_ref().map(|(view, owners)| (*view, owners.as_slice()));
                        let route = Route::start(store.clone(), metrics.clone(), update.transport.clone(), stream.clone(), update.epoch,
                            members.clone(), previous, source_marks, capacity.clone());
                        if let Some(source) = local_source {
                            route.boundaries(store.clone(), update.transport.clone(), update.epoch, &members, source,
                                change.view, successors.clone(), capacity.clone(), &mut boundaries);
                        }
                        closed.insert(stream, route);
                    }
                }
                let now = logkeeper_keeper::wall_us();
                for route in streams.values().filter(|route| route.local_owner) {
                    rate_work.at(route.stream.clone(), now);
                }
                views.insert(update.scope, ActiveView { epoch: update.epoch, transport_revision: update.transport_revision,
                    streams, closed, siblings, boundaries });
                let _ = installed.send(());
            }
            Some(drain) = drains.recv() => {
                if let Some(view) = views.get(&drain.scope).filter(|view| view.epoch == drain.epoch) {
                    let lanes = view.streams.values().chain(view.closed.values()).filter(|route| route.forward_source)
                        .map(|route| (route.forwarder.clone(), route.stop.clone())).collect();
                    tokio::spawn(drain_routes(lanes, drain.cut, capacity.clone(), drain.done));
                }
            }
            Some((epoch, stream)) = retries.recv() => {
                if views.get(&stream.scope).is_some_and(|view| view.epoch == epoch) {
                    rate_work.at(stream, logkeeper_keeper::wall_us().saturating_add(5_000_000));
                }
            }
            () = dispatch_due(&store, deadline) => {
                let dispatched = store.take_advance_dispatch(BATCH);
                if dispatched.len() == BATCH { store.advance_work().notify_one(); }
                for (scope, key) in dispatched {
                    if let Some(view) = views.get(&scope) {
                        if let Some((_, route)) = view.streams.range(..=key).next_back() { route.source(); }
                    }
                }
                let now = logkeeper_keeper::wall_us();
                let traffic = store.take_range_activity(BATCH);
                if traffic.len() == BATCH { store.advance_work().notify_one(); }
                for stream in traffic {
                    rate_work.at(stream, now);
                }
                for stream in rate_work.take(now, BATCH) {
                    let Some(view) = views.get(&stream.scope) else { continue };
                    let Some(route) = view.streams.get(&stream.range.start) else { continue };
                    if route.stream != stream || !route.local_owner { continue; }
                    let load = store.range_traffic(&stream);
                    if let Some(key) = load.hot_key
                        && let Some(proposal) = range_policy::split(&stream, view.epoch, key)
                    {
                        range_policy::offer(&proposals, proposal);
                    }
                    if load.cool
                        && let Some(sibling) = view.siblings.get(&stream)
                        && let Some(remote) = view.streams.get(&sibling.range.start)
                    {
                        let probe = range_policy::probe_merge(stream.clone(), sibling.clone(), view.epoch,
                            remote.forwarder.clone(), capacity.clone(), proposals.clone(), retry.clone());
                        tokio::spawn(probe);
                    }
                    if let Some(at) = load.reconsider_at_us { rate_work.at(stream, at); }
                }
                let checkpoints = store.take_checkpoint_dispatch(BATCH);
                if checkpoints.len() == BATCH { store.advance_work().notify_one(); }
                for stream in checkpoints {
                    if let Some(route) = views.get(&stream.scope).and_then(|view| {
                        view.streams.get(&stream.range.start).filter(|route| route.stream == stream).or_else(|| view.closed.get(&stream))
                    }) {
                        route.checkpoint();
                    }
                }
                let catchups = store.take_owner_catchups(BATCH);
                if catchups.len() == BATCH { store.advance_work().notify_one(); }
                for work in catchups {
                    let (stream, epoch) = match &work {
                        OwnerCatchup::Cold { stream, view, .. } | OwnerCatchup::Deliver { stream, view, .. } => (stream, *view),
                    };
                    let Some(view) = views.get_mut(&stream.scope).filter(|view| view.epoch == epoch) else { continue };
                    let ActiveView { streams, closed, boundaries, .. } = view;
                    let route = streams.get_mut(&stream.range.start).filter(|route| route.stream == *stream)
                        .or_else(|| closed.get_mut(stream));
                    let Some(route) = route else { continue };
                    match &work {
                        OwnerCatchup::Cold { generation, .. } => {
                            if let Some(catchup) = &route.catchup
                                && catchup.send(Some(*generation)).is_err()
                            {
                                metrics.lane_failed(ForwardingLane::Dispatch);
                            }
                        }
                        OwnerCatchup::Deliver { owner, generation, .. } => {
                            if route.redeliver(*owner, *generation, tokio::time::Instant::now())
                                && let Some(wakeups) = boundaries.get(&(stream.clone(), *owner))
                            {
                                for ready in wakeups { ready.notify_one(); }
                            }
                        }
                    }
                }
            }
        }
    }
}

async fn dispatch_due(store: &SegmentStore, deadline: Option<i64>) {
    match deadline {
        Some(at) => {
            let delay_us = at.saturating_sub(logkeeper_keeper::wall_us()).max(0) as u64;
            tokio::select! {
                () = store.advance_work().notified() => {}
                () = tokio::time::sleep(Duration::from_micros(delay_us)) => {}
            }
        }
        None => store.advance_work().notified().await,
    }
}
