//! WAL and checkpoint work are delivered by independent owner lanes.

use std::{collections::{BTreeMap, HashMap, HashSet}, io, sync::Arc, time::Duration};

use logkeeper_contract::{AdvanceStream, BoxFuture, FeedKey, IdentityVerifier, KeeperId, OwnerReadError, Scope, SourceIncarnation};
use logkeeper_keeper::{SegmentStore, SourceCut};
use logkeeper_net::{Discovery, Transport};
use logkeeper_proto::{ConditionalObjects, LeaseDirectory, ViewSnapshot};
use tokio::{sync::{Notify, Semaphore, mpsc, oneshot}, task::JoinSet};
use tokio_util::sync::CancellationToken;

use crate::{AdvanceDelivery, AdvanceForwarder, range_policy::{self, RangeProposal, RateWork}};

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

struct Drain {
    scope: Scope,
    epoch: u64,
    cut: SourceCut,
    done: oneshot::Sender<()>,
}

pub(crate) struct RoutingPublisher {
    updates: mpsc::UnboundedSender<RoutingUpdate>,
    discovered: mpsc::UnboundedReceiver<Scope>,
    proposals: mpsc::UnboundedReceiver<RangeProposal>,
    drains: mpsc::UnboundedSender<Drain>,
}

impl RoutingPublisher {
    pub(crate) fn publish(&self, update: RoutingUpdate) { let _ = self.updates.send(update); }

    pub(crate) fn drain(&self, scope: Scope, epoch: u64, cut: SourceCut) -> oneshot::Receiver<()> {
        let (done, receiver) = oneshot::channel();
        let _ = self.drains.send(Drain { scope, epoch, cut, done });
        receiver
    }

    pub(crate) fn discovered(&mut self) -> Vec<Scope> {
        (0..BATCH).map_while(|_| self.discovered.try_recv().ok()).collect()
    }    pub(crate) fn proposals(&mut self) -> Vec<RangeProposal> {
        (0..BATCH).map_while(|_| self.proposals.try_recv().ok()).collect()
    }

}

pub(crate) fn start(
    store: Arc<SegmentStore>, stop: CancellationToken, background: &mut JoinSet<io::Result<()>>,
) -> RoutingPublisher {
    let (updates, receive) = mpsc::unbounded_channel();
    let (discovered, events) = mpsc::unbounded_channel();
    let (proposals, proposals_read) = mpsc::unbounded_channel();
    let (drains, drain_requests) = mpsc::unbounded_channel();
    background.spawn(async move {
        let _ = stop.run_until_cancelled(run(store, receive, discovered, proposals, drain_requests)).await;
        Ok(())
    });
    RoutingPublisher { updates, discovered: events, proposals: proposals_read, drains }
}

struct ActiveView {
    epoch: u64,
    transport_revision: u64,
    streams: BTreeMap<FeedKey, Route>,
    closed: HashMap<AdvanceStream, Route>,
    siblings: HashMap<AdvanceStream, AdvanceStream>,
}

