//! Owns one live tenure across the segments it extends onto, and returns
//! each resolution to its originating caller.
//!
//! An extend completes inside this task: once the current holder publishes
//! `Extend{next}` it hands over an `Extension`, and the task installs the
//! successor holder whose first `Accept` carries `Seal(b)` at `base(next)`,
//! then replays the submits frozen during the extend. Callers see a pause.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use bytes::Bytes;
use journal_contract::next::{Lsn, Result};
use journal_history::{
    KeeperId,
    kernel::{Ballot, Entry, Genesis, Guard},
};
use parking_lot::RwLock;
use tokio::{
    sync::{mpsc, oneshot},
    time::Instant,
};

use crate::stream::{
    keeper::kernel::Record,
    proposer::{
        access::PublishedCut,
        chain::{Segment, leaf_of},
        driver::{KernelCalls, contract_error},
        holder::{Holder, HolderEvent, Success},
        outcome::Failure,
        seal::{Effects, RoundEvent},
        watch,
    },
};

type Prefix = Vec<Entry<Record<Bytes>>>;
type Resolution = std::result::Result<Success, ProposedRefusal>;
type Reply = oneshot::Sender<Resolution>;

const OPERATION_TIMEOUT: Duration = Duration::from_secs(10);

struct Waiter {
    reply: Reply,
    deadline: Instant,
    published: Option<PublishedCut>,
}

pub(super) struct ProposedRefusal {
    pub failure: Failure,
    pub published: Option<PublishedCut>,
}

const UNAVAILABLE: ProposedRefusal = ProposedRefusal {
    failure: Failure::Unavailable,
    published: None,
};

pub(super) enum Command {
    Append { at: Lsn, records: Vec<Bytes> },
    Trim { through: Lsn },
    End { size: Lsn },
    Publish,
    /// Extend onto `next` (a placement; the holder binds base and prev).
    Extend { next: Genesis },
}

impl Command {
    fn event(self, ticket: u64) -> HolderEvent<Bytes> {
        match self {
            Self::Append { at, records } => HolderEvent::Submit {
                ticket,
                at,
                records,
            },
            Self::Trim { through } => HolderEvent::Trim { ticket, through },
            Self::End { size } => HolderEvent::End { ticket, size },
            Self::Publish => HolderEvent::Publish { ticket },
            Self::Extend { next } => HolderEvent::StartExtend { ticket, next },
        }
    }
}

enum Request {
    Invoke(Command, Reply),
    Retire { committed: Prefix, by: Ballot },
}

/// What the session learns from a tenure as it moves along the log.
pub(super) trait Observer: Send + Sync + 'static {
    /// The tenure now writes `segment` (after an extend).
    fn switched(&self, segment: &Segment);
    /// `segment` holds a chosen entry: it is witnessed, so a hint may name it.
    fn witnessed(&self, segment: &Segment);
}

#[derive(Clone)]
pub(super) struct HolderHandle {
    ballot: Ballot,
    tail: Arc<RwLock<Segment>>,
    requests: mpsc::UnboundedSender<Request>,
}

impl HolderHandle {
    pub(super) fn start(
        calls: KernelCalls,
        ballot: Ballot,
        guard: Guard,
        tail: Segment,
        holder: Holder<Bytes>,
        incidents: Option<mpsc::Sender<KeeperId>>,
        observer: Arc<dyn Observer>,
    ) -> Self {
        let (requests, receive) = mpsc::unbounded_channel();
        let tail = Arc::new(RwLock::new(tail));
        tokio::spawn(run(Task {
            calls,
            holder,
            ballot,
            guard,
            requests: receive,
            incidents,
            tail: tail.clone(),
            observer,
            witness: None,
            waiters: BTreeMap::new(),
        }));
        Self {
            ballot,
            tail,
            requests,
        }
    }

    pub(super) fn ballot(&self) -> Ballot {
        self.ballot
    }

    /// The segment this tenure currently writes.
    pub(super) fn tail(&self) -> Segment {
        self.tail.read().clone()
    }

    pub(super) async fn call(&self, command: Command) -> Result<Success> {
        self.invoke(command)
            .await
            .map_err(|proposal| contract_error(proposal.failure))
    }

    pub(super) async fn invoke(&self, command: Command) -> Resolution {
        let (waiter, result) = oneshot::channel();
        self.requests
            .send(Request::Invoke(command, waiter))
            .map_err(|_| UNAVAILABLE)?;
        result.await.unwrap_or(Err(UNAVAILABLE))
    }

    pub(super) fn retire(&self, committed: Prefix, by: Ballot) {
        let _ = self.requests.send(Request::Retire { committed, by });
    }

    pub(super) fn closed(&self) -> bool {
        self.requests.is_closed()
    }
}

struct Task {
    calls: KernelCalls,
    holder: Holder<Bytes>,
    ballot: Ballot,
    guard: Guard,
    requests: mpsc::UnboundedReceiver<Request>,
    incidents: Option<mpsc::Sender<KeeperId>>,
    tail: Arc<RwLock<Segment>>,
    observer: Arc<dyn Observer>,
    /// A successor not yet witnessed by a chosen entry.
    witness: Option<Segment>,
    waiters: BTreeMap<u64, Waiter>,
}

