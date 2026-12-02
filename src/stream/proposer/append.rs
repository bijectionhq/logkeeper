//! Append assignment, lane progress and publication for one proposer epoch.

use std::collections::BTreeMap;

use journal_contract::{Epoch, JournalError, Lsn, Result};
use journal_history::LinkKind;

use super::refusal;
use crate::stream::{
    timed::{Entry, TimedOriginal},
    wire::{KeeperId, Link, LinkIndex, Retained},
    writer::decision::{
        QUORUM, accepted_tail, acknowledged, append_head, committed_across, reports_fenced,
        seal_quorum,
    },
};

pub(in crate::stream) const APPEND_RECORDS: usize = 1024;
const APPEND_BYTES: usize = 512 * 1024;
const RETAIN_BYTES: usize = 1024 * 1024;

pub(in crate::stream) type Completions = Vec<(u64, Result<Lsn>)>;

pub(in crate::stream) struct State {
    enabled: bool,
    closed: Option<JournalError>,
    head: Lsn,
    retained: Retained,
    pending: BTreeMap<Lsn, Pending>,
    timed_reservation: Option<TimedOriginal>,
    publishing: BTreeMap<Lsn, Vec<u64>>,
    /// An unanswered Append can still reach a keeper after a later capacity refusal.
    uncertain_through: Lsn,
    /// Chosen payloads that some lane may still need. Bounded by `RETAIN_BYTES`.
    committed: BTreeMap<Lsn, Entry>,
    committed_bytes: usize,
    /// One lane per keeper that receives this epoch's entries: the members
    /// of every ensemble this epoch names, and a learner while it joins.
    lanes: BTreeMap<KeeperId, Lane>,
    /// The ensemble governing the records after each position, in position
    /// order, with the link that installed it. Each record commits on a
    /// quorum of its own ensemble.
    governance: Vec<Governed>,
    /// The links this epoch appended after its `Seal` link, in chain order.
    /// Each sits after the record at its `at` and takes no LSN.
    links: Vec<Link>,
    /// The epoch's `Seal` link: the seal committed it and every link before it.
    seal: LinkIndex,
    /// The newest committed link.
    chain_head: LinkIndex,
    /// The barrier (section 5.3): new admissions wait until a link is appended
    /// at the assigned tail.
    holding: bool,
    /// The joining keeper the barrier waits for, and how close to the
    /// assigned tail it must be, in records, before the barrier rises.
    joining: Option<(KeeperId, usize)>,
    revision: u64,
    serial: u64,
    next_waiter: u64,
}

#[derive(Clone, Copy)]
struct Governed {
    /// The records after this position are governed by `ensemble`.
    after: Lsn,
    ensemble: [KeeperId; 3],
    /// The link that installed `ensemble`: the `Seal` link for the first.
    link: LinkIndex,
}

#[derive(Default)]
struct Lane {
    accepted: Option<Lsn>,
    /// The newest link this keeper holds: the seal's after its sync, then
    /// each link an accepted Append carried.
    chain: LinkIndex,
    published: Option<Lsn>,
    /// The chain head the newest accepted publication carried.
    published_chain: LinkIndex,
    floor: Option<Lsn>,
    failure: Option<Failure>,
    /// The last position of the Append in flight on this lane, while its reply is
    /// outstanding. Until it arrives the keeper may or may not hold those records.
    sending: Option<Lsn>,
    /// A member that a committed reconfiguration removed: it gets no more entries.
    retired: bool,
    /// Highest position an optional move may copy before the lane becomes a voter.
    copy_through: Option<Lsn>,
}

struct Failure {
    revision: u64,
    at: Lsn,
    sent_through: Option<Lsn>,
    error: JournalError,
}

struct Pending {
    payload: Entry,
    waiters: Vec<u64>,
}

pub(in crate::stream) enum Work {
    /// Sync a lane that holds nothing of this epoch from `floor`: a member to
    /// the seal's chosen history, a learner to the committed history through
    /// `head` with the committed links through `chain`.
    Sync {
        retained: Retained,
        head: Lsn,
        chain: LinkIndex,
    },
    InstallFloor(Retained),
    /// `link`, when set, precedes the records. `payloads` is the contiguous
    /// known run from `at`, or `None` to fetch up to `limit` committed records
    /// that this lane lacks. `chain` is the committed link of the cut at `head`.
    Append {
        at: Lsn,
        link: Option<Link>,
        payloads: Option<Vec<Entry>>,
        limit: usize,
        head: Lsn,
        chain: LinkIndex,
    },
    Publish {
        head: Lsn,
        chain: LinkIndex,
    },
}

pub(in crate::stream) enum Admission {
    Accepted(u64),
    Retry,
    Waiting,
    Refused(JournalError),
}

/// The append request metadata survives the await and binds its result to the
/// lane position, advertised head and revision that produced it.
pub(in crate::stream) struct Flight {
    at: Lsn,
    /// The head this request publishes, with the chain head of its cut. A
    /// Sync publishes none: the seal's own publication commits its `Seal`
    /// link, even at head 0.
    published: Option<(Lsn, LinkIndex)>,
    floor: Option<Lsn>,
    sent_through: Option<Lsn>,
    /// The newest link the keeper holds once it accepts this request.
    chain: Option<LinkIndex>,
    revision: u64,
}

impl State {
    /// The state after a seal that adopted a history through `head`, on
    /// `ensemble`, and committed its `Seal` link `seal`.
    pub(in crate::stream) fn new(
        head: Lsn,
        retained: Retained,
        ensemble: [KeeperId; 3],
        seal: LinkIndex,
    ) -> Self {
        Self {
            enabled: false,
            closed: None,
            head,
            retained,
            pending: BTreeMap::new(),
            timed_reservation: None,
            publishing: BTreeMap::new(),
            uncertain_through: Lsn(0),
            committed: BTreeMap::new(),
            committed_bytes: 0,
            lanes: ensemble.map(|keeper| (keeper, Lane::default())).into(),
            governance: vec![Governed {
                after: Lsn(0),
                ensemble,
                link: seal,
            }],
            links: Vec::new(),
            seal,
            chain_head: seal,
            holding: false,
            joining: None,
            revision: 0,
            serial: 0,
            next_waiter: 0,
        }
    }

    /// The keepers this epoch's lanes replicate to.
    pub(in crate::stream) fn keepers(&self) -> Vec<KeeperId> {
        self.lanes.keys().copied().collect()
    }

