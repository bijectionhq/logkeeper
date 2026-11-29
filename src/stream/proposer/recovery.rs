//! Election and transfer of the selected history to a voting lane.

use std::time::Duration;

use journal_contract::{Epoch, Identity, JournalError, Lsn, Result, StreamId};
use journal_history::LinkKind;

use super::{Effects, Event, Operation, Response, Send, Slot, journal_reply, refusal};
use crate::stream::{
    timed::Entry,
    wire::{
        self, CertifiedLink, Digest, KeeperId, Link, LinkIndex, Refusal, Reply, Request, StreamView,
    },
    writer::decision::{QUORUM, can_sync_from, outranks, seal_quorum},
};

#[derive(Clone)]
pub(in crate::stream) struct Election {
    stream: StreamId,
    ensemble: [KeeperId; 3],
    epoch: Epoch,
    identity: Identity,
    proposal: u128,
    /// The newest committed link the proposer knows. A keeper with a newer
    /// one refuses the seal as stale and sends the links that follow.
    chain_head: LinkIndex,
    views: Vec<(KeeperId, StreamView)>,
    failures: Vec<JournalError>,
    /// Links the members that refused as stale sent.
    stale: Vec<(KeeperId, Vec<CertifiedLink>)>,
}

/// What an election decided.
pub(in crate::stream) enum Chosen {
    /// The highest-ranked history of a quorum, to adopt once its links are known.
    History(Recovery),
    /// A member's committed chain is newer than the proposer's: the links
    /// each stale member sent after the proposer's chain head.
    Stale(Vec<(KeeperId, Vec<CertifiedLink>)>),
}

impl Election {
    pub(in crate::stream) fn new(
        stream: StreamId,
        ensemble: [KeeperId; 3],
        epoch: Epoch,
        identity: Identity,
        proposal: u128,
        chain_head: LinkIndex,
    ) -> Self {
        Self {
            stream,
            ensemble,
            epoch,
            identity,
            proposal,
            chain_head,
            views: Vec::new(),
            failures: Vec::new(),
            stale: Vec::new(),
        }
    }

    pub(in crate::stream) fn stream(&self) -> StreamId {
        self.stream
    }

    pub(in crate::stream) fn epoch(&self) -> Epoch {
        self.epoch
    }

    fn send(&self, slot: Slot, request: Request) -> Send {
        Send::new(slot, self.ensemble[slot as usize], request)
    }

    /// The seal request for `ensemble`. Interim (P6 and P9 delete `Replace`):
    /// a keeper checks the ensemble it names.
    pub(in crate::stream) fn seal_request(&self, ensemble: [KeeperId; 3]) -> Request {
        Request::Seal {
            stream: self.stream,
            epoch: self.epoch,
            proposal: self.proposal,
            chain_head: self.chain_head,
            certified: None,
            ensemble,
        }
    }

    fn seal(&self, slot: Slot) -> Send {
        self.send(slot, self.seal_request(self.ensemble))
    }

    /// A keeper's view after it promised this proposal.
    pub(in crate::stream) fn sealed(&self, response: Response) -> Result<StreamView> {
        match journal_reply(response)? {
            Reply::Sealed { view, .. }
                if view
                    .promised
                    .as_ref()
                    .is_some_and(|(epoch, identity, proposal)| {
                        *epoch == self.epoch
                            && identity == &self.identity
                            && *proposal == self.proposal
                    })
                    && view.head <= view.tail
                    && view.floor.0 != 0
                    && view.floor.0 - 1 <= view.head.0
                    && view.chain_head <= view.chain_tail
                    && view.synced.is_none_or(|synced| synced <= self.epoch) =>
            {
                Ok(view)
            }
            _ => Err(JournalError::Unavailable),
        }
    }
}

/// The history a seal adopts, from the highest-ranked promised view.
#[derive(Clone)]
pub(in crate::stream) struct Recovery {
    pub(in crate::stream) epoch: Epoch,
    pub(in crate::stream) floor: Lsn,
    election: Election,
    views: Vec<(KeeperId, StreamView)>,
    source: KeeperId,
    history: StreamView,
    /// The chosen history's links, from link 1 through its chain tail.
    links: Vec<Link>,
    /// This seal's `Seal` link, after the chosen history's chain tail.
    seal: Option<Link>,
    /// The ensemble governing the entries after the chosen history: its
    /// lanes receive this seal's link and later appends.
    ensemble: [KeeperId; 3],
}