impl Task {
    /// Execute one transition's effects. `false` stops the task.
    fn apply(&mut self, effects: Vec<Effects<Bytes, crate::stream::proposer::holder::HolderOutcome>>, retired: bool) -> bool {
        for effect in effects {
            match effect {
                Effects::Send(requests) if !retired => {
                    if !self.calls.send(requests) {
                        return false;
                    }
                }
                Effects::SendTo(stream, requests) if !retired => {
                    if !self.calls.send_to(stream, requests) {
                        return false;
                    }
                }
                Effects::Resolve(resolution) => {
                    if let Some(waiter) = self.waiters.remove(&resolution.ticket) {
                        let _ = waiter.reply.send(resolution.result.map_err(|failure| {
                            ProposedRefusal {
                                failure,
                                published: waiter.published,
                            }
                        }));
                    }
                }
                Effects::Send(_) | Effects::SendTo(..) | Effects::Locate | Effects::Retry => {}
            }
        }
        true
    }

    /// Step 4 of annex 2 §2.4: continue the tenure on the successor.
    fn switch(&mut self) -> bool {
        let Some(extension) = self.holder.take_extension() else {
            return true;
        };
        let Some(successor) = Holder::successor(&extension, self.ballot, self.guard, leaf_of)
        else {
            for queued in extension.queued {
                if let Some(waiter) = self.waiters.remove(&queued.ticket) {
                    let _ = waiter.reply.send(Err(UNAVAILABLE));
                }
            }
            return false;
        };
        let segment = Segment {
            genesis: extension.next.clone(),
            id: extension.id,
        };
        self.calls.retarget(segment.id);
        self.calls
            .certify(segment.id, segment.genesis.members.clone());
        self.holder = successor;
        *self.tail.write() = segment.clone();
        self.observer.switched(&segment);
        self.witness = Some(segment);
        // The first Accept on the successor carries Seal(b).
        let effects = self.holder.advance(HolderEvent::Round(RoundEvent::Start));
        if !self.apply(effects, false) {
            return false;
        }
        for queued in extension.queued {
            let effects = self.holder.advance(HolderEvent::Submit {
                ticket: queued.ticket,
                at: queued.at,
                records: queued.records,
            });
            if !self.apply(effects, false) {
                return false;
            }
        }
        true
    }
}

async fn run(mut task: Task) {
    let mut tickets = 0u64;
    loop {
        let mut retired = false;
        let expired = task.waiters.iter().find_map(|(&ticket, waiter)| {
            (waiter.deadline <= Instant::now() || waiter.reply.is_closed()).then_some(ticket)
        });
        let event = if let Some(ticket) = expired {
            HolderEvent::Cancel { ticket }
        } else {
            let current = task.holder.id();
            tokio::select! {
                biased;
                reply = task.calls.next_from(), if !task.calls.is_empty() => {
                    let Some((stream, reply)) = reply else { break; };
                    if stream == current {
                        if let Some(incidents) = &task.incidents
                            && let Some(keeper) = watch::incident(&reply)
                        {
                            let _ = incidents.try_send(keeper);
                        }
                        HolderEvent::Round(reply)
                    } else {
                        HolderEvent::Next(reply)
                    }
                }
                request = task.requests.recv() => match request {
                    Some(Request::Invoke(command, reply)) => {
                        let Some(ticket) = tickets.checked_add(1) else {
                            let _ = reply.send(Err(UNAVAILABLE));
                            continue;
                        };
                        tickets = ticket;
                        let published = task.holder.installed().then(|| PublishedCut {
                            cut: task.holder.published_entries().len() as u64,
                            floor: task.holder.floor(),
                        });
                        task.waiters.insert(ticket, Waiter {
                            reply,
                            published,
                            deadline: Instant::now() + OPERATION_TIMEOUT,
                        });
                        command.event(ticket)
                    }
                    Some(Request::Retire { committed, by }) => {
                        retired = true;
                        HolderEvent::Retire { committed, by }
                    }
                    None => break,
                },
                _ = tokio::time::sleep(Duration::from_millis(25)), if !task.waiters.is_empty() || task.holder.extending() => {
                    if task.calls.is_empty() { HolderEvent::Round(RoundEvent::Timer) } else { continue; }
                }
            }
        };

        let tick = matches!(&event, HolderEvent::Round(RoundEvent::Timer));
        let effects = task.holder.advance(event);
        if !task.apply(effects, retired) {
            return;
        }
        if !task.switch() {
            return;
        }
        if let Some(segment) = task.witness.take() {
            if task.holder.published_entries().is_empty() {
                task.witness = Some(segment);
            } else {
                task.observer.witnessed(&segment);
            }
        }
        if let Some(ticket) = expired
            && let Some(waiter) = task.waiters.remove(&ticket)
        {
            let _ = waiter.reply.send(Err(UNAVAILABLE));
        }
        if tick && task.calls.is_empty() {
            // A timer that issues no RPC has exhausted the current attempt.
            // Deliver Cancel so the holder resolves any uncertain operation.
            let now = Instant::now();
            for waiter in task.waiters.values_mut() {
                waiter.deadline = now;
            }
        }
        if retired {
            break;
        }
    }
}
