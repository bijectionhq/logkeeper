//! Read-only evidence for mutation refusals.

use std::collections::BTreeMap;

use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::next::{Epoch, JournalError, Lsn, StreamId};
use journal_history::kernel::{Ballot, Ensemble};

use crate::stream::{
    keeper::kernel::KRequest,
    kwire::{Refusal, Reply, Request, Transport},
    proposer::{
        driver::{RPC_TIMEOUT, contract_error},
        observe::ObservedView,
        outcome::{Failure, Vote, blocked},
        seal::Known,
    },
};

#[derive(Clone, Copy)]
pub(crate) struct PublishedCut {
    pub cut: u64,
    pub floor: Lsn,
}

pub(crate) fn requires_confirmation(failure: Failure) -> bool {
    matches!(
        failure,
        Failure::Fenced(_)
            | Failure::Conflict { .. }
            | Failure::Trimmed { .. }
            | Failure::Ended { .. }
            | Failure::Full
    )
}

pub(crate) fn confirm_refusal(
    requested: Ballot,
    proposed: Failure,
    published: Option<PublishedCut>,
    unresolved_append_at: Option<Lsn>,
    observed: &ObservedView,
) -> JournalError {
    // A published successor excludes the older ballot. For an unresolved
    // append, its committed head must also exclude the whole requested span.
    if let Some((epoch, tenure)) = observed.epoch.zip(observed.tenure)
        && (epoch > requested.epoch || (epoch == requested.epoch && !observed.mine))
        && unresolved_append_at.is_none_or(|first| observed.head < first)
    {
        return JournalError::Fenced {
            current: Epoch(epoch),
            tenure,
        };
    }
    // A holder's state-dependent refusal applies at its installed cut and floor.
    if observed.mine
        && !matches!(proposed, Failure::Fenced(_))
        && published.is_some_and(|cut| cut.cut == observed.cut && cut.floor == observed.floor)
    {
        return contract_error(proposed);
    }
    JournalError::Unavailable
}

/// `Active` is definite only with the genesis `q_W` and an observed older
/// tenure that is not released to the claimer (OD-SP5): the claim then
/// changed nothing. Anything else is `Unavailable`, so the caller retries.
pub(crate) fn confirm_claim_activity(
    requested: Ballot,
    quiet_ms: u64,
    genesis_quiet_ms: u64,
    observed: Option<&ObservedView>,
) -> JournalError {
    if quiet_ms == genesis_quiet_ms
        && observed.is_some_and(|view| {
            view.epoch.is_some_and(|epoch| epoch < requested.epoch)
                && !view.ended
                && !view.released_for(requested.node)
        })
    {
        JournalError::Active { quiet_ms }
    } else {
        JournalError::Unavailable
    }
}

pub(crate) fn seal_fence(requested: Ballot, known: &Known) -> JournalError {
    // The verified chain proves the excluding seal even while its accepted
    // record tail is unsettled. Report the seal's coordinates.
    match known.excluding_seal(requested) {
        Some((epoch, tenure)) => JournalError::Fenced {
            current: Epoch(epoch),
            tenure,
        },
        None => JournalError::Unavailable,
    }
}

pub(crate) async fn refusal(
    transport: &dyn Transport,
    stream: StreamId,
    requested: Ballot,
    ensemble: &Ensemble,
) -> Failure {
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
    blocked(
        ensemble,
        requested,
        |keeper| votes.get(&keeper).copied(),
        false,
        false,
        false,
    )
}