struct Route {
    stream: AdvanceStream,
    stop: CancellationToken,
    peers: Vec<Signals>,
    forwarder: Arc<AdvanceForwarder>,
    local_owner: bool,
    forward_source: bool,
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
    discovered: mpsc::UnboundedSender<Scope>, proposals: mpsc::UnboundedSender<RangeProposal>,
    mut drains: mpsc::UnboundedReceiver<Drain>,
) {
    let mut views = HashMap::<Scope, ActiveView>::new();
    let mut waiting = HashSet::new();
    let (retry, mut retries) = mpsc::unbounded_channel::<(u64, AdvanceStream)>();
    let mut rate_work = RateWork::default();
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
                    let route = Route::start(store.clone(), update.transport.clone(), stream, update.epoch, &members, previous, true, capacity.clone());
                    (route.stream.range.start.clone(), route)
                }).collect();
                let local = KeeperId(update.transport.node_id().0);
                let local_source = update.view.members.binary_search_by_key(&local, |member| member.keeper)
                    .ok().map(|index| update.view.members[index]);
                let mut closed = HashMap::new();
                let mut siblings = HashMap::new();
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
                        AdvanceForwarder::new(store.clone(), update.transport.clone(), stream.clone(), update.epoch, &members)
                    }).collect::<Vec<_>>().into();
                    for stream in change.predecessors {
                        let previous = update.predecessor.as_ref().map(|(epoch, before)| {
                            let members: Vec<_> = before.members.iter().map(|member| member.keeper).collect();
                            (*epoch, stream.owners(&members))
                        });
                        let previous = previous.as_ref().map(|(view, owners)| (*view, owners.as_slice()));
                        let route = Route::start(store.clone(), update.transport.clone(), stream.clone(), update.epoch,
                            &members, previous, source_marks, capacity.clone());
                        if let Some(source) = local_source {
                            route.boundaries(store.clone(), update.transport.clone(), update.epoch, &members, source,
                                change.view, successors.clone(), capacity.clone());
                        }
                        closed.insert(stream, route);
                    }
                }
                let now = logkeeper_keeper::wall_us();
                for route in streams.values().filter(|route| route.local_owner) {
                    rate_work.at(route.stream.clone(), now);
                }
                views.insert(update.scope, ActiveView { epoch: update.epoch, transport_revision: update.transport_revision, streams, closed, siblings });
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
            _ = tick.tick() => {
                for (scope, key) in store.take_advance_dispatch(BATCH) {
                    if let Some(view) = views.get(&scope) {
                        if let Some((_, route)) = view.streams.range(..=key).next_back() { route.source(); }
                    } else if waiting.insert(scope.clone()) {
                        let _ = discovered.send(scope);
                    }
                }
                let now = logkeeper_keeper::wall_us();
                for stream in store.take_range_activity(BATCH) {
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
                        let _ = proposals.send(proposal);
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
                for stream in store.take_checkpoint_dispatch(BATCH) {
                    if let Some(route) = views.get(&stream.scope).and_then(|view| {
                        view.streams.get(&stream.range.start).filter(|route| route.stream == stream).or_else(|| view.closed.get(&stream))
                    }) {
                        route.checkpoint();
                    }
                }
            }
        }
    }
}

