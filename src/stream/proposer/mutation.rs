//! Quorum completion for stream creation and retained metadata.

use std::time::Duration;

use journal_contract::{Epoch, Genesis, JournalError, Lsn, Result, StreamId};

use super::{Effects, Event, Operation, Response, Send, Slot, journal_reply, refusal};
use crate::stream::wire::{CertifiedLink, KeeperId, ReplayBookmark, Reply, Request, Retained};

#[derive(Clone)]
pub(in crate::stream) enum Kind {
    Create {
        genesis: Genesis,
        roster: Vec<CertifiedLink>,
    },
    MarkReplay {
        epoch: Epoch,
        mark: ReplayBookmark,
    },
    Trim {
        epoch: Epoch,
        through: Lsn,
        bookmark: Option<Lsn>,
    },
}

pub(in crate::stream) struct Mutation {
    kind: Kind,
    stream: StreamId,
    ensemble: [KeeperId; 3],
    first: Option<Retained>,
    errors: Vec<JournalError>,
}

impl Mutation {
    pub(in crate::stream) fn new(kind: Kind, stream: StreamId, ensemble: [KeeperId; 3]) -> Self {
        Self {
            kind,
            stream,
            ensemble,
            first: None,
            errors: Vec::new(),
        }
    }

    fn send(&self, slot: Slot) -> Send {
        let stream = self.stream;
        let ensemble = self.ensemble;
        let request = match &self.kind {
            Kind::Create { genesis, roster } => Request::Create {
                genesis: genesis.clone(),
                roster: roster.clone(),
            },
            &Kind::MarkReplay { epoch, mark } => Request::MarkReplay {
                stream,
                epoch,
                through: mark.through,
                at: mark.at,
            },
            &Kind::Trim {
                epoch,
                through,
                bookmark,
            } => Request::Trim {
                stream,
                epoch,
                through,
                bookmark,
            },
        };
        Send::new(slot, ensemble[slot as usize], request)
    }

    fn receive(&mut self, response: Response) -> Effects<Result<Retained>> {
        let reply = journal_reply(response).and_then(|reply| match (&self.kind, reply) {
            (Kind::Create { .. }, Reply::Created) => Ok(Retained::unmarked(Lsn(0))),
            (Kind::MarkReplay { mark, .. }, Reply::Checked(view))
                if view.replay.is_some_and(|current| {
                    current >= *mark && current.covers(view.floor, view.head)
                }) =>
            {
                Ok(view.retained())
            }
            (
                Kind::Trim {
                    through,
                    bookmark: requested,
                    ..
                },
                Reply::Trimmed { floor, bookmark },
            ) if floor > *through && (floor.0 - 1 != through.0 || bookmark == *requested) => {
                let retained = Retained {
                    floor,
                    bookmark,
                    replay: None,
                };
                if !retained.is_valid() {
                    return Err(JournalError::Corrupted);
                }
                Ok(retained)
            }
            _ => Err(JournalError::Unavailable),
        });
        match reply {
            Ok(retained) => {
                if let Some(first) = self.first {
                    if first.floor == retained.floor && first.bookmark != retained.bookmark {
                        return Effects::Complete(Err(JournalError::Corrupted));
                    }
                    let newest = if first.floor > retained.floor {
                        first
                    } else {
                        retained
                    };
                    return Effects::Complete(Ok(
                        newest.with_replay(first.replay.max(retained.replay), Lsn(u64::MAX))
                    ));
                }
                self.first = Some(retained);
            }
            Err(error) => self.errors.push(error),
        }
        if self.errors.len() + usize::from(self.first.is_some()) == Slot::ALL.len() {
            return Effects::Complete(Err(refusal(&self.errors)));
        }
        Effects::Pending
    }
}

impl Operation for Mutation {
    type Output = Result<Retained>;

    fn advance(&mut self, event: Event, _: Duration) -> Effects<Self::Output> {
        match event {
            Event::Invoke => Effects::Round(Slot::ALL.map(|slot| self.send(slot))),
            Event::Reply(_, response) => self.receive(response),
            _ => Effects::Pending,
        }
    }

    fn exhausted() -> Self::Output {
        Err(JournalError::Unavailable)
    }
}
