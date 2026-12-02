//! Owns one live holder and returns its resolutions to the originating callers.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use bytes::Bytes;
use journal_contract::next::{Lsn, Result};
use journal_history::{
    KeeperId,
    kernel::{Ballot, Ensemble, Entry, Member, Zone},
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
        driver::next::{KernelCalls, contract_error},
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
    Append {
        at: Lsn,
        records: Vec<Bytes>,
    },
    Trim {
        through: Lsn,
    },
    End {
        size: Lsn,
    },
    Publish,
    Move {
        slot: u8,
        replacement: (Member, Zone),
        roster_at: Lsn,
        expected: Option<Member>,
    },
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
            Self::Move {
                slot,
                replacement,
                roster_at,
                ..
            } => HolderEvent::StartMove {
                ticket,
                slot,
                replacement,
                roster_at,
            },
        }
    }
}

enum Request {
    Invoke(Command, Reply),
    Retire { committed: Prefix, by: Ballot },
}

#[derive(Clone)]
pub(super) struct HolderHandle {
    ballot: Ballot,
    ensemble: Arc<RwLock<Ensemble>>,
    requests: mpsc::UnboundedSender<Request>,
    refresh: mpsc::Sender<()>,
}

impl HolderHandle {
    pub(super) fn start(
        calls: KernelCalls,
        ballot: Ballot,
        holder: Holder<Bytes>,
        incidents: Option<mpsc::Sender<KeeperId>>,
        refresh: mpsc::Sender<()>,
    ) -> Self {
        let (requests, receive) = mpsc::unbounded_channel();
        let ensemble = Arc::new(RwLock::new(holder.ensemble().clone()));
        tokio::spawn(run(calls, holder, receive, incidents, ensemble.clone()));
        Self {
            ballot,
            ensemble,
            requests,
            refresh,
        }
    }

    pub(super) fn ballot(&self) -> Ballot {
        self.ballot
    }

    pub(super) fn has_ensemble(&self, ensemble: &Ensemble) -> bool {
        self.ensemble.read().as_slice() == ensemble.as_slice()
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

    pub(super) fn certify(&self) {
        let _ = self.refresh.try_send(());
    }
}

async fn run(
    mut calls: KernelCalls,
    mut holder: Holder<Bytes>,
    mut requests: mpsc::UnboundedReceiver<Request>,
    incidents: Option<mpsc::Sender<KeeperId>>,
    ensemble: Arc<RwLock<Ensemble>>,
) {
    let mut tickets = 0u64;
    let mut waiters = BTreeMap::<u64, Waiter>::new();
    loop {
        let mut retired = false;
        let expired = waiters.iter().find_map(|(&ticket, waiter)| {
            (waiter.deadline <= Instant::now() || waiter.reply.is_closed()).then_some(ticket)
        });
        let event = if let Some(ticket) = expired {
            HolderEvent::Cancel { ticket }
        } else {
            tokio::select! {
                biased;
                reply = calls.next(), if !calls.is_empty() => {
                    let Some(reply) = reply else { break; };
                    if let Some(incidents) = &incidents && let Some(keeper) = watch::incident(&reply) {
                        let _ = incidents.try_send(keeper);
                    }
                    HolderEvent::Round(reply)
                }
                request = requests.recv() => match request {
                    Some(Request::Invoke(command, reply)) => {
                        if let Command::Move { slot, expected: Some(expected), .. } = &command
                            && holder.ensemble().get(usize::from(*slot)).is_none_or(|(member, _)| member != expected)
                        {
                            let _ = reply.send(Err(UNAVAILABLE));
                            continue;
                        }
                        let Some(ticket) = tickets.checked_add(1) else {
                            let _ = reply.send(Err(UNAVAILABLE));
                            continue;
                        };
                        tickets = ticket;
                        let published = holder.installed().then(|| PublishedCut {
                            cut: holder.published_entries().len() as u64,
                            floor: holder.floor(),
                        });
                        waiters.insert(ticket, Waiter {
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
                _ = tokio::time::sleep(Duration::from_millis(25)), if !waiters.is_empty() => {
                    if calls.is_empty() { HolderEvent::Round(RoundEvent::Timer) } else { continue; }
                }
            }
        };

        let tick = matches!(&event, HolderEvent::Round(RoundEvent::Timer));
        let effects = holder.advance(event);
        if ensemble.read().as_slice() != holder.ensemble().as_slice() {
            ensemble.write().clone_from(holder.ensemble());
        }
        for effect in effects {
            match effect {
                Effects::Send(requests) if !retired => {
                    if !calls.send(requests) {
                        return;
                    }
                }
                Effects::Resolve(resolution) => {
                    if let Some(waiter) = waiters.remove(&resolution.ticket) {
                        let _ = waiter.reply.send(resolution.result.map_err(|failure| {
                            ProposedRefusal {
                                failure,
                                published: waiter.published,
                            }
                        }));
                    }
                }
                Effects::Send(_) | Effects::Locate | Effects::Retry => {}
            }
        }
        if let Some(ticket) = expired
            && let Some(waiter) = waiters.remove(&ticket)
        {
            let _ = waiter.reply.send(Err(UNAVAILABLE));
        }
        if tick && calls.is_empty() {
            // A timer that issues no RPC has exhausted the current attempt.
            // Deliver Cancel so the holder resolves any uncertain operation.
            let now = Instant::now();
            for waiter in waiters.values_mut() {
                waiter.deadline = now;
            }
        }
        if retired {
            break;
        }
    }
}
