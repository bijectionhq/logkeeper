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
        kernel::{Ballot, Ensemble, Link, LinkKind, Tenure},
    };

    use crate::stream::{
        keeper::kernel::{KReply, KRequest},
        proposer::{
            outcome::{Failure, Vote, has_majority, missing_majority},
            seal::{Effects, Known, RoundEvent},
        },
    };

    use super::{covers_target, result, spend_retry};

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
    struct Target {
        ballot: Option<Ballot>,
        cut: u64,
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

        fn view(&self, known: &Known, caller: Option<Ballot>) -> Option<ObservedView> {
            let chain = known
                .links
                .iter()
                .chain(&self.links)
                .enumerate()
                .take_while(|(index, link)| link.at.0.saturating_add(*index as u64) < self.cut);
            let mut last_seal = None;
            let mut ended = false;
            let mut length = 0;
            for (_, link) in chain {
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

    pub(crate) struct Observe {
        known: Known,
        mode: ObserveMode,
        retries: u32,
        discovered: Vec<Vec<Link>>,
        slots: BTreeMap<KeeperId, Slot>,
        target: Option<Target>,
        started: bool,
        retry: bool,
        done: bool,
    }

    impl Observe {
        pub(crate) fn new(known: Known, mode: ObserveMode, retries: u32) -> Self {
            Self {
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
            let usable = |sample: &Sample| sample.view(&self.known, None).is_some();
            let quorate = |ensemble, eligible: &dyn Fn(&Sample) -> bool| {
                has_majority(ensemble, |keeper| self.sample(keeper).is_some_and(eligible))
            };
            let known_ok = quorate(known, &usable);
            let named_ok = named.iter().all(|ensemble| quorate(ensemble, &usable));
            let best = |eligible: &dyn Fn(&Sample) -> bool| {
                self.slots
                    .keys()
                    .copied()
                    .filter_map(|keeper| {
                        self.sample(keeper)
                            .filter(|sample| eligible(sample))
                            .map(|sample| (keeper, sample))
                    })
                    .max_by_key(|(_, sample)| (sample.cut, sample.floor))
            };
            let mut sampled = None;
            let confirmed = match self.mode {
                ObserveMode::Acknowledged if result(known_ok, named_ok, false, false, false) => {
                    best(&usable)
                }
                ObserveMode::Acknowledged => None,
                ObserveMode::Linearizable(_) => {
                    sampled = self.target.or_else(|| self.sample_target(&ensembles));
                    sampled.and_then(|target| {
                        let confirms = |sample: &Sample| {
                            usable(sample)
                                && sample.eligible(target.ballot)
                                && covers_target(target.cut, sample.cut)
                        };
                        let published = ensembles
                            .iter()
                            .all(|ensemble| quorate(ensemble, &confirms));
                        result(known_ok, named_ok, true, true, published)
                            .then(|| best(&confirms))
                            .flatten()
                    })
                }
            };
            if let Some((keeper, sample)) = confirmed {
                let view = sample.view(&self.known, caller).unwrap();
                return self.finish(ObserveOutcome::Observed { keeper, view });
            }
            if missing_majority(known, |keeper| self.vote(keeper)) {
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
                Slot::Observed(Sample {
                    len,
                    cut,
                    floor,
                    promised,
                    synced,
                    ended,
                    retained_bytes,
                    links,
                })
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

        fn sample_target(&self, ensembles: &[Ensemble]) -> Option<Target> {
            let samples = || self.slots.keys().filter_map(|keeper| self.sample(*keeper));
            let ballot = samples()
                .max_by_key(|sample| sample.promised.map(|ballot| ballot.epoch))?
                .promised;
            if !ensembles.iter().all(|ensemble| {
                has_majority(ensemble, |keeper| {
                    self.sample(keeper)
                        .is_some_and(|sample| sample.eligible(ballot))
                })
            }) {
                return None;
            }
            let cut = samples()
                .filter(|sample| sample.eligible(ballot))
                .map(|sample| sample.len)
                .max()?;
            Some(Target { ballot, cut })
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
        kernel::{Link, LinkKind, Tenure},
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
        KReply::Observed {
            len,
            cut,
            links,
            floor: Lsn(1),
            promised: Some(ballot(1)),
            synced: Some(ballot(1)),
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
}
