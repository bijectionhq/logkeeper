//! Read-only refusal evidence for a request without a local holder.

use std::collections::BTreeMap;

use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::next::{JournalError, StreamId};
use journal_history::kernel::{Ballot, Ensemble};

use crate::stream::{
    keeper::kernel::KRequest,
    kwire::{Refusal, Reply, Request, Transport},
    proposer::{
        driver::{RPC_TIMEOUT, next::contract_error},
        outcome::{Vote, blocked},
    },
};

pub(in crate::stream) async fn refusal(
    transport: &dyn Transport,
    stream: StreamId,
    requested: Ballot,
    ensemble: &Ensemble,
) -> JournalError {
    let mut pending = FuturesUnordered::new();
    for (member, _) in ensemble {
        let keeper = member.keeper;
        // Fetch checks transport role and promise equality without touching the stream.
        let request = Request::kernel(
            stream,
            KRequest::Fetch {
                b: requested,
                from: 0,
                max: 0,
            },
        );
        pending.push(async move {
            (
                keeper,
                tokio::time::timeout(RPC_TIMEOUT, transport.call(keeper, request)).await,
            )
        });
    }
    let mut votes = BTreeMap::new();
    while let Some((keeper, answer)) = pending.next().await {
        let vote = match answer {
            Ok(Ok(Reply::Kernel { kernel, .. })) => Vote::refusal(&kernel),
            Ok(Ok(Reply::Refused(Refusal::Unauthorized))) => Vote::Unauthorized,
            _ => Vote::Unavailable,
        };
        votes.insert(keeper, vote);
    }
    contract_error(blocked(
        ensemble,
        requested,
        |keeper| votes.get(&keeper).copied(),
        false,
        false,
        false,
    ))
}
