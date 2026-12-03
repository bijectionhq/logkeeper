//! Segment creation: `Join` on every member of a segment genesis.

use std::sync::Arc;

use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::next::{JournalError, Result, StreamId};
use journal_history::kernel::{Genesis, authority::majority};

use crate::stream::{
    keeper::kernel::{KReply, KRequest},
    kwire::{Refusal, Reply, Request, Transport},
    proposer::driver::RPC_TIMEOUT,
};

/// How a `Join` round on one segment ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Joined {
    /// A majority holds the segment (fresh or existing).
    Joined,
    /// A majority refused below its create floor: re-read the roster,
    /// re-place and mint a fresh genesis (I7).
    Expired,
}

/// A majority joined this exact genesis. The session follows with an
/// observation so an `End` cannot be missed.
pub(crate) async fn join(
    transport: Arc<dyn Transport>,
    stream: StreamId,
    genesis: &Genesis,
) -> Result<Joined> {
    let mut pending = FuturesUnordered::new();
    for (member, _) in &genesis.members {
        let keeper = member.keeper;
        let transport = transport.clone();
        let request = Request::kernel(
            stream,
            KRequest::Join {
                genesis: genesis.clone(),
            },
        );
        // The remaining members can join after the quorum has replied.
        pending.push(tokio::spawn(async move {
            tokio::time::timeout(RPC_TIMEOUT, transport.call(keeper, request)).await
        }));
    }

    let n = genesis.params.n;
    let attempted = pending.len();
    let mut joined = 0;
    let mut expired = 0;
    let mut unauthorized = 0;
    while let Some(answer) = pending.next().await {
        let reply = match answer {
            Ok(Ok(Ok(Reply::Kernel { kernel, .. }))) => kernel,
            Ok(Ok(Ok(Reply::Refused(Refusal::Unauthorized)))) => KReply::Unauthorized,
            _ => continue,
        };
        match reply {
            KReply::Joined => {
                joined += 1;
                if majority(n, joined) {
                    return Ok(Joined::Joined);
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
