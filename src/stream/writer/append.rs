//! One ordered append pipeline per keeper. A slow keeper never delays a quorum.

use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};

use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::{Epoch, JournalError, Lsn, Result, StreamId};
use parking_lot::Mutex;
use tokio::sync::{oneshot, watch};

use super::{
    Io, KeeperId, Reply, Request, Stream,
    decision::{append_head, fresh_sample},
    quorum,
    recovery::{self, Recovery},
};

type Sender = oneshot::Sender<Result<Lsn>>;

pub(super) use crate::stream::proposer::append::APPEND_RECORDS;
use crate::stream::{
    proposer::append::{Admission, Completions, State, Work},
    timed::{Entry, TimedOriginal},
    wire::{Link, LinkIndex, records_entries},
};
type Observation = watch::Receiver<Option<Result<Lsn>>>;

pub(super) struct Active {
    pub(super) epoch: Epoch,
    io: Arc<Io>,
    stream: StreamId,
    /// The ensemble this epoch's lanes replicate to.
    ensemble: [KeeperId; 3],
    /// The newest link of this epoch's chain: its `Seal` link, then any link
    /// it appended. Publications commit through it.
    tip: Mutex<Link>,
    recovery: Recovery,
    state: Mutex<DriverState>,
    change: watch::Sender<()>,
}

struct DriverState {
    proposer: State,
    waiters: HashMap<u64, Sender>,
    /// The latest lane request per keeper, with the round serial it was sent in.
    observations: HashMap<KeeperId, (u64, Observation)>,
}

impl DriverState {
    fn complete(&mut self, completions: Completions) {
        for (id, result) in completions {
            if let Some(sender) = self.waiters.remove(&id) {
                let _ = sender.send(result);
            }
        }
    }
}

impl Active {
    pub(super) fn start(io: Arc<Io>, stream: &Stream, recovery: Recovery) -> Arc<Self> {
        let ensemble = recovery.ensemble();
        let proposer = State::new(recovery.tail(), recovery.floor, ensemble);
        let keepers = proposer.keepers();
        let tip = recovery
            .seal_link()
            .cloned()
            .expect("an adopted recovery holds its Seal link");
        let active = Arc::new(Self {
            epoch: recovery.epoch,
            io,
            stream: stream.id,
            ensemble,
            tip: Mutex::new(tip),
            state: Mutex::new(DriverState {
                proposer,
                waiters: HashMap::new(),
                observations: HashMap::new(),
            }),
            recovery,
            change: watch::channel(()).0,
        });
        for keeper in keepers {
            tokio::spawn(replicate(
                Arc::downgrade(&active),
                keeper,
                active.change.subscribe(),
            ));
        }
        active
    }

    pub(super) async fn ready(&self) -> Result<()> {
        let mut change = self.change.subscribe();
        loop {
            if let Some(ready) = self.state.lock().proposer.ready() {
                self.wake();
                return ready;
            }
            change
                .changed()
                .await
                .map_err(|_| JournalError::Unavailable)?;
        }
    }

    pub(super) fn head(&self) -> Lsn {
        self.state.lock().proposer.head()
    }

    pub(super) fn closed(&self) -> bool {
        self.state.lock().proposer.closed()
    }

    /// The chain head this epoch's publications commit.
    pub(super) fn chain_head(&self) -> LinkIndex {
        self.tip.lock().index
    }

    /// The newest link of this epoch's chain.
    pub(super) fn tip(&self) -> Link {
        self.tip.lock().clone()
    }

    pub(super) async fn published(&self, tail: Lsn) -> Result<()> {
        let mut change = self.change.subscribe();
        loop {
            if let Some(result) = self.state.lock().proposer.publication(tail) {
                return result;
            }
            change
                .changed()
                .await
                .map_err(|_| JournalError::Unavailable)?;
        }
    }

    pub(super) fn trim(&self, floor: Lsn) {
        self.state.lock().proposer.trim(floor);
        self.wake();
    }

    pub(super) fn close(&self, error: JournalError) {
        let mut state = self.state.lock();
        let completions = state.proposer.close(error);
        state.complete(completions);
        self.wake();
    }

    /// Close after this writer sealed `current`. `selected` is the history that seal
    /// adopted and published through its tail.
    pub(super) fn close_resealed(&self, current: Epoch, selected: &Recovery) {
        let mut state = self.state.lock();
        let completions = state
            .proposer
            .close_resealed(current, selected.tail(), |at| {
                selected.holds(self.epoch, at)
            });
        state.complete(completions);
        self.wake();
    }

