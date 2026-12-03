//! Read-only discovery and publication confirmation.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

/// Acknowledged mode needs a reply majority in every discovered ensemble.
/// Linearizable mode also needs a majority that published the pinned target.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (
        known && named && (!linearizable || (sampled && published))
    ),
))]
pub(crate) fn result(
    known: bool,
    named: bool,
    linearizable: bool,
    sampled: bool,
    published: bool,
) -> bool {
    known && named && (!linearizable || (sampled && published))
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (target <= cut),
))]
pub(crate) fn covers_target(target: u64, cut: u64) -> bool {
    target <= cut
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (cut >= target_cut && floor >= target_floor),
))]
pub(crate) fn covers_frontier(target_cut: u64, target_floor: u64, cut: u64, floor: u64) -> bool {
    covers_target(target_cut, cut) && covers_target(target_floor, floor)
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (if remaining == 0 { None } else { Some((remaining - 1) as u32) }),
))]
pub(crate) fn spend_retry(remaining: u32) -> Option<u32> {
    remaining.checked_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_modes_wait_for_named_ensembles() {
        assert!(!result(true, false, false, false, false));
        assert!(!result(true, false, true, true, true));
        assert!(result(true, true, false, false, false));
    }

    #[test]
    fn linearizable_observation_waits_for_publication_at_its_target() {
        assert!(!result(true, true, true, true, covers_target(7, 6)));
        assert!(result(true, true, true, true, covers_target(7, 7)));
    }
}

#[cfg(not(verus_keep_ghost))]
pub(crate) use machine::*;

#[cfg(not(verus_keep_ghost))]
mod machine {
    use std::collections::BTreeMap;

    use journal_history::{
        KeeperId, Lsn,
        kernel::{Ballot, Ensemble, Entry, Link, LinkKind, Tenure, authority::gov},
    };

    use crate::stream::{
        keeper::kernel::{KReply, KRequest},
        proposer::{
            outcome::{Failure, Vote, has_majority, missing_majority},
            seal::{Effects, Known, RoundEvent},
        },
    };