    /// The ensemble governing the record at `at`, or the first one for position 0.
    pub(in crate::stream) fn ensemble(&self, at: Lsn) -> [KeeperId; 3] {
        self.governance
            .iter()
            .rev()
            .find(|governed| governed.after < at)
            .unwrap_or(&self.governance[0])
            .ensemble
    }

    /// The ensemble governing the next entry this epoch appends.
    pub(in crate::stream) fn governing(&self) -> [KeeperId; 3] {
        self.governance
            .last()
            .expect("a seal governs its epoch")
            .ensemble
    }

    /// The lanes of the ensemble governing the record at `at`.
    fn members(&self, at: Lsn) -> [&Lane; 3] {
        self.ensemble(at).map(|keeper| &self.lanes[&keeper])
    }

    pub(in crate::stream) fn ready(&mut self) -> Option<Result<()>> {
        let next = Lsn(self.head.0 + 1);
        if self
            .members(next)
            .iter()
            .filter(|lane| lane.accepted.is_some())
            .count()
            >= QUORUM
        {
            self.enabled = true;
            return Some(Ok(()));
        }
        self.impossible(Lsn(0)).map(Err)
    }

    pub(in crate::stream) fn head(&self) -> Lsn {
        self.head
    }

    /// Whether no admitted append is pending or awaiting publication.
    pub(in crate::stream) fn idle(&self) -> bool {
        self.pending.is_empty() && self.publishing.is_empty()
    }

    pub(in crate::stream) fn finished_through(&self, through: Lsn) -> bool {
        self.head == through
            && self.idle()
            && self.timed_reservation.is_none()
            && self.uncertain_through <= through
            && self.tip() == self.chain_head
            && matches!(self.publication(through), Some(Ok(())))
    }

    pub(in crate::stream) fn closed(&self) -> bool {
        self.closed.is_some()
    }

    pub(in crate::stream) fn trim(&mut self, retained: Retained) {
        let current = if retained.floor > self.retained.floor {
            retained
        } else {
            self.retained
        };
        self.retained = current.with_replay(self.retained.replay.max(retained.replay), self.head);
        self.revision += 1;
    }

    pub(in crate::stream) fn close(&mut self, error: JournalError) -> Completions {
        self.closed = Some(error.clone());
        let mut completions = Vec::new();
        for pending in self.pending.values_mut() {
            complete(&mut completions, pending, Err(error.clone()));
        }
        self.finish_publications(&mut completions);
        completions
    }

    /// Close this epoch after the same writer sealed `current` and published `tail`.
    /// That seal adopted a history and synced it to a quorum, so an appended record
    /// commits exactly when the adopted history holds it: `adopted(at)` reports
    /// whether the history holds this epoch's record at `at`. A pending record past
    /// `tail` is fenced for good, since the synced quorum outranks any copy of it.
    pub(in crate::stream) fn close_resealed(
        &mut self,
        current: Epoch,
        tail: Lsn,
        adopted: impl Fn(Lsn) -> bool,
    ) -> Completions {
        let fenced = JournalError::Fenced { current };
        self.closed = Some(fenced.clone());
        let mut completions = Vec::new();
        for (&at, pending) in self.pending.iter_mut() {
            let result = if at > tail {
                Err(fenced.clone())
            } else if adopted(at) {
                Ok(at)
            } else {
                Err(JournalError::Unavailable)
            };
            complete(&mut completions, pending, result);
        }
        // A record awaiting publication was acknowledged by a quorum, so the seal
        // adopted it and published it with its head.
        for (at, waiters) in std::mem::take(&mut self.publishing) {
            let result = if at <= tail {
                Ok(at)
            } else {
                Err(JournalError::Unavailable)
            };
            completions.extend(waiters.into_iter().map(|waiter| (waiter, result.clone())));
        }
        completions
    }

    pub(in crate::stream) fn append(&mut self, at: Lsn, payload: &Entry) -> Admission {
        if let Some(error) = &self.closed {
            return Admission::Refused(error.clone());
        }
        if at < self.retained.floor {
            return Admission::Refused(JournalError::Trimmed {
                floor: self.retained.floor,
            });
        }
        if at <= self.head {
            // A returning lane can catch up from the chosen payload.
            self.revision += 1;
            return Admission::Retry;
        }
        self.raise();
        if self.holding {
            // The barrier holds new admissions until its link is appended.
            return Admission::Waiting;
        }
        if let Some(reservation) = self.timed_reservation
            && at >= reservation.at
            && !matches!(payload, Entry::Timed { evidence, .. } if evidence.origin.original == reservation)
        {
            return Admission::Refused(JournalError::Unavailable);
        }
        if at.0 == u64::MAX || at.0 > self.last().0 + 1 {
            return Admission::Refused(JournalError::Conflict { head: self.head });
        }
        let Some(waiter) = self.next_waiter.checked_add(1) else {
            return Admission::Refused(JournalError::Unavailable);
        };
        let pending = self.pending.entry(at).or_insert_with(|| Pending {
            payload: payload.clone(),
            waiters: Vec::new(),
        });
        if pending.payload == *payload {
            self.next_waiter = waiter;
            pending.waiters.push(waiter);
            self.revision += 1;
            return Admission::Accepted(waiter);
        }
        if pending.waiters.is_empty() {
            // Only a choice can resolve a conflict with an uncertain earlier append.
            // This payload was never sent, so a fence is a definite refusal.
            return Admission::Refused(match self.impossible(at) {
                Some(error @ JournalError::Fenced { .. }) => error,
                _ => self.fenced(at).unwrap_or(JournalError::Unavailable),
            });
        }
        Admission::Waiting
    }

    /// Keep the exact next position reserved after a possibly durable stage.
    /// An unavailable or cancelled original can be retried or fenced by a seal.
    pub(in crate::stream) fn reserve_timed(&mut self, original: TimedOriginal) -> Result<()> {
        if let Some(error) = &self.closed {
            return Err(error.clone());
        }
        if original.at.0 != self.head.0 + 1
            || self.holding
            || !self.pending.is_empty()
            || self
                .timed_reservation
                .is_some_and(|other| other != original)
        {
            return Err(JournalError::Unavailable);
        }
        self.timed_reservation = Some(original);
        Ok(())
    }

    pub(in crate::stream) fn timed_entry(&self, original: TimedOriginal) -> Option<Entry> {
        let entry = self
            .pending
            .get(&original.at)
            .map(|pending| &pending.payload)
            .or_else(|| self.committed.get(&original.at))?;
        match entry {
            Entry::Timed { evidence, .. } if evidence.origin.original == original => {
                Some(entry.clone())
            }
            _ => None,
        }
    }

