//! Start the delivery lanes selected by one installed route.

use std::{future::Future, sync::Arc};

use logkeeper_contract::{AdvanceStream, KeeperId, Scope};
use logkeeper_keeper::SegmentStore;
use logkeeper_net::Transport;
use tokio::sync::{Semaphore, watch};
use tokio_util::sync::CancellationToken;

use super::{Route, Signals, catchup_lane, checkpoint_lane, handoff_lane, source_lane};
use crate::{AdvanceForwarder, forwarding::pacing::HANDOFF_GRACE, metrics::ForwardingMetrics};

impl Route {
    pub(in crate::forwarding) fn start(
        store: Arc<SegmentStore>,
        metrics: Arc<ForwardingMetrics>,
        transport: Arc<dyn Transport>,
        stream: AdvanceStream,
        view: u64,
        members: Arc<[KeeperId]>,
        previous: Option<(u64, &[KeeperId])>,
        forward_source: bool,
        capacity: Arc<Semaphore>,
    ) -> Self {
        let local = KeeperId(transport.node_id().0);
        let forwarder = Arc::new(AdvanceForwarder::new(
            store.clone(),
            metrics,
            transport,
            stream.clone(),
            view,
            &members,
        ));
        let stop = CancellationToken::new();
        let launch = RouteTasks {
            store,
            forwarder: forwarder.clone(),
            stop: stop.clone(),
            capacity,
        };
        let local_owner = forwarder.owners().contains(&local);
        let source_member = forward_source && members.contains(&local);
        let relay_from = previous.filter(|(_, before)| before.contains(&local));
        let mut peers = Vec::with_capacity(forwarder.owners().len());
        for &owner in forwarder.owners() {
            let signals = Signals::default();
            if source_member {
                launch.source(&stream.scope, owner, &signals);
            }
            if local_owner && owner != local {
                launch.checkpoint(owner, &signals);
            }
            if let Some((epoch, before)) = relay_from
                && owner != local
            {
                launch.handoff(owner, epoch, !before.contains(&owner), &signals);
            }
            peers.push(signals);
        }
        let catchup =
            local_owner.then(|| launch.catchup(&members, previous.map(|(_, before)| before)));
        let route = Self {
            stream,
            stop,
            peers,
            forwarder,
            local_owner,
            forward_source,
            catchup,
        };
        route.checkpoint();
        route
    }
}

struct RouteTasks {
    store: Arc<SegmentStore>,
    forwarder: Arc<AdvanceForwarder>,
    stop: CancellationToken,
    capacity: Arc<Semaphore>,
}

impl RouteTasks {
    fn source(&self, scope: &Scope, owner: KeeperId, signals: &Signals) {
        let store = self.store.clone();
        let forwarder = self.forwarder.clone();
        let capacity = self.capacity.clone();
        let scope = scope.clone();
        let ready = signals.source.clone();
        self.spawn(async move {
            source_lane(&store, &forwarder, &scope, owner, &ready, &capacity).await;
        });
    }

    fn checkpoint(&self, owner: KeeperId, signals: &Signals) {
        let forwarder = self.forwarder.clone();
        let capacity = self.capacity.clone();
        let ready = signals.checkpoint.clone();
        let reset = signals.checkpoint_reset.clone();
        self.spawn(async move {
            checkpoint_lane(&forwarder, owner, &ready, &reset, &capacity).await;
        });
    }

    fn handoff(&self, owner: KeeperId, epoch: u64, newly_ranked: bool, signals: &Signals) {
        let forwarder = self.forwarder.clone();
        let capacity = self.capacity.clone();
        let ready = signals.handoff.clone();
        self.spawn(async move {
            let relay = async {
                if !newly_ranked {
                    ready.notified().await;
                }
                loop {
                    handoff_lane(&forwarder, owner, epoch, &capacity).await;
                    ready.notified().await;
                }
            };
            let _ = tokio::time::timeout(HANDOFF_GRACE, relay).await;
        });
    }

    fn catchup(
        &self,
        members: &[KeeperId],
        previous: Option<&[KeeperId]>,
    ) -> watch::Sender<Option<u128>> {
        let (send, receive) = watch::channel(None);
        let (targets, departed) = catchup_targets(members, previous);
        let forwarder = self.forwarder.clone();
        let capacity = self.capacity.clone();
        self.spawn(async move {
            catchup_lane(forwarder, &targets, &departed, receive, capacity).await;
        });
        send
    }

    fn spawn(&self, lane: impl Future<Output = ()> + Send + 'static) {
        let stop = self.stop.clone();
        tokio::spawn(async move {
            let _ = stop.run_until_cancelled(lane).await;
        });
    }
}

pub(super) fn catchup_targets(
    members: &[KeeperId],
    previous: Option<&[KeeperId]>,
) -> (Vec<KeeperId>, Vec<KeeperId>) {
    let departed = previous.map_or_else(Vec::new, |owners| {
        owners
            .iter()
            .copied()
            .filter(|keeper| !members.contains(keeper))
            .collect()
    });
    (members.to_vec(), departed)
}
