//! An observer pins its first eligible read index across confirmation rounds.

use std::time::Duration;

use journal_contract::{Epoch, Identity, JournalError, Lsn, Result, StreamId};

use super::{Effects, Event, Operation, Response, Send, Slot, journal_reply, refusal};
use crate::stream::{
    wire::{KeeperId, Reply, Request, Retained, StreamView},
    writer::decision::{eligible_sample, head_quorum, sample_index},
};

pub(in crate::stream) struct Samples {
    epoch: Epoch,
    count: usize,
    tail: Lsn,
    errors: Vec<JournalError>,
}

impl Samples {
    pub(in crate::stream) fn new(epoch: Epoch) -> Self {
        Self {
            epoch,
            count: 0,
            tail: Lsn(0),
            errors: Vec::new(),
        }
    }

    pub(in crate::stream) fn receive(&mut self, reply: Result<Lsn>) -> Option<Result<Lsn>> {
        match reply {
            Ok(tail) => {
                self.count += 1;
                self.tail = Lsn(sample_index(self.tail.0, tail.0));
                head_quorum(self.count).then_some(Ok(self.tail))
            }
            Err(error @ JournalError::Fenced { current }) if current > self.epoch => {
                Some(Err(error))
            }
            Err(error) => {
                self.errors.push(error);
                None
            }
        }
    }

    pub(in crate::stream) fn error(&self) -> JournalError {
        refusal(&self.errors)
    }
}

pub(in crate::stream) fn writer_tail(
    view: StreamView,
    epoch: Epoch,
    identity: &Identity,
    proposal: u128,
) -> Result<Lsn> {
    match view.promised {
        Some((current, owner, id))
            if current > epoch || (current == epoch && (&owner != identity || id != proposal)) =>
        {
            Err(JournalError::Fenced { current })
        }
        Some((current, ..)) if current == epoch && view.synced == Some(epoch) => Ok(view.tail),
        _ => Err(JournalError::Unavailable),
    }
}

const RETRY: Duration = Duration::from_millis(1);
const MAX_RETRY: Duration = Duration::from_millis(32);
const SETTLE: Duration = Duration::from_secs(2);

pub(in crate::stream) struct Observed {
    pub index: Lsn,
    pub through: Lsn,
    pub retained: Retained,
    pub retained_bytes: Option<u64>,
}

pub(in crate::stream) struct Observer {
    stream: StreamId,
    ensemble: [KeeperId; 3],
    resamples: bool,
    require_retention: bool,
    frontier: fn(&StreamView) -> Lsn,
    target: Option<Lsn>,
    pause: Duration,
    outstanding: usize,
    views: Vec<StreamView>,
    errors: Vec<JournalError>,
}

impl Observer {
    pub(in crate::stream) fn new(
        stream: StreamId,
        ensemble: [KeeperId; 3],
        resamples: bool,
    ) -> Self {
        Self {
            stream,
            ensemble,
            resamples,
            require_retention: false,
            frontier: |view| view.tail,
            target: None,
            pause: RETRY,
            outstanding: 0,
            views: Vec::with_capacity(3),
            errors: Vec::new(),
        }
    }

    pub(in crate::stream) fn with_retention(mut self) -> Self {
        self.require_retention = true;
        self
    }

    pub(in crate::stream) fn with_published_index(mut self) -> Self {
        self.frontier = |view| view.head;
        self
    }

    fn open(&mut self) -> Effects<Result<Observed>> {
        self.outstanding = 3;
        self.views.clear();
        self.errors.clear();
        Effects::Round(Slot::ALL.map(|slot| {
            Send::new(
                slot,
                self.ensemble[slot as usize],
                Request::Check {
                    stream: self.stream,
                    epoch: Epoch(0),
                },
            )
        }))
    }

