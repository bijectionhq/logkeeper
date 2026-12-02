//! One ordered append pipeline per keeper. A slow keeper never delays a quorum.

use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};

use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::{Epoch, JournalError, Lsn, Result, StreamId};
use parking_lot::Mutex;
use tokio::{
    sync::{oneshot, watch},
    task::JoinHandle,
    time::Instant,
};

use super::{
    Io, KeeperId, Reply, Request, Stream,
    batch,
    decision::fresh_sample,
    quorum,
    recovery::{self, Recovery},
};

type Sender = oneshot::Sender<Result<Lsn>>;
enum Confirmation {
    Retried {
        at: Lsn,
        count: usize,
        through: Lsn,
    },
    Admitted {
        at: Lsn,
        wait: oneshot::Receiver<Result<Lsn>>,
    },
}

pub(super) use crate::stream::proposer::append::APPEND_RECORDS;
use crate::stream::{
    proposer::append::{Admission, Completions, State, Work},
    timed::{Entry, TimedOriginal},
    wire::{self, Link, LinkIndex, Retained, Share},
};
type Observation = watch::Receiver<Option<Result<Lsn>>>;

pub(super) struct Active {
    pub(super) epoch: Epoch,
    pub(super) grant: Mutex<Option<journal_history::WriterGrant>>,
    pub(super) io: Arc<Io>,
    pub(super) stream: StreamId,
    /// The ensemble the seal synced: its lanes take the chosen history.
    ensemble: [KeeperId; 3],
    /// The newest committed link of this epoch's chain: its `Seal` link, then
    /// each link it committed.
    tip: Mutex<Link>,
    pub(super) recovery: Recovery,
    pub(super) state: Mutex<DriverState>,
    change: watch::Sender<()>,
    /// Ensemble changes are exclusive. Writer-bound checks observe a stable placement.
    pub(super) reconfiguring: tokio::sync::RwLock<()>,
}