impl Route {
    fn start(store: Arc<SegmentStore>, transport: Arc<dyn Transport>, stream: AdvanceStream, view: u64, members: &[KeeperId], previous: Option<(u64, &[KeeperId])>, forward_source: bool, capacity: Arc<Semaphore>) -> Self {
        let stop = CancellationToken::new();
        let local = KeeperId(transport.node_id().0);
        let forwarder = Arc::new(AdvanceForwarder::new(store.clone(), transport, stream.clone(), view, members));
        let is_owner = forwarder.owners().contains(&local);
        let peers = forwarder.owners().iter().map(|&owner| {
            let signals = Signals::default();
            if forward_source && members.contains(&local) {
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
        let route = Self { stream, stop, peers, forwarder, local_owner: is_owner, forward_source };
        route.checkpoint();
        route
    }

    fn boundaries(
        &self, store: Arc<SegmentStore>, transport: Arc<dyn Transport>, view: u64, members: &[KeeperId],
        source: SourceIncarnation, transition: u64, successors: Arc<[AdvanceForwarder]>, capacity: Arc<Semaphore>,
    ) {
        if source.incarnation >> 64 <= u128::from(transition) {
            for (index, successor) in successors.iter().enumerate() {
                for &owner in successor.owners() {
                    let (stop, store, predecessor, successors, capacity) =
                        (self.stop.clone(), store.clone(), self.stream.clone(), successors.clone(), capacity.clone());
                    tokio::spawn(async move {
                        let lane = forward_boundary(&store, predecessor, &successors[index], owner, &capacity);
                        let _ = stop.run_until_cancelled(lane).await;
                    });
                }
            }
        }
        let predecessor = Arc::new(AdvanceForwarder::new(store, transport, self.stream.clone(), view, members));
        for &owner in predecessor.owners() {
            let (stop, predecessor, successors, capacity) =
                (self.stop.clone(), predecessor.clone(), successors.clone(), capacity.clone());
            tokio::spawn(async move {
                let lane = finish_range(&predecessor, owner, transition, &successors, &capacity);
                let _ = stop.run_until_cancelled(lane).await;
            });
        }
    }

    fn source(&self) {
        for peer in &self.peers { peer.source.notify_one(); }
    }
    fn checkpoint(&self) {
        for peer in &self.peers { peer.checkpoint.notify_one(); }
    }
}

async fn drain_routes(
    lanes: Vec<(Arc<AdvanceForwarder>, CancellationToken)>, cut: SourceCut,
    capacity: Arc<Semaphore>, mut done: oneshot::Sender<()>,
) {
    // Drain work is explicit and one-shot. The normal dispatch turn still
    // visits only ready queues. Dropping this task aborts all outstanding turns.
    let mut tasks = JoinSet::new();
    for (forwarder, route) in lanes {
        for &owner in forwarder.owners() {
            let (forwarder, route, cut, capacity) = (forwarder.clone(), route.clone(), cut.clone(), capacity.clone());
            tasks.spawn(async move {
                let deliver = async {
                    while !try_deliver_cut(&forwarder, owner, &cut, &capacity).await {
                        tokio::time::sleep(RETRY).await;
                    }
                };
                route.run_until_cancelled(deliver).await.is_some()
            });
        }
    }
    loop {
        tokio::select! {
            _ = done.closed() => return,
            result = tasks.join_next() => match result {
                Some(Ok(true)) => {}
                None => { let _ = done.send(()); return; }
                _ => return,
            }
        }
    }
}

async fn try_deliver_cut(forwarder: &AdvanceForwarder, owner: KeeperId, cut: &SourceCut, capacity: &Semaphore) -> bool {
    loop {
        let permit = capacity.acquire().await.expect("forwarding capacity");
        let result = tokio::time::timeout(TURN, forwarder.forward(owner, cut)).await;
        drop(permit);
        match result {
            Ok(Ok(AdvanceDelivery::WatermarkDelivered)) => return true,
            Ok(Ok(_)) => continue,
            _ => return false,
        }
    }
}

async fn source_lane(
    store: &Arc<SegmentStore>, forwarder: &AdvanceForwarder, scope: &Scope,
    owner: KeeperId, ready: &Notify, capacity: &Semaphore,
) {
    // Every newly applied route certifies its own view, including if its local
    // WAL is idle. After a successful cut, wait for WAL work without a sweep.
    loop {
        loop {
            let store = store.clone();
            let scope = scope.clone();
            if let Ok(Ok(cut)) = tokio::task::spawn_blocking(move || store.sample_source_cut(&scope)).await
                && try_deliver_cut(forwarder, owner, &cut, capacity).await
            {
                break;
            }
            // A view change can reach this source before the owner. Refresh
            // the promise after a failed delivery even without any new WAL.
            tokio::time::sleep(RETRY).await;
        }
        ready.notified().await;
    }
}

async fn forward_boundary(
    store: &Arc<SegmentStore>, predecessor: AdvanceStream, successor: &AdvanceForwarder, owner: KeeperId, capacity: &Semaphore,
) {
    let marker = loop {
        let permit = capacity.acquire().await.expect("boundary numbering capacity");
        let (store, stream) = (store.clone(), predecessor.clone());
        let result = tokio::task::spawn_blocking(move || {
            let cut = store.sample_source_cut(&stream.scope)?;
            store.prepare_source_backfill(&stream, &cut)
        }).await;
        drop(permit);
        if let Ok(Ok(Some(backfill))) = result && let Some(marker) = backfill.marker {
            break marker;
        }
        tokio::time::sleep(RETRY).await;
    };
    loop {
        let permit = capacity.acquire().await.expect("boundary forwarding capacity");
        let result = tokio::time::timeout(TURN, successor.send_boundary(owner, marker.clone())).await;
        drop(permit);
        if matches!(result, Ok(Ok(()))) { return; }
        tokio::time::sleep(RETRY).await;
    }
}

async fn finish_range(
    predecessor: &AdvanceForwarder, owner: KeeperId, transition: u64,
    successors: &[AdvanceForwarder], capacity: &Semaphore,
) {
    let mut cursors = Vec::with_capacity(successors.len());
    for successor in successors {
        let cursor = loop {
            let mut found = None;
            for &candidate in successor.owners() {
                let permit = capacity.acquire().await.expect("range origin capacity");
                let result = tokio::time::timeout(TURN, successor.start_cursor(candidate)).await;
                drop(permit);
                if let Ok(Ok(cursor)) = result {
                    found = Some(cursor);
                    break;
                }
            }
            if let Some(cursor) = found { break cursor; }
            tokio::time::sleep(RETRY).await;
        };
        cursors.push(cursor);
    }
    loop {
        let permit = capacity.acquire().await.expect("range closure capacity");
        let result = tokio::time::timeout(TURN, predecessor.finish(owner, transition, cursors.clone())).await;
        drop(permit);
        if matches!(result, Ok(Ok(()))) { return; }
        tokio::time::sleep(RETRY).await;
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