impl Recovery {
    /// Rank every promised view by `(synced, tail, chain_tail)`.
    pub(in crate::stream) fn choose(
        election: Election,
        views: Vec<(KeeperId, StreamView)>,
    ) -> Result<Self> {
        let (source, history) = views
            .iter()
            .cloned()
            .reduce(|best, next| {
                let (a, b) = (&best.1, &next.1);
                if outranks(
                    a.synced.map(|e| e.0),
                    a.tail.0,
                    a.chain_tail.0,
                    b.synced.map(|e| e.0),
                    b.tail.0,
                    b.chain_tail.0,
                ) {
                    next
                } else {
                    best
                }
            })
            .ok_or(JournalError::Unavailable)?;
        let floor = views.iter().map(|(_, view)| view.floor).max().unwrap();
        let head = views.iter().map(|(_, view)| view.head).max().unwrap();
        if history.tail < head || history.tail.0 == u64::MAX {
            return Err(JournalError::Unavailable);
        }
        Ok(Self {
            epoch: election.epoch,
            floor,
            ensemble: election.ensemble,
            election,
            views,
            source,
            history,
            links: Vec::new(),
            seal: None,
        })
    }

    pub(in crate::stream) fn ensemble(&self) -> [KeeperId; 3] {
        self.ensemble
    }

    pub(in crate::stream) fn election(&self) -> &Election {
        &self.election
    }

    pub(in crate::stream) fn views(&self) -> &[(KeeperId, StreamView)] {
        &self.views
    }

    /// The keeper whose history was chosen.
    pub(in crate::stream) fn source(&self) -> KeeperId {
        self.source
    }

    /// The chosen history's view.
    pub(in crate::stream) fn history(&self) -> &StreamView {
        &self.history
    }

    pub(in crate::stream) fn tail(&self) -> Lsn {
        self.history.tail
    }

    /// Adopt the chosen history's links and append this seal's `Seal` link
    /// after them. `tip` is the digest of the chain tail's link.
    pub(in crate::stream) fn adopt(&mut self, links: Vec<Link>, tip: Digest) -> Result<()> {
        let contiguous = links
            .iter()
            .enumerate()
            .all(|(i, link)| link.index.0 == i as u64 + 1 && link.stream == self.election.stream);
        if !contiguous || links.len() as u64 != self.history.chain_tail.0 {
            return Err(JournalError::Unavailable);
        }
        let previous = links.last().map(|link| link.at).unwrap_or(Lsn(0));
        if previous > self.history.tail
            || links
                .iter()
                .any(|link| matches!(link.kind, LinkKind::Delete))
        {
            return Err(
                if links
                    .iter()
                    .any(|link| matches!(link.kind, LinkKind::Delete))
                {
                    JournalError::Deleted
                } else {
                    JournalError::Unavailable
                },
            );
        }
        self.seal = Some(Link {
            stream: self.election.stream,
            index: LinkIndex(self.history.chain_tail.0 + 1),
            previous: tip,
            epoch: self.epoch,
            at: self.history.tail,
            kind: LinkKind::Seal {
                proposal: self.election.proposal,
                identity: self.election.identity.clone(),
            },
        });
        self.links = links;
        Ok(())
    }

    /// This seal's `Seal` link.
    pub(in crate::stream) fn seal_link(&self) -> Option<&Link> {
        self.seal.as_ref()
    }

    /// The ensembles that links after the proposer's chain head name, in
    /// order, starting from `ensemble`, the one at that chain head.
    pub(in crate::stream) fn named(&self, ensemble: [KeeperId; 3]) -> Vec<[KeeperId; 3]> {
        let mut named = vec![ensemble];
        for link in &self.links {
            if link.index <= self.election.chain_head {
                continue;
            }
            if let LinkKind::Reconfigure { slot, member, .. } = &link.kind {
                let mut next = *named.last().unwrap();
                if let Some(seat) = next.get_mut(usize::from(*slot)) {
                    *seat = member.keeper;
                }
                named.push(next);
            }
        }
        named
    }

