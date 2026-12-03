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
    use std::collections::{BTreeMap, HashMap, HashSet};

    use journal_history::{
        KeeperId, LinkIndex, Lsn,
        kernel::{
            Ballot, Ensemble, Entry, Genesis, Guard, Link, LinkKind, Tenure,
            authority::{Prefix, named_ensembles, rank},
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

    /// Projection of the verified authority that the shell starts from.
    #[derive(Clone)]
    pub(crate) struct Known {
        pub(crate) genesis: Genesis,
        pub(crate) links: Vec<Link>,
    }

    impl Known {
        pub(crate) fn ensembles<'a>(
            &self,
            suffixes: impl IntoIterator<Item = &'a [Link]>,
        ) -> Vec<Ensemble> {
            let mut required = named_ensembles(&self.genesis, &self.links, suffixes);
            let mut seen = HashSet::new();
            required.retain(|ensemble| seen.insert(ensemble.clone()));
            required
        }

        pub(crate) fn after_link(&self) -> LinkIndex {
            LinkIndex(self.links.len() as u64)
        }

        pub(crate) fn cut(&self) -> u64 {
            self.links
                .last()
                .map_or(0, |link| link.at.0.saturating_add(self.links.len() as u64))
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

        fn excludes_ballot(&self, requested: Ballot) -> bool {
            self.excluding_seal(requested).is_some()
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
        Send(Vec<(KeeperId, KRequest<P>)>),
        Resolve(O),
        Locate,
        Retry,
    }

    pub(crate) enum SealOutcome<P> {
        Sealed {
            holder: Holder<P>,
            head: Lsn,
            floor: Lsn,
            ensemble: Ensemble,
            ended: Option<Lsn>,
        },
        Refused(Failure),
    }

    /// Per-stream session state. Retiring a ballot is permanent for the session.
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
        suffix: Vec<Link>,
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
                suffix: Vec::new(),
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
                ) if cut <= len && floor.0 > 0 => {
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
                            match known.links.get(self.link_count) {
                                Some(expected) if expected != link => return None,
                                Some(_) => {}
                                None => self.suffix.push(link.clone()),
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

    pub(crate) struct Seal<P> {
        known: Known,
        ballot: Ballot,
        guard: Guard,
        leaf_of: LeafOf<P>,
        lanes: BTreeMap<KeeperId, Lane<P>>,
        discoveries: Vec<Vec<Link>>,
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
                discoveries: Vec::new(),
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
                    self.lanes.retain(|_, lane| {
                        let keep = lane.complete || lane.flight.is_some();
                        if !keep
                            && !lane.suffix.is_empty()
                            && !self.discoveries.contains(&lane.suffix)
                        {
                            self.discoveries.push(std::mem::take(&mut lane.suffix));
                        }
                        keep
                    });
                }
                RoundEvent::Reply(keeper, reply) => self.receive(keeper, Some(reply), &mut sends),
                RoundEvent::Expired(keeper) => self.receive(keeper, None, &mut sends),
                RoundEvent::Timer => {}
            }
            let required = self.known.ensembles(
                self.discoveries
                    .iter()
                    .map(Vec::as_slice)
                    .chain(self.lanes.values().map(|lane| lane.suffix.as_slice())),
            );
            for (member, _) in required.iter().flatten() {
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
            let votes: Vec<_> = required
                .iter()
                .map(|ensemble| {
                    has_majority(ensemble, |keeper| {
                        self.lanes.get(&keeper).is_some_and(|lane| lane.complete)
                    })
                })
                .collect();
            if required.is_empty() {
                return self.refuse(Failure::Unavailable);
            }
            if required.iter().any(|ensemble| {
                missing_majority(ensemble, |keeper| {
                    self.lanes.get(&keeper).and_then(|lane| lane.vote)
                })
            }) {
                self.done = true;
                return vec![Effects::Locate];
            }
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
            if phase_next(promises_cover(&votes), winner.is_some()) == ElectionPhase::Install {
                let winner = winner.unwrap();
                self.holder = self.adopt(winner);
                if self.holder.is_some() {
                    return self.installation(RoundEvent::Start);
                }
            }
            let failure = required
                .iter()
                .map(|ensemble| {
                    blocked(
                        ensemble,
                        self.ballot,
                        |keeper| self.lanes.get(&keeper).and_then(|lane| lane.vote),
                        false,
                        false,
                        false,
                    )
                })
                .find(|result| *result != Failure::Unavailable)
                .unwrap_or(Failure::Unavailable);
            if matches!(failure, Failure::Fenced(_)) && !self.known.excludes_ballot(self.ballot) {
                self.done = true;
                return vec![Effects::Locate];
            }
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
            let floor = copies
                .clone()
                .map(|(_, _, promise)| promise.floor)
                .max()
                .unwrap_or(Lsn(1));
            if inherited > seed.len() as u64 {
                return None;
            }
            let mut prefix = Prefix::from_genesis(&self.known.genesis);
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
                let ensemble = holder.ensemble().clone();
                let ended = holder.committed_end();
                self.done = true;
                output.push(Effects::Resolve(SealOutcome::Sealed {
                    holder,
                    head,
                    floor,
                    ensemble,
                    ended,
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

#[cfg(test)]
pub(crate) mod machine_tests {
    use std::collections::{BTreeMap, VecDeque};

    use journal_history::{
        JournalId, KeeperId, Lsn,
        kernel::{Ballot, Entry, Genesis, Guard, Link, LinkKind, Member, Params, Tenure},
    };

    use crate::stream::{
        keeper::kernel::{
            Ctx, Delta, IdentityClass, JoinRole, KReply, KRequest, Life, Record, step,
        },
        proposer::{
            holder::{Holder, HolderEvent, HolderOutcome, KernelEntry, Success},
            outcome::Failure,
        },
    };

    use super::{Effects, Known, RetiredBallots, RoundEvent, Seal, SealOutcome, SealRoute};

    pub(crate) fn genesis() -> Genesis {
        Genesis {
            journal: JournalId(1),
            creator: [4; 32],
            nonce: 1,
            roster_at: Lsn(0),
            params: Params {
                n: 3,
                quiet_ms: 10_000,
                quota_bytes: 4096,
                max_record_bytes: 128,
                max_batch_bytes: 256,
            },
            members: (1..=3).map(member).collect(),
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

    type Payload = Vec<u8>;

    struct Keepers {
        copies: BTreeMap<KeeperId, (Life, Vec<KernelEntry<Payload>>)>,
    }

    impl Keepers {
        fn create(genesis: &Genesis) -> Self {
            let mut keepers = Self {
                copies: BTreeMap::new(),
            };
            for (member, _) in &genesis.members {
                assert_eq!(
                    keepers.reply(
                        member.keeper,
                        KRequest::Join {
                            genesis: genesis.clone(),
                            role: JoinRole::Create
                        }
                    ),
                    KReply::Joined
                );
            }
            keepers
        }

        fn reply(&mut self, keeper: KeeperId, request: KRequest<Payload>) -> KReply<Payload> {
            let (life, log) = self
                .copies
                .entry(keeper)
                .or_insert((Life::Absent, Vec::new()));
            let (delta, reply, _) = step(
                life,
                log.as_slice(),
                request,
                Ctx {
                    identity: [4; 32],
                    class: IdentityClass::Writer,
                    keeper,
                    key: [keeper.0 as u8; 32],
                    idle_ms: 10_000,
                    below_reserve: false,
                },
            );
            match delta {
                Delta::None => {}
                Delta::Join(state) => *life = Life::Live(state),
                Delta::Promise(ballot) => {
                    let Life::Live(state) = life else {
                        unreachable!()
                    };
                    state.promised = Some(ballot);
                }
                Delta::Accept {
                    start,
                    entries,
                    synced,
                    cut,
                    floor,
                } => {
                    let Life::Live(state) = life else {
                        unreachable!()
                    };
                    log.truncate(start as usize);
                    log.extend(entries);
                    state.synced = synced;
                    state.cut = cut;
                    state.floor = floor;
                }
                Delta::Trim { floor } => {
                    let Life::Live(state) = life else {
                        unreachable!()
                    };
                    state.floor = floor;
                }
                Delta::Depart { chain, .. } => *life = Life::Departed(chain),
            }
            reply
        }
    }

    fn opened() -> (Keepers, Holder<Payload>) {
        open_with_missing(None)
    }

    fn open_with_missing(missing: Option<KeeperId>) -> (Keepers, Holder<Payload>) {
        let genesis = genesis();
        let mut keepers = Keepers::create(&genesis);
        let holder = install(
            &mut keepers,
            Known {
                genesis,
                links: Vec::new(),
            },
            ballot(1),
            missing,
        );
        assert_eq!(
            (
                holder.published_head(),
                holder.floor(),
                holder.committed_end()
            ),
            (Lsn(0), Lsn(1), None)
        );
        (keepers, holder)
    }

    fn install(
        keepers: &mut Keepers,
        known: Known,
        ballot: Ballot,
        missing: Option<KeeperId>,
    ) -> Holder<Payload> {
        let mut seal = Seal::new(known, ballot, Guard::None, |bytes: &Payload| [bytes[0]; 32]);
        let mut outbound = VecDeque::new();
        let mut installed = None;
        let mut effects = seal.advance(RoundEvent::Start);
        let mut accept_count = 0;
        for _ in 0..50 {
            for effect in effects.drain(..) {
                match effect {
                    Effects::Send(requests) => outbound.extend(requests),
                    Effects::Resolve(SealOutcome::Sealed {
                        holder,
                        head,
                        floor,
                        ended,
                        ensemble,
                    }) => {
                        assert_eq!(
                            (head, floor, ended),
                            (
                                holder.published_head(),
                                holder.floor(),
                                holder.committed_end()
                            )
                        );
                        assert_eq!(&ensemble, holder.ensemble());
                        installed = Some(holder);
                    }
                    _ => panic!("seal should install"),
                }
            }
            if installed.is_some() {
                break;
            }
            let (keeper, request) = outbound.pop_front().unwrap();
            if matches!(request, KRequest::Accept { .. }) {
                accept_count += 1;
            }
            let event = if missing == Some(keeper) {
                RoundEvent::Expired(keeper)
            } else {
                RoundEvent::Reply(keeper, keepers.reply(keeper, request))
            };
            effects = seal.advance(event);
        }
        assert!(accept_count >= 4);
        let mut holder = installed.unwrap();
        while let Some((keeper, request)) = outbound.pop_front() {
            for effect in holder.advance(HolderEvent::Round(RoundEvent::Reply(
                keeper,
                keepers.reply(keeper, request),
            ))) {
                if let Effects::Send(requests) = effect {
                    outbound.extend(requests);
                }
            }
        }
        holder
    }

    #[test]
    fn installs_the_seal_and_reseals_by_publishing_under_the_open_ballot() {
        let (mut keepers, mut holder) = opened();
        let active = holder.ballot();
        let mut outbound = VecDeque::new();
        let mut retired = RetiredBallots::default();
        assert_eq!(
            retired.route(active, Some(holder.ballot())),
            SealRoute::Publish
        );
        for effect in holder.advance(HolderEvent::Publish { ticket: 8 }) {
            let Effects::Send(requests) = effect else {
                panic!("the re-seal must publish again")
            };
            outbound.extend(requests);
        }
        let mut completed = false;
        while let Some((keeper, request)) = outbound.pop_front() {
            assert!(
                matches!(request, KRequest::Accept { b, ref entries, .. } if b == active && entries.is_empty())
            );
            for effect in holder.advance(HolderEvent::Round(RoundEvent::Reply(
                keeper,
                keepers.reply(keeper, request),
            ))) {
                match effect {
                    Effects::Send(requests) => outbound.extend(requests),
                    Effects::Resolve(result) => {
                        assert_eq!(
                            (result.ticket, result.result),
                            (8, Ok(Success::Published(Lsn(0))))
                        );
                        completed = true;
                    }
                    _ => panic!("publication never elects or locates"),
                }
            }
        }
        assert!(completed);
        let successor = ballot(2);
        retired.retire(active, Some(successor));
        assert_eq!(retired.route(active, None), SealRoute::Retired);
        assert_eq!(retired.retired_outcome(active), Failure::Fenced(successor));
    }

    #[test]
    fn moves_after_a_full_learner_acknowledgement_and_joint_publication() {
        let (mut keepers, mut holder) = opened();
        let mut effects = holder.advance(HolderEvent::Submit {
            ticket: 1,
            at: Lsn(1),
            records: vec![vec![31], vec![32]],
        });
        let mut pending = VecDeque::new();
        let mut appended = false;
        let mut trimmed = false;
        let mut moved = false;
        let mut retried = false;
        let mut learner_ready = false;
        let mut learner_link_accepted = false;
        let mut learner_received_floor = false;
        for _ in 0..50 {
            for effect in effects.drain(..) {
                match effect {
                    Effects::Send(batch) => pending.extend(batch),
                    Effects::Resolve(HolderOutcome {
                        ticket: 1,
                        result: Ok(Success::Appended(Lsn(2))),
                    }) => appended = true,
                    Effects::Resolve(HolderOutcome {
                        ticket: 2,
                        result: Ok(Success::Moved(_)),
                    }) => moved = true,
                    Effects::Resolve(HolderOutcome {
                        ticket: 3,
                        result: Ok(Success::Trimmed),
                    }) => trimmed = true,
                    Effects::Resolve(HolderOutcome {
                        ticket: 4,
                        result: Ok(Success::Appended(Lsn(3))),
                    }) => retried = true,
                    _ => panic!("expected a committed change"),
                }
            }
            let Some((keeper, request)) = pending.pop_front() else {
                if appended && !trimmed {
                    effects = holder.advance(HolderEvent::Trim {
                        ticket: 3,
                        through: Lsn(1),
                    });
                    assert!(!effects.is_empty());
                    continue;
                }
                if trimmed && !moved {
                    effects = holder.advance(HolderEvent::StartMove {
                        ticket: 2,
                        slot: 2,
                        replacement: member(4),
                        roster_at: Lsn(1),
                    });
                    assert!(!effects.is_empty());
                    continue;
                }
                if moved && !retried {
                    effects = holder.advance(HolderEvent::Submit {
                        ticket: 4,
                        at: Lsn(2),
                        records: vec![vec![32], vec![33]],
                    });
                    assert!(!effects.is_empty());
                    continue;
                }
                break;
            };
            if matches!(request, KRequest::Promise { .. } | KRequest::Join { .. }) {
                assert_eq!(keeper, KeeperId(4));
            }
            let links = matches!(&request, KRequest::Accept { entries, .. } if entries.iter().any(|entry| {
                matches!(entry, Entry::Link(Link { kind: LinkKind::Reconfigure { .. }, .. }))
            }));
            assert!(!links || learner_ready);
            assert!(!links || keeper == KeeperId(4) || learner_link_accepted);
            if keeper == KeeperId(4)
                && matches!(&request, KRequest::Accept { entries, floor: Lsn(2), .. } if
                entries.iter().any(|entry| matches!(entry, Entry::Record(Record::Leaf(_)))))
            {
                learner_received_floor = true;
            }
            if moved && keeper == KeeperId(1) {
                effects = holder.advance(HolderEvent::Round(RoundEvent::Expired(keeper)));
                continue;
            }
            let reply = keepers.reply(keeper, request);
            if keeper == KeeperId(4) && matches!(reply, KReply::Accepted { len: 3.. }) {
                learner_ready = true;
                learner_link_accepted |= links;
            }
            effects = holder.advance(HolderEvent::Round(RoundEvent::Reply(keeper, reply)));
        }
        assert!(appended && trimmed && learner_ready && learner_link_accepted && moved && retried);
        assert!(learner_received_floor);
        assert_eq!(holder.published_head(), Lsn(3));
        assert_eq!(holder.ensemble()[2], member(4));
    }

    #[test]
    fn seal_with_a_named_minority_waits_and_can_retry_the_same_ballot() {
        let old = ballot(1);
        let link = Link {
            epoch: old.epoch,
            at: Lsn(0),
            kind: LinkKind::Seal {
                proposal: old.proposal,
                tenure: old.tenure,
            },
        };
        let (replacement, zone) = member(4);
        let change = Link {
            epoch: old.epoch,
            at: Lsn(0),
            kind: LinkKind::Reconfigure {
                slot: 2,
                member: replacement,
                zone,
                roster_at: Lsn(1),
            },
        };
        let known = Known {
            genesis: genesis(),
            links: vec![link.clone()],
        };
        let mut seal = Seal::new(known, ballot(2), Guard::None, |_: &Payload| [0; 32]);
        let promise = |len| KReply::Promised {
            synced: Some(old),
            len,
            cut: 1,
            floor: Lsn(1),
        };
        seal.advance(RoundEvent::Start);
        seal.advance(RoundEvent::Reply(KeeperId(1), promise(2)));
        let first = seal.advance(RoundEvent::Reply(
            KeeperId(1),
            KReply::Entries {
                from: 0,
                entries: vec![Entry::Link(link.clone()), Entry::Link(change.clone())],
            },
        ));
        assert!(
            matches!(first.as_slice(), [Effects::Send(batch)] if matches!(batch.as_slice(), [(KeeperId(4), KRequest::Promise { .. })]))
        );
        seal.advance(RoundEvent::Expired(KeeperId(2)));
        seal.advance(RoundEvent::Expired(KeeperId(4)));
        seal.advance(RoundEvent::Reply(KeeperId(3), promise(1)));
        let refusal = seal.advance(RoundEvent::Reply(
            KeeperId(3),
            KReply::Entries {
                from: 0,
                entries: vec![Entry::Link(link.clone())],
            },
        ));
        assert!(matches!(
            refusal.as_slice(),
            [Effects::Resolve(SealOutcome::Refused(Failure::Unavailable))]
        ));
        seal.advance(RoundEvent::Start);
        seal.advance(RoundEvent::Expired(KeeperId(2)));
        seal.advance(RoundEvent::Reply(KeeperId(4), promise(2)));
        let install = seal.advance(RoundEvent::Reply(
            KeeperId(4),
            KReply::Entries {
                from: 0,
                entries: vec![Entry::Link(link), Entry::Link(change)],
            },
        ));
        assert!(
            matches!(install.as_slice(), [Effects::Send(batch)] if !batch.is_empty() && batch.iter().all(|(_, req)| matches!(req, KRequest::Accept { .. })))
        );
    }

    #[test]
    fn the_open_ballot_recovers_a_member_that_missed_its_promise() {
        let returning = KeeperId(3);
        let (mut keepers, mut holder) = open_with_missing(Some(returning));
        let active = holder.ballot();
        assert!(
            holder
                .advance(HolderEvent::Round(RoundEvent::Timer))
                .is_empty()
        );
        let mut pending = VecDeque::new();
        let mut effects = holder.advance(HolderEvent::Submit {
            ticket: 21,
            at: Lsn(1),
            records: vec![vec![37]],
        });
        let mut renewed = false;
        for _ in 0..50 {
            for effect in effects.drain(..) {
                match effect {
                    Effects::Send(batch) => pending.extend(batch),
                    Effects::Resolve(HolderOutcome {
                        ticket: 21,
                        result: Ok(Success::Appended(Lsn(1))),
                    }) => {
                        assert!(renewed);
                        return;
                    }
                    _ => panic!("the recovered majority should publish"),
                }
            }
            let Some((keeper, request)) = pending.pop_front() else {
                effects = holder.advance(HolderEvent::Round(RoundEvent::Timer));
                continue;
            };
            if let KRequest::Promise { b, guard } = request {
                assert_eq!((keeper, b, guard), (returning, active, Guard::None));
                renewed = true;
            }
            let event = if keeper == KeeperId(1) {
                RoundEvent::Expired(keeper)
            } else {
                RoundEvent::Reply(keeper, keepers.reply(keeper, request))
            };
            effects = holder.advance(HolderEvent::Round(event));
        }
        panic!("the recovered majority did not publish");
    }

    #[test]
    fn a_returning_voter_finishes_the_same_interrupted_installation() {
        resume_installation(0);
        resume_installation(1);
    }

    fn resume_installation(fail_at_cut: u64) {
        let genesis = genesis();
        let mut keepers = Keepers::create(&genesis);
        let active = ballot(1);
        let guard = Guard::Quiet { ms: 1_000 };
        let mut seal = Seal::new(
            Known {
                genesis,
                links: Vec::new(),
            },
            active,
            guard,
            |_: &Payload| [0; 32],
        );
        let mut effects = seal.advance(RoundEvent::Start);
        let mut pending = VecDeque::new();
        let mut unavailable = false;
        let mut renewed = false;
        for _ in 0..50 {
            for effect in effects.drain(..) {
                match effect {
                    Effects::Send(batch) => pending.extend(batch),
                    Effects::Resolve(SealOutcome::Refused(Failure::Unavailable)) => {
                        assert!(!unavailable);
                        unavailable = true;
                    }
                    Effects::Resolve(SealOutcome::Sealed { holder, .. }) => {
                        assert!(unavailable && renewed);
                        assert_eq!(holder.ballot(), active);
                        return;
                    }
                    _ => panic!("the installed seed should now get published"),
                }
            }
            let Some((keeper, request)) = pending.pop_front() else {
                assert!(unavailable);
                effects = seal.advance(RoundEvent::Start);
                continue;
            };
            if unavailable {
                match &request {
                    KRequest::Promise { b, guard: seen } => {
                        assert_eq!((keeper, *b, *seen), (KeeperId(3), active, guard));
                        renewed = true;
                    }
                    KRequest::Accept { b, .. } => assert_eq!(*b, active),
                    _ => panic!("an installation retry keeps its elected history"),
                }
            }
            let expired = keeper == KeeperId(3) && !unavailable
                || keeper == KeeperId(2)
                    && matches!(request, KRequest::Accept { cut, .. } if cut >= fail_at_cut);
            let event = if expired {
                RoundEvent::Expired(keeper)
            } else {
                RoundEvent::Reply(keeper, keepers.reply(keeper, request))
            };
            effects = seal.advance(event);
        }
        panic!("the remaining installation majority did not publish");
    }

    #[test]
    fn expired_accept_stays_uncertain_after_a_majority_fences() {
        let (_, mut holder) = opened();
        let sends = holder.advance(HolderEvent::Submit {
            ticket: 19,
            at: Lsn(1),
            records: vec![vec![37]],
        });
        assert!(matches!(sends.as_slice(), [Effects::Send(batch)] if batch.len() == 3));
        let fenced = KReply::Fenced {
            promised: Some(ballot(2)),
        };
        for (keeper, reply) in [(KeeperId(2), fenced.clone()), (KeeperId(3), fenced)] {
            assert!(
                holder
                    .advance(HolderEvent::Round(RoundEvent::Reply(keeper, reply)))
                    .is_empty()
            );
        }
        assert!(
            holder
                .advance(HolderEvent::Round(RoundEvent::Expired(KeeperId(1))))
                .is_empty()
        );
        assert!(matches!(
            holder
                .advance(HolderEvent::Cancel { ticket: 19 })
                .as_slice(),
            [Effects::Resolve(HolderOutcome {
                ticket: 19,
                result: Err(Failure::Unavailable)
            })]
        ));
    }

    #[test]
    fn a_fencing_majority_after_installation_started_is_unavailable() {
        let known = Known {
            genesis: genesis(),
            links: Vec::new(),
        };
        let mut seal = Seal::new(known, ballot(1), Guard::None, |_: &Payload| [0; 32]);
        let promised = KReply::Promised {
            synced: None,
            len: 0,
            cut: 0,
            floor: Lsn(1),
        };
        seal.advance(RoundEvent::Start);
        for keeper in [1, 2] {
            assert!(
                seal.advance(RoundEvent::Reply(KeeperId(keeper), promised.clone()))
                    .is_empty()
            );
        }
        let initial = seal.advance(RoundEvent::Reply(KeeperId(3), promised));
        assert!(
            matches!(initial.as_slice(), [Effects::Send(batch)] if batch.iter().all(|(_, req)| matches!(req, KRequest::Accept { .. })))
        );
        let refused = KReply::Fenced {
            promised: Some(ballot(2)),
        };
        for keeper in [1, 2] {
            assert!(
                seal.advance(RoundEvent::Reply(KeeperId(keeper), refused.clone()))
                    .is_empty()
            );
        }
        assert!(matches!(
            seal.advance(RoundEvent::Reply(KeeperId(3), refused))
                .as_slice(),
            [Effects::Resolve(SealOutcome::Refused(Failure::Unavailable))]
        ));
    }

    #[test]
    fn a_promise_fence_requires_a_known_published_seal() {
        let old = ballot(1);
        let current = ballot(2);
        let fence = Link {
            epoch: current.epoch,
            at: Lsn(0),
            kind: LinkKind::Seal {
                proposal: current.proposal,
                tenure: current.tenure,
            },
        };
        for links in [Vec::new(), vec![fence]] {
            let witnessed = !links.is_empty();
            let mut seal = Seal::new(
                Known {
                    genesis: genesis(),
                    links,
                },
                old,
                Guard::None,
                |_: &Payload| [0; 32],
            );
            seal.advance(RoundEvent::Start);
            let refused = KReply::Fenced {
                promised: Some(current),
            };
            for keeper in [1, 2] {
                assert!(
                    seal.advance(RoundEvent::Reply(KeeperId(keeper), refused.clone()))
                        .is_empty()
                );
            }
            let outcome = seal.advance(RoundEvent::Reply(KeeperId(3), refused));
            if witnessed {
                assert!(
                    matches!(outcome.as_slice(), [Effects::Resolve(SealOutcome::Refused(Failure::Fenced(candidate)))] if *candidate == current)
                );
            } else {
                assert!(matches!(outcome.as_slice(), [Effects::Locate]));
            }
        }
    }

    #[test]
    fn end_becomes_definite_at_publication_and_survives_the_next_seal() {
        let (mut keepers, mut holder) = opened();
        let mut effects = holder.advance(HolderEvent::End {
            ticket: 24,
            size: Lsn(0),
        });
        let submit = |ticket| HolderEvent::Submit {
            ticket,
            at: Lsn(1),
            records: vec![vec![37]],
        };
        assert!(matches!(
            holder.advance(submit(25)).as_slice(),
            [Effects::Resolve(HolderOutcome {
                result: Err(Failure::Unavailable),
                ..
            })]
        ));
        let mut pending = VecDeque::new();
        let mut ended = false;
        for _ in 0..50 {
            for effect in effects.drain(..) {
                match effect {
                    Effects::Send(batch) => pending.extend(batch),
                    Effects::Resolve(HolderOutcome {
                        ticket: 24,
                        result: Ok(Success::Ended),
                    }) => ended = true,
                    _ => panic!("expected a committed End"),
                }
            }
            let Some((keeper, request)) = pending.pop_front() else {
                break;
            };
            effects = holder.advance(HolderEvent::Round(RoundEvent::Reply(
                keeper,
                keepers.reply(keeper, request),
            )));
        }
        assert!(ended);
        assert!(matches!(
            holder.advance(submit(26)).as_slice(),
            [Effects::Resolve(HolderOutcome {
                result: Err(Failure::Ended { size: Lsn(0) }),
                ..
            })]
        ));
        let links = holder
            .published_entries()
            .iter()
            .filter_map(|entry| match entry {
                Entry::Link(link) => Some(link.clone()),
                Entry::Record(_) => None,
            })
            .collect();
        let successor = install(
            &mut keepers,
            Known {
                genesis: genesis(),
                links,
            },
            ballot(2),
            None,
        );
        assert_eq!(successor.published_head(), Lsn(0));
        assert_eq!(successor.committed_end(), Some(Lsn(0)));
        assert!(
            holder
                .advance(HolderEvent::Retire {
                    committed: successor.published_entries().to_vec(),
                    by: successor.ballot(),
                })
                .is_empty()
        );
        assert!(matches!(
            holder
                .advance(HolderEvent::Publish { ticket: 27 })
                .as_slice(),
            [Effects::Resolve(HolderOutcome {
                result: Err(Failure::Unavailable),
                ..
            })]
        ));
    }

    #[test]
    fn writer_quiet_guard_reaches_each_promise_unchanged() {
        let known = Known {
            genesis: genesis(),
            links: Vec::new(),
        };
        let ballot = ballot(2);
        let mut seal = Seal::new(known, ballot, Guard::Quiet { ms: 14_000 }, |_: &Payload| {
            [0; 32]
        });
        let effects = seal.advance(RoundEvent::Start);
        let [Effects::Send(batch)] = effects.as_slice() else {
            panic!("expected a promise batch")
        };
        assert_eq!(batch.len(), 3);
        assert!(batch.iter().all(|(_, request)| matches!(request,
            KRequest::Promise { b, guard: Guard::Quiet { ms: 14_000 } } if *b == ballot)));
    }
}
