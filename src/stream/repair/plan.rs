//! The pure decisions of the pool manager and the custodian.
//!
//! Both shells gather facts, call one function here, and execute the
//! actions it returns. Nothing here does I/O, reads a clock or keeps state,
//! so the two reconcilers can later merge into one by concatenating their
//! plans (`pool` then `custody`), and every decision is reproducible from
//! its inputs.
//!
//! Safety never rests on these functions. A custody claim is fenced by the
//! keepers' epochs and quiet guard; an extend is admitted only by
//! `extend_ok`; a create on a drained keeper is refused by its
//! `create_floor`; a forget is admitted only by `forget_segment_admits`.
//! A wrong plan costs time, never correctness.

use std::collections::{BTreeMap, BTreeSet};

use journal_history::{
    KeeperId, Lsn, StreamId,
    attest::RosterEntry,
    kernel::{Ensemble, Genesis, Zone},
};
use sha2::{Digest as _, Sha256};

use crate::stream::placement::{
    HostedState, SegmentStatus, can_extend, drained, dues, next_ensemble, zone_cap,
};

// ---------------------------------------------------------------------------
// Sweeps: the only unit of custodian work. One per keeper and cause, never
// per stream.
// ---------------------------------------------------------------------------

/// Why every segment on a keeper is looked at.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum Cause {
    /// The keeper stopped answering for longer than `silent_after`.
    Lost,
    /// The roster no longer names the keeper: a drain or a retired loss.
    Retired,
    /// The keeper holds `excess` more live segments than its low watermark.
    Overloaded { excess: u64 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct Sweep {
    pub(crate) keeper: KeeperId,
    pub(crate) cause: Cause,
}

/// One copy a keeper listed: the segment, whether it is live there, and the
/// ensemble the copy names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Listed {
    pub(crate) segment: StreamId,
    pub(crate) live: bool,
    pub(crate) ensemble: Vec<KeeperId>,
}

/// A segment a sweep must try, and the members worth asking about it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Candidate {
    pub(crate) segment: StreamId,
    pub(crate) ask: Vec<KeeperId>,
}

/// The segments a sweep must try, from the survivors' listings of copies
/// naming `sweep.keeper` (`Lost`, `Retired`) or from the keeper's own
/// listing (`Overloaded`). Deterministic order: by `H(keeper ‖ segment)`, so
/// concurrent pool managers work the same list and an overload sheds the
/// same segments on every attempt.
pub(crate) fn candidates(
    sweep: Sweep,
    listings: &BTreeMap<KeeperId, Vec<Listed>>,
) -> Vec<Candidate> {
    let mut found: BTreeMap<StreamId, BTreeSet<KeeperId>> = BTreeMap::new();
    for (&lister, copies) in listings {
        for copy in copies.iter().filter(|copy| copy.live) {
            if !copy.ensemble.contains(&sweep.keeper) {
                continue;
            }
            // An overloaded keeper still votes; a lost or retired one is
            // not worth asking.
            let answers = matches!(sweep.cause, Cause::Overloaded { .. });
            let ask = found.entry(copy.segment).or_default();
            ask.extend(
                copy.ensemble
                    .iter()
                    .copied()
                    .filter(|keeper| answers || *keeper != sweep.keeper),
            );
            if answers || lister != sweep.keeper {
                ask.insert(lister);
            }
        }
    }
    let mut out: Vec<Candidate> = found
        .into_iter()
        .map(|(segment, ask)| Candidate {
            segment,
            ask: ask.into_iter().collect(),
        })
        .collect();
    out.sort_by_key(|candidate| (rank(sweep.keeper, candidate.segment), candidate.segment));
    out
}

/// How many segments the sweep must move before it is done: all of them for
/// a loss or a retirement, `excess` for an overload (breach-only moves).
pub(crate) fn quota(sweep: Sweep, candidates: usize) -> usize {
    match sweep.cause {
        Cause::Lost | Cause::Retired => candidates,
        Cause::Overloaded { excess } => usize::try_from(excess).unwrap_or(usize::MAX).min(candidates),
    }
}

fn rank(keeper: KeeperId, segment: StreamId) -> u64 {
    let digest = Sha256::new()
        .chain_update(b"logkeeper/sweep/v1\0")
        .chain_update(keeper.0.to_be_bytes())
        .chain_update(segment.0.to_be_bytes())
        .finalize();
    u64::from_be_bytes(digest[..8].try_into().expect("a SHA-256 digest has 32 bytes"))
}

// ---------------------------------------------------------------------------
// Custody of one segment.
// ---------------------------------------------------------------------------