    /// Section 5.5: a seal holds promises from a majority of the ensemble at
    /// its chain head and of every ensemble a link in the winning history
    /// names after it.
    pub(in crate::stream) fn quorate(&mut self, named: &[[KeeperId; 3]]) -> bool {
        if let Some(last) = named.last() {
            self.ensemble = *last;
        }
        named.iter().all(|ensemble| {
            let promised =
                ensemble.map(|keeper| self.views.iter().any(|(seen, _)| *seen == keeper));
            seal_quorum(promised[0], promised[1], promised[2])
        })
    }

    /// The writer epoch of the record at `at` in the chosen history: the epoch
    /// of the last `Seal` link before it.
    fn epoch_of(&self, at: Lsn) -> Option<Epoch> {
        self.links
            .iter()
            .chain(self.seal.iter())
            .rev()
            .find(|link| link.at < at && matches!(link.kind, LinkKind::Seal { .. }))
            .map(|link| link.epoch)
    }

    /// Whether the selected history holds a record that `epoch` appended at `at`.
    /// Sync keeps each record's original epoch, and only one proposer appends at an
    /// epoch, so a record of `epoch` at `at` is that proposer's record.
    pub(in crate::stream) fn holds(&self, epoch: Epoch, at: Lsn) -> bool {
        at <= self.history.tail && self.epoch_of(at) == Some(epoch)
    }

    /// The chosen links a keeper with committed chain head `committed` lacks
    /// and that sit before the record at `before`: a Sync repeats links from
    /// its target's committed chain head so the target can link them.
    fn links_before(&self, committed: LinkIndex, before: Lsn) -> Vec<wire::Entry> {
        self.links
            .iter()
            .filter(|link| link.index > committed && link.at < before)
            .map(|link| wire::Entry::Link(link.clone()))
            .collect()
    }

    /// The committed chain head of a cut at `head` for a keeper whose own is
    /// `committed`: no chosen link above it lies below `head`.
    fn head_link(&self, committed: LinkIndex, head: Lsn) -> LinkIndex {
        self.links
            .iter()
            .filter(|link| link.at < head)
            .map(|link| link.index)
            .fold(committed, LinkIndex::max)
    }
}

impl Operation for Election {
    type Output = Result<Chosen>;

    fn advance(&mut self, event: Event, _: Duration) -> Effects<Self::Output> {
        match event {
            Event::Invoke => Effects::Round(Slot::ALL.map(|slot| self.seal(slot))),
            Event::Reply(slot, response) => {
                let response = match response {
                    // A keeper with a newer committed chain refuses as stale. Two
                    // members hold every committed link, so no quorum can then seal
                    // this ensemble, and the links show where the stream went.
                    Ok(Reply::Refused(Refusal::Stale { links })) if !links.is_empty() => {
                        self.stale.push((self.ensemble[slot as usize], links));
                        Ok(Reply::Refused(Refusal::Stale { links: Vec::new() }))
                    }
                    response => response,
                };
                match self.sealed(response) {
                    Ok(view) => {
                        self.views.push((self.ensemble[slot as usize], view));
                        if self.views.len() >= QUORUM {
                            return Effects::Complete(
                                Recovery::choose(self.clone(), std::mem::take(&mut self.views))
                                    .map(Chosen::History),
                            );
                        }
                    }
                    Err(error) => self.failures.push(error),
                }
                if self.failures.len() + self.views.len() == Slot::ALL.len() {
                    return Effects::Complete(if self.stale.is_empty() {
                        Err(refusal(&self.failures))
                    } else {
                        Ok(Chosen::Stale(std::mem::take(&mut self.stale)))
                    });
                }
                Effects::Pending
            }
            _ => Effects::Pending,
        }
    }

    fn exhausted() -> Self::Output {
        Err(JournalError::Unavailable)
    }
}

pub(in crate::stream) struct SyncLane<'a> {
    recovery: &'a Recovery,
    target: Slot,
    keepers: [KeeperId; 3],
    requested_floor: Lsn,
    phase: Phase,
    /// Interim (P6 and P9 delete `Replace`): the target is a replacement's
    /// copy without a chain, which takes records with their epochs and no links.
    chainless: bool,
}

#[derive(Clone, Copy)]
struct Copy {
    from: Lsn,
    floor: Lsn,
    head: Lsn,
    /// The target's committed chain head.
    committed: LinkIndex,
}

