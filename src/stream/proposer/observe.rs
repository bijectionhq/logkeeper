//! Read-only discovery and publication confirmation.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

/// A segment needs a reply majority. Linearizable mode also needs a
/// sampled target and confirmation that a majority published it.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out == (
        quorate && (!linearizable || (sampled && published))
    ),
))]
pub(crate) fn result(quorate: bool, linearizable: bool, sampled: bool, published: bool) -> bool {
    quorate && (!linearizable || (sampled && published))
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
    fn both_modes_wait_for_a_segment_majority() {
        assert!(!result(false, false, false, false));
        assert!(!result(false, true, true, true));
        assert!(result(true, false, false, false));
    }

    #[test]
    fn linearizable_observation_waits_for_publication_at_its_target() {
        assert!(!result(true, true, true, covers_target(7, 6)));
        assert!(result(true, true, true, covers_target(7, 7)));
    }
}

#[cfg(not(verus_keep_ghost))]
pub(crate) use machine::*;

#[cfg(not(verus_keep_ghost))]
mod machine {
    use std::collections::BTreeMap;

    use journal_history::{
        KeeperId, Lsn,
        kernel::{
            Ballot, Genesis, KeyDigest, Link, LinkKind, NodeId, Tenure, authority::named_segments,
        },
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

    /// One segment's observed state. Positions are virtual.
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(crate) struct ObservedView {
        pub(crate) cut: u64,
        pub(crate) head: Lsn,
        pub(crate) floor: Lsn,
        pub(crate) epoch: Option<u64>,
        pub(crate) tenure: Option<Tenure>,
        pub(crate) mine: bool,
        /// A committed `End`.
        pub(crate) ended: bool,
        pub(crate) retained_bytes: u64,
        /// The tenure key of the committed newest seal, when a copy synced to
        /// that seal's ballot reported it.
        pub(crate) writer: Option<KeyDigest>,
        /// The node that claimed the committed newest seal (`Ballot::node`),
        /// when a copy synced to that seal's ballot reported it. A redirect
        /// hint (SPEC P1); it decides nothing.
        pub(crate) holder_node: Option<NodeId>,
        /// The tenure of the committed newest seal committed a `Release`.
        pub(crate) released: bool,
        /// That release's addressee, if it named one.
        pub(crate) released_to: Option<NodeId>,
        /// Some copy holds an accepted entry: the segment is on the chain
        /// (`on_chain`, annex 2 §2.2).
        pub(crate) on_chain: bool,
        /// Successors named by `Extend` links any copy holds, with whether
        /// the link lies in some copy's committed prefix.
        pub(crate) named: Vec<(Genesis, bool)>,
        /// CONTRACT §5a: the maximum `last_masking` over the copies that
        /// answered this probe (at least a quorum), capped at `head`. From
        /// the same replies as `head`.
        pub(crate) last_masking: Lsn,
    }

    impl ObservedView {
        /// The current tenure released the log to `node` or to anyone: a
        /// claim by `node` is admitted without waiting for `q_W`.
        pub(crate) fn released_for(&self, node: NodeId) -> bool {
            self.released && self.released_to.is_none_or(|to| to == node)
        }

        /// The successor of a committed `Extend`, if any.
        pub(crate) fn committed_next(&self) -> Option<&Genesis> {
            self.named
                .iter()
                .find(|(_, committed)| *committed)
                .map(|(next, _)| next)
        }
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
        retained_bytes: u64,
        last_masking: Lsn,
        links: Vec<Link>,
        committed_links: u64,
    }

    impl Sample {
        fn eligible(&self, ballot: Option<Ballot>) -> bool {
            self.promised == ballot && self.synced == ballot
        }

        fn committed_chain<'a>(&'a self, known: &'a Known) -> impl Iterator<Item = &'a Link> {
            known
                .links
                .iter()
                .chain(self.links.iter().take(self.committed_links as usize))
        }

        fn confirmable(&self, known: &Known, target: Target) -> bool {
            self.eligible(target.ballot)
                && self.view(known, None).is_some()
                && covers_frontier(target.cut, target.floor.0, self.cut, self.floor.0)
        }

        fn view(&self, known: &Known, caller: Option<Ballot>) -> Option<ObservedView> {
            let mut last_seal = None;
            let mut release = None;
            let mut ended = false;
            let mut length = 0u64;
            for link in self.committed_chain(known) {
                length += 1;
                match &link.kind {
                    LinkKind::Seal { proposal, tenure } => {
                        last_seal = Some((link.epoch, *proposal, *tenure));
                        // A seal opens a tenure and clears any release.
                        release = None;
                    }
                    LinkKind::Release { to } => release = Some(*to),
                    LinkKind::End { .. } => ended = true,
                    LinkKind::Config { .. } | LinkKind::Extend { .. } => {}
                }
            }
            let base = known.base();
            let head = Lsn(base.0.checked_add(self.cut.checked_sub(length)?)?);
            if self.cut > self.len
                || self.floor <= base
                || self.floor.0.checked_sub(1)? > head.0
                || self.committed_links > self.links.len() as u64
            {
                return None;
            }
            let sealed = |ballot: Ballot| {
                last_seal == Some((ballot.epoch, ballot.proposal, ballot.tenure))
            };
            let mine = caller.is_some_and(|ballot| self.eligible(Some(ballot)) && sealed(ballot));
            let claimer = self.synced.filter(|ballot| sealed(*ballot));
            let writer = claimer.map(|ballot| ballot.identity);
            let holder_node = claimer.map(|ballot| ballot.node);
            Some(ObservedView {
                cut: self.cut,
                head,
                floor: self.floor,
                epoch: last_seal.map(|(epoch, _, _)| epoch),
                tenure: last_seal.map(|(_, _, tenure)| tenure),
                mine,
                ended,
                retained_bytes: self.retained_bytes,
                writer,
                holder_node,
                released: release.is_some(),
                released_to: release.flatten(),
                on_chain: self.len > 0,
                named: Vec::new(),
                last_masking: self.last_masking.min(head),
            })
        }
    }

    enum Slot {
        Pending,
        Observed(Sample),
        Refused(Vote),
    }

    /// Observation of one segment: Acknowledged needs a reply majority of
    /// the segment's ensemble; Linearizable also a majority that published
    /// the pinned target.
    pub(crate) struct Observe {
        known: Known,
        mode: ObserveMode,
        retries: u32,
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
                observed_floor: Lsn(known.base().0 + 1),
                known,
                mode,
                retries,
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
            let ensemble = self.known.genesis.members.clone();
            let caller = match self.mode {
                ObserveMode::Acknowledged => None,
                ObserveMode::Linearizable(caller) => caller,
            };
            let mut sends = Vec::new();
            for (member, _) in &ensemble {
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
            if ensemble.is_empty() {
                return self.finish(ObserveOutcome::Refused(Failure::Unavailable));
            }
            let mut sampled = None;
            let confirmed = match self.mode {
                ObserveMode::Acknowledged => {
                    let usable = |sample: &Sample| sample.view(&self.known, None).is_some();
                    if result(self.quorate(usable), false, false, false) {
                        self.samples()
                            .filter(|(_, sample)| usable(sample))
                            .max_by_key(|(_, sample)| (sample.cut, sample.floor))
                    } else {
                        None
                    }
                }
                ObserveMode::Linearizable(_) => {
                    let quorate = self.quorate(|_| true);
                    sampled = self.target;
                    if sampled.is_none() && quorate {
                        sampled = self.sample_target();
                    }
                    let published = sampled.and_then(|target| self.published_sample(target));
                    if result(quorate, true, sampled.is_some(), published.is_some()) {
                        published
                    } else {
                        None
                    }
                }
            };
            if let Some((keeper, sample)) = confirmed {
                let mut view = sample.view(&self.known, caller).unwrap();
                view.on_chain = self.samples().any(|(_, sample)| sample.len > 0);
                view.named = self.named();
                // Every committed masking record is on some copy of any
                // quorum; a copy's truncated tail only over-reports.
                view.last_masking = self
                    .samples()
                    .map(|(_, sample)| sample.last_masking)
                    .chain([self.known.genesis.masking_base()])
                    .max()
                    .unwrap_or(Lsn(0))
                    .min(view.head);
                return self.finish(ObserveOutcome::Observed { keeper, view });
            }
            if missing_majority(&ensemble, |keeper| self.vote(keeper)) {
                // Forgotten, never created, or below a create floor here.
                self.done = true;
                return vec![Effects::Locate];
            }
            if has_majority(&ensemble, |keeper| {
                self.vote(keeper) == Some(Vote::Unauthorized)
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

        fn named(&self) -> Vec<(Genesis, bool)> {
            let replies: Vec<(&[Link], u64)> = self
                .samples()
                .map(|(_, sample)| (sample.links.as_slice(), sample.committed_links))
                .collect();
            named_segments(&replies)
                .into_iter()
                .map(|named| (named.next, named.committed))
                .collect()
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
                retained_bytes,
                last_masking,
                links,
                committed_links,
                ..
            }) = reply
            {
                let sample = Sample {
                    len,
                    cut,
                    floor,
                    promised,
                    synced,
                    retained_bytes,
                    last_masking,
                    links,
                    committed_links,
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

        fn quorate(&self, eligible: impl Fn(&Sample) -> bool) -> bool {
            has_majority(&self.known.genesis.members, |keeper| {
                self.sample(keeper).is_some_and(&eligible)
            })
        }

        fn sample_target(&self) -> Option<AcceptedTarget> {
            let (_, newest) = self
                .samples()
                .filter(|(_, sample)| {
                    sample.eligible(sample.promised)
                        && self.quorate(|other| other.eligible(sample.promised))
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
                        && self.quorate(|other| {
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
