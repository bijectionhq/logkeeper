//! Read a committed page of one segment from one replica, with fallback
//! across the segment's ensemble. Positions are virtual.

use std::time::Duration;

use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::next::{JournalError, Lsn, Page, Result, StreamId};
use journal_history::KeeperId;
use tokio::time::Instant;

use crate::stream::{
    kwire::{Refusal, Reply, Request, Transport},
    proposer::driver::RPC_TIMEOUT,
};

pub(crate) async fn run(
    transport: &dyn Transport,
    stream: StreamId,
    keepers: &[KeeperId],
    from: Lsn,
    max: usize,
    wait: Duration,
) -> Result<Page> {
    let wait = wait.min(Duration::from_millis(u32::MAX.into()));
    let until = Instant::now() + wait;
    let mut replies = Replies::default();
    for long_poll in [false, true] {
        let wait = if long_poll {
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() || max == 0 {
                break;
            }
            remaining
        } else {
            Duration::ZERO
        };
        let mut pending = FuturesUnordered::new();
        for &keeper in keepers {
            pending.push(page(transport, keeper, stream, from, max, wait));
        }
        while let Some(result) = pending.next().await {
            match result {
                Ok(page) if max == 0 || page.ended || !page.records.is_empty() => return Ok(page),
                Ok(page) => {
                    if replies
                        .empty
                        .as_ref()
                        .is_none_or(|old| page.head > old.head)
                    {
                        replies.empty = Some(page);
                    }
                }
                Err(JournalError::Trimmed { floor }) => {
                    replies.floor = replies.floor.max(Some(floor));
                }
                Err(_) => {}
            }
        }
    }
    if let Some(floor) = replies.floor {
        return Err(JournalError::Trimmed { floor });
    }
    replies.empty.ok_or(JournalError::Unavailable)
}

#[derive(Default)]
struct Replies {
    empty: Option<Page>,
    floor: Option<Lsn>,
}

async fn page(
    transport: &dyn Transport,
    keeper: KeeperId,
    stream: StreamId,
    from: Lsn,
    max: usize,
    wait: Duration,
) -> Result<Page> {
    let max = u64::try_from(max).unwrap_or(u64::MAX);
    let mut page = chunk(transport, keeper, stream, from, max, wait).await?;
    let count = if from <= page.head {
        (page.head.0 - from.0).saturating_add(1).min(max)
    } else {
        0
    };
    validate(from, count, &page)?;

    while (page.records.len() as u64) < count {
        let have = page.records.len() as u64;
        let at = Lsn(from.0.checked_add(have).ok_or(JournalError::Unavailable)?);
        let next = chunk(transport, keeper, stream, at, count - have, Duration::ZERO).await?;
        if next.head < page.head {
            return Err(JournalError::Unavailable);
        }
        validate(at, count - have, &next)?;
        page.records.extend(next.records);
    }
    Ok(page)
}

fn validate(from: Lsn, count: u64, page: &Page) -> Result<()> {
    check_chunk(from, count, &page.records).map_err(|_| JournalError::Unavailable)
}

async fn chunk(
    transport: &dyn Transport,
    keeper: KeeperId,
    stream: StreamId,
    from: Lsn,
    max: u64,
    wait: Duration,
) -> Result<Page> {
    let request = Request::Read {
        stream,
        from,
        max: u32::try_from(max).unwrap_or(u32::MAX),
        wait_ms: wait.as_nanos().div_ceil(1_000_000) as u32,
    };
    let reply = tokio::time::timeout(RPC_TIMEOUT + wait, transport.call(keeper, request)).await;
    match reply {
        Ok(Ok(Reply::Records {
            floor,
            records,
            head,
            ended,
        })) if floor.0 > 0 && floor <= from && floor.0 - 1 <= head.0 => Ok(Page {
            floor,
            head,
            ended,
            records,
        }),
        Ok(Ok(Reply::Refused(Refusal::Trimmed { floor }))) if from < floor => {
            Err(JournalError::Trimmed { floor })
        }
        _ => Err(JournalError::Unavailable),
    }
}

fn check_chunk(from: Lsn, remaining: u64, records: &[(Lsn, bytes::Bytes)]) -> Result<()> {
    if (remaining != 0 && records.is_empty())
        || records.len() as u64 > remaining
        || !records
            .iter()
            .enumerate()
            .all(|(offset, (lsn, _))| from.0.checked_add(offset as u64) == Some(lsn.0))
    {
        return Err(JournalError::Unavailable);
    }
    Ok(())
}