    fn observe(&mut self, response: Response, elapsed: Duration) -> Effects<Result<Observed>> {
        match journal_reply(response).and_then(|reply| checked_view(reply)) {
            Ok(view) => self.views.push(view),
            Err(error) => self.errors.push(error),
        }
        if let Some(observed) = observed_head(&self.views, self.target, self.require_retention, self.frontier) {
            return Effects::Complete(observed);
        }
        self.outstanding -= 1;
        if self.outstanding != 0 {
            return Effects::Pending;
        }
        if self.target.is_none() {
            self.target = read_index(&self.views, self.frontier);
        }
        let error = refusal(&self.errors);
        if error != JournalError::Unavailable || elapsed >= SETTLE {
            return Effects::Complete(Err(error));
        }
        if self.resamples {
            self.target = None;
        }
        let pause = self.pause;
        self.pause = (pause * 2).min(MAX_RETRY);
        Effects::Sleep(pause)
    }
}

impl Operation for Observer {
    type Output = Result<Observed>;

    fn advance(&mut self, event: Event, elapsed: Duration) -> Effects<Self::Output> {
        match event {
            Event::Invoke | Event::Timer if self.outstanding == 0 => self.open(),
            Event::Reply(_, response) if self.outstanding > 0 => self.observe(response, elapsed),
            _ => Effects::Pending,
        }
    }

    fn exhausted() -> Self::Output {
        Err(JournalError::Unavailable)
    }
}

pub(in crate::stream) fn checked_view(reply: Reply) -> Result<StreamView> {
    match reply {
        Reply::Checked(view)
            if view.head <= view.tail
                && view.retained().is_valid()
                && view.floor.0 - 1 <= view.head.0 =>
        {
            Ok(view)
        }
        _ => Err(JournalError::Unavailable),
    }
}

/// Views at the highest promised epoch, from a keeper synced at that epoch and with
/// the same promise as `candidate`.
fn eligible<'a>(
    views: &'a [StreamView],
    candidate: &'a StreamView,
) -> impl Iterator<Item = &'a StreamView> + 'a {
    let epoch = views
        .iter()
        .filter_map(|view| view.promised.as_ref().map(|p| p.0))
        .max();
    views.iter().filter(move |view| {
        eligible_sample(
            view.promised.as_ref().map(|p| (p.0).0),
            view.synced.map(|epoch| epoch.0),
            epoch.map(|epoch| epoch.0),
            view.promised == candidate.promised,
        )
    })
}

/// The maximum sampled frontier of an eligible quorum, if the views contain one.
fn read_index(views: &[StreamView], frontier: fn(&StreamView) -> Lsn) -> Option<Lsn> {
    views.iter().find_map(|candidate| {
        head_quorum(eligible(views, candidate).count())
            .then(|| eligible(views, candidate).map(frontier).max())
            .flatten()
    })
}

/// Without a target, the eligible maximum frontier must already be covered by a quorum of
/// published heads. With a pinned target, a quorum of eligible heads must reach it.
fn observed_head(
    views: &[StreamView],
    target: Option<Lsn>,
    require_retention: bool,
    frontier: fn(&StreamView) -> Lsn,
) -> Option<Result<Observed>> {
    views.iter().find_map(|candidate| {
        let index = match target {
            Some(target) => target,
            None => eligible(views, candidate).map(frontier).max()?,
        };
        let confirmed = || eligible(views, candidate).filter(|view| view.head >= index);
        if !head_quorum(confirmed().count()) {
            return None;
        }
        let view = confirmed().max_by_key(|view| (view.floor, view.head))?;
        let charges = || confirmed()
            .filter(|other| other.floor == view.floor && other.head == view.head)
            .filter_map(|other| other.retained_bytes);
        let retained_bytes = charges().next();
        if require_retention {
            if confirmed().any(|other| other.floor == view.floor && other.bookmark != view.bookmark)
            {
                return Some(Err(JournalError::Corrupted));
            }
            if charges().any(|bytes| Some(bytes) != retained_bytes) {
                return Some(Err(JournalError::Corrupted));
            }
            if view.bookmark.is_some_and(|at| at > view.head) {
                return None;
            }
        }
        Some(Ok(Observed {
            index,
            through: view.head,
            retained_bytes,
            retained: view.retained().with_replay(
                confirmed()
                    .filter_map(|other| other.replay)
                    .filter(|mark| mark.covers(view.floor, view.head))
                    .max(),
                view.head,
            ),
        }))
    })
}