    /// Append a batch at `at`. Every record is admitted under one lock before
    /// any lane is woken, so lanes send the batch in one keeper append. The
    /// batch commits as a prefix: a definite error means no record committed,
    /// and `Unavailable` means any prefix may have.
    pub(super) async fn append_batch(&self, at: Lsn, entries: Vec<Entry>) -> Result<Lsn> {
        let mut change = self.change.subscribe();
        let mut waits = Vec::with_capacity(entries.len());
        let mut next = 0;
        while next < entries.len() {
            let position = Lsn(at.0 + next as u64);
            let admission = {
                let mut state = self.state.lock();
                loop {
                    let admission = state
                        .proposer
                        .append(Lsn(at.0 + next as u64), &entries[next]);
                    let Admission::Accepted(id) = admission else {
                        break Some(admission);
                    };
                    let (send, wait) = oneshot::channel();
                    state.waiters.insert(id, send);
                    waits.push(wait);
                    next += 1;
                    if next == entries.len() {
                        break None;
                    }
                }
            };
            self.wake();
            match admission {
                None => {}
                Some(Admission::Accepted(_)) => unreachable!("admitted in the loop"),
                Some(Admission::Retry) => {
                    // A committed prefix of this batch: verify the retained copies,
                    // which also publishes them, then admit the rest.
                    let head = self.head();
                    let overlap = ((head.0 + 1).saturating_sub(position.0) as usize)
                        .clamp(1, entries.len() - next);
                    let verified = self
                        .retry_committed(position, &entries[next..next + overlap])
                        .await;
                    match verified {
                        Ok(_) => next += overlap,
                        Err(error) if next == 0 => return Err(error),
                        Err(_) => return Err(JournalError::Unavailable),
                    }
                }
                Some(Admission::Refused(error)) if next == 0 => return Err(error),
                Some(Admission::Refused(_)) => {
                    // Earlier records of this batch may still commit.
                    return Err(JournalError::Unavailable);
                }
                Some(Admission::Waiting) => {
                    // A competing live append can choose this position. Wait for
                    // that decision before reporting the head in a conflict.
                    change
                        .changed()
                        .await
                        .map_err(|_| JournalError::Unavailable)?;
                }
            }
        }
        let last = Lsn(at.0 + entries.len() as u64 - 1);
        let verified = entries.len() - waits.len();
        let mut waits = waits.into_iter();
        // Commit is prefix-closed: the first admitted record decides whether a
        // definite error holds for the batch, and the last whether all committed.
        if let Some(first) = waits.next() {
            match first.await.unwrap_or(Err(JournalError::Unavailable)) {
                Ok(_) => {}
                Err(error) if verified == 0 => return Err(error),
                Err(_) => return Err(JournalError::Unavailable),
            }
        }
        if let Some(wait) = waits.last() {
            wait.await
                .unwrap_or(Err(JournalError::Unavailable))
                .map_err(|_| JournalError::Unavailable)?;
        }
        Ok(last)
    }

    pub(super) async fn append(&self, at: Lsn, payload: Entry) -> Result<Lsn> {
        self.append_batch(at, vec![payload]).await
    }

    /// Verify that keepers retain exactly `payloads` from `at` and publish them.
    async fn retry_committed(&self, at: Lsn, payloads: &[Entry]) -> Result<Lsn> {
        // Check retained bytes before publishing. Caller-supplied bytes are never
        // sent in a lane Append until the writer has assigned them a position.
        let last = Lsn(at.0 + payloads.len() as u64 - 1);
        // A retry repeats this epoch's records. A record the seal adopted from
        // an earlier epoch is never this writer's, however equal its bytes.
        let adopted = Lsn(last.0.min(self.recovery.tail().0));
        if (at.0..=adopted.0).any(|position| !self.recovery.holds(self.epoch, Lsn(position))) {
            return Err(JournalError::Conflict { head: self.head() });
        }
        let accepted = {
            let state = self.state.lock();
            state
                .proposer
                .ensemble(last)
                .map(|keeper| state.proposer.accepted(keeper, last).then_some(keeper))
        };
        quorum(accepted.map(|keeper| async move {
            let keeper = keeper.ok_or(JournalError::Unavailable)?;
            let max = u32::try_from(payloads.len()).map_err(|_| JournalError::Unavailable)?;
            let retained =
                recovery::fetch_run(&self.io, keeper, self.stream, self.epoch, at, max).await?;
            if retained != payloads {
                return Err(JournalError::Conflict { head: self.head() });
            }
            self.io
                .publish(keeper, self.stream, self.epoch, last, self.chain_head())
                .await
        }))
        .await
        .map(|_| last)
        .map_err(|error| match error {
            JournalError::Conflict { .. } => JournalError::Conflict { head: self.head() },
            error => error,
        })
    }

