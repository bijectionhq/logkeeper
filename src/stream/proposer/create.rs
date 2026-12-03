//! Log creation: `Create` (the `Join` of a first segment) on every member of
//! `s₀`. The members decide the log's root through their own archive store
//! before they join (IMPLEMENTATION §8.7); the creator needs no access to
//! the archive bucket.

use std::sync::Arc;

use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::next::{JournalError, Result, StreamId};
use journal_history::kernel::{Genesis, authority::majority};

use crate::stream::{
    keeper::kernel::KReply,
    kwire::{Refusal, Reply, Request, Transport},
    proposer::driver::RPC_TIMEOUT,
};

/// How a `Create` round on one first segment ended.
#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(clippy::large_enum_variant)] // short-lived values moved once; a box would add an allocation per message
pub(crate) enum Joined {
    /// A majority holds the segment (fresh or existing).
    Held,
    /// A majority refused below its create floor: re-read the roster,
    /// re-place and mint a fresh genesis that supersedes this one (I7).
    Expired,
    /// The log's root names this other first segment: join it instead.
    Rooted(Genesis),
}

/// A majority joined this exact first segment, or a member reports the
/// root's genesis. `supersedes` is the segment a majority of whose members
/// answered `Expired` in the previous round, if this genesis replaces it.
/// The session follows with an observation so an `End` cannot be missed.
pub(crate) async fn join(
    transport: Arc<dyn Transport>,
    stream: StreamId,
    genesis: &Genesis,
    supersedes: Option<StreamId>,
) -> Result<Joined> {
    let mut pending = FuturesUnordered::new();
    for (member, _) in &genesis.members {
        let keeper = member.keeper;
        let transport = transport.clone();
        let request = Request::Create {
            stream,
            genesis: genesis.clone(),
            supersedes,
        };
        // The remaining members can join after the quorum has replied.
        pending.push(tokio::spawn(async move {
            tokio::time::timeout(RPC_TIMEOUT, transport.call(keeper, request)).await
        }));
    }

    let log = genesis.log_id();
    let n = genesis.params.n;
    let attempted = pending.len();
    let mut joined = 0;
    let mut expired = 0;
    let mut unauthorized = 0;
    while let Some(answer) = pending.next().await {
        let reply = match answer {
            Ok(Ok(Ok(Reply::Kernel { kernel, .. }))) => kernel,
            Ok(Ok(Ok(Reply::Rooted { genesis: root }))) => {
                // Only a first segment of this same log can be its root.
                if root.prev.is_some() || root.base.0 != 0 || root.log_id() != log {
                    return Err(JournalError::Corrupted);
                }
                if root == *genesis {
                    continue;
                }
                return Ok(Joined::Rooted(root));
            }
            Ok(Ok(Ok(Reply::Refused(Refusal::Unauthorized)))) => KReply::Unauthorized,
            _ => continue,
        };
        match reply {
            KReply::Joined => {
                joined += 1;
                if majority(n, joined) {
                    return Ok(Joined::Held);
                }
            }
            KReply::Ended { size } => return Err(JournalError::Ended { size }),
            KReply::Expired | KReply::NotMember => {
                expired += 1;
                if majority(n, expired) {
                    return Ok(Joined::Expired);
                }
            }
            KReply::Unauthorized => unauthorized += 1,
            _ => {}
        }
    }
    // Every attempted Join must have refused authorization. A minority may
    // otherwise have admitted the segment despite the refusal majority.
    if attempted != 0 && unauthorized == attempted {
        Err(JournalError::Unauthorized)
    } else {
        Err(JournalError::Unavailable)
    }
}
