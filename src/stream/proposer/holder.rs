//! Issuing, choosing, and publishing entries under one sealed ballot.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

/// Each flag records that every ensemble governing that entry has accepted it.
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

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (outgoing && incoming)
))]
pub(crate) fn entry_has_majorities(outgoing: bool, incoming: bool) -> bool {
    outgoing && incoming
}

/// Entries still needed for a fixed choice, publication, or learner target.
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

/// `accepted` is the prefix from the learner's own durable `Accepted` reply.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == match accepted {
        Some(len) => len >= prefix,
        None => false,
    }
))]
pub(crate) fn barrier_ready(accepted: Option<u64>, prefix: u64) -> bool {
    match accepted {
        Some(len) => entries_remaining(prefix, len) == 0,
        None => false,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == if floor >= dispatched { floor } else { dispatched },
))]
pub(crate) fn move_floor(floor: u64, dispatched: u64) -> u64 {
    if floor >= dispatched {
        floor
    } else {
        dispatched
    }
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
    match decision {
        SubmitDecision::Admit => true,
        _ => false,
    }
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

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == if !destination && !(accepted matches Some(end) && end > index) && index < issued {
        index
    } else { issued },
))]
pub(crate) fn learner_first_limit(
    issued: u64,
    index: u64,
    destination: bool,
    accepted: Option<u64>,
) -> u64 {
    if destination || matches!(accepted, Some(end) if end > index) {
        issued
    } else {
        send_limit(issued, Some(index))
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

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (joined && !existing_member && !aborted)
))]
pub(crate) fn promise_learner(joined: bool, existing_member: bool, aborted: bool) -> bool {
    joined && !existing_member && !aborted
}

#[derive(Clone, Copy)]
pub(crate) enum HolderRequest {
    Submit,
    End,
    Trim,
    StartMove,
}