    /// Commit a `Delete` link once every admitted append has finished: the
    /// link sits at the final head, then a publication commits it. Keepers
    /// answer that publication after erasing the stream.
    pub(super) async fn delete(&self) -> Result<()> {
        let mut change = self.change.subscribe();
        loop {
            let idle = {
                let mut state = self.state.lock();
                let idle = state.proposer.idle();
                if idle {
                    let completions = state.proposer.close(JournalError::Deleted);
                    state.complete(completions);
                }
                idle
            };
            if idle {
                break;
            }
            change
                .changed()
                .await
                .map_err(|_| JournalError::Unavailable)?;
        }
        self.wake();
        let head = self.head();
        let (link, chain_head) = {
            let tip = self.tip.lock();
            let link = Link {
                stream: self.stream,
                index: LinkIndex(tip.index.0 + 1),
                previous: tip.digest(),
                epoch: self.epoch,
                at: head,
                kind: journal_history::LinkKind::Delete,
            };
            (link, tip.index)
        };
        let index = link.index;
        self.io.transport.propose(self.stream, link.clone());
        quorum(self.ensemble.map(|keeper| {
            let request = Request::Append {
                stream: self.stream,
                epoch: self.epoch,
                at: Lsn(head.0 + 1),
                entries: vec![crate::stream::wire::Entry::Link(link.clone())],
                head,
                chain_head,
                certified: None,
            };
            async move {
                match self.io.call(keeper, request).await? {
                    Reply::Appended { chain_tail, .. } if chain_tail >= index => Ok(()),
                    _ => Err(JournalError::Unavailable),
                }
            }
        }))
        .await?;
        // The publication continues to the third keeper after a quorum answers,
        // so every member that holds the link erases the stream.
        quorum(self.ensemble.map(|keeper| {
            let (io, stream, epoch) = (self.io.clone(), self.stream, self.epoch);
            let call =
                tokio::spawn(async move { io.publish(keeper, stream, epoch, head, index).await });
            async move { call.await.unwrap_or(Err(JournalError::Unavailable)) }
        }))
        .await?;
        *self.tip.lock() = link;
        Ok(())
    }

    pub(super) fn reserve_timed(&self, original: TimedOriginal) -> Result<()> {
        self.state.lock().proposer.reserve_timed(original)
    }

    pub(super) fn timed_entry(&self, original: TimedOriginal) -> Option<Entry> {
        self.state.lock().proposer.timed_entry(original)
    }

    fn wake(&self) {
        self.change.send_replace(());
    }

    pub(super) fn open_round(&self) -> u64 {
        self.state.lock().proposer.open()
    }

    pub(super) fn retry_lanes(&self) {
        self.state.lock().proposer.retry_lanes();
        self.wake();
    }

    pub(super) fn observation(&self, keeper: KeeperId, after: u64) -> Option<Observation> {
        self.state
            .lock()
            .observations
            .get(&keeper)
            .filter(|(serial, _)| fresh_sample(after, *serial))
            .map(|(_, result)| result.clone())
    }

    pub(super) async fn cover(&self, sample: Lsn) -> Result<Lsn> {
        let mut change = self.change.subscribe();
        loop {
            if let Some(result) = self.state.lock().proposer.cover(sample) {
                return result;
            }
            change
                .changed()
                .await
                .map_err(|_| JournalError::Unavailable)?;
        }
    }

    async fn run(&self, keeper: KeeperId, work: Work) -> Result<Option<Lsn>> {
        match work {
            Work::Sync(floor) => {
                recovery::sync(&self.io, &self.recovery, self.ensemble, keeper, floor)
                    .await
                    .map(Some)
            }
            Work::InstallFloor(floor) => {
                recovery::install_floor(&self.io, keeper, self.stream, self.epoch, floor)
                    .await
                    .map(Some)
            }
            Work::Append {
                at,
                payloads,
                limit,
                head,
            } => {
                let (payloads, head) = match payloads {
                    Some(payloads) => (payloads, head),
                    None => {
                        let run = self.fetch_committed(at, keeper, limit).await?;
                        // The fetched run is committed. Lane bookkeeping keeps the lower
                        // `head` from the work item, which costs at most an extra publish.
                        let last = Lsn(at.0 + run.len() as u64 - 1);
                        (
                            run,
                            Lsn(append_head(self.state.lock().proposer.head().0, last.0)).max(head),
                        )
                    }
                };
                let last = Lsn(at.0 + payloads.len() as u64 - 1);
                let observed = self.observe(keeper);
                let result = self.send_append(keeper, at, payloads, head).await;
                observed.send_replace(Some(result.clone()));
                // After a lost reply the keeper can already hold more of this writer's
                // records than the retry carried. Those positions stay assigned, so
                // its tail is accepted up to the highest known position.
                result.map(|tail| Some(self.state.lock().proposer.accepted_tail(tail, last)))
            }
            Work::Publish(head) => {
                let observed = self.observe(keeper);
                let result = self
                    .io
                    .publish(keeper, self.stream, self.epoch, head, self.chain_head())
                    .await;
                observed.send_replace(Some(result.clone()));
                result.map(|_| None)
            }
        }
    }

