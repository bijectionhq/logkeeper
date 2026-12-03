//! Execute kernel wire sends and deliver each outstanding request's reply once.
//!
//! One `KernelCalls` may address several segments of a virtual log: a holder
//! that extends sends `Join` and `Promise` to its successor while it still
//! accepts on the current segment. Replies are keyed by `(segment, keeper)`;
//! a newer send to the same pair supersedes the older one.

use std::{collections::HashMap, sync::Arc, time::Duration};

use bytes::Bytes;
use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::{
    BoxFuture, StreamId,
    next::{Epoch, JournalError},
};
use journal_history::{
    KeeperId, LinkIndex,
    attest::{Certificate, collect_certificate},
    kernel::{Ballot, Ensemble, authority::majority},
};
use parking_lot::Mutex;
use tokio::time::Instant;

use crate::stream::{
    keeper::kernel::{KReply, KRequest},
    kwire::{Certified, Reply, Request, Transport},
    proposer::{
        kernel_service_refusal,
        outcome::Failure,
        seal::{Effects, RoundEvent},
        ticket::{matches_ticket, next_ticket},
    },
};

pub(crate) const RPC_TIMEOUT: Duration = Duration::from_secs(5);

type Completion = (StreamId, KeeperId, u64, Option<Reply>);

pub(crate) struct KernelCalls {
    stream: StreamId,
    transport: Arc<dyn Transport>,
    certificates: Arc<Certificates>,
    pending: FuturesUnordered<BoxFuture<'static, Completion>>,
    tickets: HashMap<(StreamId, KeeperId), u64>,
    issued: u64,
    sent_accept: bool,
}

impl KernelCalls {
    /// `stream` is the segment that plain `Effects::Send` addresses.
    pub(crate) fn new(transport: Arc<dyn Transport>, stream: StreamId) -> Self {
        Self {
            stream,
            transport,
            certificates: Arc::default(),
            pending: FuturesUnordered::new(),
            tickets: HashMap::new(),
            issued: 0,
            sent_accept: false,
        }
    }

    pub(crate) fn stream(&self) -> StreamId {
        self.stream
    }

    /// Address plain sends to `stream` from now on (after a holder switches
    /// to its successor). Outstanding calls keep their own segment.
    pub(crate) fn retarget(&mut self, stream: StreamId) {
        self.stream = stream;
    }

    /// Retire the pending reads before Observe starts over.
    pub(crate) fn clear_pending_observations(&mut self) {
        debug_assert!(!self.sent_accept);
        self.pending = FuturesUnordered::new();
        self.tickets.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.tickets.is_empty()
    }

    pub(crate) fn sent_accept(&self) -> bool {
        self.sent_accept
    }

    /// Track the members of `stream` whose shares certify its heads. The
    /// newest certificate rides on later empty `Accept`s so every member
    /// stores it for archive uploads.
    pub(crate) fn certify(&self, stream: StreamId, ensemble: Ensemble) {
        self.certificates.track(stream, ensemble);
    }

    pub(crate) fn send(&mut self, requests: Vec<(KeeperId, KRequest<Bytes>)>) -> bool {
        let stream = self.stream;
        self.send_to(stream, requests)
    }

    pub(crate) fn send_to(
        &mut self,
        stream: StreamId,
        requests: Vec<(KeeperId, KRequest<Bytes>)>,
    ) -> bool {
        for (keeper, request) in requests {
            let Some(ticket) = next_ticket(self.issued) else {
                return false;
            };
            self.issued = ticket;
            self.tickets.insert((stream, keeper), ticket);
            let empty_accept = matches!(&request, KRequest::Accept { entries, .. } if entries.is_empty());
            self.sent_accept |= matches!(&request, KRequest::Accept { .. });
            let certified = empty_accept
                .then(|| self.certificates.latest(stream))
                .flatten();
            let transport = self.transport.clone();
            let request = Request::Kernel {
                stream,
                kernel: request,
                certified,
            };
            let deadline = Instant::now() + RPC_TIMEOUT;
            self.pending.push(Box::pin(async move {
                let result =
                    tokio::time::timeout_at(deadline, transport.call(keeper, request)).await;
                (stream, keeper, ticket, result.ok().and_then(Result::ok))
            }));
        }
        true
    }

    /// The next reply for an outstanding request, with the segment it addressed.
    pub(crate) async fn next_from(&mut self) -> Option<(StreamId, RoundEvent<Bytes>)> {
        while let Some((stream, keeper, ticket, reply)) = self.pending.next().await {
            if !self
                .tickets
                .get(&(stream, keeper))
                .is_some_and(|&expected| matches_ticket(expected, ticket))
            {
                continue;
            }
            self.tickets.remove(&(stream, keeper));
            return Some((
                stream,
                match reply {
                    Some(Reply::Kernel { kernel, shares }) => {
                        self.certificates.gather(stream, shares);
                        RoundEvent::Reply(keeper, kernel)
                    }
                    Some(Reply::Refused(refusal)) => kernel_service_refusal(refusal)
                        .map_or(RoundEvent::Expired(keeper), |reply| {
                            RoundEvent::Reply(keeper, reply)
                        }),
                    _ => RoundEvent::Expired(keeper),
                },
            ));
        }
        None
    }

