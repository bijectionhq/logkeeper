//! Nonconfirming probes for the live writer's placement watch.

use std::{collections::HashMap, sync::Arc, time::Duration};

use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::next::StreamId;
use journal_history::{KeeperId, attest::VerifiedChain, kernel::QUIET_MIN_MS};

use crate::stream::{
    keeper::kernel::KReply,
    kwire::{CopyStatus, Reply, Request, Transport},
    placement::MemberStatus,
    proposer::{
        driver::next::{RepairProbe, probe_copy},
        seal::RoundEvent,
    },
};

pub(in crate::stream) const LANE_TIMEOUT_MS: u64 = QUIET_MIN_MS / 5;
pub(in crate::stream) const LANE_TIMEOUT: Duration = Duration::from_millis(LANE_TIMEOUT_MS);

pub(in crate::stream) fn incident(event: &RoundEvent<bytes::Bytes>) -> Option<KeeperId> {
    match event {
        RoundEvent::Expired(keeper)
        | RoundEvent::Reply(keeper, KReply::Gone | KReply::Departed) => Some(*keeper),
        _ => None,
    }
}

pub(in crate::stream) struct Snapshot {
    pub status: Vec<MemberStatus>,
    pub unavailable: Vec<KeeperId>,
}

enum Reachability {
    Live,
    Absent,
    Lost,
    Silent,
}

pub(in crate::stream) async fn sample(
    transport: &Arc<dyn Transport>,
    known: &VerifiedChain,
    silent: &HashMap<KeeperId, Duration>,
) -> Snapshot {
    let active = known
        .roster_at(known.roster_end())
        .into_iter()
        .flatten()
        .map(|entry| (entry.member.keeper, entry.member.key))
        .collect::<HashMap<_, _>>();
    let mut keepers: Vec<_> = active
        .keys()
        .copied()
        .chain(known.ensemble().iter().map(|(member, _)| member.keeper))
        .collect();
    keepers.sort_unstable();
    keepers.dedup();
    let mut probes = FuturesUnordered::new();
    for keeper in keepers {
        probes.push(async move { (keeper, probe(transport, known.stream(), keeper).await) });
    }
    let mut replies = HashMap::new();
    while let Some((keeper, status)) = probes.next().await {
        replies.insert(keeper, status);
    }

    let status = known
        .ensemble()
        .iter()
        .map(|(member, _)| match active.get(&member.keeper) {
            None => MemberStatus::Retired,
            Some(key) if *key != member.key => MemberStatus::Rekeyed,
            Some(_) => match replies.get(&member.keeper) {
                Some(Reachability::Live) => MemberStatus::Healthy,
                Some(Reachability::Lost | Reachability::Absent) => MemberStatus::NotFound,
                _ => {
                    let elapsed = silent.get(&member.keeper).copied().unwrap_or_default();
                    let for_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
                    MemberStatus::Silent { for_ms }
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
        status,
        unavailable,
    }
}

async fn probe(transport: &Arc<dyn Transport>, stream: StreamId, keeper: KeeperId) -> Reachability {
    let check = async {
        match probe_copy(transport.clone(), stream, keeper).await {
            RepairProbe::Live { .. } => Reachability::Live,
            RepairProbe::Departed => Reachability::Lost,
            RepairProbe::Gone => list_copy(&**transport, stream, keeper).await,
            RepairProbe::Unavailable => Reachability::Silent,
        }
    };
    tokio::time::timeout(LANE_TIMEOUT, check)
        .await
        .unwrap_or(Reachability::Silent)
}

async fn list_copy(transport: &dyn Transport, stream: StreamId, keeper: KeeperId) -> Reachability {
    // An Observe cannot distinguish an absorbing Gone row from a fresh spare.
    // The local inventory includes lost rows and omits streams never created here.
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

#[cfg(test)]
mod tests {
    use journal_contract::BoxFuture;
    use journal_history::kernel::IdentityId;
    use tokio::time::Instant;

    use crate::stream::kwire::TransportError;

    use super::*;

    struct SlowInventory;

    impl Transport for SlowInventory {
        fn identity_id(&self) -> IdentityId {
            [0; 32]
        }

        fn call(
            &self,
            _keeper: KeeperId,
            request: Request,
        ) -> BoxFuture<'_, Result<Reply, TransportError>> {
            Box::pin(async move {
                tokio::time::sleep(LANE_TIMEOUT * 3 / 4).await;
                match request {
                    Request::Kernel { .. } => Ok(Reply::kernel(KReply::Gone)),
                    Request::List { .. } => Ok(Reply::Listed(Vec::new())),
                    _ => unreachable!("watch probes only observe and list"),
                }
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn observe_and_inventory_share_the_lane_deadline() {
        let transport: Arc<dyn Transport> = Arc::new(SlowInventory);
        let started = Instant::now();
        let result = probe(&transport, StreamId(1), KeeperId(1)).await;
        assert!(matches!(result, Reachability::Silent));
        assert_eq!(started.elapsed(), LANE_TIMEOUT);
    }
}