enum Phase {
    Seal,
    Fetch(Copy, Epoch),
    Fallback(Copy, Epoch, [Fallback; 3]),
    Stage(Copy, Entry),
    Install(Copy),
    Floor,
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fallback {
    Seal,
    Fetch,
    Done,
}

impl<'a> SyncLane<'a> {
    /// Sync `keeper`, one of `keepers`, to the chosen history and this seal's link.
    pub(in crate::stream) fn new(
        recovery: &'a Recovery,
        keepers: [KeeperId; 3],
        keeper: KeeperId,
        requested_floor: Lsn,
    ) -> Result<Self> {
        let target = Slot::ALL
            .into_iter()
            .find(|slot| keepers[*slot as usize] == keeper)
            .ok_or(JournalError::Unavailable)?;
        Ok(Self {
            recovery,
            target,
            keepers,
            requested_floor,
            phase: Phase::Seal,
            chainless: false,
        })
    }

    fn send(&self, slot: Slot, keeper: KeeperId, request: Request) -> Send {
        Send::new(slot, keeper, request)
    }

    fn seal(&self, slot: Slot) -> Send {
        let election = &self.recovery.election;
        self.send(
            slot,
            self.keepers[slot as usize],
            election.seal_request(self.keepers),
        )
    }

    fn start(&mut self, response: Response) -> Result<Effects<Result<Lsn>>> {
        let target = self.recovery.election.sealed(response)?;
        let tail = self.recovery.tail();
        let seal = self.recovery.seal_link().ok_or(JournalError::Unavailable)?;
        if target.synced == Some(self.recovery.epoch) {
            // Keep the elected history after a lost complete Sync reply. Only
            // this proposal syncs at this epoch, so the synced copy is its own.
            let chained = target.chain_tail == seal.index;
            // Interim: a chainless replacement copy reports no links.
            if target.tail != tail || !(chained || target.chain_tail == LinkIndex(0)) {
                return Err(JournalError::Unavailable);
            }
            return self.finish(self.requested_floor > target.floor, tail);
        }
        // Install the elected seed before moving the floor past it.
        let floor = self.requested_floor.min(Lsn(tail.0 + 1)).max(target.floor);
        let head = target.head.max(Lsn(floor.0 - 1));
        if head > tail {
            return Err(JournalError::Unavailable);
        }
        // Every committed prefix is the same on every keeper, so the copy
        // starts after the target's head.
        let from = Lsn(target.head.0 + 1).max(floor);
        if !can_sync_from(floor.0, target.head.0, from.0, true) {
            return Err(JournalError::Unavailable);
        }
        self.copy(Copy {
            from,
            floor,
            head,
            committed: target.chain_head,
        })
    }

    fn copy(&mut self, copy: Copy) -> Result<Effects<Result<Lsn>>> {
        if copy.from > self.recovery.tail() {
            self.phase = Phase::Install(copy);
            return Ok(Effects::Send(self.sync(copy, None, true)));
        }
        let epoch = self
            .recovery
            .epoch_of(copy.from)
            .ok_or(JournalError::Unavailable)?;
        self.phase = Phase::Fetch(copy, epoch);
        Ok(Effects::Send(self.fetch(
            self.target,
            self.recovery.source,
            copy.from,
        )))
    }

    fn fetch(&self, slot: Slot, keeper: KeeperId, from: Lsn) -> Send {
        let election = &self.recovery.election;
        self.send(
            slot,
            keeper,
            recover_request(election.stream, election.epoch, from, 1),
        )
    }

