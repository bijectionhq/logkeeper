//! Keeper-level facts over the kernel wire: liveness, listings, segment
//! probes, floors and forgetting. Every call is bounded by `RPC_TIMEOUT`, and
//! a missing or unexpected reply is reported as "no answer", never as a
//! fact.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use journal_history::{
    KeeperId, LinkIndex, Lsn, StreamId,
    kernel::{Genesis, LinkKind},
};
use parking_lot::Mutex;
use tokio::time::Instant;

use crate::stream::kwire::{CopyStatus, KReply, KRequest, LIST_MAX, Refusal, Reply, Request, Transport};

use super::plan::{Listed, Probe};

/// The bound on every keeper call the reconciler makes.
pub(crate) const RPC_TIMEOUT: Duration = Duration::from_secs(5);

async fn call(transport: &dyn Transport, keeper: KeeperId, request: Request) -> Option<Reply> {
    match tokio::time::timeout(RPC_TIMEOUT, transport.call(keeper, request)).await {
        Ok(Ok(reply)) => Some(reply),
        _ => None,
    }
}

/// Keeper-wide liveness, shared by the roster class (which probes) and the
/// custody, deploy and drill classes (which read). One entry per keeper,
/// never per stream. Hints only.
#[derive(Default)]
pub(crate) struct Health {
    silent_since: Mutex<BTreeMap<KeeperId, Instant>>,
    answering_since: Mutex<BTreeMap<KeeperId, Instant>>,
    overloaded: Mutex<BTreeSet<KeeperId>>,
}

impl Health {
    pub(crate) fn answered(&self, keeper: KeeperId) {
        self.silent_since.lock().remove(&keeper);
        self.answering_since
            .lock()
            .entry(keeper)
            .or_insert_with(Instant::now);
    }

    pub(crate) fn unanswered(&self, keeper: KeeperId) {
        self.answering_since.lock().remove(&keeper);
        self.silent_since
            .lock()
            .entry(keeper)
            .or_insert_with(Instant::now);
    }

    /// How long `keeper` has answered every probe; 0 when it does not.
    pub(crate) fn answering_for_ms(&self, keeper: KeeperId) -> u64 {
        self.answering_since.lock().get(&keeper).map_or(0, |since| {
            u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
        })
    }

    pub(crate) fn silent_for_ms(&self, keeper: KeeperId) -> u64 {
        self.silent_since.lock().get(&keeper).map_or(0, |since| {
            u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
        })
    }

    /// Forget keepers that are no longer in the pool.
    pub(crate) fn retain(&self, keepers: &BTreeSet<KeeperId>) {
        self.silent_since.lock().retain(|keeper, _| keepers.contains(keeper));
        self.answering_since.lock().retain(|keeper, _| keepers.contains(keeper));
        self.overloaded.lock().retain(|keeper| keepers.contains(keeper));
    }

    pub(crate) fn set_overloaded(&self, keepers: BTreeSet<KeeperId>) {
        *self.overloaded.lock() = keepers;
    }

    pub(crate) fn overloaded(&self) -> BTreeSet<KeeperId> {
        self.overloaded.lock().clone()
    }
}

/// Whether `keeper` answers at all. `Enrollment` is the cheapest request
/// every keeper serves.
pub(crate) async fn ping(transport: &dyn Transport, keeper: KeeperId) -> bool {
    call(transport, keeper, Request::Enrollment).await.is_some()
}

/// Every copy `keeper` lists whose ensemble names `member`
/// (`KeeperId(0)` lists every copy). `None` when the listing did not
/// complete.
pub(crate) async fn list(
    transport: &dyn Transport,
    keeper: KeeperId,
    member: KeeperId,
) -> Option<Vec<Listed>> {
    let mut out = Vec::new();
    let mut cursor: Option<StreamId> = None;
    loop {
        let request = Request::List {
            cursor,
            member,
            max: LIST_MAX,
        };
        let Some(Reply::Listed(page)) = call(transport, keeper, request).await else {
            return None;
        };
        if page.len() > LIST_MAX as usize {
            return None;
        }
        let mut previous = cursor;
        for copy in &page {
            if previous.is_some_and(|after| copy.stream <= after) {
                return None;
            }
            previous = Some(copy.stream);
        }
        let full = page.len() == LIST_MAX as usize;
        out.extend(page.into_iter().map(|copy| Listed {
            segment: copy.stream,
            live: copy.status == CopyStatus::Live,
            ensemble: copy.ensemble,
        }));
        if !full {
            return Some(out);
        }
        cursor = previous;
    }
}

/// `keeper`'s view of one segment, from `Observe`.
pub(crate) async fn observe(transport: &dyn Transport, keeper: KeeperId, segment: StreamId) -> Probe {
    let request = Request::kernel(
        segment,
        KRequest::Observe {
            b: None,
            after_link: LinkIndex(0),
        },
    );
    match call(transport, keeper, request).await {
        Some(Reply::Kernel {
            kernel:
                KReply::Observed {
                    promised,
                    idle_ms,
                    ended,
                    links,
                    committed_links,
                    ..
                },
            ..
        }) => {
            let committed = usize::try_from(committed_links).unwrap_or(usize::MAX).min(links.len());
            let terminal = ended
                || links[..committed]
                    .iter()
                    .any(|link| matches!(link.kind, LinkKind::Extend { .. } | LinkKind::End { .. }));
            Probe::Live {
                promised_epoch: promised.map(|ballot| ballot.epoch),
                idle_ms,
                terminal,
            }
        }
        Some(Reply::Kernel {
            kernel: KReply::NotMember | KReply::Gone | KReply::Expired,
            ..
        })
        | Some(Reply::Refused(Refusal::NotFound)) => Probe::Absent,
        _ => Probe::Silent,
    }
}

/// A segment's genesis, from the first of `keepers` that serves its chain.
pub(crate) async fn genesis(
    transport: &dyn Transport,
    keepers: &[KeeperId],
    segment: StreamId,
) -> Option<Genesis> {
    for &keeper in keepers {
        let request = Request::Chain {
            stream: segment,
            from: LinkIndex(0),
        };
        if let Some(Reply::Chain { genesis, .. }) = call(transport, keeper, request).await
            && genesis.stream_id().is_ok_and(|id| id == segment)
        {
            return Some(genesis);
        }
    }
    None
}

/// Raise `keeper`'s `create_floor` to at least `to` and return it.
/// `to = Lsn(0)` only reads it.
pub(crate) async fn raise_floor(transport: &dyn Transport, keeper: KeeperId, to: Lsn) -> Option<Lsn> {
    match call(transport, keeper, Request::RaiseCreateFloor { to }).await {
        Some(Reply::Floor { create_floor }) => Some(create_floor),
        _ => None,
    }
}

/// Ask `keeper` to forget what it may of `segment`; `Some(true)` when the
/// copy is now absent.
pub(crate) async fn forget(transport: &dyn Transport, keeper: KeeperId, segment: StreamId) -> Option<bool> {
    match call(transport, keeper, Request::Forget { stream: segment }).await {
        Some(Reply::Forgot { segment, .. }) => Some(segment),
        _ => None,
    }
}