    fn last(&self) -> Lsn {
        self.pending
            .last_key_value()
            .map_or(self.head, |(at, _)| *at)
    }

    pub(in crate::stream) fn accepted(&self, keeper: KeeperId, at: Lsn) -> bool {
        self.lanes
            .get(&keeper)
            .is_some_and(|lane| lane.accepted.is_some_and(|tail| tail >= at))
    }

    pub(in crate::stream) fn open(&self) -> u64 {
        self.serial
    }

    pub(in crate::stream) fn retry_lanes(&mut self) {
        self.revision += 1;
    }

    pub(in crate::stream) fn mark_sent(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }

    pub(in crate::stream) fn cover(&self, sample: Lsn) -> Option<Result<Lsn>> {
        if let Some(error) = &self.closed {
            return Some(Err(error.clone()));
        }
        if self.head >= sample {
            return Some(Ok(self.head));
        }
        if !self.pending.contains_key(&sample) {
            return Some(Err(JournalError::Unavailable));
        }
        self.impossible(sample).map(Err)
    }

    /// The other lanes' keepers holding committed records from `at`, with how
    /// many each can serve for `target`.
    pub(in crate::stream) fn recover(
        &self,
        at: Lsn,
        target: KeeperId,
        limit: usize,
    ) -> Result<Vec<(KeeperId, u32)>> {
        if at < self.retained.floor {
            return Err(JournalError::Trimmed {
                floor: self.retained.floor,
            });
        }
        let committed = (self.head.0 - at.0 + 1).min(limit.max(1) as u64);
        Ok(self
            .lanes
            .iter()
            .filter(|&(&keeper, _)| keeper != target)
            .filter_map(|(&keeper, lane)| {
                let tail = lane.accepted.filter(|tail| *tail >= at)?;
                Some((keeper, committed.min(tail.0 - at.0 + 1) as u32))
            })
            .collect())
    }

    pub(in crate::stream) fn accepted_tail(&self, tail: Lsn, last: Lsn) -> Lsn {
        Lsn(accepted_tail(tail.0, self.last().0, last.0))
    }

    pub(in crate::stream) fn dispatch(
        &mut self,
        keeper: KeeperId,
        records: usize,
    ) -> Option<(Work, Flight)> {
        let work = self.work(keeper, records)?;
        let (at, published, floor, chain) = match &work {
            Work::Sync {
                retained, chain, ..
            } => (Lsn(0), None, Some(retained.floor), Some(*chain)),
            Work::InstallFloor(retained) => {
                let floor = retained.floor;
                let head = Lsn(floor.0 - 1);
                (floor, Some((head, LinkIndex(0))), Some(floor), None)
            }
            Work::Append {
                at,
                link,
                head,
                chain,
                ..
            } => (
                *at,
                Some((*head, *chain)),
                None,
                link.as_ref().map(|link| link.index),
            ),
            Work::Publish { head, chain } => (Lsn(head.0 + 1), Some((*head, *chain)), None, None),
        };
        let sent_through = match &work {
            Work::Append {
                at,
                payloads: Some(payloads),
                ..
            } if !payloads.is_empty() => Some(Lsn(at.0 + payloads.len() as u64 - 1)),
            _ => None,
        };
        self.lanes.get_mut(&keeper)?.sending = sent_through;
        Some((
            work,
            Flight {
                at,
                published,
                floor,
                sent_through,
                chain,
                revision: self.revision,
            },
        ))
    }

    /// The newest link this epoch appended: its `Seal` link until a later one.
    pub(in crate::stream) fn tip(&self) -> LinkIndex {
        self.links.last().map_or(self.seal, |link| link.index)
    }

    /// The committed chain head of the publication cut at `head`: the newest
    /// committed link at or before the record at `head`.
    pub(in crate::stream) fn cut_link(&self, head: Lsn) -> LinkIndex {
        self.links
            .iter()
            .filter(|link| link.index <= self.chain_head && link.at <= head)
            .map(|link| link.index)
            .fold(self.seal, LinkIndex::max)
    }

    /// The links this epoch appended, in chain order.
    pub(in crate::stream) fn links(&self) -> &[Link] {
        &self.links
    }

    /// The last assigned position: the newest pending record, or the head.
    pub(in crate::stream) fn assigned(&self) -> Lsn {
        self.last()
    }

    /// Add a lane for `keeper`, a learner that syncs from the floor and then
    /// receives every new entry. Its acceptances count for no record until a
    /// link names it.
    pub(in crate::stream) fn add_learner(&mut self, keeper: KeeperId, copy_through: Option<Lsn>) {
        let lane = self.lanes.entry(keeper).or_default();
        if lane.retired {
            *lane = Lane::default();
        }
        lane.copy_through = copy_through;
        self.revision += 1;
    }

    /// Close a learner's lane that no link named, and lift the barrier.
    pub(in crate::stream) fn drop_learner(&mut self, keeper: KeeperId) {
        if !self.named(keeper) {
            self.lanes.remove(&keeper);
        }
        self.release();
    }

    /// Whether some ensemble this epoch names includes `keeper`.
    fn named(&self, keeper: KeeperId) -> bool {
        self.governance
            .iter()
            .any(|governed| governed.ensemble.contains(&keeper))
    }

    /// Whether `keeper`'s lane holds the assigned tail and every link.
    pub(in crate::stream) fn holds_tail(&self, keeper: KeeperId) -> bool {
        self.lanes
            .get(&keeper)
            .is_some_and(|lane| lane.accepted == Some(self.last()) && lane.chain >= self.tip())
    }

    /// Wait for `keeper` to join: the barrier rises once its lane is within
    /// `run` records of the assigned tail. Returns whether it holds.
    pub(in crate::stream) fn hold(&mut self, keeper: KeeperId, run: usize) -> bool {
        self.joining = Some((keeper, run));
        self.raise();
        self.holding
    }

    /// Raise the barrier when the joining keeper is near the assigned tail.
    fn raise(&mut self) {
        let Some((keeper, run)) = self.joining else {
            return;
        };
        let near = self.lanes.get(&keeper).is_some_and(|lane| {
            lane.accepted
                .is_some_and(|tail| tail.0.saturating_add(run as u64) >= self.last().0)
        });
        self.holding |= near;
    }

    /// Lift the barrier without a link.
    pub(in crate::stream) fn release(&mut self) {
        self.holding = false;
        self.joining = None;
        self.revision += 1;
    }