    /// A chunk of the chosen history from `copy.from`: the links the target
    /// lacks before the record, then the record. The completing chunk
    /// carries every link the target lacks and this seal's `Seal` link.
    fn sync(&self, copy: Copy, record: Option<Entry>, complete: bool) -> Send {
        let election = &self.recovery.election;
        let recovery = self.recovery;
        let target = self.keepers[self.target as usize];
        let mut runs = Vec::new();
        let mut entries = match (&record, self.chainless) {
            (_, true) => Vec::new(),
            (Some(_), false) => recovery.links_before(copy.committed, Lsn(copy.from.0 + 1)),
            (None, false) => recovery.links_before(copy.committed, Lsn(u64::MAX)),
        };
        if self.chainless
            && let (Some(Entry::Ordinary(_)), Some(epoch)) = (&record, recovery.epoch_of(copy.from))
        {
            runs.push(wire::EpochRun {
                epoch,
                first: copy.from,
                last: copy.from,
            });
        }
        match record {
            Some(Entry::Timed { evidence, payload }) if entries.is_empty() => {
                // Interim (P7 makes timed originals entries).
                return self.send(
                    self.target,
                    target,
                    Request::SyncOriginal {
                        stream: election.stream,
                        epoch: election.epoch,
                        floor: copy.floor,
                        evidence,
                        payload,
                        head: copy.head,
                    },
                );
            }
            Some(Entry::Timed { evidence, payload }) => {
                entries.push(wire::Entry::Timed { evidence, payload });
            }
            Some(Entry::Ordinary(bytes)) => entries.push(wire::Entry::Records(vec![bytes])),
            None if self.chainless => {}
            None => entries.extend(recovery.seal_link().cloned().map(wire::Entry::Link)),
        }
        self.send(
            self.target,
            target,
            Request::Sync {
                stream: election.stream,
                epoch: election.epoch,
                floor: copy.floor,
                from: copy.from,
                entries,
                leaves: Vec::new(),
                head: copy.head,
                chain_head: recovery.head_link(copy.committed, copy.head),
                complete,
                certified: None,
                runs,
            },
        )
    }

    fn fetched(&self, response: Response, at: Lsn, epoch: Epoch) -> Result<Entry> {
        let entry = single_record(journal_reply(response), at)?;
        if let Entry::Timed { evidence, .. } = &entry {
            let original = evidence.origin.original;
            if original.stream != self.recovery.election.stream || original.epoch != epoch {
                return Err(JournalError::Unavailable);
            }
        }
        Ok(entry)
    }

    fn finish(&mut self, install_floor: bool, tail: Lsn) -> Result<Effects<Result<Lsn>>> {
        if !install_floor {
            return Ok(Effects::Complete(Ok(tail)));
        }
        self.phase = Phase::Floor;
        let election = &self.recovery.election;
        Ok(Effects::Send(self.send(
            self.target,
            self.keepers[self.target as usize],
            floor_request(election.stream, election.epoch, self.requested_floor),
        )))
    }

    fn fallback(&mut self, copy: Copy, epoch: Epoch) -> Effects<Result<Lsn>> {
        let mut status = [Fallback::Seal; 3];
        status[self.target as usize] = Fallback::Done;
        self.phase = Phase::Fallback(copy, epoch, status);
        let others = match self.target {
            Slot::First => [Slot::Second, Slot::Third],
            Slot::Second => [Slot::First, Slot::Third],
            Slot::Third => [Slot::First, Slot::Second],
        };
        Effects::Pair(others.map(|slot| self.seal(slot)))
    }

    /// Whether `view` holds the chosen record at `at`: committed there, or
    /// synced by the same proposer as the chosen history, whose entries every
    /// copy holds a prefix of.
    fn holds_chosen(&self, view: &StreamView, at: Lsn) -> bool {
        let history = &self.recovery.history;
        view.head >= at
            || (view.synced.is_some() && view.synced == history.synced && view.tail >= at)
    }

    /// Interim (P6 and P9 delete `Replace`): a chainless copy refuses links
    /// as unauthorized. The lane then resends the chunk without them, once.
    fn refused_links(&mut self, response: &Response) -> bool {
        let refused =
            !self.chainless && matches!(response, Ok(Reply::Refused(Refusal::Unauthorized)));
        self.chainless |= refused;
        refused
    }

