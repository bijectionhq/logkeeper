//! Dispatches durable store work to routes in the installed view.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use logkeeper_contract::{AdvanceStream, Scope};
use logkeeper_keeper::{OwnerCatchup, SegmentStore, wall_us};
use tokio::sync::{Semaphore, mpsc};

use super::views::ActiveView;
use crate::{
    membership::PoolDemand,
    metrics::{ForwardingLane, ForwardingMetrics},
    range_policy::{self, RangeProposal, RateWork},
};

pub(super) const BATCH: usize = 128;

pub(super) async fn due(store: &SegmentStore, deadline: Option<i64>) {
    match deadline {
        Some(at) => {
            let delay_us = at.saturating_sub(wall_us()).max(0) as u64;
            tokio::select! {
                () = store.advance_work().notified() => {}
                () = tokio::time::sleep(Duration::from_micros(delay_us)) => {}
            }
        }
        None => store.advance_work().notified().await,
    }
}

pub(super) fn run_turn(
    store: &SegmentStore,
    views: &mut HashMap<Scope, ActiveView>,
    metrics: &ForwardingMetrics,
    demand: &PoolDemand,
    rate_work: &mut RateWork,
    proposals: &Arc<Mutex<HashMap<Scope, RangeProposal>>>,
    retry: &mpsc::Sender<(u64, AdvanceStream)>,
    capacity: &Arc<Semaphore>,
) {
    for (scope, key) in take_batch(store, SegmentStore::take_advance_dispatch) {
        if let Some(view) = views.get(&scope) {
            if let Some((_, route)) = view.streams.range(..=key).next_back() {
                route.source();
            }
        } else {
            demand.request(&scope);
        }
    }
    dispatch_ranges(store, views, rate_work, proposals, retry, capacity);
    for stream in take_batch(store, SegmentStore::take_checkpoint_dispatch) {
        if let Some(route) = views.get(&stream.scope).and_then(|view| {
            view.streams
                .get(&stream.range.start)
                .filter(|route| route.stream == stream)
                .or_else(|| view.closed.get(&stream))
        }) {
            route.checkpoint();
        }
    }
    dispatch_catchups(store, views, metrics);
}

fn take_batch<T>(
    store: &SegmentStore,
    take: impl FnOnce(&SegmentStore, usize) -> Vec<T>,
) -> Vec<T> {
    let batch = take(store, BATCH);
    if batch.len() == BATCH {
        store.advance_work().notify_one();
    }
    batch
}

fn dispatch_ranges(
    store: &SegmentStore,
    views: &HashMap<Scope, ActiveView>,
    rate_work: &mut RateWork,
    proposals: &Arc<Mutex<HashMap<Scope, RangeProposal>>>,
    retry: &mpsc::Sender<(u64, AdvanceStream)>,
    capacity: &Arc<Semaphore>,
) {
    let now = wall_us();
    for stream in take_batch(store, SegmentStore::take_range_activity) {
        rate_work.at(stream, now);
    }
    for stream in rate_work.take(now, BATCH) {
        let Some(view) = views.get(&stream.scope) else {
            continue;
        };
        let Some(route) = view.streams.get(&stream.range.start) else {
            continue;
        };
        if route.stream != stream || !route.local_owner {
            continue;
        }
        let load = store.range_traffic(&stream);
        if let Some(key) = load.hot_key
            && let Some(proposal) = range_policy::split(&stream, view.epoch, key)
        {
            range_policy::offer(proposals, proposal);
        }
        if load.cool
            && let Some(sibling) = view.siblings.get(&stream)
            && let Some(remote) = view.streams.get(&sibling.range.start)
        {
            let probe = range_policy::probe_merge(
                stream.clone(),
                sibling.clone(),
                view.epoch,
                remote.forwarder.clone(),
                capacity.clone(),
                proposals.clone(),
                retry.clone(),
            );
            tokio::spawn(probe);
        }
        if let Some(at) = load.reconsider_at_us {
            rate_work.at(stream, at);
        }
    }
}

fn dispatch_catchups(
    store: &SegmentStore,
    views: &mut HashMap<Scope, ActiveView>,
    metrics: &ForwardingMetrics,
) {
    for work in take_batch(store, SegmentStore::take_owner_catchups) {
        let (stream, epoch) = match &work {
            OwnerCatchup::Cold { stream, view, .. }
            | OwnerCatchup::Deliver { stream, view, .. } => (stream, *view),
        };
        let Some(view) = views
            .get_mut(&stream.scope)
            .filter(|view| view.epoch == epoch)
        else {
            continue;
        };
        let ActiveView {
            streams,
            closed,
            boundaries,
            ..
        } = view;
        let route = streams
            .get_mut(&stream.range.start)
            .filter(|route| route.stream == *stream)
            .or_else(|| closed.get_mut(stream));
        let Some(route) = route else {
            continue;
        };
        match &work {
            OwnerCatchup::Cold { generation, .. } => {
                if let Some(catchup) = &route.catchup
                    && catchup.send(Some(*generation)).is_err()
                {
                    metrics.lane_failed(ForwardingLane::Dispatch);
                }
            }
            OwnerCatchup::Deliver {
                owner, generation, ..
            } => {
                if route.redeliver(*owner, *generation, tokio::time::Instant::now())
                    && let Some(wakeups) = boundaries.get(&(stream.clone(), *owner))
                {
                    for ready in wakeups {
                        ready.notify_one();
                    }
                }
            }
        }
    }
}
