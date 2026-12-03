//! Nonconfirming probes for the live writer's placement watch.
//!
//! The holder of a tenure extends its log away from a tail member that is
//! lost, silent past the lane timeout, retired or rekeyed (SPEC §5.3, §5.6).
//! The reconciler's custody class does the same for idle logs (lane D).

use std::{collections::HashMap, sync::Arc, time::Duration};

use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::next::StreamId;
use journal_history::{
    KeeperId,
    kernel::{Ensemble, Q_CELL_MS},
};


use crate::stream::{
    keeper::kernel::KReply,
    kwire::{CopyStatus, Reply, Request, Transport},
    proposer::{
        driver::{CopyProbe, probe_copy},
        seal::RoundEvent,
    },
};

pub(crate) const LANE_TIMEOUT_MS: u64 = Q_CELL_MS / 5;
pub(crate) const LANE_TIMEOUT: Duration = Duration::from_millis(LANE_TIMEOUT_MS);

/// A reply that suggests the keeper lost its copy or is unreachable.
pub(crate) fn incident(event: &RoundEvent<crate::stream::Body>) -> Option<KeeperId> {
    match event {
        RoundEvent::Expired(keeper) | RoundEvent::Reply(keeper, KReply::Gone) => Some(*keeper),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Health {
    Healthy,
    /// Live, but its reconciler asked this segment to move (`Shed`).
    Overloaded,
    Silent { for_ms: u64 },
    NotFound,
    Retired,
    Rekeyed,
}

impl Health {
    /// The placement rule's view of this member (`placement::next_ensemble`).
    pub(crate) fn status(self) -> crate::stream::placement::MemberStatus {
        use crate::stream::placement::MemberStatus;
        match self {
            Self::Healthy => MemberStatus::Healthy,
            Self::Overloaded => MemberStatus::Overloaded,
            Self::Silent { for_ms } => MemberStatus::Silent { for_ms },
            Self::NotFound => MemberStatus::NotFound,
            Self::Retired => MemberStatus::Retired,
            Self::Rekeyed => MemberStatus::Rekeyed,
        }
    }
}

pub(crate) struct Snapshot {
    pub health: Vec<Health>,
    pub unavailable: Vec<KeeperId>,
}

enum Reachability {
    Live,
    /// Live, with the keeper's shed mark on this segment.
    Shed,
    Absent,
    Lost,
    Silent,
}

/// `active` is the journal's current roster: keeper to its enrolled key.
pub(crate) async fn sample(
    transport: &Arc<dyn Transport>,
    stream: StreamId,
    ensemble: &Ensemble,
    active: &HashMap<KeeperId, [u8; 32]>,
    silent: &HashMap<KeeperId, Duration>,
) -> Snapshot {
    let mut probes = FuturesUnordered::new();
    for (member, _) in ensemble {
        let keeper = member.keeper;
        probes.push(async move { (keeper, probe(transport, stream, keeper).await) });
    }
    let mut replies = HashMap::new();
    while let Some((keeper, status)) = probes.next().await {
        replies.insert(keeper, status);
    }

    let health = ensemble
        .iter()
        .map(|(member, _)| match active.get(&member.keeper) {
            None => Health::Retired,
            Some(key) if *key != member.key => Health::Rekeyed,
            Some(_) => match replies.get(&member.keeper) {
                Some(Reachability::Live) => Health::Healthy,
                Some(Reachability::Shed) => Health::Overloaded,
                Some(Reachability::Lost | Reachability::Absent) => Health::NotFound,
                _ => {
                    let elapsed = silent.get(&member.keeper).copied().unwrap_or_default();
                    let for_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
                    Health::Silent { for_ms }
                }
            },
        })
        .collect();
    let unavailable = replies
        .into_iter()
        .filter_map(|(keeper, reach)| {
            matches!(reach, Reachability::Lost | Reachability::Silent).then_some(keeper)
        })
        .collect();
    Snapshot {
        health,
        unavailable,
    }
}

async fn probe(transport: &Arc<dyn Transport>, stream: StreamId, keeper: KeeperId) -> Reachability {
    let check = async {
        match probe_copy(transport.clone(), stream, keeper).await {
            CopyProbe::Live {
                overloaded: true, ..
            } => Reachability::Shed,
            CopyProbe::Live { .. } => Reachability::Live,
            CopyProbe::Gone => list_copy(&**transport, stream, keeper).await,
            CopyProbe::Unavailable => Reachability::Silent,
        }
    };
    tokio::time::timeout(LANE_TIMEOUT, check)
        .await
        .unwrap_or(Reachability::Silent)
}

async fn list_copy(transport: &dyn Transport, stream: StreamId, keeper: KeeperId) -> Reachability {
    // An Observe cannot distinguish an absorbing Gone row from a fresh copy.
    // The local inventory includes lost rows and omits segments never created here.
    let request = Request::List {
        cursor: stream.0.checked_sub(1).map(StreamId),
        member: KeeperId(0),
        max: 1,
    };
    let Ok(Reply::Listed(copies)) = transport.call(keeper, request).await else {
        return Reachability::Silent;
    };
    match copies.into_iter().find(|copy| copy.stream == stream) {
        Some(copy) if copy.status == CopyStatus::Live => Reachability::Live,
        Some(_) => Reachability::Lost,
        None => Reachability::Absent,
    }
}
