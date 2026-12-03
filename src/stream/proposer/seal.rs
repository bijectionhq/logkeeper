//! Electing a prefix and installing a seal.

use journal_history::{
    Lsn,
    kernel::{Ballot, Entry, Link, LinkKind},
};

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq))]
pub(crate) enum ElectionPhase {
    Promise,
    Fetch,
    Install,
}

/// Each flag corresponds to a required ensemble, starting with the known one.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (ensembles@.len() > 0 && forall|i: int|
        0 <= i < ensembles@.len() ==> #[trigger] ensembles@[i]),
))]
pub(crate) fn promises_cover(ensembles: &[bool]) -> bool {
    if ensembles.is_empty() {
        return false;
    }
    let mut index = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant index <= ensembles@.len(),
            ensembles@.len() > 0,
            forall|i: int| 0 <= i < index ==> #[trigger] ensembles@[i],
        decreases ensembles@.len() - index,
    ))]
    while index < ensembles.len() {
        if !ensembles[index] {
            return false;
        }
        index += 1;
    }
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (
        if !quorate { ElectionPhase::Promise }
        else if !fetched { ElectionPhase::Fetch }
        else { ElectionPhase::Install }
    ),
))]
pub(crate) fn phase_next(quorate: bool, fetched: bool) -> ElectionPhase {
    if !quorate {
        ElectionPhase::Promise
    } else if !fetched {
        ElectionPhase::Fetch
    } else {
        ElectionPhase::Install
    }
}

type HistoryRank = (Option<u64>, u64);

#[cfg(verus_keep_ghost)]
verus! {
pub open spec fn rank_le(left: HistoryRank, right: HistoryRank) -> bool {
    match (left.0, right.0) {
        (None, Some(_)) => true,
        (Some(_), None) => false,
        (None, None) => left.1 <= right.1,
        (Some(l), Some(r)) => l < r || l == r && left.1 <= right.1,
    }
}

proof fn rank_transitive(left: HistoryRank, middle: HistoryRank, right: HistoryRank)
    requires rank_le(left, middle), rank_le(middle, right),
    ensures rank_le(left, right),
{}

proof fn rank_total(left: HistoryRank, right: HistoryRank)
    ensures rank_le(left, right) || rank_le(right, left),
{}
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == rank_le(left, right)))]
fn rank_at_most(left: HistoryRank, right: HistoryRank) -> bool {
    match (left.0, right.0) {
        (None, Some(_)) => true,
        (Some(_), None) => false,
        (None, None) => left.1 <= right.1,
        (Some(l), Some(r)) => l < r || l == r && left.1 <= right.1,
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out.is_none() <==> copies@.len() == 0,
    out matches Some(winner) ==> winner < copies@.len() && forall|i: int|
        0 <= i < copies@.len() ==> rank_le(copies@[i].0, copies@[winner as int].0),
))]
pub(crate) fn winner_index<T>(copies: &[(HistoryRank, T)]) -> Option<usize> {
    if copies.is_empty() {
        return None;
    }
    let mut winner = 0;
    let mut index = 1;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant winner < index <= copies@.len(),
            forall|i: int| 0 <= i < index ==> rank_le(copies@[i].0, copies@[winner as int].0),
        decreases copies@.len() - index,
    ))]
    while index < copies.len() {
        if rank_at_most(copies[winner].0, copies[index].0) {
            #[cfg(verus_keep_ghost)]
            proof! {
                assert forall|i: int| 0 <= i < index implies
                    rank_le(copies@[i].0, copies@[index as int].0) by {
                    rank_transitive(copies@[i].0, copies@[winner as int].0, copies@[index as int].0);
                }
            }
            winner = index;
        } else {
            #[cfg(verus_keep_ghost)]
            proof! {
                rank_total(copies@[index as int].0, copies@[winner as int].0);
            }
        }
        index += 1;
    }
    Some(winner)
}