    /// Whether the barrier may place a link at the assigned tail: it holds,
    /// and no timed original keeps the next position reserved, since its
    /// evidence names the ensemble the link would change.
    pub(in crate::stream) fn may_link(&self) -> bool {
        self.holding && self.timed_reservation.is_none() && self.closed.is_none()
    }

    /// Append `kind` as the next link at the assigned tail and lift the
    /// barrier. A `Reconfigure` governs the records after it.
    pub(in crate::stream) fn append_link(&mut self, link: Link) -> Result<()> {
        if let Some(error) = &self.closed {
            return Err(error.clone());
        }
        if link.at != self.last() || link.index.0 != self.tip().0 + 1 {
            return Err(JournalError::Unavailable);
        }
        if let LinkKind::Reconfigure { slot, member, .. } = &link.kind {
            let mut ensemble = self.governing();
            let seat = ensemble
                .get_mut(usize::from(*slot))
                .ok_or(JournalError::Unavailable)?;
            *seat = member.keeper;
            self.lanes.entry(member.keeper).or_default().copy_through = None;
            self.governance.push(Governed {
                after: link.at,
                ensemble,
                link: link.index,
            });
        }
        self.links.push(link);
        self.holding = false;
        self.joining = None;
        self.revision += 1;
        Ok(())
    }

    /// Whether link `index` committed and a publication covering it reached
    /// a majority of the ensembles before and after it. `None` while that
    /// can still happen.
    pub(in crate::stream) fn link_settled(&self, index: LinkIndex) -> Option<Result<()>> {
        if let Some(error) = &self.closed {
            return Some(Err(error.clone()));
        }
        let (old, new) = self.around(index);
        let covered = |keeper: KeeperId| {
            self.lanes
                .get(&keeper)
                .is_some_and(|lane| lane.published_chain >= index)
        };
        let quorate = |ensemble: [KeeperId; 3]| {
            let [a, b, c] = ensemble.map(covered);
            seal_quorum(a, b, c)
        };
        if self.chain_head >= index && quorate(old) && quorate(new) {
            return Some(Ok(()));
        }
        // A majority of either ensemble that failed before it covered the link
        // can no longer settle it in this revision, whether the link committed
        // or not: a publication that no majority accepts never arrives, and a
        // fence by a higher epoch never lifts.
        let blocked = |ensemble: [KeeperId; 3]| {
            let failed: Vec<&JournalError> = ensemble
                .iter()
                .filter_map(|keeper| {
                    let lane = self.lanes.get(keeper)?;
                    let failure = lane.failure.as_ref()?;
                    (lane.published_chain < index && failure.revision == self.revision)
                        .then_some(&failure.error)
                })
                .collect();
            (failed.len() >= QUORUM).then(|| {
                failed
                    .into_iter()
                    .find(|error| matches!(error, JournalError::Fenced { .. }))
                    .cloned()
                    .unwrap_or(JournalError::Unavailable)
            })
        };
        blocked(old).or_else(|| blocked(new)).map(Err)
    }

    /// Stop sending entries to members that the committed chain no longer names.
    pub(in crate::stream) fn retire(&mut self) {
        let last = *self.governance.last().expect("a seal governs its epoch");
        if self.chain_head < last.link {
            return;
        }
        for (keeper, lane) in self.lanes.iter_mut() {
            if !last.ensemble.contains(keeper) {
                lane.retired = true;
            }
        }
    }

    /// Whether `keeper`'s lane has entries or a publication it has not
    /// acknowledged, and whether its newest refusal says it lost the stream.
    pub(in crate::stream) fn lane_status(&self, keeper: KeeperId) -> Option<(bool, bool)> {
        let lane = self.lanes.get(&keeper).filter(|lane| !lane.retired)?;
        let behind = lane.accepted.is_none_or(|tail| tail < self.last())
            || lane.published.is_none_or(|head| head < self.head)
            || lane.chain < self.tip();
        let lost = lane
            .failure
            .as_ref()
            .is_some_and(|failure| failure.error == JournalError::NotFound);
        Some((behind, lost))
    }

    /// The failure in this revision of `keeper`'s lane, if any.
    pub(in crate::stream) fn lane_failed(&self, keeper: KeeperId) -> bool {
        self.lanes.get(&keeper).is_some_and(|lane| {
            lane.failure
                .as_ref()
                .is_some_and(|failure| failure.revision == self.revision)
        })
    }

    pub(in crate::stream) fn receive(
        &mut self,
        epoch: Epoch,
        keeper: KeeperId,
        flight: Flight,
        result: Result<Option<Lsn>>,
    ) -> Completions {
        let mut completions = Vec::new();
        if self.closed() {
            return completions;
        }
        let Flight {
            at,
            published,
            floor,
            sent_through,
            chain,
            revision,
        } = flight;
        let Some(lane) = self.lanes.get_mut(&keeper) else {
            return completions;
        };
        lane.sending = None;
        match result {
            Ok(accepted) => {
                if let Some(tail) = accepted {
                    lane.accepted = Some(tail);
                }
                if let Some((head, chain)) = published {
                    lane.published = lane.published.max(Some(head));
                    lane.published_chain = lane.published_chain.max(chain);
                }
                lane.chain = lane.chain.max(chain.unwrap_or_default());
                lane.floor = lane.floor.max(floor);
                lane.failure = None;
                self.advance(epoch);
                self.raise();
            }
            Err(error) => {
                let uncertain = matches!(error, JournalError::Unavailable);
                lane.failure = Some(Failure {
                    revision,
                    at,
                    sent_through,
                    error,
                });
                if let Some(last) = sent_through.filter(|_| uncertain) {
                    self.uncertain_through = self.uncertain_through.max(last);
                }
            }
        }
        self.fail_waiters(&mut completions);
        self.finish_publications(&mut completions);
        completions
    }
}