/// What one member answered to `Observe` about a candidate segment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Probe {
    /// A live copy.
    Live {
        promised_epoch: Option<u64>,
        idle_ms: u64,
        /// The copy's committed log ends with `Extend` or `End`.
        terminal: bool,
    },
    /// `NotMember`, `Gone` or `Expired`: the keeper holds no voting copy.
    Absent,
    /// No answer.
    Silent,
}

/// Before claiming: leave the segment alone, or claim custody at `epoch`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Claim {
    /// A committed terminal: the log continues elsewhere (or ended). The
    /// successor is a separate candidate if it names the keeper too.
    Terminal,
    /// A writer committed within the quiet interval. It sees the same cause
    /// in its own `due` and extends under its own tenure; a guarded custody
    /// claim would be refused `Active` anyway.
    Active,
    /// Fewer than a majority of the asked members answered with a live copy:
    /// no seal can succeed until keepers return.
    Unreachable,
    /// Claim `Custody` at `epoch`, guarded by the segment's quiet interval.
    At { epoch: u64 },
    /// Every observed promise is at `u64::MAX`.
    Exhausted,
}

pub(crate) fn claim(n: u8, probes: &[Probe], quiet_ms: u64) -> Claim {
    let mut live = 0;
    let mut max_epoch = 0;
    for probe in probes {
        if let Probe::Live {
            promised_epoch,
            idle_ms,
            terminal,
        } = *probe
        {
            if terminal {
                return Claim::Terminal;
            }
            if idle_ms < quiet_ms {
                return Claim::Active;
            }
            live += 1;
            max_epoch = max_epoch.max(promised_epoch.unwrap_or(0));
        }
    }
    if !journal_history::kernel::authority::majority(n, live) {
        return Claim::Unreachable;
    }
    match max_epoch.checked_add(1) {
        Some(epoch) => Claim::At { epoch },
        None => Claim::Exhausted,
    }
}

/// After a successful custody chain seal of the log's tail.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Move {
    /// The log has ended: nothing to keep sealable.
    Ended,
    /// The tail needs nothing (an earlier extend already moved it).
    Healthy,
    /// The tail cannot commit an extend: a majority of its members is gone.
    /// Positions up to the archive cut are safe; the rest waits for keepers
    /// or for `recover`.
    NoMajority,
    /// No roster ensemble satisfies the zone cap without the due members.
    Degraded,
    /// Extend onto these members.
    Extend(Ensemble),
}

pub(crate) fn after_seal<'a>(
    roster: impl IntoIterator<Item = &'a RosterEntry>,
    log: StreamId,
    tail: &Genesis,
    ended: bool,
    status: &SegmentStatus,
    exclude: &[KeeperId],
) -> Move {
    if ended {
        return Move::Ended;
    }
    if dues(tail, status).is_empty() {
        return Move::Healthy;
    }
    if !can_extend(tail.params.n, status) {
        return Move::NoMajority;
    }
    match next_ensemble(roster, log, tail, status, exclude) {
        Some(members) => Move::Extend(members),
        None => Move::Degraded,
    }
}

// ---------------------------------------------------------------------------
// The pool manager.
// ---------------------------------------------------------------------------

/// An instance's lifecycle hook, as the fleet reports it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Lifecycle {
    /// The launch hook waits for `CompleteLaunch`.
    Launching,
    InService,
    /// The terminate hook waits for `CompleteTerminate`.
    Terminating,
}

/// One keeper instance of the journal's pool.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Instance {
    pub(crate) id: String,
    pub(crate) zone: Zone,
    /// The keeper identity the instance minted on its disk, once published.
    pub(crate) keeper: Option<KeeperId>,
    pub(crate) lifecycle: Lifecycle,
}

/// What the pool manager knows about one keeper this tick.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct KeeperFacts {
    /// The current roster names the keeper.
    pub(crate) enrolled: bool,
    /// How long it has not answered; 0 when it answers.
    pub(crate) silent_for_ms: u64,
    /// The keeper's `create_floor`, when it answered.
    pub(crate) create_floor: Option<Lsn>,
    /// Live segments it lists, when its listing completed.
    pub(crate) live_segments: Option<u64>,
    /// Its copies' states, gathered only while it drains.
    pub(crate) hosted: Option<Vec<HostedState>>,
    /// The possession check of an enrolling keeper failed definitely.
    pub(crate) possession_failed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ZoneCapacity {
    pub(crate) desired: u32,
    pub(crate) running: u32,
}