/// Publication and round events maintain an existing ballot. This gate
/// applies to requests that initiate a mutation under that ballot.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (!custody || request is StartMove),
))]
pub(crate) fn admits_request(custody: bool, request: HolderRequest) -> bool {
    !custody || matches!(request, HolderRequest::StartMove)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choice_stops_at_the_first_link_missing_a_majority() {
        let link = entry_has_majorities(true, false);
        assert_eq!(chosen(&[true, link, true]), 1);
        assert_eq!(chosen(&[true, true, true]), 3);
        assert!(!ticket_ready(3, 3, 2));
        assert!(ticket_ready(3, 3, 3));
    }

    #[test]
    fn barrier_requires_an_accepted_reply_through_the_preceding_entry() {
        assert!(!barrier_ready(None, 0));
        assert!(!barrier_ready(Some(4), 5));
        assert!(barrier_ready(Some(5), 5));
    }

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
        KeeperId, Lsn,
        kernel::{
            Ballot, Ensemble, Entry, Genesis, Guard, Link, LinkKind, Member, Tenure, Zone,
            authority::{Prefix, voters},
        },
    };

    use crate::stream::{
        keeper::kernel::{JoinRole, KReply, KRequest, Record},
        proposer::{
            outcome::{Failure, Vote, blocked, end_committed_at, fence_position, has_majority},
            seal::{Effects, RoundEvent},
        },
    };

    use super::{
        HolderRequest, SubmitDecision, admits_request, barrier_ready, chosen, end_may_issue,
        entries_remaining, entry_has_majorities, learner_first_limit, move_floor, promise_learner,
        refusal, send_limit, submit_may_send, ticket_ready,
    };

    pub(crate) type Ticket = u64;
    pub(crate) type KernelEntry<P> = Entry<Record<P>>;
    pub(crate) type LeafOf<P> = fn(&P) -> [u8; 32];
    const COPY_ENTRIES: usize = 128;
    const MAX_RECORDS: usize = 4096;

    /// Compare logical entries even when one copy has trimmed its payload.
    pub(crate) fn same_entry<P: AsRef<[u8]>>(
        left: &KernelEntry<P>,
        right: &KernelEntry<P>,
        leaf_of: LeafOf<P>,
    ) -> bool {
        match (left, right) {
            (Entry::Link(left), Entry::Link(right)) => left == right,
            (Entry::Record(Record::Payload(left)), Entry::Record(Record::Payload(right))) => {
                left.as_ref() == right.as_ref()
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
        Round(RoundEvent<P>),
        Submit {
            ticket: Ticket,
            at: Lsn,
            records: Vec<P>,
        },
        End {
            ticket: Ticket,
            size: Lsn,
        },
        Trim {
            ticket: Ticket,
            through: Lsn,
        },
        Publish {
            ticket: Ticket,
        },
        StartMove {
            ticket: Ticket,
            slot: u8,
            replacement: (Member, Zone),
            roster_at: Lsn,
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
        Trimmed,
        Published(Lsn),
        Moved(Link),
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(crate) struct HolderOutcome {
        pub(crate) ticket: Ticket,
        pub(crate) result: Result<Success, Failure>,
    }

    type Output<P> = Effects<P, HolderOutcome>;

    #[derive(Clone, Copy)]
    pub(crate) struct Promise {
        pub(crate) synced: Option<Ballot>,
        pub(crate) len: u64,
        pub(crate) cut: u64,
        pub(crate) floor: Lsn,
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
        Join,
        Promise,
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

    struct Move {
        ticket: Option<Ticket>,
        link: Link,
        keeper: KeeperId,
        phase: MovePhase,
    }

    #[derive(PartialEq, Eq)]
    enum MovePhase {
        Joining,
        Promising,
        CatchingUp,
        Holding,
        Linked(u64),
    }

    enum Operation {
        Append { span: Range<u64>, last: Lsn },
        End { index: u64 },
        Trim { through: Lsn },
        Publish { cut: u64, round: u64 },
    }

    pub(crate) struct Holder<P> {
        genesis: Genesis,
        ballot: Ballot,
        guard: Guard,
        issued: Vec<KernelEntry<P>>,
        prefix: Prefix,
        records: Vec<u64>,
        moves: Vec<(u64, Vec<Ensemble>)>,
        first_own_lsn: Lsn,
        floor: Lsn,
        dispatched_trim_floor: Lsn,
        seal_cut: u64,
        chosen: u64,
        published: u64,
        publication: u64,
        lanes: BTreeMap<KeeperId, Lane>,
        waiting: BTreeMap<Ticket, Operation>,
        moving: Option<Move>,
        withheld: Option<u64>,
        closed: bool,
        leaf_of: LeafOf<P>,
    }

    impl<P: AsRef<[u8]> + Clone> Holder<P> {
        pub(crate) fn install(
            genesis: Genesis,
            ballot: Ballot,
            guard: Guard,
            seed: Vec<KernelEntry<P>>,
            inherited: u64,
            floor: Lsn,
            promises: impl IntoIterator<Item = (KeeperId, Promise)>,
            leaf_of: LeafOf<P>,
        ) -> Option<Self> {
            let mut holder = Self {
                prefix: Prefix::from_genesis(&genesis),
                genesis,
                ballot,
                guard,
                issued: Vec::new(),
                records: Vec::new(),
                moves: Vec::new(),
                first_own_lsn: Lsn(0),
                floor,
                dispatched_trim_floor: floor,
                seal_cut: 0,
                chosen: inherited,
                published: inherited,
                publication: 0,
                lanes: promises
                    .into_iter()
                    .map(|(keeper, promise)| (keeper, Lane::promised(promise)))
                    .collect(),
                waiting: BTreeMap::new(),
                moving: None,
                withheld: None,
                closed: false,
                leaf_of,
            };
            for entry in seed {
                if !holder.issue(entry) {
                    return None;
                }
            }
            holder.first_own_lsn = Lsn(holder.prefix.head.0.checked_add(1)?);
            holder.seal_cut = holder.len();
            let has_floor = holder.head_at(inherited).0 >= floor.0.checked_sub(1)?;
            (inherited <= holder.len() && has_floor).then_some(holder)
        }

        pub(crate) fn ballot(&self) -> Ballot {
            self.ballot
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

        pub(crate) fn committed_end(&self) -> Option<Lsn> {
            let size = self.prefix.ended?;
            self.issued
                .get(..self.published as usize)?
                .iter()
                .any(|entry| {
                    matches!(
                        entry,
                        Entry::Link(Link {
                            kind: LinkKind::End,
                            ..
                        })
                    )
                })
                .then_some(size)
        }

        pub(crate) fn ensemble(&self) -> &Ensemble {
            &self.prefix.ensemble
        }

        pub(crate) fn has_pending_send(&self) -> bool {
            self.lanes.values().any(|lane| lane.flight.is_some())
        }

        pub(in crate::stream::proposer) fn installation_refusal(&self) -> Failure {
            blocked(
                &self.prefix.ensemble,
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

        fn head_at(&self, cut: u64) -> Lsn {
            Lsn(self.records.partition_point(|index| *index < cut) as u64)
        }

        fn floor_cut(&self, floor: Lsn) -> u64 {
            floor
                .0
                .checked_sub(2)
                .map_or(0, |record| self.records[record as usize] + 1)
        }

        fn issue(&mut self, entry: KernelEntry<P>) -> bool {
            let index = self.len();
            match &entry {
                Entry::Record(_) if self.prefix.push_record() => self.records.push(index),
                Entry::Link(link) if self.prefix.push_link(link) => {}
                _ => return false,
            }
            let changes_ensemble = matches!(
                entry,
                Entry::Link(Link {
                    kind: LinkKind::Reconfigure { .. },
                    ..
                })
            );
            self.issued.push(entry);
            if changes_ensemble {
                self.moves
                    .push((index, voters(&self.genesis, &self.issued, index)));
            }
            true
        }

        /// Reconfiguration positions cache the shared authority rule. Record
        /// positions use the last incoming ensemble, or the genesis ensemble.
        fn voters(&self, index: u64) -> &[Ensemble] {
            let slot = self
                .moves
                .partition_point(|(position, _)| *position < index);
            if let Some((_, groups)) = self
                .moves
                .get(slot)
                .filter(|(position, _)| *position == index)
            {
                return groups;
            }
            let previous = slot.checked_sub(1).and_then(|pos| self.moves.get(pos));
            let ensemble = previous
                .and_then(|(_, groups)| groups.last())
                .unwrap_or(&self.genesis.members);
            std::slice::from_ref(ensemble)
        }

        fn majorities(&self, index: u64, voted: impl Fn(KeeperId) -> bool) -> bool {
            let groups = self.voters(index);
            entry_has_majorities(
                has_majority(&groups[0], &voted),
                groups[1..].iter().all(|e| has_majority(e, &voted)),
            )
        }

        fn frontier(&self, low: u64, high: u64, covered: impl Fn(KeeperId, u64) -> bool) -> u64 {
            let mut through = low;
            while through < high {
                let stop = through.saturating_add(COPY_ENTRIES as u64).min(high);
                let votes: Vec<_> = (through..stop)
                    .map(|index| self.majorities(index, |keeper| covered(keeper, index + 1)))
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
            let ensemble = &self.voters(self.published)[0];
            let head = self.published_head().0;
            if let Some(floor) = ensemble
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
            has_majority(&self.voters(self.published)[0], |keeper| {
                self.lanes
                    .get(&keeper)
                    .is_some_and(|lane| lane.floor >= floor)
            })
        }

        fn retained_bytes(&self, head: Lsn) -> u64 {
            let first = self.floor.0.saturating_sub(1).min(head.0) as usize;
            self.records[first..head.0 as usize]
                .iter()
                .fold(0, |total: u64, index| {
                    let charge = match &self.issued[*index as usize] {
                        Entry::Record(Record::Payload(bytes)) => bytes.as_ref().len() as u64,
                        _ => 0,
                    };
                    total.saturating_add(charge)
                })
        }

        fn holding(&self) -> bool {
            self.moving
                .as_ref()
                .is_some_and(|movement| movement.phase == MovePhase::Holding)
        }

        fn submit(&mut self, ticket: Ticket, at: Lsn, records: Vec<P>) -> Result<(), Failure> {
            if self.closed || self.holding() {
                return Err(Failure::Unavailable);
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
            if at.0 == 0 || count == 0 {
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
            let conflict = at.0 > head.0 + 1 || (overlap > 0 && (at < self.first_own_lsn
                || records[..overlap].iter().enumerate().any(|(offset, asked)| {
                    let index = self.records[at.0 as usize - 1 + offset];
                    !matches!(&self.issued[index as usize], Entry::Record(Record::Payload(bytes))
                        if bytes.as_ref() == asked.as_ref())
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
                if let Some(size) = self.prefix.ended {
                    return Err(self
                        .committed_end()
                        .map_or(Failure::Unavailable, |_| Failure::Ended { size }));
                }
                for payload in records.into_iter().skip(overlap) {
                    let issued = self.issue(Entry::Record(Record::Payload(payload)));
                    debug_assert!(issued);
                }
            }
            let span = self.records[at.0 as usize - 1]..self.records[last as usize - 1] + 1;
            self.waiting.insert(
                ticket,
                Operation::Append {
                    span,
                    last: Lsn(last),
                },
            );
            Ok(())
        }

        fn end(&mut self, ticket: Ticket, size: Lsn) -> Result<(), Failure> {
            if self.closed || self.holding() {
                return Err(Failure::Unavailable);
            }
            if let Some(index) = self.issued.iter().position(|entry| {
                matches!(
                    entry,
                    Entry::Link(Link {
                        kind: LinkKind::End,
                        ..
                    })
                )
            }) {
                let index = index as u64;
                if self.prefix.ended == Some(size) {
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
            if !self.installed()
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
                kind: LinkKind::End,
            };
            if !self.issue(Entry::Link(link)) {
                return Err(Failure::Unavailable);
            }
            self.waiting.insert(ticket, Operation::End { index });
            Ok(())
        }

        fn trim(&mut self, ticket: Ticket, through: Lsn) -> Result<(), Failure> {
            if self.closed {
                return Err(Failure::Unavailable);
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
            self.waiting.insert(ticket, Operation::Trim { through });
            Ok(())
        }

        fn start_move(
            &mut self,
            ticket: Ticket,
            slot: u8,
            (member, zone): (Member, Zone),
            roster_at: Lsn,
        ) -> Result<Option<KRequest<P>>, Failure> {
            let keeper = member.keeper;
            let rotates = self
                .prefix
                .ensemble
                .get(usize::from(slot))
                .is_some_and(|(member, _)| member.keeper == keeper);
            let link = Link {
                at: self.prefix.head,
                epoch: self.ballot.epoch,
                kind: LinkKind::Reconfigure {
                    slot,
                    member,
                    zone,
                    roster_at,
                },
            };
            let mut trial = self.prefix.clone();
            if self.closed
                || self.moving.is_some()
                || !trial.push_link(&link)
                || !rotates
                    && self
                        .prefix
                        .ensemble
                        .iter()
                        .any(|(member, _)| member.keeper == keeper)
            {
                return Err(Failure::Unavailable);
            }
            let lane = self.lanes.entry(keeper).or_default();
            if lane.flight.is_some() || (rotates && !lane.promised) {
                return Err(Failure::Unavailable);
            }
            lane.vote = None;
            lane.retry = false;
            let phase = if rotates {
                MovePhase::CatchingUp
            } else {
                lane.flight = Some(Flight::Join);
                MovePhase::Joining
            };
            self.moving = Some(Move {
                ticket: Some(ticket),
                link,
                keeper,
                phase,
            });
            Ok((!rotates).then(|| KRequest::Join {
                genesis: self.genesis.clone(),
                role: JoinRole::Learn,
            }))
        }

        fn drive_move(&mut self) {
            let Some(mut movement) = self.moving.take() else {
                return;
            };
            let lane = &self.lanes[&movement.keeper];
            let acked = lane.acked;
            if movement.phase == MovePhase::CatchingUp
                && entries_remaining(self.len(), acked.unwrap_or(0)) <= COPY_ENTRIES as u64
            {
                movement.phase = MovePhase::Holding;
            }
            if movement.phase == MovePhase::Holding
                && barrier_ready(acked, self.len())
                && lane.floor >= move_floor(self.floor.0, self.dispatched_trim_floor.0)
                && lane.vote == Some(Vote::Ok)
            {
                let index = self.len();
                movement.link.at = self.prefix.head;
                if self.issue(Entry::Link(movement.link.clone())) {
                    movement.phase = MovePhase::Linked(index);
                }
            }
            self.moving = Some(movement);
        }

        fn participating(&self, keeper: KeeperId) -> bool {
            let names =
                |ensemble: &Ensemble| ensemble.iter().any(|(member, _)| member.keeper == keeper);
            names(&self.prefix.ensemble)
                || names(&self.voters(self.published)[0])
                || self
                    .moves
                    .iter()
                    .any(|(index, groups)| *index >= self.published && groups.iter().any(names))
                || self
                    .moving
                    .as_ref()
                    .is_some_and(|movement| movement.keeper == keeper)
        }

        /// A live member can return after missing the seal's promise round.
        /// Maintenance retries the open ballot outside the move protocol.
        fn refresh_promises(&mut self, sends: &mut Vec<(KeeperId, KRequest<P>)>) {
            if self.moving.is_some() || (self.waiting.is_empty() && self.published == self.len()) {
                return;
            }
            for (member, _) in &self.prefix.ensemble {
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
                    KRequest::Promise {
                        b: self.ballot,
                        guard: self.guard,
                    },
                ));
            }
        }

        fn accept_request(
            &self,
            keeper: KeeperId,
            lane: &Lane,
            publication: u64,
            barrier: bool,
        ) -> Option<(Accept, KRequest<P>)> {
            let from = lane.acked.unwrap_or(lane.start);
            let mut ceiling = send_limit(self.len(), self.withheld);
            if let Some(Move {
                keeper: destination,
                phase: MovePhase::Linked(index),
                ..
            }) = &self.moving
            {
                ceiling = learner_first_limit(
                    ceiling,
                    *index,
                    keeper == *destination,
                    self.lanes[destination].acked,
                );
            }
            let floor = if self.moving.is_some() {
                Lsn(move_floor(self.floor.0, self.dispatched_trim_floor.0))
            } else {
                self.floor
            };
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
                && !barrier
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
            self.drive_move();
            // A move carries every floor that an already dispatched Trim
            // can still establish, even if its caller canceled or timed out.
            let trim = self
                .waiting
                .values()
                .filter(|_| self.moving.is_none())
                .filter_map(|operation| match operation {
                    Operation::Trim { through } => Some(*through),
                    _ => None,
                })
                .max();
            let governing = &self.voters(self.published)[0];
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
                    if lane.flight.is_some()
                        || lane.retry
                        || !lane.promised
                        || !self.participating(keeper)
                    {
                        return None;
                    }
                    if let Some(through) = trim.filter(|through| {
                        lane.floor <= through.0
                            && lane.published >= self.published
                            && governing.iter().any(|(member, _)| member.keeper == keeper)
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
                    let barrier = lane.vote != Some(Vote::Ok)
                        && self.moving.as_ref().is_some_and(|movement| {
                            movement.keeper == keeper
                                && matches!(
                                    movement.phase,
                                    MovePhase::CatchingUp | MovePhase::Holding
                                )
                        });
                    self.accept_request(keeper, lane, publication, barrier)
                        .map(|(accept, request)| (keeper, Flight::Accept(accept), request))
                })
                .collect();
            plan.into_iter()
                .map(|(keeper, flight, request)| {
                    if let Flight::Trim(through) = flight {
                        self.dispatched_trim_floor = self
                            .dispatched_trim_floor
                            .max(Lsn(through.0.saturating_add(1)));
                    }
                    let lane = self.lanes.get_mut(&keeper).unwrap();
                    lane.flight = Some(flight);
                    lane.vote = None;
                    (keeper, request)
                })
                .collect()
        }

        fn reply(
            &mut self,
            keeper: KeeperId,
            reply: Option<KReply<P>>,
            sends: &mut Vec<(KeeperId, KRequest<P>)>,
            effects: &mut Vec<Output<P>>,
        ) {
            let existing_member = self
                .prefix
                .ensemble
                .iter()
                .any(|(member, _)| member.keeper == keeper);
            let issued = self.len();
            let Some(lane) = self.lanes.get_mut(&keeper) else {
                return;
            };
            let Some(flight) = lane.flight.take() else {
                return;
            };
            lane.vote = Some(reply.as_ref().map_or(Vote::Unavailable, Vote::refusal));
            let mut abort = false;
            match (flight, reply) {
                (Flight::Join, Some(KReply::Joined))
                    if promise_learner(true, existing_member, self.closed) =>
                {
                    if let Some(movement) = self
                        .moving
                        .as_mut()
                        .filter(|movement| movement.keeper == keeper)
                    {
                        movement.phase = MovePhase::Promising;
                        lane.flight = Some(Flight::Promise);
                        sends.push((
                            keeper,
                            KRequest::Promise {
                                b: self.ballot,
                                guard: Guard::None,
                            },
                        ));
                    }
                }
                (Flight::Promise, Some(KReply::Promised { cut, floor, .. })) => {
                    if let Some(movement) = self
                        .moving
                        .as_mut()
                        .filter(|movement| movement.keeper == keeper)
                    {
                        movement.phase = MovePhase::CatchingUp;
                        lane.promised = true;
                        lane.start = cut;
                        lane.floor = floor.0;
                    }
                }
                (Flight::RefreshPromise, Some(KReply::Promised { cut, floor, .. }))
                    if cut <= issued && floor.0 > 0 =>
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
                    abort = true;
                }
                (Flight::Trim(through), Some(KReply::Trimmed { floor })) if floor > through => {
                    lane.floor = lane.floor.max(floor.0);
                    lane.vote = Some(Vote::Ok);
                }
                (Flight::Trim(_), _) => lane.retry = true,
                _ => abort = true,
            }
            if abort
                && self.moving.as_ref().is_some_and(|movement| {
                    movement.keeper == keeper && !matches!(movement.phase, MovePhase::Linked(_))
                })
            {
                let movement = self.moving.take().unwrap();
                if let Some(ticket) = movement.ticket {
                    effects.push(resolve(ticket, Err(Failure::Unavailable)));
                }
            }
        }

        fn outcome(&self, operation: &Operation) -> Option<Result<Success, Failure>> {
            match operation {
                Operation::Append { span, last } => {
                    // Publication has already checked each entry against
                    // its own voters, including both sides of any move link.
                    if ticket_ready(span.end, self.chosen, self.published) {
                        return Some(Ok(Success::Appended(*last)));
                    }
                    let ensemble = &self.voters(fence_position(span.start, span.end - 1))[0];
                    let held = self.lanes.values().any(|lane| lane.may_hold(span));
                    let sending = self.lanes.values().any(|lane| lane.sending(span));
                    match blocked(
                        ensemble,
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
                Operation::Trim { through } => self
                    .quorum_floor(through.0.saturating_add(1))
                    .then_some(Ok(Success::Trimmed)),
                Operation::Publish { cut, round } => {
                    let ensemble = &self.voters(self.published)[0];
                    (*cut <= self.published
                        && has_majority(ensemble, |keeper| {
                            self.lanes.get(&keeper).is_some_and(|lane| {
                                lane.publication >= *round && lane.published >= *cut
                            })
                        }))
                    .then_some(Ok(Success::Published(self.published_head())))
                }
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
                if let Operation::Append { span, .. } = &operation {
                    if matches!(result, Err(Failure::Fenced(_) | Failure::Unauthorized)) {
                        self.withheld =
                            Some(self.withheld.map_or(span.start, |old| old.min(span.start)));
                        self.closed = true;
                    }
                }
                effects.push(resolve(ticket, result));
            }
            if self.moving.as_ref().is_some_and(|movement| matches!(movement.phase, MovePhase::Linked(index) if index < self.published)) {
                let movement = self.moving.take().unwrap();
                if let Some(ticket) = movement.ticket {
                    effects.push(resolve(ticket, Ok(Success::Moved(movement.link))));
                }
            }
            if self.closed {
                for (ticket, _) in std::mem::take(&mut self.waiting) {
                    effects.push(resolve(ticket, Err(Failure::Unavailable)));
                }
                if let Some(movement) = self.moving.take() {
                    if let Some(ticket) = movement.ticket {
                        effects.push(resolve(ticket, Err(Failure::Unavailable)));
                    }
                }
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
                    _ => self
                        .outcome(&operation)
                        .unwrap_or(Err(Failure::Unavailable)),
                };
                effects.push(resolve(ticket, result));
            }
            self.closed = true;
            self.finish(effects);
        }

        pub(crate) fn advance(&mut self, event: HolderEvent<P>) -> Vec<Output<P>> {
            if self.closed && matches!(event, HolderEvent::Round(_)) {
                return Vec::new();
            }
            let request = match &event {
                HolderEvent::Submit { ticket, .. } => Some((HolderRequest::Submit, *ticket)),
                HolderEvent::End { ticket, .. } => Some((HolderRequest::End, *ticket)),
                HolderEvent::Trim { ticket, .. } => Some((HolderRequest::Trim, *ticket)),
                HolderEvent::StartMove { ticket, .. } => Some((HolderRequest::StartMove, *ticket)),
                _ => None,
            };
            if let Some((_, ticket)) = request
                .filter(|(kind, _)| !admits_request(self.ballot.tenure == Tenure::Custody, *kind))
            {
                return vec![resolve(ticket, Err(Failure::Unauthorized))];
            }
            let mut effects = Vec::new();
            let mut sends = Vec::new();
            match event {
                HolderEvent::Round(RoundEvent::Reply(keeper, reply)) => {
                    self.reply(keeper, Some(reply), &mut sends, &mut effects)
                }
                HolderEvent::Round(RoundEvent::Expired(keeper)) => {
                    self.reply(keeper, None, &mut sends, &mut effects)
                }
                HolderEvent::Round(RoundEvent::Timer) => {
                    for lane in self.lanes.values_mut() {
                        if lane.vote == Some(Vote::Unavailable) {
                            lane.retry = false;
                        }
                    }
                    self.refresh_promises(&mut sends);
                }
                HolderEvent::Round(RoundEvent::Start) => {}
                HolderEvent::Submit {
                    ticket,
                    at,
                    records,
                } => {
                    if let Err(failure) = self.submit(ticket, at, records) {
                        return vec![resolve(ticket, Err(failure))];
                    }
                }
                HolderEvent::End { ticket, size } => {
                    if let Err(failure) = self.end(ticket, size) {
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
                HolderEvent::StartMove {
                    ticket,
                    slot,
                    replacement,
                    roster_at,
                } => {
                    let keeper = replacement.0.keeper;
                    match self.start_move(ticket, slot, replacement, roster_at) {
                        Ok(Some(request)) => sends.push((keeper, request)),
                        Ok(None) => {}
                        Err(failure) => return vec![resolve(ticket, Err(failure))],
                    }
                }
                HolderEvent::Cancel { ticket } => {
                    if self.waiting.remove(&ticket).is_some() {
                        return vec![resolve(ticket, Err(Failure::Unavailable))];
                    }
                    if let Some(movement) = self
                        .moving
                        .as_mut()
                        .filter(|movement| movement.ticket == Some(ticket))
                    {
                        if matches!(movement.phase, MovePhase::Linked(_)) {
                            movement.ticket = None;
                        } else {
                            self.moving.take();
                        }
                        return vec![resolve(ticket, Err(Failure::Unavailable))];
                    }
                }
                HolderEvent::Retire { committed, by } => {
                    self.retire(&committed, by, &mut effects);
                    return effects;
                }
            }
            self.update_frontiers();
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

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::stream::proposer::seal::machine_tests::{ballot, genesis, member};

        #[test]
        fn custody_rejects_mutations_other_than_start_move() {
            let b = Ballot {
                tenure: Tenure::Custody,
                ..ballot(1)
            };
            let seal = Link {
                epoch: b.epoch,
                at: Lsn(0),
                kind: LinkKind::Seal {
                    proposal: b.proposal,
                    tenure: b.tenure,
                },
            };
            let mut holder = Holder::install(
                genesis(),
                b,
                Guard::None,
                vec![Entry::Link(seal)],
                1,
                Lsn(1),
                [],
                |bytes: &[u8; 1]| [bytes[0]; 32],
            )
            .unwrap();
            for event in [
                HolderEvent::Submit {
                    ticket: 1,
                    at: Lsn(1),
                    records: vec![[7]],
                },
                HolderEvent::End {
                    ticket: 1,
                    size: Lsn(0),
                },
                HolderEvent::Trim {
                    ticket: 1,
                    through: Lsn(0),
                },
            ] {
                assert!(matches!(
                    holder.advance(event).as_slice(),
                    [Effects::Resolve(HolderOutcome {
                        ticket: 1,
                        result: Err(Failure::Unauthorized)
                    })]
                ));
            }
            assert!(matches!(
                holder.advance(HolderEvent::StartMove {
                    ticket: 2, slot: 2, replacement: member(4), roster_at: Lsn(1),
                }).as_slice(),
                [Effects::Send(batch)] if matches!(batch.as_slice(),
                    [(KeeperId(4), KRequest::Join { role: JoinRole::Learn, .. })])
            ));
        }

        #[test]
        fn a_learner_copy_carries_the_floor_past_the_normal_page() {
            let b = ballot(1);
            let seal = Link {
                epoch: b.epoch,
                at: Lsn(0),
                kind: LinkKind::Seal {
                    proposal: b.proposal,
                    tenure: b.tenure,
                },
            };
            let mut holder = Holder::install(
                genesis(),
                b,
                Guard::None,
                vec![Entry::Link(seal)],
                0,
                Lsn(1),
                [],
                |bytes: &[u8; 1]| [bytes[0]; 32],
            )
            .unwrap();
            for _ in 0..COPY_ENTRIES + 1 {
                assert!(holder.issue(Entry::Record(Record::Payload([7]))));
            }
            let chosen = holder.len();
            holder.chosen = chosen;
            holder.published = chosen;
            holder.floor = Lsn(COPY_ENTRIES as u64 + 2);
            let (_, request) = holder
                .accept_request(KeeperId(4), &Lane::default(), 0, true)
                .unwrap();
            assert!(
                matches!(request, KRequest::Accept { start: 0, entries, cut, floor, .. }
                if cut == chosen && floor == holder.floor && entries.len() as u64 == chosen
                && entries[1..].iter().all(|entry| matches!(entry, Entry::Record(Record::Leaf(_)))))
            );
        }

        #[test]
        fn a_move_carries_a_canceled_trim_before_its_replies_arrive() {
            let b = ballot(1);
            let seal = Link {
                epoch: b.epoch,
                at: Lsn(0),
                kind: LinkKind::Seal {
                    proposal: b.proposal,
                    tenure: b.tenure,
                },
            };
            let mut holder = Holder::install(
                genesis(),
                b,
                Guard::None,
                vec![
                    Entry::Link(seal),
                    Entry::Record(Record::Payload([7])),
                    Entry::Record(Record::Payload([8])),
                ],
                3,
                Lsn(1),
                [],
                |bytes: &[u8; 1]| [bytes[0]; 32],
            )
            .unwrap();
            for id in 1..=3 {
                holder.lanes.insert(
                    KeeperId(id),
                    Lane {
                        acked: Some(3),
                        published: 3,
                        floor: 1,
                        vote: Some(Vote::Ok),
                        promised: true,
                        ..Lane::default()
                    },
                );
            }
            assert!(matches!(
                holder.advance(HolderEvent::Trim { ticket: 1, through: Lsn(1) }).as_slice(),
                [Effects::Send(batch)] if batch.len() == 3 && batch.iter().all(|(_, request)|
                    matches!(request, KRequest::Trim { through: Lsn(1), .. }))
            ));
            holder.advance(HolderEvent::Cancel { ticket: 1 });
            let learner = KeeperId(4);
            holder.advance(HolderEvent::StartMove {
                ticket: 2,
                slot: 2,
                replacement: member(4),
                roster_at: Lsn(1),
            });
            assert!(
                holder
                    .advance(HolderEvent::Trim {
                        ticket: 3,
                        through: Lsn(2)
                    })
                    .is_empty()
            );
            holder.advance(HolderEvent::Round(RoundEvent::Reply(
                learner,
                KReply::Joined,
            )));
            let copy = holder.advance(HolderEvent::Round(RoundEvent::Reply(
                learner,
                KReply::Promised {
                    synced: None,
                    len: 0,
                    cut: 0,
                    floor: Lsn(1),
                },
            )));
            assert_eq!(holder.floor(), Lsn(1));
            let [Effects::Send(batch)] = copy.as_slice() else {
                panic!("expected a learner copy")
            };
            assert!(matches!(batch.as_slice(),
                [(id, KRequest::Accept { floor: Lsn(2), cut: 3, entries, .. })] if *id == learner
                    && matches!(entries.get(1), Some(Entry::Record(Record::Leaf(_))))));
            for id in 1..=2 {
                let effects = holder.advance(HolderEvent::Round(RoundEvent::Reply(
                    KeeperId(id),
                    KReply::Trimmed { floor: Lsn(2) },
                )));
                assert!(effects.is_empty());
            }
            assert_eq!(holder.floor(), Lsn(2));
            let linked = holder.advance(HolderEvent::Round(RoundEvent::Reply(
                learner,
                KReply::Accepted { len: 3 },
            )));
            let [Effects::Send(batch)] = linked.as_slice() else {
                panic!("expected a learner link")
            };
            assert!(matches!(batch.as_slice(),
                [(id, KRequest::Accept { floor: Lsn(2), entries, .. })] if *id == learner
                    && matches!(entries.as_slice(), [Entry::Link(Link { kind: LinkKind::Reconfigure { .. }, .. })])));
        }
    }
}