impl State {
    fn work(&self, keeper: KeeperId, records: usize) -> Option<Work> {
        let lane = self.lanes.get(&keeper)?;
        if self.closed.is_some()
            || lane.retired
            || lane.copy_through.is_some_and(|limit| self.last() > limit)
            || lane
                .failure
                .as_ref()
                .is_some_and(|f| f.revision == self.revision)
        {
            return None;
        }
        let Some(tail) = lane.accepted else {
            return Some(Work::Sync {
                retained: self.retained,
                head: self.head,
                chain: self.chain_head,
            });
        };
        if !self.enabled {
            return None;
        }
        let at = Lsn(tail.0 + 1);
        if lane.floor.is_none_or(|floor| floor < self.retained.floor) {
            return Some(Work::InstallFloor(self.retained));
        }
        // Once a quorum of lanes is fenced no pending record can commit at this epoch.
        // A lane that is not itself fenced may still accept one, and a later sealer
        // could adopt that copy, so it receives no pending record it does not have.
        // That keeps a quorum fence definite for every record no lane was sent.
        let withhold = self.fenced(at).is_some()
            && !lane
                .failure
                .as_ref()
                .is_some_and(|failure| matches!(failure.error, JournalError::Fenced { .. }));
        // The next link this lane lacks travels first once the lane holds
        // the records before it. A run never crosses a later link.
        let next = self.links.iter().find(|link| link.index > lane.chain);
        let link = next.filter(|link| link.at == tail).cloned();
        let bound = next
            .filter(|link| link.at > tail)
            .map(|link| (link.at.0 - tail.0) as usize);
        if (self.pending.contains_key(&at) && !withhold) || at <= self.head || link.is_some() {
            // A retry after an uncertain outcome carries one record. The keeper verifies
            // it against its history instead of refusing a range that overlaps its tail.
            let mut limit = if lane.failure.is_some() { 1 } else { records };
            if withhold {
                limit = limit.min((self.head.0 + 1).saturating_sub(at.0) as usize);
            }
            if let Some(bound) = bound {
                limit = limit.min(bound);
            }
            if let Some(copy_through) = lane.copy_through {
                let remaining =
                    usize::try_from(copy_through.0.saturating_sub(tail.0)).unwrap_or(usize::MAX);
                limit = limit.min(remaining);
            }
            let run = if withhold && at > self.head {
                Vec::new()
            } else {
                self.run_from(at, limit)
            };
            // A committed run that is no longer retained is fetched; a link
            // alone carries no records and sits at the lane's tail.
            let payloads = if !run.is_empty() {
                Some(run)
            } else if at <= self.head {
                None
            } else {
                Some(Vec::new())
            };
            let count = payloads.as_ref().map_or(1, Vec::len) as u64;
            let last = Lsn(at.0 + count - 1);
            let head = Lsn(append_head(self.head.0, last.0));
            return Some(Work::Append {
                at,
                link,
                payloads,
                limit: limit.max(1),
                head,
                chain: self.cut_link(head),
            });
        }
        let chain = self.cut_link(self.head);
        if lane.published.is_none_or(|published| published < self.head)
            || lane.published_chain < chain
        {
            return Some(Work::Publish {
                head: self.head,
                chain,
            });
        }
        None
    }

    /// The contiguous retained and pending payloads from `at`, within one append's bounds.
    fn run_from(&self, at: Lsn, records: usize) -> Vec<Entry> {
        let mut bytes = 0;
        let mut next = at;
        let mut payloads = Vec::new();
        let known = self
            .committed
            .range(at..)
            .chain(self.pending.range(at..).map(|(lsn, p)| (lsn, &p.payload)));
        for (&lsn, payload) in known {
            let timed = matches!(payload, Entry::Timed { .. });
            if lsn != next
                || (timed && !payloads.is_empty())
                || payloads.len() == records.max(1)
                || (!payloads.is_empty() && bytes + payload.len() > APPEND_BYTES)
            {
                break;
            }
            bytes += payload.len();
            payloads.push(payload.clone());
            if timed {
                break;
            }
            next = Lsn(lsn.0 + 1);
        }
        payloads
    }

    /// Forget committed payloads that every lane has accepted, that lie below the floor,
    /// or that exceed the retention bound. A lane that still needs them fetches them.
    fn release_committed(&mut self) {
        let accepted = self
            .lanes
            .values()
            .filter(|lane| !lane.retired)
            .map(|lane| lane.accepted.unwrap_or(Lsn(0)))
            .min()
            .unwrap_or(Lsn(0));
        while let Some((&lsn, payload)) = self.committed.first_key_value() {
            if lsn > accepted && lsn >= self.retained.floor && self.committed_bytes <= RETAIN_BYTES
            {
                break;
            }
            self.committed_bytes -= payload.len();
            self.committed.pop_first();
        }
    }

    /// The fence a quorum of the ensemble governing `at` reported in any
    /// revision. A fence is permanent, so a retry round that has not yet
    /// repeated it still holds.
    fn fenced(&self, at: Lsn) -> Option<JournalError> {
        let fences: Vec<_> = self
            .members(at)
            .into_iter()
            .filter_map(|lane| match lane.failure.as_ref()?.error {
                JournalError::Fenced { current } => Some(current),
                _ => None,
            })
            .collect();
        (fences.len() >= QUORUM).then(|| JournalError::Fenced {
            current: fences.into_iter().max().unwrap(),
        })
    }

    fn impossible(&self, at: Lsn) -> Option<JournalError> {
        self.failed(at, |_, failure| failure.at <= at)
    }

    pub(in crate::stream) fn publication(&self, tail: Lsn) -> Option<Result<()>> {
        if let Some(error) = &self.closed {
            return Some(Err(error.clone()));
        }
        let covered = |lane: &Lane| lane.published.is_some_and(|head| head >= tail);
        if self
            .members(tail)
            .iter()
            .filter(|lane| covered(lane))
            .count()
            >= QUORUM
        {
            return Some(Ok(()));
        }
        // A failed later append can block a lane before it publishes this head.
        self.failed(tail, |lane, _| !covered(lane)).map(Err)
    }

    /// Both named staging members must have published the preceding cut.
    pub(in crate::stream) fn timed_staging_ready(
        &self,
        keepers: [KeeperId; 2],
        tail: Lsn,
    ) -> Option<Result<()>> {
        if let Some(error) = &self.closed {
            return Some(Err(error.clone()));
        }
        let chain = self.cut_link(tail);
        let mut ready = true;
        for keeper in keepers {
            let Some(lane) = self.lanes.get(&keeper).filter(|lane| !lane.retired) else {
                return Some(Err(JournalError::Unavailable));
            };
            if lane.published.is_some_and(|head| head >= tail) && lane.published_chain >= chain {
                continue;
            }
            if lane.failure.as_ref().is_some_and(|failure| failure.revision == self.revision) {
                return Some(Err(JournalError::Unavailable));
            }
            ready = false;
        }
        ready.then_some(Ok(()))
    }

