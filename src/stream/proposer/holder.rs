//! Issuing, choosing, and publishing entries under one sealed ballot.

use journal_history::{
    Lsn, StreamId,
    kernel::{Ballot, Ensemble, Prev, Scope},
};

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

/// Each flag records that the segment's majority has accepted that entry.
/// A later vote cannot advance the frontier past a missing entry.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out <= votes@.len(),
        forall|i: int| 0 <= i < out ==> #[trigger] votes@[i],
        out < votes@.len() ==> !votes@[out as int],
))]
pub(crate) fn chosen(votes: &[bool]) -> usize {
    let mut through = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant through <= votes@.len(),
            forall|i: int| 0 <= i < through ==> #[trigger] votes@[i],
        decreases votes@.len() - through,
    ))]
    while through < votes.len() {
        if !votes[through] {
            return through;
        }
        through += 1;
    }
    through
}

/// Entries still needed for a fixed choice or publication target.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out as int == if frontier < target { target as int - frontier as int } else { 0 },
))]
pub(crate) fn entries_remaining(target: u64, frontier: u64) -> u64 {
    target.saturating_sub(frontier)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (through <= chosen && through <= published)
))]
pub(crate) fn ticket_ready(through: u64, chosen: u64, published: u64) -> bool {
    entries_remaining(through, chosen) == 0 && entries_remaining(through, published) == 0
}

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq))]
pub(crate) enum SubmitDecision {
    Admit,
    TooLarge,
    Conflict,
    Trimmed,
    Full,
}

/// The byte charge includes only new records at or above the local floor.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (
        if too_large { SubmitDecision::TooLarge }
        else if trimmed { SubmitDecision::Trimmed }
        else if conflict { SubmitDecision::Conflict }
        else if added > 0 && retained as int + added as int > quota as int { SubmitDecision::Full }
        else { SubmitDecision::Admit }
    )
))]
pub(crate) fn refusal(
    too_large: bool,
    conflict: bool,
    trimmed: bool,
    retained: u64,
    added: u64,
    quota: u64,
) -> SubmitDecision {
    if too_large {
        SubmitDecision::TooLarge
    } else if trimmed {
        SubmitDecision::Trimmed
    } else if conflict {
        SubmitDecision::Conflict
    } else if added > 0 && (retained > quota || added > quota - retained) {
        SubmitDecision::Full
    } else {
        SubmitDecision::Admit
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (decision is Admit)))]
pub(crate) fn submit_may_send(decision: SubmitDecision) -> bool {
    matches!(decision, SubmitDecision::Admit)
}

/// A withheld entry and every suffix entry must stay out of subsequent sends.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == match withheld {
        Some(first) => if first < issued { first } else { issued },
        None => issued,
    }
))]
pub(crate) fn send_limit(issued: u64, withheld: Option<u64>) -> u64 {
    match withheld {
        Some(first) if first < issued => first,
        _ => issued,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (!custody && expected == head && !records_pending && !ended)
))]
pub(crate) fn end_may_issue(
    custody: bool,
    expected: u64,
    head: u64,
    records_pending: bool,
    ended: bool,
) -> bool {
    !custody && expected == head && !records_pending && !ended
}

#[derive(Clone, Copy)]
pub(crate) enum HolderRequest {
    Submit,
    End,
    Trim,
    StartExtend,
    Release,
}

/// Publication and round events maintain an existing ballot. This gate
/// applies to requests that initiate a mutation under that ballot: a Custody
/// tenure only extends and releases (annex 2 §2.4, OD-SP11).
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (!custody || request is StartExtend || request is Release),
))]
pub(crate) fn admits_request(custody: bool, request: HolderRequest) -> bool {
    !custody || matches!(request, HolderRequest::StartExtend | HolderRequest::Release)
}

/// H2: `Extend` is issued in the current segment only after a majority of the
/// successor's voters promised the same ballot.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (successor_promised && !terminal_issued && !closed),
))]
pub(crate) fn extend_may_issue(successor_promised: bool, terminal_issued: bool, closed: bool) -> bool {
    successor_promised && !terminal_issued && !closed
}

/// H1: no record reaches the successor before its `Extend` is chosen under
/// the same ballot; the holder switches only once the `Extend` is published.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (extend_index < published),
))]
pub(crate) fn extend_switches(extend_index: u64, published: u64) -> bool {
    extend_index < published
}

/// H3: once this segment issues a terminal link, only a Seal may follow.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (!terminal_issued || seal)))]
pub(crate) fn may_follow_terminal(terminal_issued: bool, seal: bool) -> bool {
    !terminal_issued || seal
}

