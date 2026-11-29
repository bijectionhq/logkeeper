//! Drive election and recovery transfers for the writer.

use crate::stream::wire::Transport as _;
use journal_contract::{Epoch, JournalError, Lsn, Result, StreamId};

use crate::stream::proposer::{
    driver,
    recovery::{Election, SyncLane, floor_reply, floor_request, recover_request},
};

pub(super) use crate::stream::proposer::recovery::{Chosen, Recovery};

use super::{Io, KeeperId, LinkIndex, Reply, Stream};
use crate::stream::{timed::Entry, wire};

pub(super) async fn choose(io: &Io, stream: &Stream, epoch: Epoch) -> Result<Chosen> {
    let chain_head = stream
        .chain
        .as_ref()
        .map_or(LinkIndex(0), |chain| chain.checkpoint().index);
    let election = Election::new(
        stream.id,
        stream.ensemble,
        epoch,
        io.transport.identity().clone(),
        io.proposal,
        chain_head,
    );
    driver::run(&*io.transport, election, Some(driver::RPC_TIMEOUT)).await
}

pub(super) async fn sync(
    io: &Io,
    recovery: &Recovery,
    keeper: KeeperId,
    floor: Lsn,
) -> Result<Lsn> {
    driver::run(
        &*io.transport,
        SyncLane::new(recovery, keeper, floor)?,
        Some(driver::RPC_TIMEOUT),
    )
    .await
}

pub(super) async fn install_floor(
    io: &Io,
    keeper: KeeperId,
    stream: StreamId,
    epoch: Epoch,
    floor: Lsn,
) -> Result<Lsn> {
    floor_reply(
        io.call(keeper, floor_request(stream, epoch, floor)).await?,
        floor,
    )
}

pub(super) async fn fetch_run(
    io: &Io,
    keeper: KeeperId,
    stream: StreamId,
    epoch: Epoch,
    from: Lsn,
    max: u32,
) -> Result<Vec<Entry>> {
    match io
        .call(keeper, recover_request(stream, epoch, from, max))
        .await?
    {
        // Interim (P3 adopts links): a page of records, or one timed record.
        Reply::Entries { entries, .. } if max != 0 => {
            let mut records = Vec::new();
            for entry in entries {
                match entry {
                    wire::Entry::Records(run) => {
                        records.extend(run.into_iter().map(Entry::Ordinary));
                    }
                    wire::Entry::Timed { evidence, payload } if records.is_empty() => {
                        if evidence.origin.original.at != from
                            || !evidence.origin.original.matches(&payload)
                        {
                            return Err(JournalError::Unavailable);
                        }
                        return Ok(vec![Entry::Timed { evidence, payload }]);
                    }
                    wire::Entry::Timed { .. } => break,
                    wire::Entry::Link(_) => {}
                }
            }
            if records.is_empty() || records.len() > max as usize {
                return Err(JournalError::Unavailable);
            }
            Ok(records)
        }
        _ => Err(JournalError::Unavailable),
    }
}
