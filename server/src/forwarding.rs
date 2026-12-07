//! WAL and checkpoint work are delivered by independent owner lanes.

use std::{collections::{BTreeMap, HashMap, HashSet}, io, sync::Arc, time::Duration};

use logkeeper_contract::{AdvanceStream, BoxFuture, FeedKey, IdentityVerifier, KeeperId, OwnerReadError, Scope, SourceIncarnation};
use logkeeper_keeper::SegmentStore;
use logkeeper_net::{Discovery, Transport};
use logkeeper_proto::{ConditionalObjects, LeaseDirectory, ViewSnapshot};
use tokio::{sync::{Notify, Semaphore, mpsc}, task::JoinSet};
use tokio_util::sync::CancellationToken;

use crate::{AdvanceDelivery, AdvanceForwarder};

const TURN: Duration = Duration::from_secs(3);
const RETRY: Duration = Duration::from_millis(250);
const DISPATCH: Duration = Duration::from_millis(50);
const BATCH: usize = 128;
const CONCURRENT: usize = 32;

pub(crate) struct DirectoryDiscovery {
    objects: Arc<dyn ConditionalObjects>,
    verifier: Arc<dyn IdentityVerifier>,
    leases: LeaseDirectory,
    members: std::sync::RwLock<Arc<[SourceIncarnation]>>,
}

impl DirectoryDiscovery {
    pub(crate) fn new(scope: Scope, objects: Arc<dyn ConditionalObjects>, verifier: Arc<dyn IdentityVerifier>) -> Self {
        Self { objects, verifier, leases: LeaseDirectory::new(scope), members: Default::default() }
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
                let at = members.binary_search_by_key(&keeper, |member| member.keeper)
                    .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "keeper has left the directory"))?;
                members[at]
            };
            let lease = self.leases.read(self.objects.as_ref(), self.verifier.as_ref(), member).await
                .map_err(|error| io::Error::other(format!("keeper directory lease: {error:?}")))?;
            match lease {
                Some((lease, None)) => Ok(lease.address),
                _ => Err(io::Error::new(io::ErrorKind::NotFound, "keeper has no current endpoint")),
            }
        })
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

pub(crate) struct RoutingPublisher {
    updates: mpsc::UnboundedSender<RoutingUpdate>,
    discovered: mpsc::UnboundedReceiver<Scope>,
}

impl RoutingPublisher {
    pub(crate) fn publish(&self, update: RoutingUpdate) { let _ = self.updates.send(update); }

    pub(crate) fn discovered(&mut self) -> Vec<Scope> {
        (0..BATCH).map_while(|_| self.discovered.try_recv().ok()).collect()
    }
}

pub(crate) fn start(
    store: Arc<SegmentStore>, stop: CancellationToken, background: &mut JoinSet<io::Result<()>>,
) -> RoutingPublisher {
    let (updates, receive) = mpsc::unbounded_channel();
    let (discovered, events) = mpsc::unbounded_channel();
    background.spawn(async move {
        let _ = stop.run_until_cancelled(run(store, receive, discovered)).await;
        Ok(())
    });
    RoutingPublisher { updates, discovered: events }
}

struct ActiveView {
    epoch: u64,
    transport_revision: u64,
    streams: BTreeMap<FeedKey, Route>,
}

struct Route {
    stream: AdvanceStream,
    stop: CancellationToken,
    peers: Vec<Signals>,
}

impl Drop for Route {
    fn drop(&mut self) { self.stop.cancel(); }
}

#[derive(Default)]
struct Signals {
    source: Arc<Notify>,
    checkpoint: Arc<Notify>,
}

async fn run(
    store: Arc<SegmentStore>, mut updates: mpsc::UnboundedReceiver<RoutingUpdate>,
    discovered: mpsc::UnboundedSender<Scope>,
) {
    let mut views = HashMap::<Scope, ActiveView>::new();
    let mut waiting = HashSet::new();
    let capacity = Arc::new(Semaphore::new(CONCURRENT));
    let mut tick = tokio::time::interval(DISPATCH);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            update = updates.recv() => {
                let Some(update) = update else { return };
                if views.get(&update.scope).is_some_and(|prior| {
                    (update.epoch, update.transport_revision) <= (prior.epoch, prior.transport_revision)
                }) { continue; }
                waiting.remove(&update.scope);
                let members: Vec<_> = update.view.members.iter().map(|member| member.keeper).collect();
                let streams = update.view.ranges.into_iter().map(|range| {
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
                    let route = Route::start(store.clone(), update.transport.clone(), stream, update.epoch, &members, previous, capacity.clone());
                    (route.stream.range.start.clone(), route)
                }).collect();
                views.insert(update.scope, ActiveView { epoch: update.epoch, transport_revision: update.transport_revision, streams });
            }
            _ = tick.tick() => {
                for (scope, key) in store.take_advance_dispatch(BATCH) {
                    if let Some(view) = views.get(&scope) {
                        if let Some((_, route)) = view.streams.range(..=key).next_back() { route.source(); }
                    } else if waiting.insert(scope.clone()) {
                        let _ = discovered.send(scope);
                    }
                }
                for stream in store.take_checkpoint_dispatch(BATCH) {
                    if let Some(route) = views.get(&stream.scope).and_then(|view| view.streams.get(&stream.range.start))
                        && route.stream == stream
                    {
                        route.checkpoint();
                    }
                }
            }
        }
    }
}