/// The pool manager's inputs for one tick.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct PoolView {
    pub(crate) roster_end: Lsn,
    pub(crate) instances: Vec<Instance>,
    pub(crate) keepers: BTreeMap<KeeperId, KeeperFacts>,
    pub(crate) zones: BTreeMap<Zone, ZoneCapacity>,
}

/// The pool's per-keeper limits and scaling policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Policy {
    /// The journal's voters per segment (3 for data, 5 for the anchor).
    pub(crate) n: u8,
    /// A keeper silent this long is lost: retired, swept and replaced.
    pub(crate) silent_after_ms: u64,
    /// Breach: more live segments than this moves segments off the keeper.
    pub(crate) segments_high: u64,
    /// A breach sheds down to this many.
    pub(crate) segments_low: u64,
    /// Scaling target: live segments per keeper.
    pub(crate) segments_target: u64,
    pub(crate) min_per_zone: u32,
    pub(crate) max_per_zone: u32,
}

impl Policy {
    /// Every zone keeps enough keepers for a full ensemble's share plus one
    /// replacement, and the hysteresis band is well formed.
    pub(crate) fn valid(&self) -> bool {
        self.n >= 3
            && self.n % 2 == 1
            && self.min_per_zone > u32::from(zone_cap(self.n))
            && self.min_per_zone <= self.max_per_zone
            && self.segments_low < self.segments_high
            && self.segments_target > 0
            && self.segments_target <= self.segments_low
            && self.silent_after_ms > 0
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum Action {
    /// Publish `keeper` → the instance's address in service discovery. A
    /// hint: it confers no vote.
    Register { instance: String, keeper: KeeperId },
    /// Check possession of the keeper's keys and append `Enroll`.
    Enroll { keeper: KeeperId },
    /// Let the launch proceed.
    CompleteLaunch { instance: String },
    /// Abandon the launch: the instance never becomes a keeper.
    AbandonLaunch { instance: String },
    /// Append `Retire`: no new segment will name the keeper.
    Retire { keeper: KeeperId },
    /// Raise the keeper's `create_floor` to the roster position.
    RaiseFloor { keeper: KeeperId, to: Lsn },
    /// Hand a sweep to the custodian.
    Sweep(Sweep),
    /// Ask the keeper to forget what it may and report its copies.
    Forget { keeper: KeeperId },
    /// Keep the terminate hook waiting.
    Heartbeat { instance: String },
    /// Terminate an instance; `replace` keeps the desired count.
    Terminate { instance: String, replace: bool },
    CompleteTerminate { instance: String },
    Deregister { keeper: KeeperId },
    SetDesired { zone: Zone, desired: u32 },
}

/// One reconciliation step of the pool: launches, drains, losses, breaches
/// and capacity. Stateless: the same view yields the same actions, and an
/// action that already took effect is a no-op the next tick.
pub(crate) fn plan(view: &PoolView, policy: &Policy) -> Vec<Action> {
    let mut actions = Vec::new();
    let facts_of = |keeper: KeeperId| view.keepers.get(&keeper).cloned().unwrap_or_default();
    let lost = |facts: &KeeperFacts| facts.silent_for_ms >= policy.silent_after_ms;
    let mut draining_zones: BTreeSet<&str> = BTreeSet::new();

    for instance in &view.instances {
        let Some(keeper) = instance.keeper else {
            // A terminating instance that never published an identity
            // never held a segment.
            if instance.lifecycle == Lifecycle::Terminating {
                actions.push(Action::CompleteTerminate {
                    instance: instance.id.clone(),
                });
            }
            continue;
        };
        let facts = facts_of(keeper);
        match instance.lifecycle {
            Lifecycle::Launching => {
                if facts.enrolled {
                    actions.push(Action::Register {
                        instance: instance.id.clone(),
                        keeper,
                    });
                    actions.push(Action::CompleteLaunch {
                        instance: instance.id.clone(),
                    });
                } else if facts.possession_failed {
                    actions.push(Action::Deregister { keeper });
                    actions.push(Action::AbandonLaunch {
                        instance: instance.id.clone(),
                    });
                } else {
                    actions.push(Action::Register {
                        instance: instance.id.clone(),
                        keeper,
                    });
                    actions.push(Action::Enroll { keeper });
                }
            }
            Lifecycle::Terminating => {
                drain(&mut actions, view, instance, keeper, &facts, lost(&facts), true);
                draining_zones.insert(instance.zone.as_str());
            }
            Lifecycle::InService => {
                if facts.enrolled && lost(&facts) {
                    // Loss: no new placements, every affected segment moves
                    // now, and the instance is replaced by a new identity.
                    actions.push(Action::Retire { keeper });
                    actions.push(Action::Sweep(Sweep {
                        keeper,
                        cause: Cause::Lost,
                    }));
                } else if !facts.enrolled {
                    // Retired (a scale-in choice or a past loss): drain,
                    // then terminate without replacement unless lost.
                    drain(&mut actions, view, instance, keeper, &facts, lost(&facts), false);
                    draining_zones.insert(instance.zone.as_str());
                } else if let Some(live) = facts.live_segments
                    && live > policy.segments_high
                {
                    actions.push(Action::Sweep(Sweep {
                        keeper,
                        cause: Cause::Overloaded {
                            excess: live - policy.segments_low,
                        },
                    }));
                }
            }
        }
    }

    capacity(&mut actions, view, policy, &draining_zones);
    actions.sort();
    actions.dedup();
    actions
}

/// A retired keeper: raise its floor, move its segments, wait for drained,
/// then let it go. A lost keeper cannot report `drained`; its segments are
/// covered by survivors and the archive, and the sweep extends them.
fn drain(
    actions: &mut Vec<Action>,
    view: &PoolView,
    instance: &Instance,
    keeper: KeeperId,
    facts: &KeeperFacts,
    lost: bool,
    terminating: bool,
) {
    if facts.enrolled {
        actions.push(Action::Retire { keeper });
        if terminating {
            actions.push(Action::Heartbeat {
                instance: instance.id.clone(),
            });
        }
        return;
    }
    let cause = if lost { Cause::Lost } else { Cause::Retired };
    actions.push(Action::Sweep(Sweep { keeper, cause }));
    let done = lost || facts.hosted.as_ref().is_some_and(|hosted| drained(hosted.iter().copied()));
    if !done {
        if facts.create_floor.is_none_or(|floor| floor < view.roster_end) {
            actions.push(Action::RaiseFloor {
                keeper,
                to: view.roster_end,
            });
        }
        actions.push(Action::Forget { keeper });
        if terminating {
            actions.push(Action::Heartbeat {
                instance: instance.id.clone(),
            });
        }
        return;
    }
    actions.push(Action::Deregister { keeper });
    if terminating {
        actions.push(Action::CompleteTerminate {
            instance: instance.id.clone(),
        });
    } else {
        actions.push(Action::Terminate {
            instance: instance.id.clone(),
            replace: lost,
        });
    }
}

/// Per-zone capacity with hysteresis: grow one keeper at a time when the
/// zone's live segments exceed `segments_target` per keeper; shrink by
/// retiring the least-loaded keeper only when the zone would stay under
/// target with one fewer, and only one drain per zone at a time. Adding a
/// keeper moves nothing; new segments find it through `place`.
fn capacity(
    actions: &mut Vec<Action>,
    view: &PoolView,
    policy: &Policy,
    draining_zones: &BTreeSet<&str>,
) {
    for (zone, capacity) in &view.zones {
        let serving: Vec<(KeeperId, u64)> = view
            .instances
            .iter()
            .filter(|instance| &instance.zone == zone && instance.lifecycle == Lifecycle::InService)
            .filter_map(|instance| {
                let keeper = instance.keeper?;
                let facts = view.keepers.get(&keeper)?;
                (facts.enrolled && facts.silent_for_ms < policy.silent_after_ms)
                    .then_some((keeper, facts.live_segments?))
            })
            .collect();
        let launching = view
            .instances
            .iter()
            .any(|instance| &instance.zone == zone && instance.lifecycle == Lifecycle::Launching);
        let load: u64 = serving.iter().map(|(_, live)| live).sum();
        let count = u32::try_from(serving.len()).unwrap_or(u32::MAX);
        let wanted = u32::try_from(load.div_ceil(policy.segments_target))
            .unwrap_or(u32::MAX)
            .clamp(policy.min_per_zone, policy.max_per_zone);

        if capacity.desired < policy.min_per_zone
            || (!launching && wanted > count && capacity.desired <= capacity.running)
        {
            let desired = capacity.running.max(capacity.desired).saturating_add(1);
            actions.push(Action::SetDesired {
                zone: zone.clone(),
                desired: desired.clamp(policy.min_per_zone, policy.max_per_zone),
            });
            continue;
        }
        let shrink = count > policy.min_per_zone
            && u64::from(count - 1) * policy.segments_target > load.saturating_mul(2)
            && !launching
            && !draining_zones.contains(zone.as_str());
        if shrink
            && let Some((keeper, _)) = serving
                .iter()
                .min_by_key(|(keeper, live)| (*live, *keeper))
        {
            actions.push(Action::Retire { keeper: *keeper });
        }
    }
}
