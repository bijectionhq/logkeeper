//! Append assignment, lane progress and publication for one proposer epoch.

use std::collections::BTreeMap;

use journal_contract::{Epoch, JournalError, Lsn, Result};

use super::refusal;
use crate::stream::{
    timed::{Entry, TimedOriginal},
    wire::KeeperId,
    writer::decision::{
        QUORUM, accepted_tail, acknowledged, append_head, committed_across, reports_fenced,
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
    floor: Lsn,
    pending: BTreeMap<Lsn, Pending>,
    timed_reservation: Option<TimedOriginal>,
    publishing: BTreeMap<Lsn, Vec<u64>>,
    /// An unanswered Append can still reach a keeper after a later capacity refusal.
    uncertain_through: Lsn,
    /// Chosen payloads that some lane may still need. Bounded by `RETAIN_BYTES`.
    committed: BTreeMap<Lsn, Entry>,
    committed_bytes: usize,
    /// One lane per keeper that receives this epoch's entries.
    lanes: BTreeMap<KeeperId, Lane>,
    /// The ensemble governing the records after each position, in position
    /// order. Each record commits on a quorum of its own ensemble.
    governance: Vec<(Lsn, [KeeperId; 3])>,
    revision: u64,
    serial: u64,
    next_waiter: u64,
}

#[derive(Default)]
struct Lane {
    accepted: Option<Lsn>,
    published: Option<Lsn>,
    floor: Option<Lsn>,
    failure: Option<Failure>,
    /// The last position of the Append in flight on this lane, while its reply is
    /// outstanding. Until it arrives the keeper may or may not hold those records.
    sending: Option<Lsn>,
}

struct Failure {
    revision: u64,
    at: Lsn,
    error: JournalError,
}

struct Pending {
    payload: Entry,
    waiters: Vec<u64>,
}

pub(in crate::stream) enum Work {
    Sync(Lsn),
    InstallFloor(Lsn),
    /// `payloads` is the contiguous known run from `at`, or `None` to fetch up to
    /// `limit` committed records that this lane lacks.
    Append {
        at: Lsn,
        payloads: Option<Vec<Entry>>,
        limit: usize,
        head: Lsn,
    },
    Publish(Lsn),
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
    /// The head this request publishes. A Sync publishes none: the seal's
    /// own publication commits its `Seal` link, even at head 0.
    published: Option<Lsn>,
    floor: Option<Lsn>,
    sent_through: Option<Lsn>,
    revision: u64,
}

impl State {
    pub(in crate::stream) fn new(head: Lsn, floor: Lsn, ensemble: [KeeperId; 3]) -> Self {
        Self {
            enabled: false,
            closed: None,
            head,
            floor,
            pending: BTreeMap::new(),
            timed_reservation: None,
            publishing: BTreeMap::new(),
            uncertain_through: Lsn(0),
            committed: BTreeMap::new(),
            committed_bytes: 0,
            lanes: ensemble.map(|keeper| (keeper, Lane::default())).into(),
            governance: vec![(Lsn(0), ensemble)],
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
            .find(|(after, _)| *after < at)
            .unwrap_or(&self.governance[0])
            .1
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

    pub(in crate::stream) fn closed(&self) -> bool {
        self.closed.is_some()
    }

    pub(in crate::stream) fn trim(&mut self, floor: Lsn) {
        self.floor = self.floor.max(floor);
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
        if at < self.floor {
            return Admission::Refused(JournalError::Trimmed { floor: self.floor });
        }
        if at <= self.head {
            // A returning lane can catch up from the chosen payload.
            self.revision += 1;
            return Admission::Retry;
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
        if at < self.floor {
            return Err(JournalError::Trimmed { floor: self.floor });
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
        let (at, published, floor) = match &work {
            Work::Sync(floor) => (Lsn(0), None, Some(*floor)),
            Work::InstallFloor(floor) => (*floor, Some(Lsn(floor.0 - 1)), Some(*floor)),
            Work::Append { at, head, .. } => (*at, Some(*head), None),
            Work::Publish(head) => (Lsn(head.0 + 1), Some(*head), None),
        };
        let sent_through = match &work {
            Work::Append {
                at,
                payloads: Some(payloads),
                ..
            } => Some(Lsn(at.0 + payloads.len() as u64 - 1)),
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
                revision: self.revision,
            },
        ))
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
                lane.published = lane.published.max(published);
                lane.floor = lane.floor.max(floor);
                lane.failure = None;
                self.advance(epoch);
            }
            Err(error) => {
                let uncertain = matches!(error, JournalError::Unavailable);
                lane.failure = Some(Failure {
                    revision,
                    at,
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
            || lane
                .failure
                .as_ref()
                .is_some_and(|f| f.revision == self.revision)
        {
            return None;
        }
        let Some(tail) = lane.accepted else {
            return Some(Work::Sync(self.floor));
        };
        if !self.enabled {
            return None;
        }
        let at = Lsn(tail.0 + 1);
        if lane.floor.is_none_or(|floor| floor < self.floor) {
            return Some(Work::InstallFloor(self.floor));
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
        if (self.pending.contains_key(&at) && !withhold) || at <= self.head {
            // A retry after an uncertain outcome carries one record. The keeper verifies
            // it against its history instead of refusing a range that overlaps its tail.
            let mut limit = if lane.failure.is_some() { 1 } else { records };
            if withhold {
                limit = limit.min((self.head.0 - at.0 + 1) as usize);
            }
            let payloads = Some(self.run_from(at, limit)).filter(|run| !run.is_empty());
            let last = Lsn(at.0 + payloads.as_ref().map_or(1, Vec::len) as u64 - 1);
            return Some(Work::Append {
                at,
                payloads,
                limit,
                head: Lsn(append_head(self.head.0, last.0)),
            });
        }
        if lane.published.is_none_or(|published| published < self.head) {
            return Some(Work::Publish(self.head));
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
            .map(|lane| lane.accepted.unwrap_or(Lsn(0)))
            .min()
            .unwrap_or(Lsn(0));
        while let Some((&lsn, payload)) = self.committed.first_key_value() {
            if lsn > accepted && lsn >= self.floor && self.committed_bytes <= RETAIN_BYTES {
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

    /// Whether every ensemble change before `at` that is not yet committed
    /// is held by a majority of both the outgoing and the incoming ensemble
    /// (section 5.3). A lane past the change holds its link, because keepers
    /// accept entries contiguously.
    fn changes_committed(&self, at: Lsn) -> bool {
        self.governance.windows(2).all(|pair| {
            let [(_, old), (change, new)] = [pair[0], pair[1]];
            if change < self.head || change >= at {
                return true;
            }
            let past = |keeper: KeeperId| {
                self.lanes[&keeper]
                    .accepted
                    .is_some_and(|tail| tail > change)
            };
            let [old_a, old_b, old_c] = old.map(past);
            let [new_a, new_b, new_c] = new.map(past);
            committed_across(old_a, old_b, old_c, new_a, new_b, new_c)
        })
    }

    fn advance(&mut self, epoch: Epoch) {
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
                    && failure.at == first
                    && matches!(
                        failure.error,
                        JournalError::Full { .. } | JournalError::TooLarge { .. }
                    )
            })
        });
        if failed_at_first && first > self.uncertain_through {
            // Every lane finished without accepting the first pending record.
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
        let mut state = State::new(head, floor, ENSEMBLE);
        state.lanes = ENSEMBLE.into_iter().zip(lanes).collect();
        state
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
    fn a_new_payload_behind_a_fenced_uncertain_append_is_fenced_after_a_retry() {
        let fenced = |current| Lane {
            accepted: Some(Lsn(1)),
            published: Some(Lsn(1)),
            failure: Some(Failure {
                revision: 1,
                at: Lsn(2),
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
        let incoming = [ENSEMBLE[0], ENSEMBLE[1], joiner];
        let accepted = |tail: u64| Lane {
            accepted: Some(Lsn(tail)),
            ..Lane::default()
        };
        let mut state = State::new(Lsn(2), Lsn(1), ENSEMBLE);
        state.enabled = true;
        // Records after position 2 are governed by the incoming ensemble.
        state.governance.push((Lsn(2), incoming));
        state.lanes = [
            (ENSEMBLE[0], accepted(3)),
            (ENSEMBLE[1], accepted(2)),
            (ENSEMBLE[2], accepted(2)),
            (joiner, accepted(3)),
        ]
        .into();
        state.pending.insert(
            Lsn(3),
            Pending {
                payload: Entry::Ordinary(bytes::Bytes::from_static(b"after")),
                waiters: Vec::new(),
            },
        );
        // The incoming majority {1, 4} holds the record, but only keeper 1 of
        // the outgoing ensemble holds the change, so it has not committed.
        state.advance(Epoch(1));
        assert_eq!(state.head, Lsn(2));
        state.lanes.insert(ENSEMBLE[1], accepted(3));
        state.advance(Epoch(1));
        assert_eq!(state.head, Lsn(3));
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