    fn observe(&self, keeper: KeeperId) -> watch::Sender<Option<Result<Lsn>>> {
        let (send, receive) = watch::channel(None);
        let mut state = self.state.lock();
        let serial = state.proposer.mark_sent();
        state.observations.insert(keeper, (serial, receive));
        send
    }

    /// Fetch a contiguous committed run from `at`, up to the writer's head.
    async fn fetch_committed(&self, at: Lsn, target: KeeperId, limit: usize) -> Result<Vec<Entry>> {
        let sources = self.state.lock().proposer.recover(at, target, limit)?;
        let mut fetches = FuturesUnordered::from_iter(sources.into_iter().map(|(keeper, max)| {
            recovery::fetch_run(&self.io, keeper, self.stream, self.epoch, at, max)
        }));
        while let Some(result) = fetches.next().await {
            if let Ok(payload) = result {
                return Ok(payload);
            }
        }
        Err(JournalError::Unavailable)
    }

    async fn send_append(
        &self,
        keeper: KeeperId,
        at: Lsn,
        entries: Vec<Entry>,
        head: Lsn,
    ) -> Result<Lsn> {
        let last = Lsn(at.0 + entries.len() as u64 - 1);
        let request = match entries.as_slice() {
            [Entry::Timed { evidence, payload }] => {
                let original = evidence.origin.original;
                if original.stream != self.stream
                    || original.epoch != self.epoch
                    || original.at != at
                {
                    return Err(JournalError::Unavailable);
                }
                Request::AppendOriginal {
                    stream: self.stream,
                    evidence: evidence.clone(),
                    payload: payload.clone(),
                    head,
                }
            }
            _ => Request::Append {
                stream: self.stream,
                epoch: self.epoch,
                at,
                entries: records_entries(
                    entries
                        .into_iter()
                        .map(|entry| match entry {
                            Entry::Ordinary(bytes) => Ok(bytes),
                            _ => Err(JournalError::Unavailable),
                        })
                        .collect::<Result<_>>()?,
                ),
                head,
                chain_head: self.chain_head(),
                certified: None,
            },
        };
        match self.io.call(keeper, request).await? {
            Reply::Appended { tail, .. } if tail >= last => Ok(tail),
            _ => Err(JournalError::Unavailable),
        }
    }
}

async fn replicate(active: Weak<Active>, keeper: KeeperId, mut change: watch::Receiver<()>) {
    loop {
        change.borrow_and_update();
        let Some(current) = active.upgrade() else {
            return;
        };
        let next = current
            .state
            .lock()
            .proposer
            .dispatch(keeper, current.io.append_records);
        let Some((work, flight)) = next else {
            // An idle lane delivers the newest certificate in one trailing
            // empty append, once its keeper is due for it.
            let closed = current.state.lock().proposer.closed();
            let idle = current.io.transport.idle(current.stream, keeper);
            let now = tokio::time::Instant::now();
            if !closed && idle.is_some_and(|due| due <= now) {
                let head = current.head();
                let _ = current
                    .io
                    .publish(
                        keeper,
                        current.stream,
                        current.epoch,
                        head,
                        current.chain_head(),
                    )
                    .await;
                // The request counts as activity, so a lost reply is retried
                // one interval later.
                continue;
            }
            let wake = idle.filter(|_| !closed);
            drop(current);
            let changed = async {
                match wake {
                    Some(wake) => {
                        tokio::select! {
                            changed = change.changed() => changed.is_ok(),
                            () = tokio::time::sleep_until(wake) => true,
                        }
                    }
                    None => change.changed().await.is_ok(),
                }
            };
            if !changed.await {
                return;
            }
            continue;
        };
        let result = current.run(keeper, work).await;
        let mut state = current.state.lock();
        let completions = state
            .proposer
            .receive(current.epoch, keeper, flight, result);
        state.complete(completions);
        current.wake();
    }
}
