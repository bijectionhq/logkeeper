//! Genesis admission over the next wire.

use std::sync::Arc;

use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::next::{JournalError, Result, StreamId};
use journal_history::kernel::{Genesis, authority::majority};

use crate::stream::{
    keeper::kernel::{JoinRole, KReply, KRequest},
    kwire::{Reply, Request, Transport},
    proposer::driver::RPC_TIMEOUT,
};

/// A majority joined or has departed this exact genesis. The session follows
/// with an observation so an End on the current ensemble cannot be missed.
pub(in crate::stream) async fn join(
    transport: Arc<dyn Transport>,
    stream: StreamId,
    genesis: &Genesis,
) -> Result<()> {
    let mut pending = FuturesUnordered::new();
    for (member, _) in &genesis.members {
        let keeper = member.keeper;
        let transport = transport.clone();
        let request = Request::kernel(
            stream,
            KRequest::Join {
                genesis: genesis.clone(),
                role: JoinRole::Create,
            },
        );
        // The remaining members can join after the quorum has replied.
        pending.push(tokio::spawn(async move {
            tokio::time::timeout(RPC_TIMEOUT, transport.call(keeper, request)).await
        }));
    }

    let mut joined = 0;
    let mut unauthorized = 0;
    while let Some(answer) = pending.next().await {
        let Ok(Ok(Ok(Reply::Kernel { kernel, .. }))) = answer else {
            continue;
        };
        match kernel {
            KReply::Joined | KReply::Departed => {
                joined += 1;
                if majority(genesis.params.n, joined) {
                    return Ok(());
                }
            }
            KReply::Ended { size } => return Err(JournalError::Ended { size }),
            KReply::Unauthorized => {
                unauthorized += 1;
                if majority(genesis.params.n, unauthorized) {
                    return Err(JournalError::Unauthorized);
                }
            }
            _ => {}
        }
    }
    Err(JournalError::Unavailable)
}
