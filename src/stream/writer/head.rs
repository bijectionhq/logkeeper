//! A fresh quorum round for the callers queued when the round opens.

use crate::stream::wire::Transport as _;
use std::sync::Arc;

use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::{Epoch, JournalError, Lsn, Result, StreamId};
use tokio::sync::oneshot;

use super::{Io, KeeperId, ObservedHead, Reply, Request, Stream, append::Active};
use crate::stream::{
    proposer::{
        driver,
        head::{Observer, Samples, checked_view, writer_tail},
    },
    wire::StreamView,
};

pub(super) async fn head(io: Arc<Io>, stream: Arc<Stream>) -> Result<Lsn> {
    let (send, receive) = oneshot::channel();
    {
        let mut heads = stream.heads.lock();
        if heads.is_empty() {
            let stream = stream.clone();
            tokio::spawn(async move {
                tokio::task::yield_now().await;
                let waiting = std::mem::take(&mut *stream.heads.lock());
                let active = stream.active.lock().clone();
                let result = match check(&io, &stream, active.clone()).await {
                    Err(JournalError::Fenced { .. } | JournalError::Unavailable)
                        if active.is_some() =>
                    {
                        observer(&io, &stream).await
                    }
                    result => result,
                };
                for head in waiting {
                    let _ = head.send(result.clone());
                }
            });
        }
        heads.push(send);
    }
    receive.await.unwrap_or(Err(JournalError::Unavailable))
}

pub(super) async fn check(io: &Io, stream: &Stream, active: Option<Arc<Active>>) -> Result<Lsn> {
    if let Some(active) = active {
        writer(io, stream, &active).await
    } else {
        observer(io, stream).await
    }
}

pub(super) async fn writer(io: &Io, stream: &Stream, active: &Active) -> Result<Lsn> {
    let opened = active.open_round();
    // Give append lanes an opportunity to issue a request after the round opens.
    tokio::task::yield_now().await;
    let mut calls =
        FuturesUnordered::from_iter(stream.ensemble().into_iter().map(|keeper| async move {
            if let Some(mut observation) = active.observation(keeper, opened) {
                if let Ok(tail) = observation.wait_for(|seen| seen.is_some()).await {
                    match tail.as_ref().unwrap() {
                        Ok(tail) => return Ok(*tail),
                        Err(error @ JournalError::Fenced { .. }) => return Err(error.clone()),
                        _ => {}
                    }
                }
            }
            let view = check_keeper(io, stream.id, keeper, active.epoch).await?;
            writer_tail(view, active.epoch, io.transport.identity(), io.proposal)
        }));
    let mut samples = Samples::new(active.epoch);
    while let Some(reply) = calls.next().await {
        if let Some(sample) = samples.receive(reply) {
            let head = active.cover(sample?).await?;
            active.published(head).await?;
            return Ok(head);
        }
    }
    Err(samples.error())
}

/// How an observer chooses the position that later rounds must cover.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Index {
    /// Keep the first quorum's maximum eligible tail. Later rounds wait for it.
    Pinned,
    /// Negative control: every round samples a new tail, which concurrent appends
    /// can keep ahead of the published heads indefinitely.
    #[cfg(test)]
    Resampled,
}

impl Index {
    fn resamples(self) -> bool {
        match self {
            Self::Pinned => false,
            #[cfg(test)]
            Self::Resampled => true,
        }
    }
}

async fn observer(io: &Io, stream: &Stream) -> Result<Lsn> {
    observe(io, stream, Index::Pinned).await
}

pub(super) async fn observe(io: &Io, stream: &Stream, index: Index) -> Result<Lsn> {
    let operation = Observer::new(stream.id, stream.ensemble(), index.resamples());
    driver::run(&*io.transport, operation, Some(driver::RPC_TIMEOUT))
        .await
        .map(|observed| observed.index)
}

pub(super) async fn observed_head(io: &Io, stream: &Stream) -> Result<ObservedHead> {
    let operation = Observer::new(stream.id, stream.ensemble(), false);
    retained(io, operation).await
}

pub(super) async fn published_prefix(io: &Io, stream: &Stream) -> Result<ObservedHead> {
    let operation = Observer::new(stream.id, stream.ensemble(), false).with_published_index();
    retained(io, operation).await
}