    fn receive(&mut self, slot: Slot, response: Response) -> Result<Effects<Result<Lsn>>> {
        let phase = std::mem::replace(&mut self.phase, Phase::Done);
        match phase {
            Phase::Seal if slot == self.target => self.start(response),
            Phase::Fetch(copy, epoch) if slot == self.target => {
                match self.fetched(response, copy.from, epoch) {
                    Ok(record) => {
                        self.phase = Phase::Stage(copy, record.clone());
                        Ok(Effects::Send(self.sync(copy, Some(record), false)))
                    }
                    Err(_) => Ok(self.fallback(copy, epoch)),
                }
            }
            Phase::Fallback(copy, epoch, mut status) => {
                let step = &mut status[slot as usize];
                match *step {
                    Fallback::Seal => {
                        let matched = self
                            .recovery
                            .election
                            .sealed(response)
                            .is_ok_and(|view| self.holds_chosen(&view, copy.from));
                        if matched {
                            *step = Fallback::Fetch;
                            self.phase = Phase::Fallback(copy, epoch, status);
                            let keeper = self.keepers[slot as usize];
                            return Ok(Effects::Send(self.fetch(slot, keeper, copy.from)));
                        }
                    }
                    Fallback::Fetch => {
                        if let Ok(record) = self.fetched(response, copy.from, epoch) {
                            self.phase = Phase::Stage(copy, record.clone());
                            return Ok(Effects::CancelAndSend(self.sync(
                                copy,
                                Some(record),
                                false,
                            )));
                        }
                    }
                    Fallback::Done => {}
                }
                *step = Fallback::Done;
                if status == [Fallback::Done; 3] {
                    return Err(JournalError::Unavailable);
                }
                self.phase = Phase::Fallback(copy, epoch, status);
                Ok(Effects::Pending)
            }
            Phase::Stage(copy, record) if slot == self.target && self.refused_links(&response) => {
                self.phase = Phase::Stage(copy, record.clone());
                Ok(Effects::Send(self.sync(copy, Some(record), false)))
            }
            Phase::Stage(mut copy, _) if slot == self.target => {
                sync_tail(journal_reply(response)?)?;
                copy.from = Lsn(copy.from.0 + 1);
                self.copy(copy)
            }
            Phase::Install(copy) if slot == self.target && self.refused_links(&response) => {
                self.phase = Phase::Install(copy);
                Ok(Effects::Send(self.sync(copy, None, true)))
            }
            Phase::Install(copy) if slot == self.target => {
                let tail = sync_tail(journal_reply(response)?)?;
                if tail != self.recovery.tail() {
                    return Err(JournalError::Unavailable);
                }
                self.finish(self.requested_floor > copy.floor, tail)
            }
            Phase::Floor if slot == self.target => {
                let tail = floor_reply(journal_reply(response)?, self.requested_floor)?;
                Ok(Effects::Complete(Ok(tail)))
            }
            phase => {
                self.phase = phase;
                Ok(Effects::Pending)
            }
        }
    }
}

impl Operation for SyncLane<'_> {
    type Output = Result<Lsn>;

    fn advance(&mut self, event: Event, _: Duration) -> Effects<Self::Output> {
        match event {
            Event::Invoke => Effects::Send(self.seal(self.target)),
            Event::Reply(slot, response) => self
                .receive(slot, response)
                .unwrap_or_else(|error| Effects::Complete(Err(error))),
            _ => Effects::Pending,
        }
    }

    fn exhausted() -> Self::Output {
        Err(JournalError::Unavailable)
    }
}

pub(in crate::stream) fn recover_request(
    stream: StreamId,
    epoch: Epoch,
    from: Lsn,
    max: u32,
) -> Request {
    Request::Recover {
        stream,
        epoch,
        from,
        max,
    }
}

/// The one record at `from` that a `Recover` with `max = 1` returned. The
/// links in the reply are the chosen history's, which the recovery holds.
pub(in crate::stream) fn single_record(reply: Result<Reply>, from: Lsn) -> Result<Entry> {
    let Reply::Entries { entries, .. } = reply? else {
        return Err(JournalError::Unavailable);
    };
    let mut records = entries.into_iter().filter_map(|entry| match entry {
        crate::stream::wire::Entry::Records(mut run) if run.len() == 1 => {
            Some(Entry::Ordinary(run.pop().expect("one record")))
        }
        crate::stream::wire::Entry::Timed { evidence, payload }
            if evidence.origin.original.at == from
                && evidence.origin.original.matches(&payload) =>
        {
            Some(Entry::Timed { evidence, payload })
        }
        _ => None,
    });
    match (records.next(), records.next()) {
        (Some(record), None) => Ok(record),
        _ => Err(JournalError::Unavailable),
    }
}

fn sync_tail(reply: Reply) -> Result<Lsn> {
    match reply {
        Reply::Synced { tail, .. } => Ok(tail),
        _ => Err(JournalError::Unavailable),
    }
}

pub(in crate::stream) fn floor_request(stream: StreamId, epoch: Epoch, floor: Lsn) -> Request {
    Request::Sync {
        stream,
        epoch,
        floor,
        from: floor,
        entries: Vec::new(),
        leaves: Vec::new(),
        head: Lsn(floor.0.saturating_sub(1)),
        chain_head: LinkIndex(0),
        complete: false,
        certified: None,
        runs: Vec::new(),
    }
}

