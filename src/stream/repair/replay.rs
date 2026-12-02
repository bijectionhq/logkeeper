//! Record the actual observations and decisions for Lean replay.

use std::{collections::BTreeMap, fs::OpenOptions, io::Write, path::PathBuf};

use journal_history::{
    KeeperId,
    attest::VerifiedChain,
    kernel::{Ballot, Member, Zone},
};
use serde::Serialize;

use super::{
    decide::{Decision, Due, MemberStatus, Observation, SealResult},
    discovery::CopyProbe,
};

#[derive(Serialize)]
struct RosterMember {
    keeper: u128,
    key: usize,
    zone: usize,
}

#[derive(Clone, Copy, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Status {
    Healthy,
    Silent { for_ms: u64 },
    NotFound,
    Retired,
    Rekeyed,
}

impl From<MemberStatus> for Status {
    fn from(value: MemberStatus) -> Self {
        match value {
            MemberStatus::Healthy => Self::Healthy,
            MemberStatus::Silent { for_ms } => Self::Silent { for_ms },
            MemberStatus::NotFound => Self::NotFound,
            MemberStatus::Retired => Self::Retired,
            MemberStatus::Rekeyed => Self::Rekeyed,
        }
    }
}

#[derive(Serialize)]
struct View {
    promised_epoch: Option<u64>,
    idle_ms: u64,
}

#[derive(Serialize)]
struct Probe {
    keeper: u128,
    view: Option<View>,
}

#[derive(Serialize)]
struct Attempt {
    epoch: u64,
    proposal: u128,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Last {
    Ok,
    Fenced { tenure: &'static str },
    Active,
    Unavailable,
    Unauthorized,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Cause {
    Lost { slot: usize },
    Rotate { slot: usize },
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Answer {
    Healthy,
    Discard { keepers: Vec<u128> },
    Active,
    Unknown,
    Degraded,
    Lost,
    Failed,
    Seal { epoch: u64 },
    RetrySame,
    Reconfigure { cause: Cause, keeper: u128 },
}

#[derive(Serialize)]
struct Input<'a> {
    governing: &'a [RosterMember],
    status: &'a [Status],
    probes: &'a [Probe],
    enrolled: &'a [RosterMember],
    unavailable: &'a [u128],
    spare: Option<u128>,
    orphans: Vec<u128>,
    quiet_ms: u64,
    attempt: Option<Attempt>,
    last: Option<Last>,
}

#[derive(Serialize)]
struct Row<'a> {
    observation: Input<'a>,
    lane_timeout_ms: u64,
    retries_left: u8,
    decision: Answer,
}

pub(super) struct Trace {
    output: PathBuf,
    governing: Vec<RosterMember>,
    status: Vec<Status>,
    probes: Vec<Probe>,
    enrolled: Vec<RosterMember>,
    unavailable: Vec<u128>,
}

impl Trace {
    pub(super) fn new(
        known: &VerifiedChain,
        observation: &Observation<KeeperId, (Member, &Zone)>,
        roster: &BTreeMap<KeeperId, (Member, &Zone)>,
        probes: &BTreeMap<KeeperId, CopyProbe>,
        unavailable: &[KeeperId],
    ) -> Option<Self> {
        let output = PathBuf::from(std::env::var_os("LK_DECIDE_TRACE")?);
        // The model uses natural numbers for keys and zones. Preserve the
        // equality relations by assigning each distinct value its own number.
        let mut keys = BTreeMap::new();
        let mut zones = BTreeMap::new();
        let mut project_member = |member: Member, zone: &Zone| {
            let next_key = keys.len();
            let next_zone = zones.len();
            RosterMember {
                keeper: member.keeper.0,
                key: *keys.entry(member.key).or_insert(next_key),
                zone: *zones.entry(zone.clone()).or_insert(next_zone),
            }
        };
        let enrolled = roster
            .values()
            .map(|&(member, zone)| project_member(member, zone))
            .collect();
        let governing = known
            .ensemble()
            .iter()
            .map(|(member, zone)| project_member(*member, zone))
            .collect();
        let status: Vec<Status> = observation.status.iter().copied().map(Into::into).collect();
        let probes = probes
            .iter()
            .map(|(&keeper, probe)| Probe {
                keeper: keeper.0,
                view: match probe {
                    CopyProbe::Live { promised, idle_ms } => Some(View {
                        promised_epoch: promised.map(|ballot| ballot.epoch),
                        idle_ms: *idle_ms,
                    }),
                    _ => None,
                },
            })
            .collect();
        Some(Self {
            output,
            governing,
            status,
            probes,
            enrolled,
            unavailable: unavailable.iter().map(|keeper| keeper.0).collect(),
        })
    }

    pub(super) fn record(
        &self,
        observation: &Observation<KeeperId, (Member, &Zone)>,
        lane_timeout_ms: u64,
        retries_left: u8,
        attempt: Option<Ballot>,
        last: Option<SealResult>,
        decision: &Decision<'_, KeeperId, (Member, &Zone)>,
    ) {
        let last = last.map(|result| match result {
            SealResult::Sealed => Last::Ok,
            SealResult::Fenced { custody } => Last::Fenced {
                tenure: if custody { "custody" } else { "writer" },
            },
            SealResult::Active => Last::Active,
            SealResult::Unavailable => Last::Unavailable,
            SealResult::Unauthorized => Last::Unauthorized,
        });
        let decision = match decision {
            Decision::Healthy => Answer::Healthy,
            Decision::Discard(keepers) => Answer::Discard {
                keepers: keepers.iter().map(|keeper| keeper.0).collect(),
            },
            Decision::Active => Answer::Active,
            Decision::Unknown => Answer::Unknown,
            Decision::Degraded => Answer::Degraded,
            Decision::Lost => Answer::Lost,
            Decision::Failed => Answer::Failed,
            Decision::Seal { epoch } => Answer::Seal { epoch: *epoch },
            Decision::RetrySame => Answer::RetrySame,
            Decision::Reconfigure { cause, destination } => Answer::Reconfigure {
                cause: match *cause {
                    Due::Lost(slot) => Cause::Lost { slot },
                    Due::Rotate(slot) => Cause::Rotate { slot },
                },
                keeper: destination.0.keeper.0,
            },
        };
        let row = Row {
            observation: Input {
                governing: &self.governing,
                status: &self.status,
                probes: &self.probes,
                enrolled: &self.enrolled,
                unavailable: &self.unavailable,
                spare: observation.destination.map(|(member, _)| member.keeper.0),
                orphans: observation.discard.iter().map(|keeper| keeper.0).collect(),
                quiet_ms: observation.quiet_ms,
                attempt: attempt.map(|b| Attempt {
                    epoch: b.epoch,
                    proposal: b.proposal,
                }),
                last,
            },
            lane_timeout_ms,
            retries_left,
            decision,
        };
        let mut line = serde_json::to_vec(&row).expect("serializable repair observation");
        line.push(b'\n');
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.output)
            .and_then(|mut file| file.write_all(&line))
            .expect("record the decision replay row");
    }
}