pub(super) struct DriverState {
    pub(super) proposer: State,
    waiters: HashMap<u64, Sender>,
    /// The latest lane request per keeper, with the round serial it was sent in.
    observations: HashMap<KeeperId, (u64, Observation)>,
    /// When each lane's keeper last accepted a request, or when its lane opened.
    pub(super) progress: HashMap<KeeperId, Instant>,
    /// The newest admission share each keeper sent, with the tail it covers.
    pub(super) admissions: HashMap<KeeperId, (Lsn, Share)>,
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
        let tip = recovery
            .seal_link()
            .cloned()
            .expect("an adopted recovery holds its Seal link");
        let proposer = State::new(recovery.tail(), recovery.retained, ensemble, tip.index);
        let keepers = proposer.keepers();
        let now = Instant::now();
        let active = Arc::new(Self {
            epoch: recovery.epoch,
            grant: Mutex::new(journal_history::WriterGrant::from_links(recovery.links().iter().chain([&tip]))),
            io,
            stream: stream.id,
            ensemble,
            tip: Mutex::new(tip),
            state: Mutex::new(DriverState {
                proposer,
                waiters: HashMap::new(),
                observations: HashMap::new(),
                progress: keepers.iter().map(|keeper| (*keeper, now)).collect(),
                admissions: HashMap::new(),
            }),
            recovery,
            change: watch::channel(()).0,
            reconfiguring: tokio::sync::RwLock::new(()),
        });
        for keeper in keepers {
            active.spawn_lane(keeper);
        }
        active
    }

    /// Start the replication task of `keeper`'s lane.
    pub(super) fn spawn_lane(self: &Arc<Self>, keeper: KeeperId) -> JoinHandle<()> {
        tokio::spawn(replicate(
            Arc::downgrade(self),
            keeper,
            self.change.subscribe(),
        ))
    }

    /// Open a learner lane for `keeper`: it syncs from the floor, then
    /// receives every new entry.
    pub(super) fn add_learner(
        self: &Arc<Self>,
        keeper: KeeperId,
        copy_through: Option<Lsn>,
    ) -> JoinHandle<()> {
        {
            let mut state = self.state.lock();
            state.proposer.add_learner(keeper, copy_through);
            state.progress.insert(keeper, Instant::now());
            state.admissions.remove(&keeper);
        }
        let lane = self.spawn_lane(keeper);
        self.wake();
        lane
    }

    /// Every link of this epoch's chain from link 1: the chosen history's,
    /// the `Seal` link, then each link this epoch appended.
    pub(super) fn chain(&self) -> Vec<Link> {
        let mut links = self.recovery.links().to_vec();
        links.extend(self.recovery.seal_link().cloned());
        links.extend(self.state.lock().proposer.links().iter().cloned());
        links
    }

    /// Record `link` as this epoch's newest committed link.
    pub(super) fn committed(&self, link: Link) {
        *self.tip.lock() = link;
    }

    /// Record that `keeper` accepted a request on its lane.
    pub(super) fn progressed(&self, keeper: KeeperId) {
        self.state.lock().progress.insert(keeper, Instant::now());
    }

    pub(super) fn subscribe(&self) -> watch::Receiver<()> {
        self.change.subscribe()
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

    /// The chain head of the publication cut at `head`.
    fn chain_head(&self, head: Lsn) -> LinkIndex {
        self.state.lock().proposer.cut_link(head)
    }

    /// The newest link of this epoch's chain.
    pub(super) fn tip(&self) -> Link {
        self.tip.lock().clone()
    }

    pub(super) async fn published(&self, tail: Lsn) -> Result<()> {
        self.await_publication(|state| state.publication(tail)).await
    }

    pub(super) async fn published_for_timed_staging(
        &self,
        keepers: [KeeperId; 2],
        tail: Lsn,
    ) -> Result<()> {
        self.await_publication(|state| state.timed_staging_ready(keepers, tail)).await
    }

    async fn await_publication(&self, check: impl Fn(&State) -> Option<Result<()>>) -> Result<()> {
        let mut change = self.change.subscribe();
        loop {
            if let Some(result) = check(&self.state.lock().proposer) {
                return result;
            }
            change
                .changed()
                .await
                .map_err(|_| JournalError::Unavailable)?;
        }
    }

    pub(super) fn trim(&self, retained: Retained) {
        self.state.lock().proposer.trim(retained);
        self.wake();
    }

    pub(super) fn close(&self, error: JournalError) {
        let mut state = self.state.lock();
        let completions = state.proposer.close(error);
        state.complete(completions);
        self.wake();
    }

    /// Close this epoch after a higher one fenced it, unless something closed
    /// it first. A successor may adopt any pending record, so each reports
    /// `Unavailable`.
    pub(super) fn abandon(&self) {
        let mut state = self.state.lock();
        if state.proposer.closed() {
            return;
        }
        let completions = state.proposer.close(JournalError::Unavailable);
        state.complete(completions);
        self.wake();
    }

    pub(super) fn finish(&self, through: Lsn) -> Option<LinkIndex> {
        let mut state = self.state.lock();
        if !state.proposer.finished_through(through) {
            return None;
        }
        let chain = state.proposer.cut_link(through);
        let completions = state.proposer.close(JournalError::Unavailable);
        state.complete(completions);
        self.wake();
        Some(chain)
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
        if self.recovery.is_closed() {
            return Err(JournalError::Conflict { head: self.head() });
        }
        let mut change = self.change.subscribe();
        let batch = batch::new(at.0, entries.len())
            .ok_or_else(|| JournalError::Conflict { head: self.head() })?;
        let mut confirmations = Vec::with_capacity(entries.len());
        let mut verified_retry = false;
        let mut next = 0;
        while next < entries.len() {
            let start = next;
            let admission = {
                let mut state = self.state.lock();
                loop {
                    let position = Lsn(batch.position(next));
                    let admission = state.proposer.append(position, &entries[next]);
                    let Admission::Accepted(id) = admission else {
                        break Some(admission);
                    };
                    let (send, wait) = oneshot::channel();
                    state.waiters.insert(id, send);
                    confirmations.push(Confirmation::Admitted { at: position, wait });
                    next += 1;
                    if next == entries.len() {
                        break None;
                    }
                }
            };
            // A held admission changed nothing, and waking on it would wake
            // this loop's own wait.
            if next != start || !matches!(admission, Some(Admission::Waiting)) {
                self.wake();
            }
            match admission {
                None => {}
                Some(Admission::Accepted(_)) => unreachable!("admitted in the loop"),
                Some(Admission::Retry) => {
                    // A committed prefix of this batch: verify the retained copies,
                    // which also publishes them, then admit the rest.
                    let position = Lsn(batch.position(next));
                    let head = self.head();
                    let overlap = ((head.0 + 1).saturating_sub(position.0) as usize)
                        .clamp(1, entries.len() - next);
                    let verified = self
                        .retry_committed(position, &entries[next..next + overlap])
                        .await;
                    match verified {
                        Ok(through) => {
                            confirmations.push(Confirmation::Retried {
                                at: position,
                                count: overlap,
                                through,
                            });
                            verified_retry = true;
                            next += overlap;
                        }
                        Err(error) if next == 0 => return Err(error),
                        Err(_) => return Err(JournalError::Unavailable),
                    }
                }
                Some(Admission::Refused(JournalError::Fenced { current })) if next == 0 => {
                    let ensemble = self.state.lock().proposer.ensemble(at);
                    return Err(self.io.current_fence(self.stream, ensemble, current).await);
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
        // Check the published spans in submission order, including each waiter position.
        let mut covered = at.0;
        for confirmation in confirmations {
            let (position, count, through) = match confirmation {
                Confirmation::Retried { at, count, through } => (at, count, through),
                Confirmation::Admitted { at: position, wait } => {
                    let through = match wait.await.unwrap_or(Err(JournalError::Unavailable)) {
                        Ok(through) => through,
                        Err(error) if covered == at.0 && !verified_retry => return Err(error),
                        Err(_) => return Err(JournalError::Unavailable),
                    };
                    (position, 1, through)
                }
            };
            covered = batch
                .confirm(covered, position.0, count, through.0)
                .ok_or(JournalError::Unavailable)?;
        }
        batch.finish(covered).map(Lsn).ok_or(JournalError::Unavailable)
    }

    pub(super) async fn append(&self, at: Lsn, payload: Entry) -> Result<Lsn> {
        self.append_batch(at, vec![payload]).await
    }

    /// Verify that keepers retain exactly `payloads` from `at` and publish them.
    async fn retry_committed(&self, at: Lsn, payloads: &[Entry]) -> Result<Lsn> {
        // Check retained bytes before publishing. Caller-supplied bytes are never
        // sent in a lane Append until the writer has assigned them a position.
        let last = Lsn(at.0 + payloads.len() as u64 - 1);
        // Managed writers keep their logical generation across recovery. Its
        // records may have different physical ballots but the generation is
        // monotonic, so checking the ends covers the adopted range.
        let adopted = Lsn(last.0.min(self.recovery.tail().0));
        if at <= adopted {
            let grant = *self.grant.lock();
            let same_writer = if let Some(grant) = grant {
                [at, adopted].into_iter().all(|position| {
                    self.recovery.logical_epoch_of(position) == Some(grant.generation)
                })
            } else {
                (at.0..=adopted.0).all(|position| self.recovery.holds(self.epoch, Lsn(position)))
            };
            if !same_writer { return Err(JournalError::Conflict { head: self.head() }); }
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
            if !batch::same_run(payloads, &retained, Entry::eq) {
                return Err(JournalError::Conflict { head: self.head() });
            }
            self.io
                .publish(keeper, self.stream, self.epoch, last, self.chain_head(last))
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
        let ensemble = self.state.lock().proposer.governing();
        quorum(ensemble.map(|keeper| {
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
        quorum(ensemble.map(|keeper| {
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
        if self.recovery.is_closed() {
            return Err(JournalError::Conflict { head: self.head() });
        }
        self.state.lock().proposer.reserve_timed(original)
    }

    pub(super) fn timed_entry(&self, original: TimedOriginal) -> Option<Entry> {
        self.state.lock().proposer.timed_entry(original)
    }

    pub(super) fn wake(&self) {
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
            Work::Sync { retained, .. } if self.ensemble.contains(&keeper) => {
                recovery::sync(&self.io, &self.recovery, self.ensemble, keeper, retained)
                    .await
                    .map(Some)
            }
            Work::Sync {
                retained,
                head,
                chain,
            } => {
                let (tail, admission) =
                    super::reconfigure::catch_up(self, keeper, retained, head, chain).await?;
                self.admitted(keeper, tail, admission);
                Ok(Some(tail))
            }
            Work::InstallFloor(retained) => {
                recovery::install_floor(&self.io, keeper, self.stream, self.epoch, retained)
                    .await
                    .map(Some)
            }
            Work::Append {
                at,
                link,
                payloads,
                limit,
                head,
                chain,
            } => {
                let (payloads, head) = match payloads {
                    Some(payloads) => (payloads, head),
                    // The fetched run is committed. The request keeps the work
                    // item's cut, which costs at most an extra publish.
                    None => (self.fetch_committed(at, keeper, limit).await?, head),
                };
                let last = Lsn(at.0 + payloads.len() as u64 - 1);
                let observed = self.observe(keeper);
                let result = self
                    .send_append(keeper, at, link, payloads, head, chain)
                    .await
                    .map(|(tail, admission)| {
                        self.admitted(keeper, tail, admission);
                        tail
                    });
                observed.send_replace(Some(result.clone()));
                // After a lost reply the keeper can already hold more of this writer's
                // records than the retry carried. Those positions stay assigned, so
                // its tail is accepted up to the highest known position.
                result.map(|tail| Some(self.state.lock().proposer.accepted_tail(tail, last)))
            }
            Work::Publish { head, chain } => {
                let observed = self.observe(keeper);
                let result = self
                    .io
                    .publish(keeper, self.stream, self.epoch, head, chain)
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

    /// Keep an admission share `keeper` sent with its tail.
    fn admitted(&self, keeper: KeeperId, tail: Lsn, admission: Option<Share>) {
        if let Some(share) = admission {
            self.state.lock().admissions.insert(keeper, (tail, share));
        }
    }

    async fn send_append(
        &self,
        keeper: KeeperId,
        at: Lsn,
        link: Option<Link>,
        entries: Vec<Entry>,
        head: Lsn,
        chain_head: LinkIndex,
    ) -> Result<(Lsn, Option<Share>)> {
        let last = Lsn((at.0 + entries.len() as u64).saturating_sub(1));
        let writer_epoch = self.grant.lock().map_or(self.epoch, |grant| grant.generation);
        let request = {
            let mut wire_entries: Vec<wire::Entry> =
                link.into_iter().map(wire::Entry::Link).collect();
            let mut records = Vec::new();
            for entry in entries {
                match entry {
                    Entry::Ordinary(bytes) => records.push(bytes),
                    Entry::Timed { evidence, payload } => {
                        // A timed original is always its own entry, at its
                        // reserved position under this epoch.
                        let original = evidence.origin.original;
                        if original.stream != self.stream
                            || original.epoch != writer_epoch
                            || original.at != Lsn(at.0 + (records.len() as u64))
                        {
                            return Err(JournalError::Unavailable);
                        }
                        if !records.is_empty() {
                            wire_entries.push(wire::Entry::Records(std::mem::take(&mut records)));
                        }
                        wire_entries.push(wire::Entry::Timed { evidence, payload });
                    }
                }
            }
            if !records.is_empty() {
                wire_entries.push(wire::Entry::Records(records));
            }
            Request::Append {
                stream: self.stream,
                epoch: self.epoch,
                at,
                entries: wire_entries,
                head,
                chain_head,
                certified: None,
            }
        };
        match self.io.call(keeper, request).await? {
            Reply::Appended {
                tail, admission, ..
            } if tail >= last => Ok((tail, admission)),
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
                        current.chain_head(head),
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
        if result.is_ok() {
            state.progress.insert(keeper, Instant::now());
        }
        let completions = state
            .proposer
            .receive(current.epoch, keeper, flight, result);
        state.complete(completions);
        current.wake();
    }
}