impl Route {
    fn start(store: Arc<SegmentStore>, transport: Arc<dyn Transport>, stream: AdvanceStream, view: u64, members: &[KeeperId], previous: Option<(u64, &[KeeperId])>, capacity: Arc<Semaphore>) -> Self {
        let stop = CancellationToken::new();
        let local = KeeperId(transport.node_id().0);
        let forwarder = Arc::new(AdvanceForwarder::new(store.clone(), transport, stream.clone(), view, members));
        let is_owner = forwarder.owners().contains(&local);
        let peers = forwarder.owners().iter().map(|&owner| {
            let signals = Signals::default();
            if members.contains(&local) {
                let (store, forwarder, stop, ready, capacity, scope) = (store.clone(), forwarder.clone(), stop.clone(),
                    signals.source.clone(), capacity.clone(), stream.scope.clone());
                tokio::spawn(async move {
                    let _ = stop.run_until_cancelled(source_lane(&store, &forwarder, &scope, owner, &ready, &capacity)).await;
                });
            }
            if is_owner && owner != local {
                let (forwarder, stop, ready, capacity) = (forwarder.clone(), stop.clone(), signals.checkpoint.clone(), capacity.clone());
                tokio::spawn(async move {
                    let _ = stop.run_until_cancelled(checkpoint_lane(&forwarder, owner, &ready, &capacity)).await;
                });
            }
            if let Some((epoch, previous)) = previous && previous.contains(&local) && !previous.contains(&owner) {
                let (forwarder, stop, capacity) = (forwarder.clone(), stop.clone(), capacity.clone());
                tokio::spawn(async move {
                    let _ = stop.run_until_cancelled(handoff_lane(&forwarder, owner, epoch, &capacity)).await;
                });
            }
            signals
        }).collect();
        let route = Self { stream, stop, peers };
        route.source();
        route.checkpoint();
        route
    }

    fn source(&self) {
        for peer in &self.peers { peer.source.notify_one(); }
    }
    fn checkpoint(&self) {
        for peer in &self.peers { peer.checkpoint.notify_one(); }
    }
}

async fn source_lane(
    store: &Arc<SegmentStore>, forwarder: &AdvanceForwarder, scope: &Scope,
    owner: KeeperId, ready: &Notify, capacity: &Semaphore,
) {
    loop {
        ready.notified().await;
        let cut = loop {
            let store = store.clone();
            let scope = scope.clone();
            match tokio::task::spawn_blocking(move || store.sample_source_cut(&scope)).await {
                Ok(Ok(cut)) => break cut,
                _ => tokio::time::sleep(RETRY).await,
            }
        };
        loop {
            let permit = capacity.acquire().await.expect("forwarding capacity");
            let result = tokio::time::timeout(TURN, forwarder.forward(owner, &cut)).await;
            drop(permit);
            match result {
                Ok(Ok(AdvanceDelivery::WatermarkDelivered)) => break,
                Ok(Ok(_)) => continue,
                _ => tokio::time::sleep(RETRY).await,
            }
        }
    }
}

async fn checkpoint_lane(forwarder: &AdvanceForwarder, owner: KeeperId, ready: &Notify, capacity: &Semaphore) {
    let mut after = None;
    loop {
        ready.notified().await;
        loop {
            let permit = capacity.acquire().await.expect("checkpoint capacity");
            let result = tokio::time::timeout(TURN, forwarder.replicate_checkpoint(owner, after.as_ref())).await;
            drop(permit);
            match result {
                Ok(Ok(Some(position))) => after = Some(position),
                Ok(Ok(None)) => break,
                result => {
                    if matches!(result, Ok(Err(OwnerReadError::Busy))) { after = None; }
                    tokio::time::sleep(RETRY).await;
                }
            }
        }
    }
}

async fn handoff_lane(forwarder: &AdvanceForwarder, owner: KeeperId, previous: u64, capacity: &Semaphore) {
    let mut after = None;
    loop {
        let permit = capacity.acquire().await.expect("checkpoint hand-off capacity");
        let result = tokio::time::timeout(TURN, forwarder.hand_off_checkpoint(owner, previous, after.as_ref())).await;
        drop(permit);
        match result {
            Ok(Ok(Some(position))) => after = Some(position),
            Ok(Ok(None)) => return,
            _ => tokio::time::sleep(RETRY).await,
        }
    }
}