/// Bind the successor to the frozen predecessor under this ballot (H4).
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (Prev {
    log, stream, base, epoch_floor: ballot.epoch, masking_base, ensemble, writer_scope,
})))]
pub(crate) fn extend_predecessor(
    log: StreamId,
    stream: StreamId,
    base: Lsn,
    ballot: Ballot,
    masking_base: Lsn,
    ensemble: Ensemble,
    writer_scope: Scope,
) -> Prev {
    Prev {
        log,
        stream,
        base,
        epoch_floor: ballot.epoch,
        masking_base,
        ensemble,
        writer_scope,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_refusal_cannot_send_and_retries_cost_no_extra_bytes() {
        let full = refusal(false, false, false, 10, 1, 10);
        assert_eq!(full, SubmitDecision::Full);
        assert!(!submit_may_send(full));
        assert!(submit_may_send(refusal(false, false, false, 10, 0, 10)));
        assert_eq!(send_limit(8, Some(5)), 5);
    }
}

#[cfg(not(verus_keep_ghost))]
pub(crate) use machine::*;

#[cfg(not(verus_keep_ghost))]
mod machine {
    use std::{collections::BTreeMap, ops::Range};

    use journal_history::{
        KeeperId, Lsn, StreamId,
        kernel::{Ballot, Entry, Genesis, Link, LinkKind, NodeId, Tenure, authority::Prefix},
    };

    use crate::stream::{
        keeper::kernel::{KReply, KRequest, Record},
        proposer::{
            Masking,
            outcome::{Failure, Vote, blocked, end_committed_at, has_majority, missing_majority},
            seal::{Effects, RoundEvent},
        },
    };

    use super::{
        HolderRequest, SubmitDecision, admits_request, chosen, end_may_issue, extend_may_issue,
        extend_predecessor, extend_switches, may_follow_terminal, refusal, send_limit,
        submit_may_send, ticket_ready,
    };

    pub(crate) type Ticket = u64;
    pub(crate) type KernelEntry<P> = Entry<Record<P>>;
    pub(crate) type LeafOf<P> = fn(&P) -> [u8; 32];
    const COPY_ENTRIES: usize = 128;
    const MAX_RECORDS: usize = 4096;
    /// Promise retries per successor member while `Join` may still be in flight.
    const NEXT_ATTEMPTS: u8 = 3;

    /// Compare logical entries even when one copy has trimmed its payload.
    /// Records compare on their bytes and masking class (CONTRACT §5a); a
    /// trimmed copy's leaf binds both.
    pub(crate) fn same_entry<P: AsRef<[u8]> + Masking>(
        left: &KernelEntry<P>,
        right: &KernelEntry<P>,
        leaf_of: LeafOf<P>,
    ) -> bool {
        match (left, right) {
            (Entry::Link(left), Entry::Link(right)) => left == right,
            (Entry::Record(Record::Payload(left)), Entry::Record(Record::Payload(right))) => {
                left.masking() == right.masking() && left.as_ref() == right.as_ref()
            }
            (Entry::Record(Record::Leaf(left)), Entry::Record(Record::Leaf(right))) => {
                left == right
            }
            (Entry::Record(Record::Payload(payload)), Entry::Record(Record::Leaf(leaf)))
            | (Entry::Record(Record::Leaf(leaf)), Entry::Record(Record::Payload(payload))) => {
                leaf_of(payload) == *leaf
            }
            _ => false,
        }
    }

    pub(crate) enum HolderEvent<P> {
        /// A reply from the current segment.
        Round(RoundEvent<P>),
        /// A reply from the successor of an extend in progress.
        Next(RoundEvent<P>),
        Submit {
            ticket: Ticket,
            at: Lsn,
            records: Vec<P>,
        },
        End {
            ticket: Ticket,
            size: Lsn,
            dispose: bool,
        },
        /// Commit `Release{to}` at the head (OD-SP5). Irrevocable: the holder
        /// stops writing as soon as it issues the link.
        Release {
            ticket: Ticket,
            to: Option<NodeId>,
        },
        Trim {
            ticket: Ticket,
            through: Lsn,
        },
        Publish {
            ticket: Ticket,
        },
        /// Freeze, Join and Promise `next` pipelined, commit `Extend{next}`.
        /// The holder binds `next.base` and `next.prev` to the frozen head
        /// (H4); every other field is the caller's placement.
        StartExtend {
            ticket: Ticket,
            next: Genesis,
        },
        Cancel {
            ticket: Ticket,
        },
        /// The successor's published prefix, including its own Seal.
        Retire {
            committed: Vec<KernelEntry<P>>,
            by: Ballot,
        },
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(crate) enum Success {
        Appended(Lsn),
        Ended,
        /// The tenure's `Release` committed; the holder is closed.
        Released,
        Trimmed,
        Published(Lsn),
        /// The `Extend` committed at this virtual position; the log continues
        /// on the successor, whose first entry is this ballot's Seal.
        Extended(Lsn),
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(crate) struct HolderOutcome {
        pub(crate) ticket: Ticket,
        pub(crate) result: Result<Success, Failure>,
    }

    type Output<P> = Effects<P, HolderOutcome>;

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) struct Promise {
        pub(crate) synced: Option<Ballot>,
        pub(crate) len: u64,
        pub(crate) cut: u64,
        pub(crate) floor: Lsn,
        /// The keeper's `last_masking` (CONTRACT §5a).
        pub(crate) last_masking: Lsn,
    }

    /// What the shell needs to continue the same tenure on the successor.
    pub(crate) struct Extension<P> {
        pub(crate) next: Genesis,
        pub(crate) id: StreamId,
        pub(crate) promises: Vec<(KeeperId, Promise)>,
        /// Submits frozen during the extend, in arrival order.
        pub(crate) queued: Vec<Queued<P>>,
    }

    pub(crate) struct Queued<P> {
        pub(crate) ticket: Ticket,
        pub(crate) at: Lsn,
        pub(crate) records: Vec<P>,
    }

    #[derive(Clone, Debug)]
    struct Accept {
        entries: Range<u64>,
        cut: u64,
        floor: Lsn,
        publication: u64,
    }

    #[derive(Clone, Debug)]
    enum Flight {
        Accept(Accept),
        RefreshPromise,
        Trim(Lsn),
    }

    #[derive(Default)]
    struct Lane {
        /// The unchanged committed prefix before the first Accept at this ballot.
        start: u64,
        acked: Option<u64>,
        published: u64,
        publication: u64,
        floor: u64,
        flight: Option<Flight>,
        uncertain_until: u64,
        vote: Option<Vote>,
        promised: bool,
        retry: bool,
    }

    impl Lane {
        fn promised(promise: Promise) -> Self {
            Self {
                start: promise.cut,
                floor: promise.floor.0,
                promised: true,
                ..Self::default()
            }
        }

        fn may_hold(&self, span: &Range<u64>) -> bool {
            self.acked.is_some_and(|acked| span.start < acked) || span.start < self.uncertain_until
        }

        fn sending(&self, span: &Range<u64>) -> bool {
            matches!(&self.flight, Some(Flight::Accept(accept)) if !accept.entries.is_empty()
                && accept.entries.start < span.end && span.start < accept.entries.end)
        }
    }

    /// One successor member during `Joining`.
    #[derive(Default)]
    struct NextLane {
        promise: Option<Promise>,
        vote: Option<Vote>,
        attempts: u8,
        pending: bool,
    }

    /// annex 2 §2.4: `Idle | Joining | Proposed`; the switch is the shell's
    /// install of the successor holder from the `Extension`.
    enum Extending {
        Idle,
        Joining {
            ticket: Option<Ticket>,
            next: Genesis,
            id: StreamId,
            lanes: BTreeMap<KeeperId, NextLane>,
        },
        Proposed {
            ticket: Option<Ticket>,
            next: Genesis,
            id: StreamId,
            index: u64,
            at: Lsn,
            promises: Vec<(KeeperId, Promise)>,
        },
    }

    impl Extending {
        fn active(&self) -> bool {
            !matches!(self, Self::Idle)
        }

        fn ticket_mut(&mut self) -> Option<&mut Option<Ticket>> {
            match self {
                Self::Idle => None,
                Self::Joining { ticket, .. } | Self::Proposed { ticket, .. } => Some(ticket),
            }
        }
    }

    enum Operation {
        Append { span: Range<u64>, last: Lsn },
        End { index: u64 },
        Release { index: u64 },
        Trim { through: Lsn },
        Publish { cut: u64, round: u64 },
    }

    /// One tenure on one segment. Positions (`Lsn`) are virtual: the
    /// segment's records are `base + 1 ..`; entry indices are local.
    pub(crate) struct Holder<P> {
        genesis: Genesis,
        id: StreamId,
        ballot: Ballot,
        issued: Vec<KernelEntry<P>>,
        prefix: Prefix,
        records: Vec<u64>,
        first_own_lsn: Lsn,
        floor: Lsn,
        seal_cut: u64,
        chosen: u64,
        published: u64,
        publication: u64,
        lanes: BTreeMap<KeeperId, Lane>,
        waiting: BTreeMap<Ticket, Operation>,
        extending: Extending,
        queued: Vec<Queued<P>>,
        extension: Option<Extension<P>>,
        withheld: Option<u64>,
        closed: bool,
        leaf_of: LeafOf<P>,
        /// CONTRACT §5a: the log's `last_masking` through the issued head:
        /// the genesis's `masking_base`, the promise quorum's maximum
        /// (capped at the adopted head) and every masking body issued since.
        /// A successor's `masking_base` at the `Extend`.
        last_masking: Lsn,
    }

    /// Kernel requests addressed to keepers.
    type Sends<P> = Vec<(KeeperId, KRequest<P>)>;

    impl<P: AsRef<[u8]> + Clone + Masking> Holder<P> {
        #[allow(clippy::too_many_arguments)]
        pub(crate) fn install(
            genesis: Genesis,
            id: StreamId,
            ballot: Ballot,
            seed: Vec<KernelEntry<P>>,
            inherited: u64,
            floor: Lsn,
            promises: impl IntoIterator<Item = (KeeperId, Promise)>,
            leaf_of: LeafOf<P>,
        ) -> Option<Self> {
            let promises: Vec<_> = promises.into_iter().collect();
            // Every committed masking record is on some member of the
            // promise quorum, whose scalars include it (CONTRACT §5a).
            let promised_masking = promises
                .iter()
                .map(|(_, promise)| promise.last_masking)
                .max()
                .unwrap_or(Lsn(0));
            let mut holder = Self {
                prefix: Prefix::from_genesis(&genesis, id),
                genesis,
                id,
                ballot,
                issued: Vec::new(),
                records: Vec::new(),
                first_own_lsn: Lsn(0),
                floor,
                seal_cut: 0,
                chosen: inherited,
                published: inherited,
                publication: 0,
                lanes: promises
                    .into_iter()
                    .map(|(keeper, promise)| (keeper, Lane::promised(promise)))
                    .collect(),
                waiting: BTreeMap::new(),
                extending: Extending::Idle,
                queued: Vec::new(),
                extension: None,
                withheld: None,
                closed: false,
                leaf_of,
                last_masking: Lsn(0),
            };
            holder.last_masking = holder.genesis.masking_base();
            for entry in seed {
                if !holder.issue(entry) {
                    return None;
                }
            }
            // A promise may count a masking body of a tail this adoption
            // truncated; above the adopted head it only over-reports.
            holder.last_masking = holder
                .last_masking
                .max(promised_masking.min(holder.prefix.head));
            holder.first_own_lsn = Lsn(holder.prefix.head.0.checked_add(1)?);
            holder.seal_cut = holder.len();
            let has_floor = holder.head_at(inherited).0 >= floor.0.checked_sub(1)?;
            let above_base = floor > holder.genesis.base;
            (inherited <= holder.len() && has_floor && above_base).then_some(holder)
        }

        /// The first holder on a successor: its only seed is this ballot's
        /// Seal at `base`, and every lane is a successor promise.
        pub(crate) fn successor(
            extension: &Extension<P>,
            ballot: Ballot,
            leaf_of: LeafOf<P>,
        ) -> Option<Self> {
            let base = extension.next.base;
            let seal = Link {
                epoch: ballot.epoch,
                at: base,
                kind: LinkKind::Seal {
                    proposal: ballot.proposal,
                    tenure: ballot.tenure,
                },
            };
            Self::install(
                extension.next.clone(),
                extension.id,
                ballot,
                vec![Entry::Link(seal)],
                0,
                Lsn(base.0.checked_add(1)?),
                extension.promises.iter().copied(),
                leaf_of,
            )
        }

        pub(crate) fn id(&self) -> StreamId {
            self.id
        }

        pub(crate) fn floor(&self) -> Lsn {
            self.floor
        }

        pub(crate) fn published_head(&self) -> Lsn {
            self.head_at(self.published)
        }

        pub(crate) fn published_entries(&self) -> &[KernelEntry<P>] {
            &self.issued[..self.published as usize]
        }

        pub(crate) fn installed(&self) -> bool {
            self.published == self.len()
        }

        pub(crate) fn extending(&self) -> bool {
            self.extending.active()
        }

        /// Taken once by the shell after the `Extend` is published.
        pub(crate) fn take_extension(&mut self) -> Option<Extension<P>> {
            self.extension.take()
        }

        pub(crate) fn committed_end(&self) -> Option<Lsn> {
            let size = self.prefix.terminal?;
            self.published_entries()
                .iter()
                .any(|entry| {
                    matches!(
                        entry,
                        Entry::Link(Link {
                            kind: LinkKind::End { .. },
                            ..
                        })
                    )
                })
                .then_some(size)
        }

        /// The issued `Release` of this tenure: its entry index and addressee.
        /// An adopted prefix may end with an earlier tenure's release, at a
        /// lower epoch; only this ballot's own counts.
        fn issued_release(&self) -> Option<(u64, Option<NodeId>)> {
            self.issued.iter().enumerate().find_map(|(index, entry)| match entry {
                Entry::Link(Link {
                    epoch,
                    kind: LinkKind::Release { to },
                    ..
                }) if *epoch == self.ballot.epoch => Some((index as u64, *to)),
                _ => None,
            })
        }

        /// After its `Release` is issued the tenure writes nothing more:
        /// `Fenced` at its own ballot once the release is published,
        /// `Unavailable` while it may still be lost.
        fn released_refusal(&self) -> Option<Failure> {
            let (index, _) = self.issued_release()?;
            Some(if end_committed_at(index, self.published) {
                Failure::Fenced(self.ballot)
            } else {
                Failure::Unavailable
            })
        }

        /// The successor named by a committed `Extend` in this segment.
        pub(crate) fn committed_extend(&self) -> Option<&Genesis> {
            self.published_entries().iter().find_map(|entry| match entry {
                Entry::Link(Link {
                    kind: LinkKind::Extend { next },
                    ..
                }) => Some(&**next),
                _ => None,
            })
        }

        pub(crate) fn has_pending_send(&self) -> bool {
            self.lanes.values().any(|lane| lane.flight.is_some())
        }

        pub(crate) fn installation_refusal(&self) -> Failure {
            blocked(
                &self.genesis.members,
                self.ballot,
                |keeper| self.lanes.get(&keeper).and_then(|lane| lane.vote),
                false,
                false,
                false,
            )
        }

        fn len(&self) -> u64 {
            self.issued.len() as u64
        }

        fn base(&self) -> u64 {
            self.genesis.base.0
        }

        /// The virtual head after the first `cut` entries.
        fn head_at(&self, cut: u64) -> Lsn {
            Lsn(self.base() + self.records.partition_point(|index| *index < cut) as u64)
        }

        /// The entry index of the record at virtual position `at`.
        fn record_index(&self, at: Lsn) -> Option<u64> {
            let local = at.0.checked_sub(self.base())?.checked_sub(1)?;
            self.records.get(usize::try_from(local).ok()?).copied()
        }

        /// The entry index after the last record below `floor`.
        fn floor_cut(&self, floor: Lsn) -> u64 {
            floor
                .0
                .checked_sub(self.base() + 2)
                .map_or(0, |local| self.records[local as usize] + 1)
        }

        fn issue(&mut self, entry: KernelEntry<P>) -> bool {
            if !may_follow_terminal(
                self.prefix.terminal.is_some(),
                matches!(&entry, Entry::Link(Link { kind: LinkKind::Seal { .. }, .. })),
            ) {
                return false;
            }
            let index = self.len();
            match &entry {
                Entry::Record(record) if self.prefix.push_record() => {
                    self.records.push(index);
                    if matches!(record, Record::Payload(body) if body.masking()) {
                        self.last_masking = self.prefix.head;
                    }
                }
                Entry::Link(link) if self.prefix.push_link(link) => {}
                _ => return false,
            }
            self.issued.push(entry);
            true
        }

        fn majority(&self, voted: impl Fn(KeeperId) -> bool) -> bool {
            has_majority(&self.genesis.members, voted)
        }

        fn frontier(&self, low: u64, high: u64, covered: impl Fn(KeeperId, u64) -> bool) -> u64 {
            let mut through = low;
            while through < high {
                let stop = through.saturating_add(COPY_ENTRIES as u64).min(high);
                let votes: Vec<_> = (through..stop)
                    .map(|index| self.majority(|keeper| covered(keeper, index + 1)))
                    .collect();
                through += chosen(&votes) as u64;
                if through < stop {
                    break;
                }
            }
            through
        }

        fn update_frontiers(&mut self) {
            self.chosen = self.frontier(self.chosen, self.len(), |keeper, cut| {
                self.lanes
                    .get(&keeper)
                    .and_then(|lane| lane.acked)
                    .is_some_and(|acked| acked >= cut)
            });
            self.published = self.frontier(self.published, self.chosen, |keeper, cut| {
                self.lanes
                    .get(&keeper)
                    .is_some_and(|lane| lane.published >= cut)
            });
            let head = self.published_head().0;
            if let Some(floor) = self
                .genesis
                .members
                .iter()
                .filter_map(|(member, _)| self.lanes.get(&member.keeper))
                .map(|lane| lane.floor)
                .filter(|&floor| floor > self.floor.0 && floor - 1 <= head)
                .filter(|&floor| self.quorum_floor(floor))
                .max()
            {
                self.floor = Lsn(floor);
            }
        }

        fn quorum_floor(&self, floor: u64) -> bool {
            self.majority(|keeper| {
                self.lanes
                    .get(&keeper)
                    .is_some_and(|lane| lane.floor >= floor)
            })
        }

        fn retained_bytes(&self, head: Lsn) -> u64 {
            let first = self.floor.0.saturating_sub(1).min(head.0).saturating_sub(self.base()) as usize;
            let last = head.0.saturating_sub(self.base()) as usize;
            self.records[first..last]
                .iter()
                .fold(0, |total: u64, index| {
                    let charge = match &self.issued[*index as usize] {
                        Entry::Record(Record::Payload(bytes)) => bytes.as_ref().len() as u64,
                        _ => 0,
                    };
                    total.saturating_add(charge)
                })
        }

        fn submit(&mut self, ticket: Ticket, at: Lsn, records: Vec<P>) -> Result<(), Failure> {
            if self.closed {
                return Err(Failure::Unavailable);
            }
            if let Some(failure) = self.released_refusal() {
                return Err(failure);
            }
            let head = self.prefix.head;
            let published = self.published_head();
            let count = records.len() as u64;
            let Some(last) =
                at.0.checked_add(count.saturating_sub(1))
                    .filter(|n| *n < u64::MAX)
            else {
                return Err(Failure::Conflict { head: published });
            };
            if at.0 <= self.base() || count == 0 {
                return Err(Failure::Conflict { head: published });
            }
            let params = self.genesis.params;
            let size = |items: &[P]| {
                items.iter().fold(0u64, |sum, bytes| {
                    sum.saturating_add(bytes.as_ref().len() as u64)
                })
            };
            let too_large = if records.len() > MAX_RECORDS {
                Some(MAX_RECORDS as u64)
            } else if records
                .iter()
                .any(|bytes| bytes.as_ref().len() > params.max_record_bytes as usize)
            {
                Some(u64::from(params.max_record_bytes))
            } else if count > 1 && size(&records) > u64::from(params.max_batch_bytes) {
                Some(u64::from(params.max_batch_bytes))
            } else {
                None
            };
            let overlap = count.min(head.0.saturating_add(1).saturating_sub(at.0)) as usize;
            let conflict = at.0 > head.0 + 1
                || (overlap > 0
                    && (at < self.first_own_lsn
                        || records[..overlap].iter().enumerate().any(|(offset, asked)| {
                            let Some(index) = self.record_index(Lsn(at.0 + offset as u64)) else {
                                return true;
                            };
                            // A retry matches on bytes and masking class
                            // (CONTRACT §5a); a flipped bit is a conflict.
                            !matches!(&self.issued[index as usize], Entry::Record(Record::Payload(bytes))
                                if bytes.masking() == asked.masking()
                                    && bytes.as_ref() == asked.as_ref())
                        })));
            let added = size(&records[overlap..]);
            let decision = refusal(
                too_large.is_some(),
                conflict,
                at < self.floor,
                self.retained_bytes(head),
                added,
                params.quota_bytes,
            );
            if !submit_may_send(decision) {
                return Err(match decision {
                    SubmitDecision::TooLarge => Failure::TooLarge {
                        max: too_large.unwrap(),
                    },
                    SubmitDecision::Trimmed => Failure::Trimmed { floor: self.floor },
                    SubmitDecision::Conflict if self.installed() => {
                        Failure::Conflict { head: published }
                    }
                    SubmitDecision::Full if self.installed() => Failure::Full,
                    _ => Failure::Unavailable,
                });
            }
            if overlap < records.len() {
                if let Some(size) = self.prefix.terminal {
                    return Err(self
                        .committed_end()
                        .map_or(Failure::Unavailable, |_| Failure::Ended { size }));
                }
                for payload in records.into_iter().skip(overlap) {
                    let issued = self.issue(Entry::Record(Record::Payload(payload)));
                    debug_assert!(issued);
                }
            }
            let (Some(first), Some(end)) = (self.record_index(at), self.record_index(Lsn(last)))
            else {
                return Err(Failure::Unavailable);
            };
            self.waiting.insert(
                ticket,
                Operation::Append {
                    span: first..end + 1,
                    last: Lsn(last),
                },
            );
            Ok(())
        }

        fn end(&mut self, ticket: Ticket, size: Lsn, dispose: bool) -> Result<(), Failure> {
            if self.closed || self.extending.active() {
                return Err(Failure::Unavailable);
            }
            if let Some((index, issued)) =
                self.issued
                    .iter()
                    .enumerate()
                    .find_map(|(index, entry)| match entry {
                        Entry::Link(Link {
                            kind: LinkKind::End { dispose },
                            ..
                        }) => Some((index as u64, *dispose)),
                        _ => None,
                    })
            {
                if self.prefix.terminal == Some(size) && issued == dispose {
                    self.waiting.insert(ticket, Operation::End { index });
                    return Ok(());
                }
                return Err(if end_committed_at(index, self.published) {
                    Failure::Ended {
                        size: self.prefix.head,
                    }
                } else {
                    Failure::Unavailable
                });
            }
            if let Some(failure) = self.released_refusal() {
                return Err(failure);
            }
            if self.prefix.terminal.is_some()
                || !self.installed()
                || self
                    .waiting
                    .values()
                    .any(|operation| matches!(operation, Operation::Append { .. }))
            {
                return Err(Failure::Unavailable);
            }
            if !end_may_issue(false, size.0, self.prefix.head.0, false, false) {
                return Err(Failure::Conflict {
                    head: self.published_head(),
                });
            }
            let index = self.len();
            let link = Link {
                epoch: self.ballot.epoch,
                at: size,
                kind: LinkKind::End { dispose },
            };
            if !self.issue(Entry::Link(link)) {
                return Err(Failure::Unavailable);
            }
            self.waiting.insert(ticket, Operation::End { index });
            Ok(())
        }

        /// Issue `Release{to}` at the head (OD-SP5). Repeating the same
        /// release waits on the issued link; a different addressee is refused,
        /// since a release is irrevocable. Pending appends must resolve first:
        /// the release closes the tenure's view at the head it names.
        fn release(&mut self, ticket: Ticket, to: Option<NodeId>) -> Result<(), Failure> {
            if self.closed || self.extending.active() {
                return Err(Failure::Unavailable);
            }
            if let Some((index, issued)) = self.issued_release() {
                if issued == to {
                    self.waiting.insert(ticket, Operation::Release { index });
                    return Ok(());
                }
                return Err(self.released_refusal().unwrap_or(Failure::Unavailable));
            }
            if let Some(size) = self.committed_end() {
                return Err(Failure::Ended { size });
            }
            if self.prefix.terminal.is_some()
                || !self.installed()
                || self.waiting.values().any(|operation| {
                    matches!(operation, Operation::Append { .. } | Operation::End { .. })
                })
            {
                return Err(Failure::Unavailable);
            }
            let index = self.len();
            let link = Link {
                epoch: self.ballot.epoch,
                at: self.prefix.head,
                kind: LinkKind::Release { to },
            };
            if !self.issue(Entry::Link(link)) {
                return Err(Failure::Unavailable);
            }
            self.waiting.insert(ticket, Operation::Release { index });
            Ok(())
        }

        fn trim(&mut self, ticket: Ticket, through: Lsn) -> Result<(), Failure> {
            if self.closed {
                return Err(Failure::Unavailable);
            }
            if let Some(failure) = self.released_refusal() {
                return Err(failure);
            }
            if through > self.published_head() {
                return Err(if through > self.prefix.head {
                    Failure::Conflict {
                        head: self.published_head(),
                    }
                } else {
                    Failure::Unavailable
                });
            }
            if through.0 <= self.base() {
                // Nothing of this segment lies at or below `through`.
                return Err(Failure::Trimmed { floor: self.floor });
            }
            self.waiting.insert(ticket, Operation::Trim { through });
            Ok(())
        }

        /// Step 1 and 2 of annex 2 §2.4: freeze at `z`, bind `next` to it, and
        /// send `Join` and `Promise` pipelined to the successor's voters.
        fn start_extend(
            &mut self,
            ticket: Ticket,
            mut next: Genesis,
        ) -> Result<(StreamId, Sends<P>), Failure> {
            if let Some(size) = self.committed_end() {
                return Err(Failure::Ended { size });
            }
            if let Some(failure) = self.released_refusal() {
                return Err(failure);
            }
            if self.closed
                || self.extending.active()
                || self.prefix.terminal.is_some()
                || self
                    .waiting
                    .values()
                    .any(|operation| matches!(operation, Operation::End { .. }))
            {
                return Err(Failure::Unavailable);
            }
            let at = self.prefix.head;
            next.base = at;
            // The config in force at the `Extend` (genesis config folded with
            // its `Config` links), never the caller's.
            next.config = *self.prefix.config();
            next.prev = Some(extend_predecessor(
                self.genesis.log_id(),
                self.id,
                at,
                self.ballot,
                self.last_masking.min(at),
                self.genesis.members.clone(),
                self.genesis.writer_scope.clone(),
            ));
            let link = Link {
                epoch: self.ballot.epoch,
                at,
                kind: LinkKind::Extend {
                    next: Box::new(next.clone()),
                },
            };
            // valid_next covers extend_ok: params, durability, prev binding.
            let mut trial = self.prefix.clone();
            if !trial.push_link(&link) {
                return Err(Failure::Unavailable);
            }
            let id = next.stream_id().map_err(|_| Failure::Unavailable)?;
            let mut lanes = BTreeMap::new();
            let mut sends = Vec::new();
            for (member, _) in &next.members {
                lanes.insert(
                    member.keeper,
                    NextLane {
                        attempts: 1,
                        pending: true,
                        ..NextLane::default()
                    },
                );
                sends.push((
                    member.keeper,
                    KRequest::Join {
                        genesis: next.clone(),
                    },
                ));
                sends.push((
                    member.keeper,
                    KRequest::Promise { b: self.ballot },
                ));
            }
            self.extending = Extending::Joining {
                ticket: Some(ticket),
                next,
                id,
                lanes,
            };
            Ok((id, sends))
        }

        fn next_reply(
            &mut self,
            keeper: KeeperId,
            reply: Option<KReply<P>>,
            sends: &mut Vec<(KeeperId, KRequest<P>)>,
        ) {
            let ballot = self.ballot;
            let Extending::Joining { next, lanes, .. } = &mut self.extending else {
                return;
            };
            let Some(lane) = lanes.get_mut(&keeper) else {
                return;
            };
            match reply {
                // The Join reply is superseded by the pipelined Promise.
                Some(KReply::Joined) => (),
                Some(KReply::Promised {
                    synced,
                    len,
                    cut,
                    floor,
                    last_masking,
                }) if floor > next.base => {
                    lane.pending = false;
                    lane.promise = Some(Promise {
                        synced,
                        len,
                        cut,
                        floor,
                        last_masking,
                    });
                    lane.vote = Some(Vote::Ok);
                }
                // The Promise overtook its Join, or the copy is starting:
                // send both again while attempts remain.
                Some(KReply::NotMember | KReply::Gone | KReply::Busy) | None
                    if lane.attempts < NEXT_ATTEMPTS =>
                {
                    lane.attempts += 1;
                    lane.pending = true;
                    sends.push((
                        keeper,
                        KRequest::Join {
                            genesis: next.clone(),
                        },
                    ));
                    sends.push((
                        keeper,
                        KRequest::Promise { b: ballot },
                    ));
                }
                Some(KReply::Expired) => {
                    lane.pending = false;
                    lane.vote = Some(Vote::Missing);
                }
                reply => {
                    lane.pending = false;
                    lane.vote = Some(reply.as_ref().map_or(Vote::Unavailable, Vote::refusal));
                }
            }
        }

        /// Steps 2 to 4: promote, propose `Extend`, hand over.
        fn drive_extend(&mut self, effects: &mut Vec<Output<P>>) {
            match std::mem::replace(&mut self.extending, Extending::Idle) {
                Extending::Idle => {}
                Extending::Joining {
                    mut ticket,
                    next,
                    id,
                    lanes,
                } => {
                    let promised = has_majority(&next.members, |keeper| {
                        lanes.get(&keeper).is_some_and(|lane| lane.promise.is_some())
                    });
                    if extend_may_issue(promised, self.prefix.terminal.is_some(), self.closed) {
                        let at = self.prefix.head;
                        let link = Link {
                            epoch: self.ballot.epoch,
                            at,
                            kind: LinkKind::Extend {
                                next: Box::new(next.clone()),
                            },
                        };
                        let promises = lanes
                            .iter()
                            .filter_map(|(&keeper, lane)| {
                                lane.promise.map(|promise| (keeper, promise))
                            })
                            .collect();
                        let index = self.len();
                        if !self.issue(Entry::Link(link)) {
                            self.abort_extend(ticket, Failure::Unavailable, effects);
                            return;
                        }
                        self.extending = Extending::Proposed {
                            ticket,
                            next,
                            id,
                            index,
                            at,
                            promises,
                        };
                        return;
                    }
                    if lanes.values().any(|lane| lane.pending) {
                        self.extending = Extending::Joining {
                            ticket,
                            next,
                            id,
                            lanes,
                        };
                        return;
                    }
                    let vote = |keeper: KeeperId| lanes.get(&keeper).and_then(|lane| lane.vote);
                    let failure = if missing_majority(&next.members, vote) {
                        Failure::Expired
                    } else {
                        match blocked(&next.members, self.ballot, vote, false, false, false) {
                            failure @ (Failure::Fenced(_) | Failure::Unauthorized) => failure,
                            _ => Failure::Unavailable,
                        }
                    };
                    self.abort_extend(ticket.take(), failure, effects);
                }
                Extending::Proposed {
                    mut ticket,
                    next,
                    id,
                    index,
                    at,
                    promises,
                } => {
                    if extend_switches(index, self.published) {
                        if let Some(ticket) = ticket.take() {
                            effects.push(resolve(ticket, Ok(Success::Extended(at))));
                        }
                        self.extension = Some(Extension {
                            next,
                            id,
                            promises,
                            queued: std::mem::take(&mut self.queued),
                        });
                        // The segment is terminal for this tenure.
                        self.closed = true;
                        return;
                    }
                    let span = index..index + 1;
                    let held = self.lanes.values().any(|lane| lane.may_hold(&span));
                    let sending = self.lanes.values().any(|lane| lane.sending(&span));
                    if let failure @ (Failure::Fenced(_) | Failure::Unauthorized) = blocked(
                        &self.genesis.members,
                        self.ballot,
                        |keeper| self.lanes.get(&keeper).and_then(|lane| lane.vote),
                        false,
                        held,
                        sending,
                    ) {
                        // `next` is an orphan; this tenure is over here.
                        if let Some(ticket) = ticket.take() {
                            effects.push(resolve(ticket, Err(failure)));
                        }
                        for queued in std::mem::take(&mut self.queued) {
                            effects.push(resolve(queued.ticket, Err(failure)));
                        }
                        self.closed = true;
                        return;
                    }
                    self.extending = Extending::Proposed {
                        ticket,
                        next,
                        id,
                        index,
                        at,
                        promises,
                    };
                }
            }
        }

        /// Abort before `Extend` was issued: unfreeze in `cur`.
        fn abort_extend(
            &mut self,
            ticket: Option<Ticket>,
            failure: Failure,
            effects: &mut Vec<Output<P>>,
        ) {
            self.extending = Extending::Idle;
            if let Some(ticket) = ticket {
                effects.push(resolve(ticket, Err(failure)));
            }
            for queued in std::mem::take(&mut self.queued) {
                if let Err(failure) = self.submit(queued.ticket, queued.at, queued.records) {
                    effects.push(resolve(queued.ticket, Err(failure)));
                }
            }
        }

        /// A live member can return after missing the seal's promise round.
        fn refresh_promises(&mut self, sends: &mut Vec<(KeeperId, KRequest<P>)>) {
            if self.waiting.is_empty() && self.published == self.len() {
                return;
            }
            for (member, _) in &self.genesis.members {
                let lane = self.lanes.entry(member.keeper).or_default();
                if lane.promised
                    || lane.flight.is_some()
                    || matches!(
                        lane.vote,
                        Some(Vote::Fenced(_) | Vote::Unauthorized | Vote::Missing)
                    )
                {
                    continue;
                }
                lane.flight = Some(Flight::RefreshPromise);
                lane.vote = None;
                sends.push((
                    member.keeper,
                    KRequest::Promise { b: self.ballot },
                ));
            }
        }

        fn accept_request(
            &self,
            lane: &Lane,
            publication: u64,
        ) -> Option<(Accept, KRequest<P>)> {
            let from = lane.acked.unwrap_or(lane.start);
            let ceiling = send_limit(self.len(), self.withheld);
            let floor = self.floor;
            let floor_cut = self.floor_cut(floor);
            let cut_limit = self.chosen.min(ceiling);
            let needed = self.seal_cut.max(floor_cut);
            if from > ceiling || needed > ceiling || floor_cut > cut_limit {
                return None;
            }
            // Install the Seal and the evidence for the transmitted floor in
            // one logical request, even when either is beyond this copy page.
            let install_through = needed.saturating_sub(from);
            let mut to = from;
            let mut bytes = 0u64;
            let mut lsn = self.head_at(from).0;
            let mut entries = Vec::new();
            for item in self.issued[from as usize..ceiling as usize]
                .iter()
                .take(COPY_ENTRIES.max(install_through as usize))
            {
                let item = match item {
                    Entry::Record(record) => {
                        lsn += 1;
                        let projected = if lsn < floor.0 {
                            match record {
                                Record::Leaf(leaf) => Record::Leaf(*leaf),
                                Record::Payload(payload) => Record::Leaf((self.leaf_of)(payload)),
                            }
                        } else {
                            record.clone()
                        };
                        let added = match &projected {
                            Record::Payload(payload) => payload.as_ref().len() as u64,
                            Record::Leaf(_) => 32,
                        };
                        if to >= needed
                            && !entries.is_empty()
                            && bytes.saturating_add(added)
                                > u64::from(self.genesis.params.max_batch_bytes)
                        {
                            break;
                        }
                        bytes = bytes.saturating_add(added);
                        Entry::Record(projected)
                    }
                    Entry::Link(link) => Entry::Link(link.clone()),
                };
                entries.push(item);
                to += 1;
            }
            let cut = cut_limit.min(to);
            if entries.is_empty()
                && cut <= lane.published
                && lane.acked.is_some()
                && floor.0 <= lane.floor
                && publication <= lane.publication
            {
                return None;
            }
            let accept = Accept {
                entries: from..to,
                cut,
                floor,
                publication,
            };
            Some((
                accept,
                KRequest::Accept {
                    b: self.ballot,
                    start: from,
                    entries,
                    cut,
                    floor,
                },
            ))
        }

        fn drive(&mut self) -> Vec<(KeeperId, KRequest<P>)> {
            if self.closed {
                return Vec::new();
            }
            let trim = self
                .waiting
                .values()
                .filter_map(|operation| match operation {
                    Operation::Trim { through } => Some(*through),
                    _ => None,
                })
                .max();
            let publication = self
                .waiting
                .values()
                .filter_map(|operation| match operation {
                    Operation::Publish { round, .. } => Some(*round),
                    _ => None,
                })
                .max()
                .unwrap_or(0);
            let plan: Vec<_> = self
                .lanes
                .iter()
                .filter_map(|(&keeper, lane)| {
                    if lane.flight.is_some() || lane.retry || !lane.promised {
                        return None;
                    }
                    if let Some(through) = trim.filter(|through| {
                        lane.floor <= through.0 && lane.published >= self.published
                    }) {
                        return Some((
                            keeper,
                            Flight::Trim(through),
                            KRequest::Trim {
                                b: self.ballot,
                                through,
                            },
                        ));
                    }
                    self.accept_request(lane, publication)
                        .map(|(accept, request)| (keeper, Flight::Accept(accept), request))
                })
                .collect();
            plan.into_iter()
                .map(|(keeper, flight, request)| {
                    let lane = self.lanes.get_mut(&keeper).unwrap();
                    lane.flight = Some(flight);
                    lane.vote = None;
                    (keeper, request)
                })
                .collect()
        }

        fn reply(&mut self, keeper: KeeperId, reply: Option<KReply<P>>) {
            let issued = self.len();
            let Some(lane) = self.lanes.get_mut(&keeper) else {
                return;
            };
            let Some(flight) = lane.flight.take() else {
                return;
            };
            lane.vote = Some(reply.as_ref().map_or(Vote::Unavailable, Vote::refusal));
            match (flight, reply) {
                (Flight::RefreshPromise, Some(KReply::Promised { cut, floor, .. }))
                    if cut <= issued && floor > self.genesis.base =>
                {
                    lane.promised = true;
                    lane.start = cut;
                    lane.floor = floor.0;
                }
                (Flight::RefreshPromise, _) => {}
                (Flight::Accept(accept), Some(KReply::Accepted { len }))
                    if len >= accept.entries.end =>
                {
                    lane.acked = Some(lane.acked.unwrap_or(0).max(accept.entries.end));
                    lane.published = lane.published.max(accept.cut);
                    lane.floor = lane.floor.max(accept.floor.0);
                    lane.publication = lane.publication.max(accept.publication);
                    lane.vote = Some(Vote::Ok);
                }
                (Flight::Accept(accept), reply) => {
                    if !accept.entries.is_empty()
                        && matches!(reply, None | Some(KReply::Accepted { .. }))
                    {
                        lane.uncertain_until = lane.uncertain_until.max(accept.entries.end);
                    }
                    if matches!(reply, Some(KReply::Fenced { promised })
                        if promised.is_none_or(|b| b.epoch < self.ballot.epoch))
                    {
                        lane.promised = false;
                        lane.vote = Some(Vote::Unavailable);
                    }
                    lane.retry = true;
                }
                (Flight::Trim(through), Some(KReply::Trimmed { floor })) if floor > through => {
                    lane.floor = lane.floor.max(floor.0);
                    lane.vote = Some(Vote::Ok);
                }
                (Flight::Trim(_), _) => lane.retry = true,
            }
        }

        fn outcome(&self, operation: &Operation) -> Option<Result<Success, Failure>> {
            match operation {
                Operation::Append { span, last } => {
                    if ticket_ready(span.end, self.chosen, self.published) {
                        return Some(Ok(Success::Appended(*last)));
                    }
                    let held = self.lanes.values().any(|lane| lane.may_hold(span));
                    let sending = self.lanes.values().any(|lane| lane.sending(span));
                    match blocked(
                        &self.genesis.members,
                        self.ballot,
                        |keeper| self.lanes.get(&keeper).and_then(|lane| lane.vote),
                        false,
                        held,
                        sending,
                    ) {
                        failure @ (Failure::Fenced(_) | Failure::Unauthorized) => {
                            Some(Err(failure))
                        }
                        _ => None,
                    }
                }
                Operation::End { index } => {
                    end_committed_at(*index, self.published).then_some(Ok(Success::Ended))
                }
                Operation::Release { index } => {
                    end_committed_at(*index, self.published).then_some(Ok(Success::Released))
                }
                Operation::Trim { through } => self
                    .quorum_floor(through.0.saturating_add(1))
                    .then_some(Ok(Success::Trimmed)),
                Operation::Publish { cut, round } => (*cut <= self.published
                    && self.majority(|keeper| {
                        self.lanes.get(&keeper).is_some_and(|lane| {
                            lane.publication >= *round && lane.published >= *cut
                        })
                    }))
                .then_some(Ok(Success::Published(self.published_head()))),
            }
        }

        fn finish(&mut self, effects: &mut Vec<Output<P>>) {
            let resolved: Vec<_> = self
                .waiting
                .iter()
                .filter_map(|(&ticket, operation)| {
                    self.outcome(operation).map(|result| (ticket, result))
                })
                .collect();
            for (ticket, result) in resolved {
                let operation = self.waiting.remove(&ticket).unwrap();
                if matches!(operation, Operation::Release { .. }) && result.is_ok() {
                    // The tenure is over: nothing more is sent under it.
                    self.closed = true;
                }
                if let Operation::Append { span, .. } = &operation
                    && matches!(result, Err(Failure::Fenced(_) | Failure::Unauthorized))
                {
                    self.withheld =
                        Some(self.withheld.map_or(span.start, |old| old.min(span.start)));
                    self.closed = true;
                }
                effects.push(resolve(ticket, result));
            }
            if self.closed {
                for (ticket, _) in std::mem::take(&mut self.waiting) {
                    effects.push(resolve(ticket, Err(Failure::Unavailable)));
                }
                // Queued submits after a switch travel in the extension.
                if self.extension.is_none() {
                    for queued in std::mem::take(&mut self.queued) {
                        effects.push(resolve(queued.ticket, Err(Failure::Unavailable)));
                    }
                }
                if let Some(ticket) = self.extending.ticket_mut().and_then(Option::take) {
                    effects.push(resolve(ticket, Err(Failure::Unavailable)));
                }
                self.extending = Extending::Idle;
            }
        }

        fn retire(
            &mut self,
            committed: &[KernelEntry<P>],
            by: Ballot,
            effects: &mut Vec<Output<P>>,
        ) {
            if by.epoch <= self.ballot.epoch {
                return;
            }
            let successor = committed
                .iter()
                .position(|entry| {
                    matches!(entry, Entry::Link(Link {
                    epoch, kind: LinkKind::Seal { proposal, tenure }, ..
                }) if *epoch == by.epoch && *proposal == by.proposal && *tenure == by.tenure)
                })
                .map(|position| position as u64);
            let Some(successor) = successor else {
                return;
            };
            let adopted = self
                .issued
                .iter()
                .zip(committed)
                .take_while(|(old, new)| same_entry(old, new, self.leaf_of))
                .count() as u64;
            for (ticket, operation) in std::mem::take(&mut self.waiting) {
                let result = match operation {
                    Operation::Append { span, last } if span.end <= adopted => {
                        Ok(Success::Appended(last))
                    }
                    Operation::Append { span, .. } if span.start >= successor => {
                        Err(Failure::Fenced(by))
                    }
                    Operation::End { index } if index < adopted => Ok(Success::Ended),
                    Operation::End { index } if index >= successor => Err(Failure::Fenced(by)),
                    Operation::Release { index } if index < adopted => Ok(Success::Released),
                    Operation::Release { index } if index >= successor => {
                        Err(Failure::Fenced(by))
                    }
                    _ => self
                        .outcome(&operation)
                        .unwrap_or(Err(Failure::Unavailable)),
                };
                effects.push(resolve(ticket, result));
            }
            for queued in std::mem::take(&mut self.queued) {
                effects.push(resolve(queued.ticket, Err(Failure::Fenced(by))));
            }
            if let Some(ticket) = self.extending.ticket_mut().and_then(Option::take) {
                effects.push(resolve(ticket, Err(Failure::Fenced(by))));
            }
            self.extending = Extending::Idle;
            self.closed = true;
            self.finish(effects);
        }

        pub(crate) fn advance(&mut self, event: HolderEvent<P>) -> Vec<Output<P>> {
            if self.closed && matches!(event, HolderEvent::Round(_) | HolderEvent::Next(_)) {
                return Vec::new();
            }
            let request = match &event {
                HolderEvent::Submit { ticket, .. } => Some((HolderRequest::Submit, *ticket)),
                HolderEvent::End { ticket, .. } => Some((HolderRequest::End, *ticket)),
                HolderEvent::Release { ticket, .. } => Some((HolderRequest::Release, *ticket)),
                HolderEvent::Trim { ticket, .. } => Some((HolderRequest::Trim, *ticket)),
                HolderEvent::StartExtend { ticket, .. } => {
                    Some((HolderRequest::StartExtend, *ticket))
                }
                _ => None,
            };
            if let Some((_, ticket)) = request
                .filter(|(kind, _)| !admits_request(self.ballot.tenure == Tenure::Custody, *kind))
            {
                return vec![resolve(ticket, Err(Failure::Unauthorized))];
            }
            let mut effects = Vec::new();
            let mut sends = Vec::new();
            let mut next_sends = Vec::new();
            match event {
                HolderEvent::Round(RoundEvent::Reply(keeper, reply)) => {
                    self.reply(keeper, Some(reply))
                }
                HolderEvent::Round(RoundEvent::Expired(keeper)) => self.reply(keeper, None),
                HolderEvent::Round(RoundEvent::Timer) => {
                    for lane in self.lanes.values_mut() {
                        if lane.vote == Some(Vote::Unavailable) {
                            lane.retry = false;
                        }
                    }
                    self.refresh_promises(&mut sends);
                }
                HolderEvent::Round(RoundEvent::Start) | HolderEvent::Next(RoundEvent::Start) => {}
                HolderEvent::Next(RoundEvent::Reply(keeper, reply)) => {
                    self.next_reply(keeper, Some(reply), &mut next_sends)
                }
                HolderEvent::Next(RoundEvent::Expired(keeper)) => {
                    self.next_reply(keeper, None, &mut next_sends)
                }
                HolderEvent::Next(RoundEvent::Timer) => {}
                HolderEvent::Submit {
                    ticket,
                    at,
                    records,
                } => {
                    if self.extending.active() {
                        // Frozen: the shell replays these on the successor.
                        self.queued.push(Queued {
                            ticket,
                            at,
                            records,
                        });
                        return Vec::new();
                    }
                    if let Err(failure) = self.submit(ticket, at, records) {
                        return vec![resolve(ticket, Err(failure))];
                    }
                }
                HolderEvent::End {
                    ticket,
                    size,
                    dispose,
                } => {
                    if let Err(failure) = self.end(ticket, size, dispose) {
                        return vec![resolve(ticket, Err(failure))];
                    }
                }
                HolderEvent::Release { ticket, to } => {
                    if let Err(failure) = self.release(ticket, to) {
                        return vec![resolve(ticket, Err(failure))];
                    }
                }
                HolderEvent::Trim { ticket, through } => {
                    if let Err(failure) = self.trim(ticket, through) {
                        return vec![resolve(ticket, Err(failure))];
                    }
                }
                HolderEvent::Publish { ticket } => {
                    if self.closed {
                        return vec![resolve(ticket, Err(Failure::Unavailable))];
                    }
                    let Some(round) = self.publication.checked_add(1) else {
                        return vec![resolve(ticket, Err(Failure::Unavailable))];
                    };
                    self.publication = round;
                    self.waiting.insert(
                        ticket,
                        Operation::Publish {
                            cut: self.chosen,
                            round,
                        },
                    );
                }
                HolderEvent::StartExtend { ticket, next } => {
                    match self.start_extend(ticket, next) {
                        Ok((id, requests)) => effects.push(Effects::SendTo(id, requests)),
                        Err(failure) => return vec![resolve(ticket, Err(failure))],
                    }
                }
                HolderEvent::Cancel { ticket } => {
                    if self.waiting.remove(&ticket).is_some() {
                        return vec![resolve(ticket, Err(Failure::Unavailable))];
                    }
                    if let Some(position) =
                        self.queued.iter().position(|queued| queued.ticket == ticket)
                    {
                        self.queued.remove(position);
                        return vec![resolve(ticket, Err(Failure::Unavailable))];
                    }
                    if let Some(slot) = self.extending.ticket_mut()
                        && *slot == Some(ticket)
                    {
                        // The extend proceeds; only its caller stops waiting.
                        *slot = None;
                        return vec![resolve(ticket, Err(Failure::Unavailable))];
                    }
                }
                HolderEvent::Retire { committed, by } => {
                    self.retire(&committed, by, &mut effects);
                    return effects;
                }
            }
            if !next_sends.is_empty()
                && let Extending::Joining { id, .. } = &self.extending
            {
                effects.push(Effects::SendTo(*id, next_sends));
            }
            self.update_frontiers();
            self.drive_extend(&mut effects);
            self.finish(&mut effects);
            if self.closed {
                return effects;
            }
            sends.extend(self.drive());
            if !sends.is_empty() {
                effects.insert(0, Effects::Send(sends));
            }
            effects
        }
    }

    fn resolve<P>(ticket: Ticket, result: Result<Success, Failure>) -> Output<P> {
        Effects::Resolve(HolderOutcome { ticket, result })
    }
}