    /// The refusal of a quorum of the ensemble governing `at` whose failures
    /// in this revision are `blocked`.
    fn failed(&self, at: Lsn, blocked: impl Fn(&Lane, &Failure) -> bool) -> Option<JournalError> {
        let errors: Vec<_> = self
            .members(at)
            .into_iter()
            .filter_map(|lane| {
                lane.failure
                    .as_ref()
                    .filter(|failure| failure.revision == self.revision && blocked(lane, failure))
                    .map(|f| f.error.clone())
            })
            .collect();
        if errors.len() >= QUORUM {
            Some(refusal(&errors))
        } else {
            None
        }
    }

    /// Whether every link before the record at `at` committed: commit is
    /// prefix-closed over entries.
    fn changes_committed(&self, at: Lsn) -> bool {
        self.links
            .iter()
            .all(|link| link.at >= at || link.index <= self.chain_head)
    }

    /// The ensembles before and after link `index`: equal unless it is a
    /// `Reconfigure`.
    fn around(&self, index: LinkIndex) -> ([KeeperId; 3], [KeeperId; 3]) {
        let position = self
            .governance
            .iter()
            .position(|governed| governed.link == index);
        match position {
            Some(position) if position > 0 => (
                self.governance[position - 1].ensemble,
                self.governance[position].ensemble,
            ),
            _ => {
                let before = self
                    .governance
                    .iter()
                    .rev()
                    .find(|governed| governed.link < index)
                    .unwrap_or(&self.governance[0])
                    .ensemble;
                (before, before)
            }
        }
    }

    /// Commit the next links in order. A link commits once the records before
    /// it committed and a majority of the ensemble before it and of the
    /// ensemble after it hold it (section 5.3).
    fn commit_links(&mut self) {
        while let Some(link) = self
            .links
            .iter()
            .find(|link| link.index.0 == self.chain_head.0 + 1)
        {
            let (index, at) = (link.index, link.at);
            if at > self.head {
                return;
            }
            let (old, new) = self.around(index);
            let holds = |keeper: KeeperId| {
                self.lanes
                    .get(&keeper)
                    .is_some_and(|lane| lane.chain >= index)
            };
            let [old_a, old_b, old_c] = old.map(holds);
            let [new_a, new_b, new_c] = new.map(holds);
            if !committed_across(old_a, old_b, old_c, new_a, new_b, new_c) {
                return;
            }
            self.chain_head = index;
        }
    }

    fn advance(&mut self, epoch: Epoch) {
        self.commit_links();
        while let Some((&at, _)) = self.pending.first_key_value() {
            let [a, b, c] = self
                .members(at)
                .map(|lane| lane.accepted.map(|tail| (epoch.0, tail.0)));
            if !acknowledged(a, b, c, epoch.0, at.0) || !self.changes_committed(at) {
                break;
            }
            self.head = at;
            if self
                .timed_reservation
                .is_some_and(|original| original.at == at)
            {
                self.timed_reservation = None;
            }
            let pending = self.pending.pop_first().unwrap().1;
            if !pending.waiters.is_empty() {
                self.publishing.insert(at, pending.waiters);
            }
            self.committed_bytes += pending.payload.len();
            self.committed.insert(at, pending.payload);
            self.commit_links();
        }
        self.release_committed();
    }

    fn finish_publications(&mut self, completions: &mut Completions) {
        while let Some((&at, _)) = self.publishing.first_key_value() {
            let Some(result) = self.publication(at) else {
                break;
            };
            let (_, waiters) = self.publishing.pop_first().unwrap();
            let result = result.map(|_| at).map_err(|_| JournalError::Unavailable);
            completions.extend(waiters.into_iter().map(|waiter| (waiter, result.clone())));
        }
        // A blocked lane can rule out a later publication while an earlier
        // one still has a possible quorum.
        while let Some((&at, _)) = self.publishing.last_key_value() {
            if !matches!(self.publication(at), Some(Err(_))) {
                break;
            }
            let (_, waiters) = self.publishing.pop_last().unwrap();
            completions.extend(
                waiters
                    .into_iter()
                    .map(|waiter| (waiter, Err(JournalError::Unavailable))),
            );
        }
    }