pub(in crate::stream) fn floor_reply(reply: Reply, floor: Lsn) -> Result<Lsn> {
    let tail = sync_tail(reply)?;
    if tail.0 < floor.0.saturating_sub(1) {
        return Err(JournalError::Unavailable);
    }
    Ok(tail)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENSEMBLE: [KeeperId; 3] = [KeeperId(1), KeeperId(2), KeeperId(3)];
    const JOINER: KeeperId = KeeperId(4);
    const STREAM: StreamId = StreamId(7);

    fn election() -> Election {
        Election::new(
            STREAM,
            ENSEMBLE,
            Epoch(2),
            Identity::from_static("urn:logkeeper:client:test"),
            1,
            LinkIndex(1),
        )
    }

    fn view(tail: u64, chain_tail: u64) -> StreamView {
        StreamView {
            promised: None,
            synced: Some(Epoch(1)),
            tail: Lsn(tail),
            head: Lsn(0),
            floor: Lsn(1),
            chain_tail: LinkIndex(chain_tail),
            chain_head: LinkIndex(1),
            certified: None,
            ledger_complete: true,
            idle_ms: 0,
            runs: Vec::new(),
            ensemble: ENSEMBLE,
        }
    }

    /// Link 1, the first writer's seal, and link 2, a pending `Reconfigure`
    /// that puts the joiner in slot 2.
    fn links() -> Vec<Link> {
        let seal = Link {
            stream: STREAM,
            index: LinkIndex(1),
            previous: [0; 32],
            epoch: Epoch(1),
            at: Lsn(0),
            kind: LinkKind::Seal {
                proposal: 9,
                identity: Identity::from_static("urn:logkeeper:client:first"),
            },
        };
        let member = journal_history::Member {
            keeper: JOINER,
            key: [4; 32],
            attestation: None,
        };
        let reconfigure = Link {
            stream: STREAM,
            index: LinkIndex(2),
            previous: seal.digest(),
            epoch: Epoch(1),
            at: Lsn(0),
            kind: LinkKind::Reconfigure {
                slot: 2,
                member,
                admission: journal_history::Share {
                    keeper: JOINER,
                    round_size: 1,
                    index: 0,
                    path: Vec::new(),
                    signature: [0; 64],
                },
            },
        };
        vec![seal, reconfigure]
    }

    #[test]
    fn a_seal_needs_a_majority_of_every_ensemble_the_winning_history_names() {
        // The keeper holding the pending link wins on its chain tail.
        let views = vec![(ENSEMBLE[0], view(0, 2)), (ENSEMBLE[2], view(0, 1))];
        let mut recovery = Recovery::choose(election(), views).unwrap();
        assert_eq!(recovery.source(), ENSEMBLE[0]);
        recovery.adopt(links(), links()[1].digest()).unwrap();
        let named = recovery.named(ENSEMBLE);
        let incoming = [ENSEMBLE[0], ENSEMBLE[1], JOINER];
        assert_eq!(named, [ENSEMBLE, incoming]);
        // Keepers 1 and 3 are a majority of the chain-head ensemble but only
        // keeper 1 of the incoming one.
        assert!(!recovery.quorate(&named));
        // The joiner's promise completes the seal, re-ranked over every report.
        let mut views = recovery.views().to_vec();
        views.push((JOINER, view(0, 2)));
        let mut recovery = Recovery::choose(election(), views).unwrap();
        recovery.adopt(links(), links()[1].digest()).unwrap();
        assert!(recovery.quorate(&named));
        assert_eq!(
            recovery.ensemble(),
            incoming,
            "lanes follow the named ensemble"
        );
        // The seal's own link follows the pending one.
        assert_eq!(recovery.seal_link().unwrap().index, LinkIndex(3));
    }

    #[test]
    fn re_ranking_adopts_a_newly_promised_longer_history() {
        let views = vec![(ENSEMBLE[0], view(1, 2)), (ENSEMBLE[2], view(0, 1))];
        let recovery = Recovery::choose(election(), views).unwrap();
        assert_eq!(recovery.tail(), Lsn(1));
        let mut views = recovery.views().to_vec();
        views.push((JOINER, view(2, 2)));
        let recovery = Recovery::choose(election(), views).unwrap();
        assert_eq!((recovery.source(), recovery.tail()), (JOINER, Lsn(2)));
    }
}