    use super::{covers_frontier, result, spend_retry};

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum ObserveMode {
        Acknowledged,
        Linearizable(Option<Ballot>),
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(crate) struct ObservedView {
        pub(crate) cut: u64,
        pub(crate) head: Lsn,
        pub(crate) floor: Lsn,
        pub(crate) epoch: Option<u64>,
        pub(crate) tenure: Option<Tenure>,
        pub(crate) mine: bool,
        pub(crate) ended: bool,
        pub(crate) retained_bytes: u64,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(crate) enum ObserveOutcome {
        Observed {
            keeper: KeeperId,
            view: ObservedView,
        },
        Refused(Failure),
    }

    #[derive(Clone, Copy)]
    struct AcceptedTarget {
        ballot: Option<Ballot>,
        cut: u64,
    }

    #[derive(Clone, Copy)]
    struct Target {
        ballot: Option<Ballot>,
        cut: u64,
        floor: Lsn,
    }

    #[derive(Clone)]
    struct Sample {
        len: u64,
        cut: u64,
        floor: Lsn,
        promised: Option<Ballot>,
        synced: Option<Ballot>,
        ended: bool,
        retained_bytes: u64,
        links: Vec<Link>,
    }

    impl Sample {
        fn eligible(&self, ballot: Option<Ballot>) -> bool {
            self.promised == ballot && self.synced == ballot
        }

        fn committed_chain<'a>(&'a self, known: &'a Known) -> impl Iterator<Item = &'a Link> {
            known
                .links
                .iter()
                .chain(&self.links)
                .enumerate()
                .take_while(|(index, link)| link.at.0.saturating_add(*index as u64) < self.cut)
                .map(|(_, link)| link)
        }

        fn ensemble(&self, known: &Known) -> Ensemble {
            let chain: Vec<_> = self
                .committed_chain(known)
                .cloned()
                .map(Entry::<()>::Link)
                .collect();
            gov(&known.genesis, &chain, chain.len() as u64)
        }

        fn confirmable(&self, known: &Known, target: Target) -> bool {
            self.eligible(target.ballot)
                && self.view(known, None).is_some()
                && covers_frontier(target.cut, target.floor.0, self.cut, self.floor.0)
        }

        fn view(&self, known: &Known, caller: Option<Ballot>) -> Option<ObservedView> {
            let mut last_seal = None;
            let mut ended = false;
            let mut length = 0;
            for link in self.committed_chain(known) {
                length += 1;
                match link.kind {
                    LinkKind::Seal { proposal, tenure } => {
                        last_seal = Some((link.epoch, proposal, tenure))
                    }
                    LinkKind::End => ended = true,
                    _ => {}
                }
            }
            let head = Lsn(self.cut.checked_sub(length)?);
            if self.cut > self.len || self.floor.0.checked_sub(1)? > head.0 || self.ended != ended {
                return None;
            }
            let mine = caller.is_some_and(|ballot| {
                self.eligible(Some(ballot))
                    && last_seal == Some((ballot.epoch, ballot.proposal, ballot.tenure))
            });
            Some(ObservedView {
                cut: self.cut,
                head,
                floor: self.floor,
                epoch: last_seal.map(|(epoch, _, _)| epoch),
                tenure: last_seal.map(|(_, _, tenure)| tenure),
                mine,
                ended,
                retained_bytes: self.retained_bytes,
            })
        }
    }

    enum Slot {
        Pending,
        Observed(Sample),
        Refused(Vote),
    }

    /// Committed coordinates observed during one journal operation.
    #[derive(Clone, Copy)]
    pub(crate) struct ObserveFrontier {
        cut: u64,
        floor: Lsn,
    }

    impl Default for ObserveFrontier {
        fn default() -> Self {
            Self {
                cut: 0,
                floor: Lsn(1),
            }
        }
    }

    pub(crate) struct Observe {
        known: Known,
        mode: ObserveMode,
        retries: u32,
        discovered: Vec<Vec<Link>>,
        slots: BTreeMap<KeeperId, Slot>,
        target: Option<AcceptedTarget>,
        observed_cut: u64,
        observed_floor: Lsn,
        started: bool,
        retry: bool,
        done: bool,
    }

    impl Observe {
        pub(crate) fn new(known: Known, mode: ObserveMode, retries: u32) -> Self {
            Self {
                observed_cut: known.cut(),
                observed_floor: Lsn(1),
                known,
                mode,
                retries,
                discovered: Vec::new(),
                slots: BTreeMap::new(),
                target: None,
                started: false,
                retry: false,
                done: false,
            }
        }

        pub(crate) fn with_frontier(mut self, previous: ObserveFrontier) -> Self {
            self.observed_cut = self.observed_cut.max(previous.cut);
            self.observed_floor = self.observed_floor.max(previous.floor);
            self
        }

        pub(crate) fn frontier(&self) -> ObserveFrontier {
            ObserveFrontier {
                cut: self.observed_cut,
                floor: self.observed_floor,
            }
        }

        pub(crate) fn advance<P>(
            &mut self,
            event: RoundEvent<P>,
        ) -> Vec<Effects<P, ObserveOutcome>> {
            if self.done {
                return Vec::new();
            }
            match event {
                RoundEvent::Start if !self.started => self.started = true,
                RoundEvent::Timer if self.retry => {
                    self.retry = false;
                    self.slots.clear();
                }
                RoundEvent::Reply(keeper, reply) if self.started && !self.retry => {
                    self.receive(keeper, Some(reply))
                }
                RoundEvent::Expired(keeper) if self.started && !self.retry => {
                    self.receive::<P>(keeper, None)
                }
                _ => return Vec::new(),
            }
            let ensembles = self.required();
            let caller = match self.mode {
                ObserveMode::Acknowledged => None,
                ObserveMode::Linearizable(caller) => caller,
            };
            let mut sends = Vec::new();
            for (member, _) in ensembles.iter().flatten() {
                if let std::collections::btree_map::Entry::Vacant(slot) =
                    self.slots.entry(member.keeper)
                {
                    slot.insert(Slot::Pending);
                    sends.push((
                        member.keeper,
                        KRequest::Observe {
                            b: caller,
                            after_link: self.known.after_link(),
                        },
                    ));
                }
            }
            if !sends.is_empty() {
                return vec![Effects::Send(sends)];
            }
            let Some((known, named)) = ensembles.split_first() else {
                return self.finish(ObserveOutcome::Refused(Failure::Unavailable));
            };
            let mut sampled = None;
            let confirmed = match self.mode {
                ObserveMode::Acknowledged => {
                    let usable = |sample: &Sample| sample.view(&self.known, None).is_some();
                    let known_ok = self.quorate(known, usable);
                    let named_ok = named.iter().all(|ensemble| self.quorate(ensemble, usable));
                    if result(known_ok, named_ok, false, false, false) {
                        self.samples()
                            .filter(|(_, sample)| usable(sample))
                            .max_by_key(|(_, sample)| (sample.cut, sample.floor))
                    } else {
                        None
                    }
                }
                ObserveMode::Linearizable(_) => {
                    let known_ok = self.quorate(known, |_| true);
                    let named_ok = named
                        .iter()
                        .all(|ensemble| self.quorate(ensemble, |_| true));
                    sampled = self.target;
                    if sampled.is_none() && known_ok && named_ok {
                        sampled = self.sample_target();
                    }
                    let published = sampled.and_then(|target| self.published_sample(target));
                    if result(
                        known_ok,
                        named_ok,
                        true,
                        sampled.is_some(),
                        published.is_some(),
                    ) {
                        published
                    } else {
                        None
                    }
                }
            };
            if let Some((keeper, sample)) = confirmed {
                let view = sample.view(&self.known, caller).unwrap();
                return self.finish(ObserveOutcome::Observed { keeper, view });
            }
            if ensembles
                .iter()
                .any(|ensemble| missing_majority(ensemble, |keeper| self.vote(keeper)))
            {
                self.done = true;
                return vec![Effects::Locate];
            }
            if ensembles.iter().any(|ensemble| {
                has_majority(ensemble, |keeper| {
                    self.vote(keeper) == Some(Vote::Unauthorized)
                })
            }) {
                return self.finish(ObserveOutcome::Refused(Failure::Unauthorized));
            }
            if self
                .slots
                .values()
                .any(|slot| matches!(slot, Slot::Pending))
            {
                return Vec::new();
            }
            if self.mode == ObserveMode::Acknowledged {
                return self.finish(ObserveOutcome::Refused(Failure::Unavailable));
            }
            let Some(retries) = spend_retry(self.retries) else {
                return self.finish(ObserveOutcome::Refused(Failure::Unavailable));
            };
            let newest = self
                .slots
                .keys()
                .filter_map(|keeper| self.sample(*keeper).and_then(|sample| sample.promised))
                .map(|b| b.epoch)
                .max();
            self.target = sampled.filter(|target| newest <= target.ballot.map(|b| b.epoch));
            self.retries = retries;
            self.retry = true;
            vec![Effects::Retry]
        }

        fn required(&self) -> Vec<Ensemble> {
            self.known
                .ensembles(self.discovered.iter().map(Vec::as_slice))
        }

        fn receive<P>(&mut self, keeper: KeeperId, reply: Option<KReply<P>>) {
            if !matches!(self.slots.get(&keeper), Some(Slot::Pending)) {
                return;
            }
            let slot = if let Some(KReply::Observed {
                len,
                cut,
                floor,
                promised,
                synced,
                ended,
                retained_bytes,
                links,
                ..
            }) = reply
            {
                let required = self.required();
                let names_new = self
                    .known
                    .ensembles([links.as_slice()])
                    .iter()
                    .any(|group| !required.contains(group));
                if names_new {
                    self.discovered.push(links.clone());
                    self.target = None;
                }
                let sample = Sample {
                    len,
                    cut,
                    floor,
                    promised,
                    synced,
                    ended,
                    retained_bytes,
                    links,
                };
                if matches!(self.mode, ObserveMode::Linearizable(_))
                    && sample.view(&self.known, None).is_some()
                {
                    self.observed_cut = self.observed_cut.max(cut);
                    self.observed_floor = self.observed_floor.max(floor);
                }
                Slot::Observed(sample)
            } else {
                Slot::Refused(reply.as_ref().map_or(Vote::Unavailable, Vote::refusal))
            };
            self.slots.insert(keeper, slot);
        }

        fn sample(&self, keeper: KeeperId) -> Option<&Sample> {
            match self.slots.get(&keeper) {
                Some(Slot::Observed(sample)) => Some(sample),
                _ => None,
            }
        }

        fn vote(&self, keeper: KeeperId) -> Option<Vote> {
            match self.slots.get(&keeper) {
                Some(Slot::Observed(_)) => Some(Vote::Ok),
                Some(Slot::Refused(vote)) => Some(*vote),
                _ => None,
            }
        }

        fn samples(&self) -> impl Iterator<Item = (KeeperId, &Sample)> {
            self.slots.iter().filter_map(|(&keeper, slot)| match slot {
                Slot::Observed(sample) => Some((keeper, sample)),
                _ => None,
            })
        }

        fn quorate(&self, ensemble: &Ensemble, eligible: impl Fn(&Sample) -> bool) -> bool {
            has_majority(ensemble, |keeper| {
                self.sample(keeper).is_some_and(&eligible)
            })
        }

        fn sample_target(&self) -> Option<AcceptedTarget> {
            let (_, newest) = self
                .samples()
                .filter(|(_, sample)| {
                    sample.eligible(sample.promised)
                        && self.quorate(&sample.ensemble(&self.known), |other| {
                            other.eligible(sample.promised)
                        })
                })
                .max_by_key(|(_, sample)| sample.promised.map(|ballot| ballot.epoch))?;
            let ballot = newest.promised;
            let cut = self
                .samples()
                .filter(|(_, sample)| sample.eligible(ballot))
                .map(|(_, sample)| sample.len)
                .max()?;
            Some(AcceptedTarget { ballot, cut })
        }

        fn published_sample(&self, sampled: AcceptedTarget) -> Option<(KeeperId, &Sample)> {
            // A retry can repin the accepted tail, but it cannot forget either
            // component of the committed frontier observed during this call.
            let target = Target {
                ballot: sampled.ballot,
                cut: sampled.cut.max(self.observed_cut),
                floor: self.observed_floor,
            };
            self.samples()
                .filter(|(_, sample)| {
                    sample.confirmable(&self.known, target)
                        && self.quorate(&sample.ensemble(&self.known), |other| {
                            other.confirmable(
                                &self.known,
                                Target {
                                    ballot: target.ballot,
                                    cut: sample.cut,
                                    floor: sample.floor,
                                },
                            )
                        })
                })
                .max_by_key(|(_, sample)| (sample.floor, sample.cut))
        }

        fn finish<P>(&mut self, outcome: ObserveOutcome) -> Vec<Effects<P, ObserveOutcome>> {
            self.done = true;
            vec![Effects::Resolve(outcome)]
        }
    }
}

#[cfg(test)]
mod machine_tests {
    use journal_history::{
        KeeperId, Lsn,
        kernel::{Ballot, Link, LinkKind, Tenure},
    };

    use crate::stream::{
        keeper::kernel::KReply,
        proposer::seal::machine_tests::{ballot, genesis, member},
    };

    use super::{Observe, ObserveMode, ObserveOutcome};
    use crate::stream::proposer::seal::{Effects, Known, RoundEvent};

    fn known() -> Known {
        Known {
            genesis: genesis(),
            links: vec![Link {
                epoch: 1,
                at: Lsn(0),
                kind: LinkKind::Seal {
                    proposal: ballot(1).proposal,
                    tenure: Tenure::Writer,
                },
            }],
        }
    }

    fn observed(len: u64, cut: u64, links: Vec<Link>) -> KReply<Vec<u8>> {
        sample(len, cut, Lsn(1), ballot(1), links)
    }

    fn sample(len: u64, cut: u64, floor: Lsn, ballot: Ballot, links: Vec<Link>) -> KReply<Vec<u8>> {
        KReply::Observed {
            len,
            cut,
            links,
            floor,
            promised: Some(ballot),
            synced: Some(ballot),
            ended: false,
            retained_bytes: 0,
            idle_ms: 0,
        }
    }

    #[test]
    fn stale_acknowledged_observer_probes_the_ensemble_named_by_a_reply() {
        let (replacement, zone) = member(4);
        let moved = Link {
            epoch: 1,
            at: Lsn(0),
            kind: LinkKind::Reconfigure {
                slot: 2,
                member: replacement,
                zone,
                roster_at: Lsn(1),
            },
        };
        let mut observe = Observe::new(known(), ObserveMode::Acknowledged, 0);
        assert!(
            matches!(observe.advance::<Vec<u8>>(RoundEvent::Start).as_slice(), [Effects::Send(batch)] if batch.len() == 3)
        );
        assert!(
            matches!(observe.advance(RoundEvent::Reply(KeeperId(1), observed(3, 3, vec![moved.clone()]))).as_slice(),
            [Effects::Send(batch)] if batch.len() == 1 && batch[0].0 == KeeperId(4))
        );
        assert!(
            observe
                .advance(RoundEvent::Reply(KeeperId(3), observed(1, 1, Vec::new())))
                .is_empty()
        );
        let resolved = observe.advance(RoundEvent::Reply(KeeperId(4), observed(3, 3, vec![moved])));
        assert!(
            matches!(resolved.as_slice(), [Effects::Resolve(ObserveOutcome::Observed { view, .. })]
            if view.cut == 3 && view.head == Lsn(1))
        );
    }

    #[test]
    fn linearizable_observer_keeps_its_pinned_target_while_the_tail_grows() {
        let mut observe = Observe::new(known(), ObserveMode::Linearizable(Some(ballot(1))), 1);
        observe.advance::<Vec<u8>>(RoundEvent::Start);
        for keeper in [1, 2] {
            assert!(
                observe
                    .advance(RoundEvent::Reply(
                        KeeperId(keeper),
                        observed(2, 1, Vec::new())
                    ))
                    .is_empty()
            );
        }
        assert!(matches!(
            observe
                .advance(RoundEvent::Reply(KeeperId(3), observed(2, 1, Vec::new())))
                .as_slice(),
            [Effects::Retry]
        ));
        assert!(
            matches!(observe.advance::<Vec<u8>>(RoundEvent::Timer).as_slice(), [Effects::Send(batch)] if batch.len() == 3)
        );
        assert!(
            observe
                .advance(RoundEvent::Reply(KeeperId(1), observed(3, 2, Vec::new())))
                .is_empty()
        );
        let result = observe.advance(RoundEvent::Reply(KeeperId(2), observed(3, 2, Vec::new())));
        assert!(
            matches!(result.as_slice(), [Effects::Resolve(ObserveOutcome::Observed { view, .. })]
            if view.head == Lsn(1) && view.mine)
        );
    }

    #[test]
    fn linearizable_observer_waits_for_the_pinned_floor() {
        let mut observe = Observe::new(known(), ObserveMode::Linearizable(Some(ballot(1))), 1);
        let advanced = || sample(2, 2, Lsn(2), ballot(1), Vec::new());
        observe.advance::<Vec<u8>>(RoundEvent::Start);
        assert!(
            observe
                .advance(RoundEvent::Reply(KeeperId(1), advanced()))
                .is_empty()
        );
        assert!(
            observe
                .advance(RoundEvent::Reply(KeeperId(2), observed(2, 2, Vec::new())))
                .is_empty()
        );
        assert!(matches!(
            observe
                .advance(RoundEvent::Reply(KeeperId(3), observed(2, 2, Vec::new())))
                .as_slice(),
            [Effects::Retry]
        ));
        observe.advance::<Vec<u8>>(RoundEvent::Timer);
        assert!(
            observe
                .advance(RoundEvent::Reply(KeeperId(1), advanced()))
                .is_empty()
        );
        assert!(
            matches!(observe.advance(RoundEvent::Reply(KeeperId(2), advanced())).as_slice(),
            [Effects::Resolve(ObserveOutcome::Observed { view, .. })] if view.floor == Lsn(2) && view.mine)
        );
    }

    #[test]
    fn linearizable_observer_carries_the_split_frontier_across_retries() {
        let mut observe = Observe::new(known(), ObserveMode::Linearizable(Some(ballot(1))), 3);
        observe.advance::<Vec<u8>>(RoundEvent::Start);
        for replies in [
            [(2, 1, 1); 3],
            [(3, 3, 1), (3, 2, 2), (3, 2, 2)],
            [(3, 3, 1); 3],
        ] {
            for (index, (len, cut, floor)) in replies.into_iter().enumerate() {
                let effects = observe.advance(RoundEvent::Reply(
                    KeeperId(index as u128 + 1),
                    sample(len, cut, Lsn(floor), ballot(1), Vec::new()),
                ));
                if index == 2 {
                    assert!(matches!(effects.as_slice(), [Effects::Retry]));
                } else {
                    assert!(effects.is_empty());
                }
            }
            observe.advance::<Vec<u8>>(RoundEvent::Timer);
        }

        let combined = || sample(3, 3, Lsn(2), ballot(1), Vec::new());
        assert!(
            observe
                .advance(RoundEvent::Reply(KeeperId(1), combined()))
                .is_empty()
        );
        assert!(matches!(
            observe.advance(RoundEvent::Reply(KeeperId(2), combined())).as_slice(),
            [Effects::Resolve(ObserveOutcome::Observed { view, .. })]
                if view.head == Lsn(2) && view.floor == Lsn(2) && view.mine
        ));
    }

    #[test]
    fn a_replacement_observer_retains_both_coordinates_after_locate() {
        let mode = ObserveMode::Linearizable(Some(ballot(1)));
        let mut original = Observe::new(known(), mode, 0);
        original.advance::<Vec<u8>>(RoundEvent::Start);
        assert!(
            original
                .advance(RoundEvent::Reply(
                    KeeperId(1),
                    sample(3, 3, Lsn(2), ballot(1), Vec::new())
                ))
                .is_empty()
        );
        assert!(
            original
                .advance(RoundEvent::Reply(KeeperId(2), KReply::<Vec<u8>>::Gone))
                .is_empty()
        );
        assert!(matches!(
            original
                .advance(RoundEvent::Reply(KeeperId(3), KReply::<Vec<u8>>::Gone))
                .as_slice(),
            [Effects::Locate]
        ));

        let mut replacement = Observe::new(known(), mode, 2).with_frontier(original.frontier());
        replacement.advance::<Vec<u8>>(RoundEvent::Start);
        for (cut, floor) in [(2, Lsn(2)), (3, Lsn(1))] {
            let reply = || sample(cut, cut, floor, ballot(1), Vec::new());
            for id in [KeeperId(1), KeeperId(2)] {
                assert!(
                    replacement
                        .advance(RoundEvent::Reply(id, reply()))
                        .is_empty()
                );
            }
            assert!(matches!(
                replacement
                    .advance(RoundEvent::Reply(KeeperId(3), reply()))
                    .as_slice(),
                [Effects::Retry]
            ));
            replacement.advance::<Vec<u8>>(RoundEvent::Timer);
        }
        let both = || sample(3, 3, Lsn(2), ballot(1), Vec::new());
        assert!(
            replacement
                .advance(RoundEvent::Reply(KeeperId(1), both()))
                .is_empty()
        );
        assert!(
            matches!(replacement.advance(RoundEvent::Reply(KeeperId(2), both())).as_slice(),
            [Effects::Resolve(ObserveOutcome::Observed { view, .. })] if view.cut == 3 && view.floor == Lsn(2))
        );
    }

    #[test]
    fn former_members_supply_discovery_without_publishing_the_new_ballot() {
        let (replacement, zone) = member(4);
        let change = Link {
            epoch: 1,
            at: Lsn(0),
            kind: LinkKind::Reconfigure {
                slot: 2,
                member: replacement,
                zone,
                roster_at: Lsn(1),
            },
        };
        let b = ballot(2);
        let seal = Link {
            epoch: b.epoch,
            at: Lsn(0),
            kind: LinkKind::Seal {
                proposal: b.proposal,
                tenure: b.tenure,
            },
        };
        let latest = || sample(3, 3, Lsn(1), b, vec![change.clone(), seal.clone()]);
        let mut observe = Observe::new(known(), ObserveMode::Linearizable(Some(b)), 0);
        observe.advance::<Vec<u8>>(RoundEvent::Start);
        let discovery = observe.advance(RoundEvent::Reply(KeeperId(1), latest()));
        assert!(
            matches!(discovery.as_slice(), [Effects::Send(batch)] if batch.len() == 1 && batch[0].0 == KeeperId(4))
        );
        assert!(
            observe
                .advance(RoundEvent::Reply(KeeperId(3), observed(1, 1, Vec::new())))
                .is_empty()
        );
        observe.advance::<Vec<u8>>(RoundEvent::Expired(KeeperId(2)));
        assert!(
            matches!(observe.advance(RoundEvent::Reply(KeeperId(4), latest())).as_slice(),
            [Effects::Resolve(ObserveOutcome::Observed { view, .. })] if view.epoch == Some(2) && view.cut == 3 && view.mine)
        );
    }
}
