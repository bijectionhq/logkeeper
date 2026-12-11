//! Installs each signed view's routes and owns their lifetime.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use logkeeper_contract::{AdvanceStream, FeedKey, KeeperId, Scope};
use logkeeper_keeper::{SegmentStore, SourceCut};
use logkeeper_net::Transport;
use logkeeper_proto::ViewSnapshot;
use tokio::sync::{Semaphore, oneshot};

use super::{
    pacing::BoundaryWakeups,
    routes::{Route, drain_routes},
};
use crate::{AdvanceForwarder, metrics::ForwardingMetrics};

pub(crate) struct RoutingUpdate {
    pub scope: Scope,
    pub epoch: u64,
    pub transport_revision: u64,
    pub view: ViewSnapshot,
    pub predecessor: Option<(u64, ViewSnapshot)>,
    pub transport: Arc<dyn Transport>,
}

pub(super) struct ActiveView {
    pub(super) epoch: u64,
    transport_revision: u64,
    pub(super) streams: BTreeMap<FeedKey, Route>,
    pub(super) closed: HashMap<AdvanceStream, Route>,
    pub(super) siblings: HashMap<AdvanceStream, AdvanceStream>,
    pub(super) boundaries: BoundaryWakeups,
}

pub(super) fn install<'a>(
    active: &'a mut HashMap<Scope, ActiveView>,
    update: RoutingUpdate,
    store: &Arc<SegmentStore>,
    metrics: &Arc<ForwardingMetrics>,
    capacity: &Arc<Semaphore>,
) -> Option<&'a ActiveView> {
    if active.get(&update.scope).is_some_and(|prior| {
        (update.epoch, update.transport_revision) <= (prior.epoch, prior.transport_revision)
    }) {
        return None;
    }
    if let Some((epoch, before)) = &update.predecessor {
        store.install_owner_view(update.scope.clone(), *epoch, before);
    }
    // The dispatcher handles the store's wakes after the matching routes
    // have been installed.
    store.install_owner_view(update.scope.clone(), update.epoch, &update.view);

    let members: Arc<[KeeperId]> = update
        .view
        .members
        .iter()
        .map(|member| member.keeper)
        .collect();
    let local = KeeperId(update.transport.node_id().0);
    let local_source = update
        .view
        .members
        .binary_search_by_key(&local, |member| member.keeper)
        .ok()
        .map(|index| update.view.members[index]);
    let previous = update.predecessor.as_ref().map(|(epoch, before)| {
        let members: Vec<_> = before.members.iter().map(|member| member.keeper).collect();
        (*epoch, &before.ranges, members)
    });
    let start = |stream, previous: Option<(u64, &[KeeperId])>, source_marks| {
        Route::start(
            store.clone(),
            metrics.clone(),
            update.transport.clone(),
            stream,
            update.epoch,
            members.clone(),
            previous,
            source_marks,
            capacity.clone(),
        )
    };

    let mut streams = BTreeMap::new();
    for range in update.view.ranges {
        let stream = AdvanceStream {
            scope: update.scope.clone(),
            range: range.bounds,
            birth: range.birth,
        };
        let prior = previous.as_ref().and_then(|(epoch, ranges, keepers)| {
            let at = ranges
                .binary_search_by(|range| range.bounds.start.cmp(&stream.range.start))
                .ok()?;
            let prior = &ranges[at];
            (prior.birth == stream.birth && prior.bounds == stream.range)
                .then(|| (*epoch, stream.owners(keepers)))
        });
        let prior = prior
            .as_ref()
            .map(|(epoch, owners)| (*epoch, owners.as_slice()));
        let start_key = stream.range.start.clone();
        streams.insert(start_key, start(stream, prior, true));
    }

    let mut closed = HashMap::new();
    let mut siblings = HashMap::new();
    let mut boundaries = BoundaryWakeups::new();
    for change in &update.view.transitions {
        let change = change.scoped(&update.scope);
        if let [left, right] = change.successors.as_slice()
            && [left, right].into_iter().all(|stream| {
                streams
                    .get(&stream.range.start)
                    .is_some_and(|route| route.stream == *stream)
            })
        {
            siblings.insert(left.clone(), right.clone());
            siblings.insert(right.clone(), left.clone());
        }
        let source_marks =
            local_source.is_some_and(|source| source.incarnation >> 64 <= u128::from(change.view));
        let successors: Arc<[_]> = change
            .successors
            .iter()
            .map(|stream| {
                AdvanceForwarder::new(
                    store.clone(),
                    metrics.clone(),
                    update.transport.clone(),
                    stream.clone(),
                    update.epoch,
                    &members,
                )
            })
            .collect::<Vec<_>>()
            .into();
        for stream in change.predecessors {
            let prior = previous
                .as_ref()
                .map(|(epoch, _, keepers)| (*epoch, stream.owners(keepers)));
            let prior = prior
                .as_ref()
                .map(|(epoch, owners)| (*epoch, owners.as_slice()));
            let route = start(stream.clone(), prior, source_marks);
            if let Some(source) = local_source {
                route.boundaries(
                    store.clone(),
                    update.transport.clone(),
                    update.epoch,
                    &members,
                    source,
                    change.view,
                    successors.clone(),
                    capacity.clone(),
                    &mut boundaries,
                );
            }
            closed.insert(stream, route);
        }
    }

    let scope = update.scope;
    active.insert(
        scope.clone(),
        ActiveView {
            epoch: update.epoch,
            transport_revision: update.transport_revision,
            streams,
            closed,
            siblings,
            boundaries,
        },
    );
    active.get(&scope)
}

impl ActiveView {
    pub(super) fn drain(
        &self,
        cut: SourceCut,
        capacity: Arc<Semaphore>,
        done: oneshot::Sender<()>,
    ) {
        let lanes = self
            .streams
            .values()
            .chain(self.closed.values())
            .filter(|route| route.forward_source)
            .map(|route| (route.forwarder.clone(), route.stop.clone()))
            .collect();
        tokio::spawn(drain_routes(lanes, cut, capacity, done));
    }
}