/// Build the seal at the record head obtained by replaying the adopted entries.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (Link {
        at: adopted_head,
        epoch: ballot.epoch,
        kind: LinkKind::Seal { proposal: ballot.proposal, tenure: ballot.tenure },
    }),
))]
pub(crate) fn seal_link(adopted_head: Lsn, ballot: Ballot) -> Link {
    Link {
        at: adopted_head,
        epoch: ballot.epoch,
        kind: LinkKind::Seal {
            proposal: ballot.proposal,
            tenure: ballot.tenure,
        },
    }
}

/// The caller checks the link against the adopted prefix before appending it.
#[cfg_attr(verus_keep_ghost, verus_spec(
    ensures final(adopted)@ == old(adopted)@.push(Entry::Link(seal)),
))]
pub(crate) fn append_seal<T>(adopted: &mut Vec<Entry<T>>, seal: Link) {
    adopted.push(Entry::Link(seal));
}

/// Definitive election refusals are safe only before any `Accept` is sent.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == !accept_sent))]
pub(crate) fn may_report_refusal(accept_sent: bool) -> bool {
    !accept_sent
}

#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, Eq, PartialEq))]
pub(crate) enum SealRoute {
    Retired,
    Publish,
    Elect,
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (
        if retired { SealRoute::Retired }
        else if owns_ballot { SealRoute::Publish }
        else { SealRoute::Elect }
    ),
))]
pub(crate) fn seal_route(retired: bool, owns_ballot: bool) -> SealRoute {
    if retired {
        SealRoute::Retired
    } else if owns_ballot {
        SealRoute::Publish
    } else {
        SealRoute::Elect
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn election_must_cover_every_named_ensemble_before_installing() {
        assert_eq!(
            phase_next(promises_cover(&[]), true),
            ElectionPhase::Promise
        );
        assert_eq!(
            phase_next(promises_cover(&[true, false]), true),
            ElectionPhase::Promise,
        );
        assert_eq!(
            phase_next(promises_cover(&[true, true]), false),
            ElectionPhase::Fetch
        );
        assert_eq!(
            phase_next(promises_cover(&[true, true]), true),
            ElectionPhase::Install
        );
        assert!(!may_report_refusal(true));
    }

    #[test]
    fn own_reseal_routes_to_publication_and_retired_ballots_cannot_elect() {
        assert_eq!(seal_route(false, true), SealRoute::Publish);
        assert_eq!(seal_route(true, false), SealRoute::Retired);
        assert_eq!(seal_route(false, false), SealRoute::Elect);
    }
}

#[cfg(not(verus_keep_ghost))]
pub(crate) use machine::*;

#[cfg(not(verus_keep_ghost))]
mod machine {
    use std::collections::{BTreeMap, HashMap};

    use journal_history::{
        KeeperId, LinkIndex, Lsn, StreamId,
        kernel::{
            Ballot, Entry, Genesis, Guard, Link, LinkKind, Tenure,
            authority::{Prefix, rank},
        },
    };

    use crate::stream::{
        keeper::kernel::{KReply, KRequest, Record},
        proposer::{
            holder::{Holder, HolderEvent, KernelEntry, LeafOf, Promise, same_entry},
            outcome::{Failure, Vote, blocked, has_majority, missing_majority},
        },
    };

    use super::{
        ElectionPhase, SealRoute, append_seal, may_report_refusal, phase_next, promises_cover,
        seal_link, seal_route, winner_index,
    };

    /// One segment as the shell knows it: its genesis (self-certifying by its
    /// id) and the links it already knows committed there, possibly none.
    #[derive(Clone)]
    pub(crate) struct Known {
        pub(crate) genesis: Genesis,
        pub(crate) id: StreamId,
        pub(crate) links: Vec<Link>,
    }

    impl Known {
        pub(crate) fn new(genesis: Genesis, id: StreamId) -> Self {
            Self {
                genesis,
                id,
                links: Vec::new(),
            }
        }

        pub(crate) fn base(&self) -> Lsn {
            self.genesis.base
        }

        pub(crate) fn after_link(&self) -> LinkIndex {
            LinkIndex(self.links.len() as u64)
        }

        /// The entry index just after the last known committed link.
        pub(crate) fn cut(&self) -> u64 {
            self.links.last().map_or(0, |link| {
                link.at
                    .0
                    .saturating_sub(self.genesis.base.0)
                    .saturating_add(self.links.len() as u64)
            })
        }

        pub(crate) fn excluding_seal(&self, requested: Ballot) -> Option<(u64, Tenure)> {
            self.links.iter().rev().find_map(|link| match link.kind {
                LinkKind::Seal { proposal, tenure }
                    if requested.epoch < link.epoch
                        || (requested.epoch == link.epoch
                            && (requested.proposal != proposal || requested.tenure != tenure)) =>
                {
                    Some((link.epoch, tenure))
                }
                _ => None,
            })
        }

    }

    /// Reply and expiry events belong to the keeper's currently outstanding
    /// request. The driver discards events for superseded request tickets.
    pub(crate) enum RoundEvent<P> {
        Start,
        Reply(KeeperId, KReply<P>),
        Expired(KeeperId),
        Timer,
    }

    /// Actions for the driver to execute after a machine transition.
    pub(crate) enum Effects<P, O> {
        /// Requests to the machine's own segment.
        Send(Vec<(KeeperId, KRequest<P>)>),
        /// Requests to another segment of the same log (an extend's successor).
        SendTo(StreamId, Vec<(KeeperId, KRequest<P>)>),
        Resolve(O),
        Locate,
        Retry,
    }

    pub(crate) enum SealOutcome<P> {
        Sealed {
            holder: Holder<P>,
            head: Lsn,
            floor: Lsn,
            ended: Option<Lsn>,
            /// The adopted log ends with a committed `Extend{next}`: the
            /// chain seal continues on `next`.
            extended: Option<Genesis>,
        },
        Refused(Failure),
    }

    /// Per-log session state. Retiring a ballot is permanent for the session.
    #[derive(Default)]
    pub(crate) struct RetiredBallots {
        retired: HashMap<Ballot, Option<Ballot>>,
    }

    impl RetiredBallots {
        pub(crate) fn route(&self, ballot: Ballot, open: Option<Ballot>) -> SealRoute {
            seal_route(self.retired.contains_key(&ballot), open == Some(ballot))
        }

        pub(crate) fn retire(&mut self, ballot: Ballot, successor: Option<Ballot>) {
            let known = self.retired.entry(ballot).or_default();
            if let Some(successor) = successor.filter(|candidate| candidate.epoch > ballot.epoch) {
                if known.is_none_or(|old| old.epoch < successor.epoch) {
                    *known = Some(successor);
                }
            }
        }

        pub(crate) fn retired_outcome(&self, ballot: Ballot) -> Failure {
            self.retired
                .get(&ballot)
                .copied()
                .flatten()
                .map_or(Failure::Unavailable, Failure::Fenced)
        }
    }

    const FETCH_ENTRIES: u64 = 128;

    #[derive(Clone, Copy)]
    enum Flight {
        Promise,
        Fetch { from: u64, max: u64 },
    }

    struct Lane<P> {
        flight: Option<Flight>,
        vote: Option<Vote>,
        offer: Option<Promise>,
        log: Vec<KernelEntry<P>>,
        link_count: usize,
        complete: bool,
    }

    impl<P> Default for Lane<P> {
        fn default() -> Self {
            Self {
                flight: None,
                vote: None,
                offer: None,
                log: Vec::new(),
                link_count: 0,
                complete: false,
            }
        }
    }

    impl<P> Lane<P> {
        fn fetch(&mut self, ballot: Ballot) -> Option<KRequest<P>> {
            let offer = self.offer?;
            let from = self.log.len() as u64;
            let max = offer.len.checked_sub(from)?.min(FETCH_ENTRIES);
            if max == 0 {
                self.complete = true;
                self.vote = Some(Vote::Ok);
                return None;
            }
            self.flight = Some(Flight::Fetch { from, max });
            Some(KRequest::Fetch {
                b: ballot,
                from,
                max,
            })
        }

        fn receive(
            &mut self,
            known: &Known,
            ballot: Ballot,
            response: Option<KReply<P>>,
        ) -> Option<KRequest<P>> {
            let flight = self.flight.take()?;
            self.vote = Some(response.as_ref().map_or(Vote::Unavailable, Vote::refusal));
            match (flight, response) {
                (
                    Flight::Promise,
                    Some(KReply::Promised {
                        synced,
                        len,
                        cut,
                        floor,
                    }),
                ) if cut <= len && floor > known.base() => {
                    self.offer = Some(Promise {
                        synced,
                        len,
                        cut,
                        floor,
                    });
                    self.fetch(ballot)
                }
                (
                    Flight::Fetch { from, max },
                    Some(KReply::Entries {
                        from: start,
                        entries,
                    }),
                ) if from == start && !entries.is_empty() && entries.len() as u64 <= max => {
                    for entry in &entries {
                        if let Entry::Link(link) = entry {
                            if known
                                .links
                                .get(self.link_count)
                                .is_some_and(|expected| expected != link)
                            {
                                return None;
                            }
                            self.link_count += 1;
                        }
                    }
                    self.log.extend(entries);
                    self.fetch(ballot)
                }
                _ => None,
            }
        }
    }

    fn witnessed_cut<P: AsRef<[u8]>>(
        adopted: &[KernelEntry<P>],
        copy: &[KernelEntry<P>],
        cut: u64,
        leaf_of: LeafOf<P>,
    ) -> u64 {
        let Ok(end) = usize::try_from(cut) else {
            return 0;
        };
        let (Some(adopted), Some(copy)) = (adopted.get(..end), copy.get(..end)) else {
            return 0;
        };
        let agrees = adopted
            .iter()
            .zip(copy)
            .all(|(entry, other)| same_entry(entry, other, leaf_of));
        if agrees { cut } else { 0 }
    }

    type Output<P> = Effects<P, SealOutcome<P>>;

    /// The single-segment seal: promise a majority of the segment's fixed
    /// ensemble, fetch, adopt the highest-ranked copy, append `Seal(b)` and
    /// install it. A chain seal composes it per segment (`chain.rs`).
    pub(crate) struct Seal<P> {
        known: Known,
        ballot: Ballot,
        guard: Guard,
        leaf_of: LeafOf<P>,
        lanes: BTreeMap<KeeperId, Lane<P>>,
        holder: Option<Holder<P>>,
        active: bool,
        accept_sent: bool,
        done: bool,
    }

    impl<P: AsRef<[u8]> + Clone> Seal<P> {
        pub(crate) fn new(known: Known, ballot: Ballot, guard: Guard, leaf_of: LeafOf<P>) -> Self {
            Self {
                known,
                ballot,
                guard,
                leaf_of,
                lanes: BTreeMap::new(),
                holder: None,
                active: false,
                accept_sent: false,
                done: false,
            }
        }

        pub(crate) fn advance(&mut self, event: RoundEvent<P>) -> Vec<Output<P>> {
            if self.done {
                return Vec::new();
            }
            if matches!(event, RoundEvent::Start) {
                self.active = true;
            }
            if self.holder.is_some() {
                let event = if matches!(event, RoundEvent::Start) {
                    RoundEvent::Timer
                } else {
                    event
                };
                return self.installation(event);
            }
            if !self.active {
                return Vec::new();
            }
            let mut sends = Vec::new();
            match event {
                RoundEvent::Start => {
                    self.lanes
                        .retain(|_, lane| lane.complete || lane.flight.is_some());
                }
                RoundEvent::Reply(keeper, reply) => self.receive(keeper, Some(reply), &mut sends),
                RoundEvent::Expired(keeper) => self.receive(keeper, None, &mut sends),
                RoundEvent::Timer => {}
            }
            let ensemble = self.known.genesis.members.clone();
            for (member, _) in &ensemble {
                if let std::collections::btree_map::Entry::Vacant(slot) =
                    self.lanes.entry(member.keeper)
                {
                    slot.insert(Lane {
                        flight: Some(Flight::Promise),
                        ..Lane::default()
                    });
                    sends.push((
                        member.keeper,
                        KRequest::Promise {
                            b: self.ballot,
                            guard: self.guard,
                        },
                    ));
                }
            }
            if !sends.is_empty() {
                return vec![Effects::Send(sends)];
            }
            if self.lanes.values().any(|lane| lane.flight.is_some()) {
                return Vec::new();
            }
            if ensemble.is_empty() {
                return self.refuse(Failure::Unavailable);
            }
            if missing_majority(&ensemble, |keeper| {
                self.lanes.get(&keeper).and_then(|lane| lane.vote)
            }) {
                // The segment is forgotten or below a create floor here:
                // the walker tries the next hint source.
                self.done = true;
                return vec![Effects::Locate];
            }
            let quorate = has_majority(&ensemble, |keeper| {
                self.lanes.get(&keeper).is_some_and(|lane| lane.complete)
            });
            let candidates: Vec<_> = self
                .lanes
                .values()
                .filter(|lane| lane.complete)
                .filter_map(|lane| {
                    lane.offer.map(|offer| {
                        let len = if offer.synced.is_some() { offer.len } else { 0 };
                        (rank(offer.synced, len), lane)
                    })
                })
                .collect();
            let winner = winner_index(&candidates).map(|index| candidates[index].1);
            if phase_next(promises_cover(&[quorate]), winner.is_some()) == ElectionPhase::Install {
                let winner = winner.unwrap();
                self.holder = self.adopt(winner);
                if self.holder.is_some() {
                    return self.installation(RoundEvent::Start);
                }
            }
            let failure = blocked(
                &ensemble,
                self.ballot,
                |keeper| self.lanes.get(&keeper).and_then(|lane| lane.vote),
                false,
                false,
                false,
            );
            // A fence without a known excluding seal is confirmed by the shell
            // through observation before it reaches the caller.
            self.refuse(failure)
        }

        fn receive(
            &mut self,
            keeper: KeeperId,
            response: Option<KReply<P>>,
            sends: &mut Vec<(KeeperId, KRequest<P>)>,
        ) {
            if let Some(request) = self
                .lanes
                .get_mut(&keeper)
                .and_then(|lane| lane.receive(&self.known, self.ballot, response))
            {
                sends.push((keeper, request));
            }
        }

        fn adopt(&self, winner: &Lane<P>) -> Option<Holder<P>> {
            let grant = winner.offer?;
            let mut seed = if grant.synced.is_some() {
                winner.log.clone()
            } else {
                Vec::new()
            };
            let copies = self
                .lanes
                .iter()
                .filter_map(|(&keeper, lane)| lane.complete.then_some((keeper, lane, lane.offer?)));
            let inherited = copies
                .clone()
                .fold(self.known.cut(), |cut, (_, lane, promise)| {
                    if promise.cut <= cut {
                        cut
                    } else {
                        cut.max(witnessed_cut(&seed, &lane.log, promise.cut, self.leaf_of))
                    }
                });
            let first = Lsn(self.known.base().0.checked_add(1)?);
            let floor = copies
                .clone()
                .map(|(_, _, promise)| promise.floor)
                .max()
                .unwrap_or(first);
            if inherited > seed.len() as u64 {
                return None;
            }
            let mut prefix = Prefix::from_genesis(&self.known.genesis, self.known.id);
            let mut verified = self.known.links.iter();
            for entry in &seed {
                let valid = match entry {
                    Entry::Record(record) => {
                        prefix.push_record()
                            && (prefix.head < floor || matches!(record, Record::Payload(_)))
                    }
                    Entry::Link(link) => {
                        verified.next().is_none_or(|known| known == link) && prefix.push_link(link)
                    }
                };
                if !valid {
                    return None;
                }
            }
            if verified.next().is_some() {
                return None;
            }
            // After an adopted terminal only a Seal at the same position is
            // valid: the chain seal commits the terminal with this adoption.
            let seal = seal_link(prefix.head, self.ballot);
            if prefix.push_link(&seal) {
                append_seal(&mut seed, seal);
            } else if grant.synced != Some(self.ballot)
                || !matches!(seed.last(), Some(Entry::Link(last)) if *last == seal)
            {
                return None;
            }
            let inherited = inherited.min(seed.len() as u64 - 1);
            Holder::install(
                self.known.genesis.clone(),
                self.known.id,
                self.ballot,
                self.guard,
                seed,
                inherited,
                floor,
                copies.map(|(keeper, _, promise)| (keeper, promise)),
                self.leaf_of,
            )
        }

        fn installation(&mut self, event: RoundEvent<P>) -> Vec<Output<P>> {
            let holder = self.holder.as_mut().unwrap();
            let mut output: Vec<_> = holder
                .advance(HolderEvent::Round(event))
                .into_iter()
                .filter_map(|effect| match effect {
                    Effects::Send(sends) => Some(Effects::Send(sends)),
                    _ => None,
                })
                .collect();
            self.accept_sent |= output.iter().any(|effect| {
                matches!(effect, Effects::Send(sends) if sends.iter().any(|(_, request)|
                    matches!(request, KRequest::Accept { .. })))
            });
            if holder.installed() {
                let holder = self.holder.take().unwrap();
                let head = holder.published_head();
                let floor = holder.floor();
                let ended = holder.committed_end();
                let extended = holder.committed_extend().cloned();
                self.done = true;
                output.push(Effects::Resolve(SealOutcome::Sealed {
                    holder,
                    head,
                    floor,
                    ended,
                    extended,
                }));
            } else if self.active && !holder.has_pending_send() {
                let failure = holder.installation_refusal();
                output.extend(self.refuse(failure));
            }
            output
        }

        fn refuse(&mut self, failure: Failure) -> Vec<Output<P>> {
            let failure = if may_report_refusal(self.accept_sent) {
                failure
            } else {
                Failure::Unavailable
            };
            self.active = false;
            self.done = failure != Failure::Unavailable;
            vec![Effects::Resolve(SealOutcome::Refused(failure))]
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_promise_only_witnesses_a_cut_on_the_adopted_prefix() {
            let adopted = [
                Entry::Record(Record::Payload([7u8])),
                Entry::Record(Record::Payload([8u8])),
            ];
            let copy = [
                Entry::Record(Record::Leaf([7; 32])),
                Entry::Record(Record::Payload([9])),
            ];
            let leaf_of = |payload: &[u8; 1]| [payload[0]; 32];
            assert_eq!(witnessed_cut(&adopted, &copy, 1, leaf_of), 1);
            assert_eq!(witnessed_cut(&adopted, &copy, 2, leaf_of), 0);
            assert_eq!(witnessed_cut(&adopted, &copy, 3, leaf_of), 0);
        }
    }
}

/// Fixtures shared by the proposer's and the keeper simulation's tests.
#[cfg(test)]
pub(crate) mod machine_tests {
    use journal_history::{
        JournalId, KeeperId, Lsn,
        kernel::{
            Ballot, CellId, DATA_VOTERS, Durability, Genesis, Member, Params, PoolId, Scope,
            Tenure,
        },
    };

    pub(crate) fn scope() -> Scope {
        Scope {
            cell: CellId::new("cell-a").expect("a valid cell"),
            pool: PoolId::new("pool-a").expect("a valid pool"),
        }
    }

    pub(crate) fn genesis() -> Genesis {
        Genesis {
            journal: JournalId(1),
            nonce: 1,
            roster_at: Lsn(0),
            params: Params {
                n: DATA_VOTERS,
                quiet_ms: 10_000,
                quota_bytes: 4096,
                max_record_bytes: 128,
                max_batch_bytes: 256,
            },
            members: (1..=3).map(member).collect(),
            base: Lsn(0),
            prev: None,
            writer_scope: scope(),
            reader_scope: scope(),
            durability: Durability::Quorum,
        }
    }

    pub(crate) fn member(id: u8) -> (Member, String) {
        (
            Member {
                keeper: KeeperId(u128::from(id)),
                key: [id; 32],
            },
            format!("zone-{id}"),
        )
    }

    pub(crate) fn ballot(epoch: u64) -> Ballot {
        Ballot {
            epoch,
            identity: [4; 32],
            proposal: epoch as u128 + 9,
            tenure: Tenure::Writer,
        }
    }
}
