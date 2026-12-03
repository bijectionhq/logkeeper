//! Execute kernel wire sends and deliver each outstanding request's reply once.

use std::{collections::HashMap, sync::Arc, time::Duration};

use bytes::Bytes;
use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::{
    BoxFuture, StreamId,
    next::{Epoch, JournalError},
};
use journal_history::{
    KeeperId, LinkIndex,
    attest::Leaf,
    kernel::{Ballot, Entry, Guard},
};
use tokio::time::Instant;

use crate::stream::{
    keeper::kernel::{KReply, KRequest, Record},
    kwire::{Reply, Request, Transport},
    proposer::{
        driver::RPC_TIMEOUT,
        holder::Holder,
        kernel_service_refusal,
        outcome::Failure,
        seal::{Effects, RoundEvent},
        ticket::{matches_ticket, next_ticket},
    },
};

type Completion = (KeeperId, u64, Option<Reply>);

pub(in crate::stream) struct KernelCalls {
    stream: StreamId,
    transport: Arc<dyn Transport>,
    pending: FuturesUnordered<BoxFuture<'static, Completion>>,
    tickets: HashMap<KeeperId, u64>,
    issued: u64,
    sent_accept: bool,
}

impl KernelCalls {
    pub(in crate::stream) fn new(transport: Arc<dyn Transport>, stream: StreamId) -> Self {
        Self {
            stream,
            transport,
            pending: FuturesUnordered::new(),
            tickets: HashMap::new(),
            issued: 0,
            sent_accept: false,
        }
    }

    /// Retire the pending reads before Observe starts over with another authority.
    pub(in crate::stream) fn clear_pending_observations(&mut self) {
        debug_assert!(!self.sent_accept);
        self.pending = FuturesUnordered::new();
        self.tickets.clear();
    }

    pub(in crate::stream) fn is_empty(&self) -> bool {
        self.tickets.is_empty()
    }

    pub(in crate::stream) fn sent_accept(&self) -> bool {
        self.sent_accept
    }

    pub(in crate::stream) fn send(&mut self, requests: Vec<(KeeperId, KRequest<Bytes>)>) -> bool {
        for (keeper, request) in requests {
            let Some(ticket) = next_ticket(self.issued) else {
                return false;
            };
            self.issued = ticket;
            self.tickets.insert(keeper, ticket);
            self.sent_accept |= matches!(&request, KRequest::Accept { .. });
            let transport = self.transport.clone();
            let request = Request::kernel(self.stream, request);
            let deadline = Instant::now() + RPC_TIMEOUT;
            self.pending.push(Box::pin(async move {
                let result =
                    tokio::time::timeout_at(deadline, transport.call(keeper, request)).await;
                (keeper, ticket, result.ok().and_then(Result::ok))
            }));
        }
        true
    }

    pub(in crate::stream) async fn next(&mut self) -> Option<RoundEvent<Bytes>> {
        while let Some((keeper, ticket, reply)) = self.pending.next().await {
            if !self
                .tickets
                .get(&keeper)
                .is_some_and(|&expected| matches_ticket(expected, ticket))
            {
                continue;
            }
            self.tickets.remove(&keeper);
            return Some(match reply {
                Some(Reply::Kernel { kernel, .. }) => RoundEvent::Reply(keeper, kernel),
                Some(Reply::Refused(refusal)) => kernel_service_refusal(refusal)
                    .map_or(RoundEvent::Expired(keeper), |reply| {
                        RoundEvent::Reply(keeper, reply)
                    }),
                _ => RoundEvent::Expired(keeper),
            });
        }
        None
    }
}

pub(in crate::stream) enum RoundStop<T> {
    Resolved(T),
    Locate,
    Exhausted,
}

pub(in crate::stream) async fn run_round<T>(
    transport: Arc<dyn Transport>,
    stream: StreamId,
    advance: impl FnMut(RoundEvent<Bytes>) -> Vec<Effects<Bytes, T>>,
) -> RoundStop<T> {
    let mut calls = KernelCalls::new(transport, stream);
    drive_round(&mut calls, advance).await
}