    /// The next reply, for machines that address a single segment.
    pub(crate) async fn next(&mut self) -> Option<RoundEvent<Bytes>> {
        self.next_from().await.map(|(_, event)| event)
    }
}

/// One-share certificates gathered from kernel replies, assembled per segment
/// into a `Committed` certificate once a majority of the segment's members
/// signed the same statement. Keepers verify what they store.
#[derive(Default)]
struct Certificates {
    segments: Mutex<HashMap<StreamId, Gathered>>,
}

struct Gathered {
    ensemble: Ensemble,
    shares: HashMap<journal_history::attest::Committed, Vec<journal_history::attest::Share>>,
    latest: Option<Certificate>,
}

impl Certificates {
    fn track(&self, stream: StreamId, ensemble: Ensemble) {
        self.segments
            .lock()
            .entry(stream)
            .or_insert_with(|| Gathered {
                ensemble,
                shares: HashMap::new(),
                latest: None,
            });
    }

    fn gather(&self, stream: StreamId, certificates: Vec<Certificate>) {
        if certificates.is_empty() {
            return;
        }
        let mut segments = self.segments.lock();
        let Some(gathered) = segments.get_mut(&stream) else {
            return;
        };
        for certificate in certificates {
            if certificate.statement.stream != stream {
                continue;
            }
            let statement = certificate.statement;
            if gathered.latest.as_ref().is_some_and(|latest| {
                (latest.statement.size, latest.statement.link) >= (statement.size, statement.link)
            }) {
                continue;
            }
            let shares = gathered.shares.entry(statement).or_default();
            for share in certificate.shares {
                if shares.iter().all(|seen| seen.keeper != share.keeper) {
                    shares.push(share);
                }
            }
            if majority(gathered.ensemble.len() as u8, shares.len())
                && let Some(certificate) =
                    collect_certificate(statement, &gathered.ensemble, shares.clone())
            {
                gathered.latest = Some(certificate);
                let newest = (statement.size, statement.link);
                gathered
                    .shares
                    .retain(|other, _| (other.size, other.link) > newest);
            }
        }
    }

    fn latest(&self, stream: StreamId) -> Option<Certified> {
        self.segments
            .lock()
            .get(&stream)
            .and_then(|gathered| gathered.latest.clone())
            .map(|head| Certified {
                head,
                links: Vec::new(),
            })
    }
}

pub(crate) enum RoundStop<T> {
    Resolved(T),
    Locate,
    Exhausted,
}

pub(crate) async fn run_round<T>(
    transport: Arc<dyn Transport>,
    stream: StreamId,
    advance: impl FnMut(RoundEvent<Bytes>) -> Vec<Effects<Bytes, T>>,
) -> RoundStop<T> {
    let mut calls = KernelCalls::new(transport, stream);
    drive_round(&mut calls, advance).await
}

/// Drive a single-segment machine (seal, observe) to its resolution.
pub(crate) async fn drive_round<T>(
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
                Effects::SendTo(stream, requests) => {
                    if !calls.send_to(stream, requests) {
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

/// One copy's liveness, for the writer's placement watch.
pub(crate) enum CopyProbe {
    Live {
        promised: Option<Ballot>,
        idle_ms: u64,
        /// The keeper's reconciler marked this segment shed (`Shed`).
        overloaded: bool,
    },
    Gone,
    Unavailable,
}

pub(crate) async fn probe_copy(
    transport: Arc<dyn Transport>,
    stream: StreamId,
    keeper: KeeperId,
) -> CopyProbe {
    let request = KRequest::Observe {
        b: None,
        after_link: LinkIndex(u64::MAX),
    };
    match one(&*transport, stream, keeper, request).await {
        Some(KReply::Observed {
            promised,
            idle_ms,
            overloaded,
            ..
        }) => CopyProbe::Live {
            promised,
            idle_ms,
            overloaded,
        },
        Some(KReply::Gone | KReply::Expired) => CopyProbe::Gone,
        _ => CopyProbe::Unavailable,
    }
}

pub(crate) async fn one(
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

pub(crate) fn contract_error(failure: Failure) -> JournalError {
    match failure {
        Failure::Fenced(ballot) => JournalError::Fenced {
            current: Epoch(ballot.epoch),
            tenure: ballot.tenure,
        },
        Failure::Active { quiet_ms } => JournalError::Active { quiet_ms },
        Failure::Unavailable | Failure::Expired => JournalError::Unavailable,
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