    fn fail_waiters(&mut self, completions: &mut Completions) {
        let Some((&first, _)) = self.pending.first_key_value() else {
            return;
        };
        let failed_at_first = self.members(first).iter().all(|lane| {
            lane.failure.as_ref().is_some_and(|failure| {
                failure.revision == self.revision
                    && failure.at <= first
                    && failure.sent_through.is_some_and(|last| last >= first)
                    && matches!(
                        failure.error,
                        JournalError::Full { .. } | JournalError::TooLarge { .. }
                    )
            })
        });
        if failed_at_first && first > self.uncertain_through {
            // Every lane refused an atomic batch containing the first pending
            // record. A lagging lane may have sent that record with committed
            // records it still needs.
            // An earlier unanswered request covering it would still own its bytes.
            let error = self.impossible(first).unwrap();
            for (_, mut pending) in std::mem::take(&mut self.pending) {
                complete(completions, &mut pending, Err(error.clone()));
            }
            return;
        }
        if let Some((&last, _)) = self.pending.last_key_value() {
            if self.impossible(last).is_none() {
                return;
            }
        }
        let failed: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, pending)| !pending.waiters.is_empty())
            .filter_map(|(&at, _)| {
                let error = self.impossible(at)?;
                if matches!(
                    error,
                    JournalError::Full { .. } | JournalError::TooLarge { .. }
                ) {
                    // A third reply can still make the refusal definitive.
                    let outstanding = self.members(at).iter().any(|lane| {
                        lane.accepted.is_none_or(|tail| tail < at)
                            && !lane.failure.as_ref().is_some_and(|failure| {
                                failure.revision == self.revision && failure.at <= at
                            })
                    });
                    if outstanding && at > self.uncertain_through {
                        return None;
                    }
                    return Some((at, JournalError::Unavailable));
                }
                if matches!(error, JournalError::Fenced { .. }) {
                    // A fence is a definite refusal only when a quorum of lanes was
                    // fenced and none accepted the record. One fence beside an
                    // unanswered lane is no quorum, and a sealer adopts the highest
                    // history of its quorum, so a lane's copy can still commit: a
                    // repair sealing past a lost keeper adopts the survivor's copy.
                    let fences = self
                        .members(at)
                        .iter()
                        .filter(|lane| {
                            lane.failure.as_ref().is_some_and(|failure| {
                                failure.revision == self.revision
                                    && failure.at <= at
                                    && matches!(failure.error, JournalError::Fenced { .. })
                            })
                        })
                        .count();
                    // A lane may hold the record when it accepted it, or when an Append
                    // carrying it went unanswered: a lost reply leaves the keeper's
                    // acceptance unknown, and a fence on a later retry does not undo
                    // an acceptance that came before it.
                    let held = at <= self.uncertain_through
                        || self
                            .lanes
                            .values()
                            .any(|lane| lane.accepted.is_some_and(|tail| tail >= at));
                    // An Append carrying the record still in flight decides
                    // whether that keeper holds it.
                    let sending = self
                        .lanes
                        .values()
                        .any(|lane| lane.sending.is_some_and(|last| last >= at));
                    if !reports_fenced(fences, held, sending) {
                        if held {
                            return Some((at, JournalError::Unavailable));
                        }
                        // A third reply can still make the fence a quorum.
                        let outstanding = self.members(at).iter().any(|lane| {
                            !lane.failure.as_ref().is_some_and(|failure| {
                                failure.revision == self.revision && failure.at <= at
                            })
                        });
                        if sending || outstanding {
                            return None;
                        }
                        return Some((at, JournalError::Unavailable));
                    }
                }
                Some((at, error))
            })
            .collect();
        for (at, error) in failed {
            let error = match error {
                JournalError::Conflict { .. } => JournalError::Conflict { head: self.head },
                error => error,
            };
            complete(completions, self.pending.get_mut(&at).unwrap(), Err(error));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENSEMBLE: [KeeperId; 3] = [KeeperId(1), KeeperId(2), KeeperId(3)];

    fn state(head: Lsn, floor: Lsn, lanes: [Lane; 3]) -> State {
        let mut state = State::new(head, Retained::unmarked(floor), ENSEMBLE, LinkIndex(1));
        state.lanes = ENSEMBLE.into_iter().zip(lanes).collect();
        state
    }

    #[test]
    fn timed_staging_requires_the_named_pair_after_quorum_publication() {
        let published = || Lane {
            accepted: Some(Lsn(1)),
            published: Some(Lsn(1)),
            published_chain: LinkIndex(1),
            ..Lane::default()
        };
        let mut state = state(Lsn(1), Lsn(1), [published(), Lane::default(), published()]);
        let staging = [ENSEMBLE[0], ENSEMBLE[1]];
        assert_eq!(state.publication(Lsn(1)), Some(Ok(())));
        assert_eq!(state.timed_staging_ready(staging, Lsn(1)), None);

        state.lanes.get_mut(&ENSEMBLE[1]).unwrap().failure = Some(Failure {
            revision: state.revision,
            at: Lsn(1),
            sent_through: None,
            error: JournalError::Unavailable,
        });
        assert_eq!(state.timed_staging_ready(staging, Lsn(1)), Some(Err(JournalError::Unavailable)));

        state.lanes.insert(ENSEMBLE[1], published());
        assert_eq!(state.timed_staging_ready(staging, Lsn(1)), Some(Ok(())));
    }

    #[test]
    fn publication_detects_a_lane_blocked_by_a_later_append() {
        let mut state = state(
            Lsn(3),
            Lsn(1),
            [
                Lane {
                    accepted: Some(Lsn(4)),
                    published: Some(Lsn(2)),
                    failure: Some(Failure {
                        revision: 1,
                        at: Lsn(5),
                        sent_through: Some(Lsn(5)),
                        error: JournalError::Unavailable,
                    }),
                    ..Lane::default()
                },
                Lane {
                    accepted: Some(Lsn(3)),
                    published: Some(Lsn(3)),
                    ..Lane::default()
                },
                Lane {
                    failure: Some(Failure {
                        revision: 1,
                        at: Lsn(1),
                        sent_through: None,
                        error: JournalError::Unavailable,
                    }),
                    ..Lane::default()
                },
            ],
        );
        state.enabled = true;
        state.revision = 1;
        assert_eq!(
            state.publication(Lsn(3)),
            Some(Err(JournalError::Unavailable)),
            "pending publication must finish when both uncovered lanes are blocked"
        );
        state.revision += 1;
        assert_eq!(state.publication(Lsn(3)), None);
    }

    #[test]
    fn a_capacity_refusal_covers_the_pending_record_in_a_catch_up_batch() {
        let accepted = [Lsn(2), Lsn(2), Lsn(1)];
        let mut state = state(
            Lsn(2),
            Lsn(1),
            accepted.map(|tail| Lane {
                accepted: Some(tail),
                ..Lane::default()
            }),
        );
        state.revision = 1;
        let first = Lsn(3);
        state.pending.insert(
            first,
            Pending {
                payload: Entry::Ordinary(bytes::Bytes::from_static(b"pending")),
                waiters: vec![1],
            },
        );
        let error = JournalError::Full { floor: Lsn(1) };
        let mut completed = Vec::new();
        for (keeper, tail) in ENSEMBLE.into_iter().zip(accepted) {
            let flight = Flight {
                at: Lsn(tail.0 + 1),
                published: None,
                floor: None,
                sent_through: Some(first),
                chain: None,
                revision: 1,
            };
            completed.extend(state.receive(Epoch(1), keeper, flight, Err(error.clone())));
        }
        assert_eq!(completed, vec![(1, Err(error))]);
        assert!(state.pending.is_empty());
    }

    #[test]
    fn a_new_payload_behind_a_fenced_uncertain_append_is_fenced_after_a_retry() {
        let fenced = |current| Lane {
            accepted: Some(Lsn(1)),
            published: Some(Lsn(1)),
            failure: Some(Failure {
                revision: 1,
                at: Lsn(2),
                sent_through: Some(Lsn(2)),
                error: JournalError::Fenced { current },
            }),
            ..Lane::default()
        };
        let mut state = state(
            Lsn(1),
            Lsn(1),
            [fenced(Epoch(2)), fenced(Epoch(2)), Lane::default()],
        );
        state.revision = 1;
        // The fenced append keeps its slot without a waiter.
        state.pending.insert(
            Lsn(2),
            Pending {
                payload: Entry::Ordinary(bytes::Bytes::from_static(b"before")),
                waiters: Vec::new(),
            },
        );
        let stale = Entry::Ordinary(bytes::Bytes::from_static(b"stale"));
        assert!(matches!(
            state.append(Lsn(2), &stale),
            Admission::Refused(JournalError::Fenced { current: Epoch(2) })
        ));
        // A reseal at the old epoch retries the lanes before they answer again.
        state.retry_lanes();
        assert!(matches!(
            state.append(Lsn(2), &stale),
            Admission::Refused(JournalError::Fenced { current: Epoch(2) })
        ));
        // One fence is no quorum: the outcome stays unknown.
        let second = state.lanes.get_mut(&ENSEMBLE[1]).unwrap();
        second.failure.as_mut().unwrap().error = JournalError::Unavailable;
        assert!(matches!(
            state.append(Lsn(2), &stale),
            Admission::Refused(JournalError::Unavailable)
        ));
    }

    #[test]
    fn a_change_commits_only_on_a_majority_of_both_ensembles() {
        let joiner = KeeperId(4);
        let mut state = State::new(Lsn(2), Retained::unmarked(Lsn(1)), ENSEMBLE, LinkIndex(1));
        state.enabled = true;
        let accepted = |tail: u64, chain: u64| Lane {
            accepted: Some(Lsn(tail)),
            chain: LinkIndex(chain),
            ..Lane::default()
        };
        state.lanes = ENSEMBLE.map(|keeper| (keeper, accepted(2, 1))).into();
        state.lanes.insert(joiner, accepted(2, 1));
        // A `Reconfigure` link at position 2 puts the joiner in slot 2.
        let link = Link {
            stream: journal_contract::StreamId(7),
            index: LinkIndex(2),
            previous: [0; 32],
            epoch: Epoch(1),
            at: Lsn(2),
            kind: LinkKind::Reconfigure {
                slot: 2,
                member: journal_history::Member {
                    keeper: joiner,
                    key: [4; 32],
                    attestation: None,
                },
                admission: journal_history::Share {
                    keeper: joiner,
                    round_size: 1,
                    index: 0,
                    path: Vec::new(),
                    signature: [0; 64],
                },
            },
        };
        assert!(state.hold(joiner, 1));
        state.append_link(link).unwrap();
        assert_eq!(state.governing(), [ENSEMBLE[0], ENSEMBLE[1], joiner]);
        state.pending.insert(
            Lsn(3),
            Pending {
                payload: Entry::Ordinary(bytes::Bytes::from_static(b"after")),
                waiters: Vec::new(),
            },
        );
        // The incoming majority {1, 4} holds the link and the record, but only
        // keeper 1 of the outgoing ensemble holds the link, so neither committed.
        state.lanes.insert(ENSEMBLE[0], accepted(3, 2));
        state.lanes.insert(joiner, accepted(3, 2));
        state.advance(Epoch(1));
        assert_eq!((state.head, state.chain_head), (Lsn(2), LinkIndex(1)));
        // Keeper 3 holding the link completes the outgoing majority. The
        // record after it then commits on the incoming majority.
        state.lanes.insert(ENSEMBLE[2], accepted(2, 2));
        state.advance(Epoch(1));
        assert_eq!((state.head, state.chain_head), (Lsn(3), LinkIndex(2)));
        assert_eq!(state.cut_link(Lsn(2)), LinkIndex(2));
        state.retire();
        assert!(
            state.lanes[&ENSEMBLE[2]].retired,
            "the replaced member's lane closes"
        );
    }

    /// The repairer's seed 285: the link committed on the new ensemble, but a
    /// higher epoch fenced both old members before a publication covered it.
    /// Settling it must end with the fence, not wait for a publication that
    /// no majority will ever accept.
    #[test]
    fn a_committed_link_that_no_majority_can_cover_is_not_awaited() {
        let joiner = KeeperId(4);
        let mut state = State::new(Lsn(2), Retained::unmarked(Lsn(1)), ENSEMBLE, LinkIndex(1));
        state.enabled = true;
        let lane = |chain: u64, published_chain: u64| Lane {
            accepted: Some(Lsn(2)),
            chain: LinkIndex(chain),
            published_chain: LinkIndex(published_chain),
            ..Lane::default()
        };
        state.lanes = ENSEMBLE.map(|keeper| (keeper, lane(2, 1))).into();
        state.lanes.insert(joiner, lane(2, 2));
        let link = Link {
            stream: journal_contract::StreamId(7),
            index: LinkIndex(2),
            previous: [0; 32],
            epoch: Epoch(1),
            at: Lsn(2),
            kind: LinkKind::Reconfigure {
                slot: 0,
                member: journal_history::Member {
                    keeper: joiner,
                    key: [4; 32],
                    attestation: None,
                },
                admission: journal_history::Share {
                    keeper: joiner,
                    round_size: 1,
                    index: 0,
                    path: Vec::new(),
                    signature: [0; 64],
                },
            },
        };
        assert!(state.hold(joiner, 1));
        state.append_link(link).unwrap();
        state.advance(Epoch(1));
        assert_eq!(state.chain_head, LinkIndex(2));
        // Committed, and the publications are still on their way.
        assert_eq!(state.link_settled(LinkIndex(2)), None);
        state.revision = 2;
        for keeper in [ENSEMBLE[1], ENSEMBLE[2]] {
            state.lanes.get_mut(&keeper).unwrap().failure = Some(Failure {
                revision: 2,
                at: Lsn(3),
                sent_through: None,
                error: JournalError::Fenced { current: Epoch(5) },
            });
        }
        assert_eq!(
            state.link_settled(LinkIndex(2)),
            Some(Err(JournalError::Fenced { current: Epoch(5) }))
        );
    }

    #[test]
    fn the_barrier_holds_admissions_until_its_link_is_appended() {
        let learner = KeeperId(4);
        let mut state = State::new(Lsn(0), Retained::unmarked(Lsn(1)), ENSEMBLE, LinkIndex(1));
        state.enabled = true;
        state.add_learner(learner, None);
        let payload = Entry::Ordinary(bytes::Bytes::from_static(b"record"));
        assert!(matches!(
            state.append(Lsn(1), &payload),
            Admission::Accepted(_)
        ));
        // The learner is far behind: no barrier yet.
        assert!(!state.hold(learner, 0));
        state.lanes.get_mut(&learner).unwrap().accepted = Some(Lsn(0));
        assert!(state.hold(learner, 1));
        assert!(matches!(state.append(Lsn(2), &payload), Admission::Waiting));
        assert!(!state.holds_tail(learner));
        state.release();
        assert!(matches!(
            state.append(Lsn(2), &payload),
            Admission::Accepted(_)
        ));
    }
}

fn complete(completions: &mut Completions, pending: &mut Pending, result: Result<Lsn>) {
    completions.extend(
        pending
            .waiters
            .drain(..)
            .map(|waiter| (waiter, result.clone())),
    );
}