pub(in crate::stream) async fn drive_round<T>(
    calls: &mut KernelCalls,
    mut advance: impl FnMut(RoundEvent<Bytes>) -> Vec<Effects<Bytes, T>>,
) -> RoundStop<T> {
    let mut event = RoundEvent::Start;
    let mut retry = false;
    let mut dispatched = 0;
    loop {
        let Some(next) = next_ticket(dispatched) else {
            return RoundStop::Exhausted;
        };
        dispatched = next;
        for effect in advance(event) {
            match effect {
                Effects::Send(requests) => {
                    if !calls.send(requests) {
                        return RoundStop::Exhausted;
                    }
                }
                Effects::Resolve(value) => return RoundStop::Resolved(value),
                Effects::Locate => return RoundStop::Locate,
                Effects::Retry => retry = true,
            }
        }
        event = if !calls.is_empty()
            && let Some(reply) = calls.next().await
        {
            reply
        } else if retry {
            tokio::time::sleep(Duration::from_millis(25)).await;
            retry = false;
            RoundEvent::Timer
        } else {
            return RoundStop::Exhausted;
        };
    }
}

pub(in crate::stream) enum RepairProbe {
    Live {
        promised: Option<Ballot>,
        idle_ms: u64,
    },
    Departed,
    Gone,
    Unavailable,
}

pub(in crate::stream) async fn probe_copy(
    transport: Arc<dyn Transport>,
    stream: StreamId,
    keeper: KeeperId,
) -> RepairProbe {
    let request = KRequest::Observe {
        b: None,
        after_link: LinkIndex(u64::MAX),
    };
    match one(&*transport, stream, keeper, request).await {
        Some(KReply::Observed {
            promised, idle_ms, ..
        }) => RepairProbe::Live { promised, idle_ms },
        Some(KReply::Departed) => RepairProbe::Departed,
        Some(KReply::Gone) => RepairProbe::Gone,
        _ => RepairProbe::Unavailable,
    }
}

pub(in crate::stream) async fn discard_copy(
    transport: Arc<dyn Transport>,
    stream: StreamId,
    keeper: KeeperId,
    ballot: Ballot,
) -> bool {
    matches!(
        one(&*transport, stream, keeper, KRequest::Discard { b: ballot }).await,
        Some(KReply::Departed)
    )
}

pub(in crate::stream) async fn discard_committed(
    transport: Arc<dyn Transport>,
    stream: StreamId,
    keeper: KeeperId,
    holder: &Holder<Bytes>,
) -> bool {
    let ballot = holder.ballot();
    match one(
        &*transport,
        stream,
        keeper,
        KRequest::Promise {
            b: ballot,
            guard: Guard::None,
        },
    )
    .await
    {
        Some(KReply::Promised { .. }) => {}
        Some(KReply::Departed) => return true,
        _ => return false,
    }
    let floor = holder.floor();
    let mut at = 0;
    let entries: Vec<_> = holder
        .published_entries()
        .iter()
        .map(|entry| {
            if let Entry::Record(record) = entry {
                at += 1;
                if at < floor.0
                    && let Record::Payload(payload) = record
                {
                    return Entry::Record(Record::Leaf(Leaf::new(payload).payload_sha256));
                }
            }
            entry.clone()
        })
        .collect();
    let cut = entries.len() as u64;
    let accept = KRequest::Accept {
        b: ballot,
        start: 0,
        entries,
        cut,
        floor,
    };
    if !matches!(one(&*transport, stream, keeper, accept).await, Some(KReply::Accepted { len }) if len >= cut)
    {
        return false;
    }
    discard_copy(transport, stream, keeper, ballot).await
}

async fn one(
    transport: &dyn Transport,
    stream: StreamId,
    keeper: KeeperId,
    kernel: KRequest<Bytes>,
) -> Option<KReply<Bytes>> {
    let request = Request::kernel(stream, kernel);
    match tokio::time::timeout(RPC_TIMEOUT, transport.call(keeper, request)).await {
        Ok(Ok(Reply::Kernel { kernel, .. })) => Some(kernel),
        Ok(Ok(Reply::Refused(refusal))) => kernel_service_refusal(refusal),
        _ => None,
    }
}

pub(in crate::stream) fn contract_error(failure: Failure) -> JournalError {
    match failure {
        Failure::Fenced(ballot) => JournalError::Fenced {
            current: Epoch(ballot.epoch),
            tenure: ballot.tenure,
        },
        Failure::Active { quiet_ms } => JournalError::Active { quiet_ms },
        Failure::Unavailable => JournalError::Unavailable,
        Failure::Unauthorized => JournalError::Unauthorized,
        Failure::Ended { size } => JournalError::Ended { size },
        Failure::Conflict { head } => JournalError::Conflict { head },
        Failure::Trimmed { floor } => JournalError::Trimmed { floor },
        Failure::TooLarge { max } => JournalError::TooLarge {
            max: usize::try_from(max).unwrap_or(usize::MAX),
        },
        Failure::Full => JournalError::Full,
    }
}
