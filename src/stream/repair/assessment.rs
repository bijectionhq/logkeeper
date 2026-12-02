//! Project verified authority and keeper replies into the takeover policy.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use journal_history::{
    KeeperId, StreamId,
    attest::VerifiedChain,
    kernel::{Member, Zone},
};
use tokio::time::Instant;

use crate::stream::placement::{MemberStatus, due, kernel::destination};

use super::{
    custodian::Attempt,
    decide::{Decision, Observation, Probe, ProbeView, SealResult, decide},
    discovery::{CopyProbe, Discovery},
};

pub(super) type Silence = BTreeMap<(StreamId, KeeperId), Instant>;

pub(super) struct Assessment<'a> {
    observation: Observation<KeeperId, (Member, &'a Zone)>,
    lane_timeout_ms: u64,
    #[cfg(all(test, feature = "testing"))]
    trace: Option<super::replay::Trace>,
}

impl<'a> Assessment<'a> {
    pub(super) fn new(
        chain: &'a VerifiedChain,
        discovery: &Discovery,
        holders: &BTreeSet<KeeperId>,
        probes: &BTreeMap<KeeperId, CopyProbe>,
        silence: &mut Silence,
        lane_timeout: Duration,
    ) -> Option<Self> {
        let stream = chain.stream();
        let ensemble = chain.ensemble();
        let roster: BTreeMap<_, _> = chain
            .roster_at(chain.roster_end())?
            .map(|entry| (entry.member.keeper, (entry.member, &entry.zone)))
            .collect();

        let now = Instant::now();
        for (&keeper, probe) in probes {
            if matches!(probe, CopyProbe::Silent) {
                silence.entry((stream, keeper)).or_insert(now);
            } else {
                silence.remove(&(stream, keeper));
            }
        }
        let status: Vec<_> = ensemble
            .iter()
            .map(|(member, _)| {
                let keeper = member.keeper;
                match &probes[&keeper] {
                    CopyProbe::Live { .. } => match roster.get(&keeper) {
                        None => MemberStatus::Retired,
                        Some((current, _)) if current.key != member.key => MemberStatus::Rekeyed,
                        Some(_) => MemberStatus::Healthy,
                    },
                    CopyProbe::Silent => MemberStatus::Silent {
                        for_ms: millis(now.duration_since(silence[&(stream, keeper)])),
                    },
                    CopyProbe::Departed | CopyProbe::Gone => MemberStatus::NotFound,
                }
            })
            .collect();

        let members: BTreeSet<_> = ensemble.iter().map(|(member, _)| member.keeper).collect();
        // A complete List with no row establishes a fresh candidate. Observe
        // cannot distinguish an absent copy from a Gone copy.
        let unavailable: Vec<_> = probes
            .iter()
            .filter_map(|(&keeper, probe)| {
                (!matches!(probe, CopyProbe::Live { .. })).then_some(keeper)
            })
            .chain(
                roster
                    .keys()
                    .copied()
                    .filter(|&keeper| !discovery.completed_listing(keeper)),
            )
            .collect();
        let lane_timeout_ms = millis(lane_timeout);
        let target = due(&status, lane_timeout_ms).and_then(|cause| {
            destination(
                roster.values().copied(),
                stream,
                ensemble,
                cause,
                &unavailable,
            )
        });
        let quiet_ms = chain.params().quiet_ms;
        let tip_epoch = chain.epoch_lower_bound().0;
        let discard = probes
            .iter()
            .filter_map(|(&keeper, probe)| {
                let excluded_copy = holders.contains(&keeper) && !members.contains(&keeper);
                (excluded_copy && probe.quiet_before_tip(tip_epoch, quiet_ms)).then_some(keeper)
            })
            .collect();
        let observation = Observation {
            status,
            probes: probes
                .iter()
                .map(|(&keeper, probe)| Probe {
                    member: members.contains(&keeper),
                    view: match probe {
                        CopyProbe::Live { promised, idle_ms } => Some(ProbeView {
                            promised_epoch: promised.map(|ballot| ballot.epoch),
                            idle_ms: *idle_ms,
                        }),
                        _ => None,
                    },
                })
                .collect(),
            destination: target,
            discard,
            quiet_ms,
        };
        Some(Self {
            #[cfg(all(test, feature = "testing"))]
            trace: super::replay::Trace::new(chain, &observation, &roster, probes, &unavailable),
            observation,
            lane_timeout_ms,
        })
    }

    pub(super) fn decide(
        &self,
        last: Option<SealResult>,
        attempt: Option<&Attempt>,
        retries_left: u8,
    ) -> Decision<'_, KeeperId, (Member, &'a Zone)> {
        let decision = decide(
            &self.observation,
            self.lane_timeout_ms,
            last,
            attempt.is_some(),
            retries_left,
        );
        #[cfg(all(test, feature = "testing"))]
        if let Some(trace) = &self.trace {
            trace.record(
                &self.observation,
                self.lane_timeout_ms,
                retries_left,
                attempt.map(Attempt::ballot),
                last,
                &decision,
            );
        }
        decision
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