pub(super) async fn recover_published_prefix(io: &Io, stream: &Stream) -> Result<ObservedHead> {
    match published_prefix(io, stream).await {
        Err(JournalError::Unavailable) => {}
        result => return result,
    }

    let mut calls = FuturesUnordered::from_iter(stream.ensemble().map(|keeper| async move {
        (keeper, check_keeper(io, stream.id, keeper, Epoch(0)).await)
    }));
    let mut views = Vec::new();
    while let Some((keeper, result)) = calls.next().await {
        if let Ok(view) = result {
            views.push((keeper, view));
        }
    }
    let highest = views.iter()
        .filter_map(|(_, view)| view.promised.as_ref().map(|promise| promise.0))
        .max()
        .ok_or(JournalError::Unavailable)?;
    views.sort_by_key(|(keeper, view)| (std::cmp::Reverse(view.head), *keeper));
    for (keeper, view) in &views {
        let Some((epoch, _, proposal)) = view.promised.as_ref() else { continue; };
        if *epoch != highest || view.synced != Some(*epoch) || view.chain_head != view.chain_tail {
            continue;
        }
        let targets = views.iter().filter(|(_, other)| {
            other.can_finish_publication
                && other.promised == view.promised
                && other.synced == view.synced
                && other.chain_head == view.chain_head
                && other.chain_tail == view.chain_tail
                && other.head < view.head
        }).collect::<Vec<_>>();
        if targets.is_empty() {
            continue;
        }
        let Ok(Reply::HeadShare(published)) = io.call(*keeper, Request::HeadShare { stream: stream.id }).await
        else {
            continue;
        };
        if published.statement.head().is_none_or(|head| {
            head.stream != stream.id || head.size != view.head.0 || head.link != view.chain_head
        }) || !matches!(published.shares.as_slice(), [share] if share.keeper == *keeper)
        {
            continue;
        }

        // HeadShare came from the enrolled publisher's live connection.
        let mut finish = FuturesUnordered::from_iter(targets.into_iter().map(|(target, other)| {
            let published = &published;
            async move {
                let records = copy_published_tail(io, stream.id, *keeper, other.tail, view.head).await?;
                io.call(*target, Request::FinishPublication {
                    stream: stream.id,
                    epoch: *epoch,
                    proposal: *proposal,
                    published: published.clone(),
                    records,
                }).await
            }
        }));
        while let Some(reply) = finish.next().await {
            if matches!(reply, Ok(Reply::Appended { .. } | Reply::Checked(_))) {
                return published_prefix(io, stream).await;
            }
        }
    }
    Err(JournalError::Unavailable)
}

async fn copy_published_tail(
    io: &Io,
    stream: StreamId,
    publisher: KeeperId,
    accepted: Lsn,
    through: Lsn,
) -> Result<Vec<bytes::Bytes>> {
    let count = through.0.saturating_sub(accepted.0);
    if count == 0 {
        return Ok(Vec::new());
    }
    let count = u32::try_from(count).ok().filter(|count| *count <= 4096)
        .ok_or(JournalError::Unavailable)?;
    let from = Lsn(accepted.0 + 1);
    let Reply::Records { records, .. } = io.call(publisher, Request::Read {
        stream,
        from,
        max: count,
        wait_ms: 0,
    }).await? else {
        return Err(JournalError::Unavailable);
    };
    if records.len() != count as usize || records.iter().enumerate()
        .any(|(i, (at, _))| at.0 != from.0 + i as u64)
    {
        return Err(JournalError::Unavailable);
    }
    Ok(records.into_iter().map(|(_, record)| record).collect())
}

async fn retained(io: &Io, operation: Observer) -> Result<ObservedHead> {
    let operation = operation.with_retention();
    let head = driver::run(&*io.transport, operation, Some(driver::RPC_TIMEOUT)).await?;
    Ok(ObservedHead {
        through: head.through,
        first_retained: head.retained.floor,
        bookmark: head.retained.bookmark,
        replay: head.retained.replay,
        retained_bytes: head.retained_bytes,
    })
}

pub(super) async fn published_head(io: &Io, stream: &Stream) -> Result<Lsn> {
    let operation = Observer::new(stream.id, stream.ensemble(), false).with_published_index();
    driver::run(&*io.transport, operation, Some(driver::RPC_TIMEOUT))
        .await
        .map(|observed| observed.index)
}

pub(super) async fn check_keeper(
    io: &Io,
    stream: StreamId,
    keeper: KeeperId,
    epoch: Epoch,
) -> Result<StreamView> {
    checked_view(io.call(keeper, Request::Check { stream, epoch }).await?)
}
