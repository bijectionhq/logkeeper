//! Range changes originate at owners. The queue visits changed ranges and due
//! rate windows, and each merge probe addresses at most three sibling owners.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};

use logkeeper_contract::{AdvanceStream, FeedKey, FeedKeyRange, Scope};
use logkeeper_proto::{RangeId, ViewChanges};
use tokio::sync::{Semaphore, mpsc};

use crate::AdvanceForwarder;

const PROBE: Duration = Duration::from_secs(2);

pub(crate) struct RangeProposal {
    pub(crate) scope: Scope,
    pub(crate) view: u64,
    pub(crate) changes: ViewChanges,
}

#[derive(Default)]
pub(crate) struct RateWork {
    serial: u64,
    queue: BTreeMap<(i64, u64), AdvanceStream>,
    pending: HashMap<AdvanceStream, (i64, u64)>,
}

impl RateWork {
    pub(crate) fn deadline(&self) -> Option<i64> {
        self.queue.first_key_value().map(|(&(at, _), _)| at)
    }

    pub(crate) fn at(&mut self, stream: AdvanceStream, at: i64) {
        if let Some(key) = self.pending.get(&stream).copied() {
            if key.0 <= at {
                return;
            }
            self.queue.remove(&key);
        }
        let key = (at, self.serial);
        self.serial = self.serial.checked_add(1).expect("range work counter");
        self.pending.insert(stream.clone(), key);
        self.queue.insert(key, stream);
    }

    pub(crate) fn remove_scope(&mut self, scope: &Scope) {
        let queue = &mut self.queue;
        self.pending.retain(|stream, key| {
            if &stream.scope == scope {
                queue.remove(key);
                false
            } else {
                true
            }
        });
    }

    pub(crate) fn take(&mut self, now: i64, limit: usize) -> Vec<AdvanceStream> {
        let mut streams = Vec::new();
        for _ in 0..limit {
            if self
                .queue
                .first_key_value()
                .is_none_or(|(key, _)| key.0 > now)
            {
                break;
            }
            let (_, stream) = self.queue.pop_first().expect("due range");
            self.pending.remove(&stream);
            streams.push(stream);
        }
        streams
    }
}

fn range(stream: &AdvanceStream) -> RangeId {
    RangeId {
        bounds: stream.range.clone(),
        birth: stream.birth,
    }
}

pub(crate) fn split(stream: &AdvanceStream, view: u64, key: FeedKey) -> Option<RangeProposal> {
    if key <= stream.range.start || !stream.range.contains(&key) {
        return None;
    }
    let birth = view.checked_add(1)?;
    let left = FeedKeyRange {
        start: stream.range.start.clone(),
        end: Some(key.clone()),
    };
    let right = FeedKeyRange {
        start: key,
        end: stream.range.end.clone(),
    };
    Some(RangeProposal {
        scope: stream.scope.clone(),
        view,
        changes: ViewChanges {
            close: vec![range(stream)],
            open: vec![
                RangeId {
                    bounds: left,
                    birth,
                },
                RangeId {
                    bounds: right,
                    birth,
                },
            ],
            ..ViewChanges::default()
        },
    })
}

fn merge(left: &AdvanceStream, right: &AdvanceStream, view: u64) -> Option<RangeProposal> {
    if left.range.end.as_ref() != Some(&right.range.start) {
        return None;
    }
    let birth = view.checked_add(1)?;
    let bounds = FeedKeyRange {
        start: left.range.start.clone(),
        end: right.range.end.clone(),
    };
    Some(RangeProposal {
        scope: left.scope.clone(),
        view,
        changes: ViewChanges {
            close: vec![range(left), range(right)],
            open: vec![RangeId { bounds, birth }],
            ..ViewChanges::default()
        },
    })
}

pub(crate) fn offer(pending: &Mutex<HashMap<Scope, RangeProposal>>, proposal: RangeProposal) {
    // At most one proposal for each installed scope. A late observation of an
    // older view cannot overwrite a proposal based on newer membership.
    let mut pending = pending.lock().expect("range proposals");
    if pending
        .get(&proposal.scope)
        .is_none_or(|prior| prior.view <= proposal.view)
    {
        pending.insert(proposal.scope.clone(), proposal);
    }
}

pub(crate) async fn probe_merge(
    local: AdvanceStream,
    sibling: AdvanceStream,
    view: u64,
    remote: Arc<AdvanceForwarder>,
    capacity: Arc<Semaphore>,
    proposals: Arc<Mutex<HashMap<Scope, RangeProposal>>>,
    retries: mpsc::Sender<(u64, AdvanceStream)>,
) {
    for &owner in remote.owners() {
        let permit = capacity.acquire().await.expect("range probe capacity");
        let result = tokio::time::timeout(PROBE, remote.traffic(owner)).await;
        drop(permit);
        if let Ok(Ok(load)) = result {
            if load.cool {
                let (left, right) = if local.range.start < sibling.range.start {
                    (&local, &sibling)
                } else {
                    (&sibling, &local)
                };
                if let Some(proposal) = merge(left, right, view) {
                    offer(&proposals, proposal);
                }
            }
            return;
        }
    }
    remote
        .metrics
        .lane_failed(crate::metrics::ForwardingLane::Range);
    if retries.send((view, local)).await.is_err() {
        remote
            .metrics
            .lane_failed(crate::metrics::ForwardingLane::Dispatch);
        eprintln!("logkeeper keeper: forwarding stopped before range retry");
    }
}
