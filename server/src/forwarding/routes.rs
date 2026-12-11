//! Forwarding lanes, owned by the lifetime of their installed route.

use std::sync::atomic::{AtomicBool, Ordering};
use std::{sync::Arc, time::Duration};

use logkeeper_contract::{AdvanceStream, KeeperId, OwnerReadError, Scope, SourceIncarnation};
use logkeeper_keeper::{SegmentStore, SourceCut};
use logkeeper_net::Transport;
use tokio::{
    sync::{Notify, Semaphore, oneshot, watch},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

use super::pacing::{
    BoundaryWakeups, CATCHUP_INTERVAL, CONCURRENT, HANDOFF_GRACE, MAX_RETRY, RETRY, TURN,
};
use crate::{
    AdvanceDelivery, AdvanceForwarder,
    metrics::{ForwardingLane, ForwardingMetrics},
};

pub(super) struct Route {
    pub(super) stream: AdvanceStream,
    pub(super) stop: CancellationToken,
    peers: Vec<Signals>,
    pub(super) forwarder: Arc<AdvanceForwarder>,
    pub(super) local_owner: bool,
    pub(super) forward_source: bool,
    pub(super) catchup: Option<watch::Sender<Option<u128>>>,
}

impl Drop for Route {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

#[derive(Default)]
struct Signals {
    source: Arc<Notify>,
    checkpoint: Arc<Notify>,
    checkpoint_reset: Arc<AtomicBool>,
    handoff: Arc<Notify>,
    redelivered: Option<(u128, tokio::time::Instant)>,
}

async fn backoff(delay: &mut Duration) {
    tokio::time::sleep(*delay).await;
    *delay = delay.saturating_mul(2).min(MAX_RETRY);
}

impl Route {
    pub(super) fn start(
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
        let stop = CancellationToken::new();
        let local = KeeperId(transport.node_id().0);
        let forwarder = Arc::new(AdvanceForwarder::new(
            store.clone(),
            metrics,
            transport,
            stream.clone(),
            view,
            &members,
        ));
        let is_owner = forwarder.owners().contains(&local);
        let peers = forwarder
            .owners()
            .iter()
            .map(|&owner| {
                let signals = Signals::default();
                if forward_source && members.contains(&local) {
                    let (store, forwarder, stop, ready, capacity, scope) = (
                        store.clone(),
                        forwarder.clone(),
                        stop.clone(),
                        signals.source.clone(),
                        capacity.clone(),
                        stream.scope.clone(),
                    );
                    tokio::spawn(async move {
                        let _ = stop
                            .run_until_cancelled(source_lane(
                                &store, &forwarder, &scope, owner, &ready, &capacity,
                            ))
                            .await;
                    });
                }
                if is_owner && owner != local {
                    let (forwarder, stop, ready, capacity, reset) = (
                        forwarder.clone(),
                        stop.clone(),
                        signals.checkpoint.clone(),
                        capacity.clone(),
                        signals.checkpoint_reset.clone(),
                    );
                    tokio::spawn(async move {
                        let _ = stop
                            .run_until_cancelled(checkpoint_lane(
                                &forwarder, owner, &ready, &reset, &capacity,
                            ))
                            .await;
                    });
                }
                if let Some((epoch, previous)) = previous
                    && previous.contains(&local)
                    && owner != local
                {
                    let (forwarder, stop, capacity, ready) = (
                        forwarder.clone(),
                        stop.clone(),
                        capacity.clone(),
                        signals.handoff.clone(),
                    );
                    let newly_ranked = !previous.contains(&owner);
                    tokio::spawn(async move {
                        let relay = async {
                            if !newly_ranked {
                                ready.notified().await;
                            }
                            loop {
                                handoff_lane(&forwarder, owner, epoch, &capacity).await;
                                ready.notified().await;
                            }
                        };
                        let _ = stop
                            .run_until_cancelled(tokio::time::timeout(HANDOFF_GRACE, relay))
                            .await;
                    });
                }
                signals
            })
            .collect();
        let catchup = is_owner.then(|| {
            let (send, receive) = watch::channel(None);
            let (forwarder, stop) = (forwarder.clone(), stop.clone());
            let (targets, departed) = catchup_targets(&members, previous.map(|(_, owners)| owners));
            tokio::spawn(async move {
                let _ = stop
                    .run_until_cancelled(catchup_lane(
                        forwarder, &targets, &departed, receive, capacity,
                    ))
                    .await;
            });
            send
        });
        let route = Self {
            stream,
            stop,
            peers,
            forwarder,
            local_owner: is_owner,
            forward_source,
            catchup,
        };
        route.checkpoint();
        route
    }

    pub(super) fn boundaries(
        &self,
        store: Arc<SegmentStore>,
        transport: Arc<dyn Transport>,
        view: u64,
        members: &[KeeperId],
        source: SourceIncarnation,
        transition: u64,
        successors: Arc<[AdvanceForwarder]>,
        capacity: Arc<Semaphore>,
        wakeups: &mut BoundaryWakeups,
    ) {
        if source.incarnation >> 64 <= u128::from(transition) {
            for (index, successor) in successors.iter().enumerate() {
                for &owner in successor.owners() {
                    let (stop, store, predecessor, successors, capacity) = (
                        self.stop.clone(),
                        store.clone(),
                        self.stream.clone(),
                        successors.clone(),
                        capacity.clone(),
                    );
                    let ready = Arc::new(Notify::new());
                    wakeups
                        .entry((successor.stream().clone(), owner))
                        .or_default()
                        .push(ready.clone());
                    tokio::spawn(async move {
                        let lane = async {
                            loop {
                                forward_boundary(
                                    &store,
                                    &predecessor,
                                    &successors[index],
                                    owner,
                                    &capacity,
                                )
                                .await;
                                ready.notified().await;
                            }
                        };
                        let _ = stop.run_until_cancelled(lane).await;
                    });
                }
            }
        }
        let predecessor = Arc::new(AdvanceForwarder::new(
            store,
            self.forwarder.metrics.clone(),
            transport,
            self.stream.clone(),
            view,
            members,
        ));
        for &owner in predecessor.owners() {
            let (stop, predecessor, successors, capacity) = (
                self.stop.clone(),
                predecessor.clone(),
                successors.clone(),
                capacity.clone(),
            );
            let ready = Arc::new(Notify::new());
            wakeups
                .entry((self.stream.clone(), owner))
                .or_default()
                .push(ready.clone());
            tokio::spawn(async move {
                let lane = async {
                    loop {
                        finish_range(&predecessor, owner, transition, &successors, &capacity).await;
                        ready.notified().await;
                    }
                };
                let _ = stop.run_until_cancelled(lane).await;
            });
        }
    }

    pub(super) fn source(&self) {
        for peer in &self.peers {
            peer.source.notify_one();
        }
    }
    pub(super) fn checkpoint(&self) {
        for peer in &self.peers {
            peer.checkpoint.notify_one();
        }
    }

    pub(super) fn redeliver(
        &mut self,
        owner: KeeperId,
        generation: u128,
        now: tokio::time::Instant,
    ) -> bool {
        let Some(index) = self
            .forwarder
            .owners()
            .iter()
            .position(|&peer| peer == owner)
        else {
            return false;
        };
        redeliver_peer(&mut self.peers[index], generation, now)
    }
}

fn redeliver_peer(peer: &mut Signals, generation: u128, now: tokio::time::Instant) -> bool {
    peer.source.notify_one();
    if let Some((last_gen, at)) = peer.redelivered
        && last_gen == generation
        && now.saturating_duration_since(at) < CATCHUP_INTERVAL
    {
        return false;
    }
    peer.redelivered = Some((generation, now));
    peer.checkpoint_reset.store(true, Ordering::Release);
    peer.checkpoint.notify_one();
    peer.handoff.notify_one();
    true
}

fn catchup_targets(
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

async fn catchup_lane(
    forwarder: Arc<AdvanceForwarder>,
    members: &[KeeperId],
    departed_owners: &[KeeperId],
    mut requested: watch::Receiver<Option<u128>>,
    capacity: Arc<Semaphore>,
) {
    let handoff_until = tokio::time::Instant::now() + HANDOFF_GRACE;
    while requested.changed().await.is_ok() {
        // A stream needs recovery only for its most recently observed
        // journal generation. Coalesce arrivals during a turn or its cooldown.
        let Some(generation) = *requested.borrow_and_update() else {
            continue;
        };
        let extra = if tokio::time::Instant::now() < handoff_until {
            departed_owners
        } else {
            &[]
        };
        for target_list in [members, extra] {
            for batch in target_list.chunks(CONCURRENT) {
                let mut requests = JoinSet::new();
                for &member in batch {
                    let forwarder = forwarder.clone();
                    let capacity = capacity.clone();
                    requests.spawn(async move {
                        let _permit = capacity.acquire().await.expect("owner catchup capacity");
                        if let failure @ (Ok(Err(_)) | Err(_)) = tokio::time::timeout(
                            TURN,
                            forwarder.request_catchup(member, generation),
                        )
                        .await
                        {
                            forwarder.metrics.lane_failed(ForwardingLane::Catchup);
                            eprintln!(
                                "logkeeper keeper: catch-up request at {member:?}: {failure:?}"
                            );
                        }
                    });
                }
                while let Some(result) = requests.join_next().await {
                    if let Err(error) = result {
                        forwarder.metrics.lane_failed(ForwardingLane::Catchup);
                        eprintln!("logkeeper keeper: catch-up task failed: {error}");
                    }
                }
            }
        }
        tokio::time::sleep(CATCHUP_INTERVAL).await;
    }
}

pub(super) async fn drain_routes(
    lanes: Vec<(Arc<AdvanceForwarder>, CancellationToken)>,
    cut: SourceCut,
    capacity: Arc<Semaphore>,
    mut done: oneshot::Sender<()>,
) {
    // Drain work is explicit and one-shot. The normal dispatch turn still
    // visits only ready queues. Dropping this task aborts all outstanding turns.
    let mut tasks = JoinSet::new();
    for (forwarder, route) in lanes {
        for &owner in forwarder.owners() {
            let (forwarder, route, cut, capacity) = (
                forwarder.clone(),
                route.clone(),
                cut.clone(),
                capacity.clone(),
            );
            tasks.spawn(async move {
                let deliver = async {
                    let mut delay = RETRY;
                    while !try_deliver_cut(&forwarder, owner, &cut, &capacity).await {
                        backoff(&mut delay).await;
                    }
                };
                route.run_until_cancelled(deliver).await.is_some()
            });
        }
    }
    loop {
        tokio::select! {
            _ = done.closed() => return,
            result = tasks.join_next() => {
                match result {
                    Some(Ok(true)) => {}
                    None => {
                        let _ = done.send(());
                        return;
                    }
                    _ => return,
                }
            }
        }
    }
}

async fn try_deliver_cut(
    forwarder: &AdvanceForwarder,
    owner: KeeperId,
    cut: &SourceCut,
    capacity: &Semaphore,
) -> bool {
    loop {
        let permit = capacity.acquire().await.expect("forwarding capacity");
        let result = tokio::time::timeout(TURN, forwarder.forward(owner, cut)).await;
        drop(permit);
        match result {
            Ok(Ok(AdvanceDelivery::WatermarkDelivered)) => return true,
            Ok(Ok(_)) => continue,
            error => {
                forwarder.metrics.lane_failed(ForwardingLane::Source);
                eprintln!("logkeeper keeper: source cut delivery at {owner:?}: {error:?}");
                return false;
            }
        }
    }
}

async fn source_lane(
    store: &Arc<SegmentStore>,
    forwarder: &AdvanceForwarder,
    scope: &Scope,
    owner: KeeperId,
    ready: &Notify,
    capacity: &Semaphore,
) {
    // Every newly applied route certifies its own view, including if its local
    // WAL is idle. After a successful cut, wait for WAL work without a sweep.
    loop {
        let mut delay = RETRY;
        loop {
            let store = store.clone();
            let scope = scope.clone();
            match tokio::task::spawn_blocking(move || store.sample_source_cut(&scope)).await {
                Ok(Ok(cut)) => {
                    if try_deliver_cut(forwarder, owner, &cut, capacity).await {
                        break;
                    }
                }
                failed => {
                    forwarder.metrics.lane_failed(ForwardingLane::Source);
                    eprintln!("logkeeper keeper: source cut sampling at {owner:?}: {failed:?}");
                }
            }
            // A view change can reach this source before the owner. Refresh
            // the promise after a failed delivery even without any new WAL.
            backoff(&mut delay).await;
        }
        ready.notified().await;
    }
}

async fn forward_boundary(
    store: &Arc<SegmentStore>,
    predecessor: &AdvanceStream,
    successor: &AdvanceForwarder,
    owner: KeeperId,
    capacity: &Semaphore,
) {
    let mut delay = RETRY;
    let marker = loop {
        let permit = capacity
            .acquire()
            .await
            .expect("boundary numbering capacity");
        let (store, stream) = (store.clone(), (*predecessor).clone());
        let result = tokio::task::spawn_blocking(move || {
            let cut = store.sample_source_cut(&stream.scope)?;
            store.prepare_source_backfill(&stream, &cut)
        })
        .await;
        drop(permit);
        if let Ok(Ok(Some(backfill))) = result
            && let Some(marker) = backfill.marker
        {
            break marker;
        }
        successor.metrics.lane_failed(ForwardingLane::Boundary);
        backoff(&mut delay).await;
    };
    let mut delay = RETRY;
    loop {
        let permit = capacity
            .acquire()
            .await
            .expect("boundary forwarding capacity");
        let result =
            tokio::time::timeout(TURN, successor.send_boundary(owner, marker.clone())).await;
        drop(permit);
        if matches!(result, Ok(Ok(()))) {
            return;
        }
        successor.metrics.lane_failed(ForwardingLane::Boundary);
        backoff(&mut delay).await;
    }
}

async fn finish_range(
    predecessor: &AdvanceForwarder,
    owner: KeeperId,
    transition: u64,
    successors: &[AdvanceForwarder],
    capacity: &Semaphore,
) {
    let mut cursors = Vec::with_capacity(successors.len());
    for successor in successors {
        let mut delay = RETRY;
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
                successor.metrics.lane_failed(ForwardingLane::Range);
            }
            if let Some(cursor) = found {
                break cursor;
            }
            backoff(&mut delay).await;
        };
        cursors.push(cursor);
    }
    let mut delay = RETRY;
    loop {
        let permit = capacity.acquire().await.expect("range closure capacity");
        let result =
            tokio::time::timeout(TURN, predecessor.finish(owner, transition, cursors.clone()))
                .await;
        drop(permit);
        if matches!(result, Ok(Ok(()))) {
            return;
        }
        predecessor.metrics.lane_failed(ForwardingLane::Range);
        backoff(&mut delay).await;
    }
}

async fn checkpoint_lane(
    forwarder: &AdvanceForwarder,
    owner: KeeperId,
    ready: &Notify,
    reset: &AtomicBool,
    capacity: &Semaphore,
) {
    let mut after = None;
    loop {
        ready.notified().await;
        let mut delay = RETRY;
        loop {
            if reset.swap(false, Ordering::AcqRel) {
                after = None;
            }
            let permit = capacity.acquire().await.expect("checkpoint capacity");
            let result =
                tokio::time::timeout(TURN, forwarder.replicate_checkpoint(owner, after.as_ref()))
                    .await;
            drop(permit);
            match result {
                Ok(Ok(Some(position))) => {
                    after = Some(position);
                    delay = RETRY;
                }
                Ok(Ok(None)) => break,
                result => {
                    forwarder.metrics.lane_failed(ForwardingLane::Checkpoint);
                    if delay == RETRY {
                        eprintln!("logkeeper keeper: checkpoint delivery at {owner:?}: {result:?}");
                    }
                    if matches!(result, Ok(Err(OwnerReadError::Busy))) {
                        after = None;
                    }
                    backoff(&mut delay).await;
                }
            }
        }
    }
}

async fn handoff_lane(
    forwarder: &AdvanceForwarder,
    owner: KeeperId,
    previous: u64,
    capacity: &Semaphore,
) {
    let mut after = None;
    let mut delay = RETRY;
    loop {
        let permit = capacity
            .acquire()
            .await
            .expect("checkpoint hand-off capacity");
        let result = tokio::time::timeout(
            TURN,
            forwarder.hand_off_checkpoint(owner, previous, after.as_ref()),
        )
        .await;
        drop(permit);
        match result {
            Ok(Ok(Some(position))) => {
                after = Some(position);
                delay = RETRY;
            }
            Ok(Ok(None)) => return,
            result => {
                forwarder.metrics.lane_failed(ForwardingLane::Handoff);
                if delay == RETRY {
                    eprintln!("logkeeper keeper: checkpoint hand-off at {owner:?}: {result:?}");
                }
                if matches!(result, Ok(Err(OwnerReadError::Busy))) {
                    after = None;
                }
                backoff(&mut delay).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn redeliver_rate_limits_retries_and_allows_retry_after_interval() {
        let mut peer = Signals::default();
        let t0 = tokio::time::Instant::now();
        assert!(redeliver_peer(&mut peer, 7, t0));
        assert!(peer.checkpoint_reset.swap(false, Ordering::AcqRel));

        // Duplicate catchup within CATCHUP_INTERVAL is suppressed.
        assert!(!redeliver_peer(
            &mut peer,
            7,
            t0 + CATCHUP_INTERVAL - Duration::from_millis(1)
        ));
        assert!(!peer.checkpoint_reset.load(Ordering::Acquire));

        // Once CATCHUP_INTERVAL has elapsed, the same generation can retry.
        assert!(redeliver_peer(&mut peer, 7, t0 + CATCHUP_INTERVAL));
        assert!(peer.checkpoint_reset.swap(false, Ordering::AcqRel));

        // A new generation bypasses the interval and triggers immediately.
        assert!(redeliver_peer(
            &mut peer,
            8,
            t0 + CATCHUP_INTERVAL + Duration::from_millis(1)
        ));
        assert!(peer.checkpoint_reset.load(Ordering::Acquire));
    }

    #[test]
    fn catchup_targets_include_departed_predecessor_owners_without_duplicates() {
        let members = [KeeperId(2), KeeperId(3)];
        let previous = [KeeperId(1), KeeperId(2)];
        let (targets, departed) = catchup_targets(&members, Some(&previous));
        assert_eq!(targets, vec![KeeperId(2), KeeperId(3)]);
        assert_eq!(departed, vec![KeeperId(1)]);
    }
}
