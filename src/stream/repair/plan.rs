//! The pure decisions of the Logkeeper reconciler (SPEC §5.11, OD-SP10, R5).
//!
//! The reconciler has four classes: `roster`, `custody`, `deploy` and
//! `drill`. Each tick it observes, calls the functions here, and runs the
//! acts they return through the act port (`steward`), one token of the
//! act's class each. Nothing here does I/O, reads a clock or keeps state,
//! so every decision is reproducible from its inputs.
//!
//! [`Act`] is the declared effect set: the reconciler can do nothing that
//! is not one of its variants. None of them is a `Writer` claim on a
//! database log, a data append, a database `trim`, an `end`, a `remove` or a
//! `destroy` (R5). The only appends are roster records and roster snapshots
//! on the journal's own log.
//!
//! Safety never rests on these functions. A custody claim is admitted by the
//! keepers (release or quiet, steward role in the genesis cell); a custody
//! extend must keep both scopes, the parameters and the durability, which
//! keepers check; a create on a drained keeper is refused by its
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
// Classes and the declared effect set.
// ---------------------------------------------------------------------------

/// A reconciler class. Each has its own token bucket (OD-SP10).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub(crate) enum Class {
    /// Keeper count and membership: ASG hooks, `Enroll`, `Retire`, floors,
    /// forgetting, capacity and roster snapshots.
    Roster,
    /// Steward `claim(Custody)` → scope-preserving `extend` → `release`.
    Custody,
    /// Keeper binary rollout, one keeper at a time.
    Deploy,
    /// Archive verification and seal-and-extend drills on idle logs.
    Drill,
}

impl Class {
    pub(crate) const ALL: [Self; 4] = [Self::Roster, Self::Custody, Self::Deploy, Self::Drill];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Roster => "roster",
            Self::Custody => "custody",
            Self::Deploy => "deploy",
            Self::Drill => "drill",
        }
    }
}

/// Every effect the reconciler may have (R5). Why a duplicate of each is
/// harmless (R9) is stated on the variant; replicas run without election.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum Act {
    // ---- roster ----------------------------------------------------------
    /// Publish `keeper` → the instance's address in service discovery. A
    /// hint that confers no vote. Duplicate: the same registration.
    Register { instance: String, keeper: KeeperId },
    /// Remove the discovery record. Duplicate: already absent.
    Deregister { keeper: KeeperId },
    /// Check possession of the keeper's keys and append `Enroll`.
    /// Duplicate: idempotent by keeper id (the roster already names it).
    Enroll { keeper: KeeperId },
    /// Complete the launch hook (`proceed = false` abandons the launch).
    /// Duplicate: the hook token completes once.
    CompleteLaunch { instance: String, proceed: bool },
    /// Append `Retire`: no new segment will name the keeper. Duplicate:
    /// idempotent by keeper id.
    Retire { keeper: KeeperId },
    /// `RaiseCreateFloor` on the keeper to the roster position. Duplicate:
    /// the floor is monotone.
    RaiseFloor { keeper: KeeperId, to: Lsn },
    /// Ask a draining keeper to check what it may forget. Duplicate: the
    /// keeper admits only what `forget_segment_admits` allows.
    Forget { keeper: KeeperId },
    /// Keep the terminate hook waiting. Duplicate: a second heartbeat.
    Heartbeat { instance: String },
    /// Terminate a drained instance; `replace` keeps the desired count.
    /// Duplicate: the instance is already terminating.
    Terminate { instance: String, replace: bool },
    /// Duplicate: the hook token completes once.
    CompleteTerminate { instance: String },
    /// Duplicate: the same value written twice.
    SetDesired { zone: Zone, desired: u32 },
    /// Under a `Writer` tenure on the journal's own log: extend it onto the
    /// same members and append the folded roster as a `Snapshot` record, the
    /// first of the new segment, so roster readers fold from there instead
    /// of from position 1. Duplicate: rechecked under the tenure; claims
    /// fence each other, so at most one snapshot per tail.
    Snapshot,

    // ---- custody ---------------------------------------------------------
    /// Steward `claim(Custody)` on the candidate's log → `extend` away from
    /// every due member, scopes unchanged → `release(None)`. Duplicate: a
    /// second claim fences the first; the loser retries later (liveness
    /// only). Work is partitioned by `rank(segment, replicas)`.
    Extend { candidate: Candidate, sweep: Sweep },

    // ---- deploy ----------------------------------------------------------
    /// Set the keeper's pinned binary; its host supervisor restarts it in
    /// place. Duplicate: the same value written twice, and the plan pins
    /// only while no other keeper is in flight.
    Pin { instance: String, version: String },

    // ---- drill -----------------------------------------------------------
    /// Read the candidate's archived slices and verify them
    /// (`verify_snapshot`, then a record sample). Read-only; its output is
    /// an alarm.
    Verify { candidate: Candidate },
    /// A seal-and-extend drill on an idle, released log: the custody path
    /// onto the same members. Duplicate: as `Extend`.
    Drill { candidate: Candidate },
}

impl Act {
    pub(crate) fn class(&self) -> Class {
        match self {
            Self::Register { .. }
            | Self::Deregister { .. }
            | Self::Enroll { .. }
            | Self::CompleteLaunch { .. }
            | Self::Retire { .. }
            | Self::RaiseFloor { .. }
            | Self::Forget { .. }
            | Self::Heartbeat { .. }
            | Self::Terminate { .. }
            | Self::CompleteTerminate { .. }
            | Self::SetDesired { .. }
            | Self::Snapshot => Class::Roster,
            Self::Extend { .. } => Class::Custody,
            Self::Pin { .. } => Class::Deploy,
            Self::Verify { .. } | Self::Drill { .. } => Class::Drill,
        }
    }
}

// ---------------------------------------------------------------------------
// Partitioning between replicas (R9). A hint: every act is duplicate-safe,
// so a disagreement on the replica set only duplicates work.
// ---------------------------------------------------------------------------

/// The reconciler replicas of this cell (or region) as the fleet lists them.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Partition {
    /// This replica's id, when the platform reports it.
    pub(crate) me: Option<String>,
    pub(crate) replicas: BTreeSet<String>,
}

impl Partition {
    /// Whether this replica owns `key`: it ranks first by
    /// `H(replica ‖ key)`. A replica that does not know itself, or that the
    /// listing does not name yet, owns everything.
    pub(crate) fn owns(&self, key: &[u8]) -> bool {
        let Some(me) = &self.me else {
            return true;
        };
        if !self.replicas.contains(me) {
            return true;
        }
        self.replicas
            .iter()
            .max_by(|a, b| {
                partition_score(a, key)
                    .cmp(&partition_score(b, key))
                    .then_with(|| b.cmp(a))
            })
            .is_some_and(|owner| owner == me)
    }

    pub(crate) fn owns_segment(&self, segment: StreamId) -> bool {
        self.owns(&segment.0.to_be_bytes())
    }
}

fn partition_score(replica: &str, key: &[u8]) -> u64 {
    let digest = Sha256::new()
        .chain_update(b"logkeeper/reconcile/partition/v1\0")
        .chain_update((replica.len() as u64).to_be_bytes())
        .chain_update(replica.as_bytes())
        .chain_update(key)
        .finalize();
    u64::from_be_bytes(digest[..8].try_into().expect("a SHA-256 digest has 32 bytes"))
}

// ---------------------------------------------------------------------------
// Custody: sweeps, one per keeper and cause, never per stream.
// ---------------------------------------------------------------------------

/// Why every segment naming a keeper is looked at.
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

/// A segment to work on, and the members worth asking about it.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct Candidate {
    pub(crate) segment: StreamId,
    pub(crate) ask: Vec<KeeperId>,
}

/// The segments a sweep must try, from the survivors' keeper-local
/// enumerations of copies naming `sweep.keeper` (`Lost`, `Retired`) or from
/// the keeper's own listing (`Overloaded`), restricted to the segments this
/// replica owns. Deterministic order: by `H(keeper ‖ segment)`, so an
/// overload sheds the same segments on every attempt.
pub(crate) fn candidates(
    sweep: Sweep,
    listings: &BTreeMap<KeeperId, Vec<Listed>>,
    partition: &Partition,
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
        .filter(|(segment, _)| partition.owns_segment(*segment))
        .map(|(segment, ask)| Candidate {
            segment,
            ask: ask.into_iter().collect(),
        })
        .collect();
    out.sort_by_key(|candidate| {
        (
            rank(b"logkeeper/sweep/v1\0", &sweep.keeper.0.to_be_bytes(), candidate.segment),
            candidate.segment,
        )
    });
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

fn rank(tag: &[u8], salt: &[u8], segment: StreamId) -> u64 {
    let digest = Sha256::new()
        .chain_update(tag)
        .chain_update(salt)
        .chain_update(segment.0.to_be_bytes())
        .finalize();
    u64::from_be_bytes(digest[..8].try_into().expect("a SHA-256 digest has 32 bytes"))
}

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

/// Why the custody path runs on a log.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Purpose {
    /// Extend away from the members a sweep found due.
    Repair(Sweep),
    /// A seal-and-extend drill: only on a released log, and it extends even
    /// when every member is healthy.
    Drill,
}

/// Before claiming: leave the log alone, or claim custody at `epoch`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Claim {
    /// A committed terminal: the log continues elsewhere (or ended). The
    /// successor is a separate candidate if it names the keeper too.
    Terminal,
    /// A writer tenure that is neither released nor quiet: its holder sees
    /// the same cause in its own `due` and extends under its own tenure; the
    /// keepers would refuse the claim `Active` anyway. A drill also leaves
    /// every unreleased log alone.
    Active,
    /// Fewer than a majority of the asked members answered with a live copy:
    /// no claim can succeed until keepers return.
    Unreachable,
    /// Claim `Custody` at `epoch`.
    At { epoch: u64 },
    /// Every observed promise is at `u64::MAX`.
    Exhausted,
}

/// Whether to claim. `released` is `head_lin`'s report that the current
/// tenure committed a release addressed to nobody (`released ∧ released_to
/// = None`): the keepers then grant a claim at once. A release addressed to
/// a node is that node's to take, so it counts as unreleased here, and like
/// any other tenure it is claimable only after the genesis's `q_W` of quiet.
/// The keepers decide either way.
pub(crate) fn claim(n: u8, probes: &[Probe], quiet_ms: u64, released: bool, purpose: Purpose) -> Claim {
    if matches!(purpose, Purpose::Drill) && !released {
        return Claim::Active;
    }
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
            if !released && idle_ms < quiet_ms {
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

/// After a successful custody claim of the log's tail.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Move {
    /// The log has ended: nothing to keep sealable.
    Ended,
    /// The tail needs nothing (an earlier extend already moved it).
    Healthy,
    /// The tail cannot commit an extend: a majority of its members is gone.
    /// Positions up to the archive cut are safe; the rest waits for keepers
    /// or for declared-loss salvage.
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
    purpose: Purpose,
) -> Move {
    if ended {
        return Move::Ended;
    }
    if dues(tail, status).is_empty() {
        return match purpose {
            // The drill exercises claim, extend and release end to end; the
            // members stay where they are.
            Purpose::Drill => Move::Extend(tail.members.clone()),
            Purpose::Repair(_) => Move::Healthy,
        };
    }
    if !can_extend(tail.params.n, status) {
        return Move::NoMajority;
    }
    match next_ensemble(roster, log, tail, status, exclude) {
        Some(members) => Move::Extend(members),
        None => Move::Degraded,
    }
}

/// The custody extend rule (SPEC P1, OD-SP5): an `Extend` committed under a
/// `Custody` tenure keeps `writer_scope`, `reader_scope`, `params`,
/// `durability`, `config` and the journal, and changes only the members. Keepers
/// enforce it; the act port checks it before sending so a bug here is a
/// local failure, never a refused round.
pub(crate) fn custody_preserves(tail: &Genesis, next: &Genesis) -> bool {
    next.writer_scope == tail.writer_scope
        && next.reader_scope == tail.reader_scope
        && next.params == tail.params
        && next.durability == tail.durability
        && next.config == tail.config
        && next.journal == tail.journal
}

// ---------------------------------------------------------------------------
// Roster: launches, drains, losses, breaches, capacity and snapshots.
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
    /// The binary the deploy class pinned for it, if any.
    pub(crate) pinned: Option<String>,
    /// The binary its host supervisor last started.
    pub(crate) running: Option<String>,
}

/// What the reconciler knows about one keeper this tick.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct KeeperFacts {
    /// The current roster names the keeper.
    pub(crate) enrolled: bool,
    /// How long it has not answered; 0 when it answers.
    pub(crate) silent_for_ms: u64,
    /// How long it has answered without a gap; 0 when it does not.
    pub(crate) answering_for_ms: u64,
    /// The keeper's `create_floor`, when it answered.
    pub(crate) create_floor: Option<Lsn>,
    /// Live segments it lists, when its listing completed.
    pub(crate) live_segments: Option<u64>,
    /// The other voters of its live copies, when its listing completed.
    pub(crate) peers: Option<BTreeSet<KeeperId>>,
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

/// The reconciler's observation for one tick.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct View {
    pub(crate) roster_end: Lsn,
    pub(crate) instances: Vec<Instance>,
    pub(crate) keepers: BTreeMap<KeeperId, KeeperFacts>,
    pub(crate) zones: BTreeMap<Zone, ZoneCapacity>,
    /// The keeper binary the owner wants everywhere.
    pub(crate) target: Option<String>,
    /// The roster end at the last completed snapshot check; `None` before
    /// the first one.
    pub(crate) snapshot_checked: Option<Lsn>,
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
    /// A roster reader folds at most about twice this many records past the
    /// newest snapshot.
    pub(crate) snapshot_every: u64,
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
            && self.snapshot_every > 0
    }
}

/// The roster class's output: its own acts, and the sweeps it hands to the
/// custody class.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct RosterPlan {
    pub(crate) acts: Vec<Act>,
    pub(crate) sweeps: Vec<Sweep>,
}

/// One reconciliation of the roster: launches, drains, losses, breaches,
/// capacity and snapshots. Stateless: the same view yields the same plan,
/// and an act that already took effect is a no-op the next tick.
pub(crate) fn roster(view: &View, policy: &Policy) -> RosterPlan {
    let mut plan = RosterPlan::default();
    let facts_of = |keeper: KeeperId| view.keepers.get(&keeper).cloned().unwrap_or_default();
    let lost = |facts: &KeeperFacts| facts.silent_for_ms >= policy.silent_after_ms;
    let mut draining_zones: BTreeSet<&str> = BTreeSet::new();

    for instance in &view.instances {
        let Some(keeper) = instance.keeper else {
            // A terminating instance that never published an identity
            // never held a segment.
            if instance.lifecycle == Lifecycle::Terminating {
                plan.acts.push(Act::CompleteTerminate {
                    instance: instance.id.clone(),
                });
            }
            continue;
        };
        let facts = facts_of(keeper);
        match instance.lifecycle {
            Lifecycle::Launching => {
                if facts.enrolled {
                    plan.acts.push(Act::Register {
                        instance: instance.id.clone(),
                        keeper,
                    });
                    plan.acts.push(Act::CompleteLaunch {
                        instance: instance.id.clone(),
                        proceed: true,
                    });
                } else if facts.possession_failed {
                    plan.acts.push(Act::Deregister { keeper });
                    plan.acts.push(Act::CompleteLaunch {
                        instance: instance.id.clone(),
                        proceed: false,
                    });
                } else {
                    plan.acts.push(Act::Register {
                        instance: instance.id.clone(),
                        keeper,
                    });
                    plan.acts.push(Act::Enroll { keeper });
                }
            }
            Lifecycle::Terminating => {
                drain(&mut plan, view, instance, keeper, &facts, lost(&facts), true);
                draining_zones.insert(instance.zone.as_str());
            }
            Lifecycle::InService => {
                if facts.enrolled && lost(&facts) {
                    // Loss: no new placements, every affected segment moves
                    // now, and the instance is replaced by a new identity.
                    plan.acts.push(Act::Retire { keeper });
                    plan.sweeps.push(Sweep {
                        keeper,
                        cause: Cause::Lost,
                    });
                } else if !facts.enrolled {
                    // Retired (a scale-in choice or a past loss): drain,
                    // then terminate without replacement unless lost.
                    drain(&mut plan, view, instance, keeper, &facts, lost(&facts), false);
                    draining_zones.insert(instance.zone.as_str());
                } else if let Some(live) = facts.live_segments
                    && live > policy.segments_high
                {
                    plan.sweeps.push(Sweep {
                        keeper,
                        cause: Cause::Overloaded {
                            excess: live - policy.segments_low,
                        },
                    });
                }
            }
        }
    }

    capacity(&mut plan.acts, view, policy, &draining_zones);
    if snapshot_check_due(view.snapshot_checked, view.roster_end, policy.snapshot_every) {
        plan.acts.push(Act::Snapshot);
    }
    plan.acts.sort();
    plan.acts.dedup();
    plan.sweeps.sort();
    plan.sweeps.dedup();
    plan
}

/// Check the journal log's tail again once `every` roster records were
/// appended since the last check (and once at start). Between checks the
/// tail grows by at most `every`, so a reader folds at most about `2·every`
/// records past the newest snapshot.
pub(crate) fn snapshot_check_due(checked: Option<Lsn>, roster_end: Lsn, every: u64) -> bool {
    checked.is_none_or(|at| roster_end.0 >= at.0.saturating_add(every))
}

/// Under the claimed tenure: whether the journal log's tail segment, which
/// spans `(base, head]`, holds enough roster records to start a new one with
/// a snapshot. The newest snapshot is always the first record of some
/// segment, so a tail at most `every` long bounds the reader's fold.
pub(crate) fn snapshot_due(base: Lsn, head: Lsn, every: u64) -> bool {
    head.0.saturating_sub(base.0) >= every
}

/// A retired keeper: raise its floor, move its segments, wait for drained,
/// then let it go. A lost keeper cannot report `drained`; its segments are
/// covered by survivors and the archive, and the sweep extends them.
fn drain(
    plan: &mut RosterPlan,
    view: &View,
    instance: &Instance,
    keeper: KeeperId,
    facts: &KeeperFacts,
    lost: bool,
    terminating: bool,
) {
    if facts.enrolled {
        plan.acts.push(Act::Retire { keeper });
        if terminating {
            plan.acts.push(Act::Heartbeat {
                instance: instance.id.clone(),
            });
        }
        return;
    }
    let cause = if lost { Cause::Lost } else { Cause::Retired };
    plan.sweeps.push(Sweep { keeper, cause });
    let done = lost || facts.hosted.as_ref().is_some_and(|hosted| drained(hosted.iter().copied()));
    if !done {
        if facts.create_floor.is_none_or(|floor| floor < view.roster_end) {
            plan.acts.push(Act::RaiseFloor {
                keeper,
                to: view.roster_end,
            });
        }
        plan.acts.push(Act::Forget { keeper });
        if terminating {
            plan.acts.push(Act::Heartbeat {
                instance: instance.id.clone(),
            });
        }
        return;
    }
    plan.acts.push(Act::Deregister { keeper });
    if terminating {
        plan.acts.push(Act::CompleteTerminate {
            instance: instance.id.clone(),
        });
    } else {
        plan.acts.push(Act::Terminate {
            instance: instance.id.clone(),
            replace: lost,
        });
    }
}

/// Per-zone capacity with hysteresis: grow one keeper at a time when the
/// zone's live segments exceed `segments_target` per keeper; shrink by
/// retiring the least-loaded keeper only when the zone would stay under
/// target with one fewer, and only one drain per zone at a time. Adding a
/// keeper moves nothing; new segments find it through `place`. The roster
/// class is the only decider of the keeper count (R8).
fn capacity(acts: &mut Vec<Act>, view: &View, policy: &Policy, draining_zones: &BTreeSet<&str>) {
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
            acts.push(Act::SetDesired {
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
            && let Some((keeper, _)) = serving.iter().min_by_key(|(keeper, live)| (*live, *keeper))
        {
            acts.push(Act::Retire { keeper: *keeper });
        }
    }
}

// ---------------------------------------------------------------------------
// Deploy: roll the keeper binary one keeper at a time, zone by zone.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DeployPolicy {
    /// A restarted keeper counts as caught up once it has answered this long.
    pub(crate) settle_ms: u64,
}

/// Whether `instance` is an in-service, enrolled keeper that runs what it is
/// pinned to and has answered for `settle_ms`.
fn settled(view: &View, instance: &Instance, policy: &DeployPolicy) -> bool {
    let Some(facts) = instance.keeper.and_then(|keeper| view.keepers.get(&keeper)) else {
        return false;
    };
    instance
        .pinned
        .as_ref()
        .is_none_or(|pinned| instance.running.as_ref() == Some(pinned))
        && facts.silent_for_ms == 0
        && facts.answering_for_ms >= policy.settle_ms
}

fn serving(view: &View) -> impl Iterator<Item = &Instance> {
    view.instances.iter().filter(|instance| {
        instance.lifecycle == Lifecycle::InService
            && instance
                .keeper
                .and_then(|keeper| view.keepers.get(&keeper))
                .is_some_and(|facts| facts.enrolled)
    })
}

/// In-service keepers that do not run the target binary.
pub(crate) fn behind(view: &View) -> u64 {
    let Some(target) = view.target.as_deref() else {
        return 0;
    };
    serving(view)
        .filter(|instance| instance.running.as_deref() != Some(target))
        .count() as u64
}

/// At most one `Pin`, and only while every serving keeper is settled, so
/// at most one keeper restarts at a time and never while another is down.
/// The keeper chosen is the first behind the target, zone by zone, whose
/// every live copy has its other voters answering and enrolled: its
/// restart then costs no segment its majority. Only the replica that owns
/// the deploy key pins.
pub(crate) fn deploy(view: &View, policy: &DeployPolicy, partition: &Partition) -> Vec<Act> {
    let Some(target) = view.target.as_deref() else {
        return Vec::new();
    };
    if !partition.owns(b"deploy") {
        return Vec::new();
    }
    if serving(view).any(|instance| !settled(view, instance, policy)) {
        return Vec::new();
    }
    let healthy = |keeper: &KeeperId| {
        view.keepers
            .get(keeper)
            .is_some_and(|facts| facts.enrolled && facts.silent_for_ms == 0)
    };
    let mut behind: Vec<&Instance> = serving(view)
        .filter(|instance| {
            instance.running.as_deref() != Some(target) && instance.pinned.as_deref() != Some(target)
        })
        .collect();
    behind.sort_by(|a, b| (&a.zone, a.keeper).cmp(&(&b.zone, b.keeper)));
    behind
        .into_iter()
        .find(|instance| {
            instance
                .keeper
                .and_then(|keeper| view.keepers.get(&keeper))
                .and_then(|facts| facts.peers.as_ref())
                .is_some_and(|peers| peers.iter().all(healthy))
        })
        .map(|instance| Act::Pin {
            instance: instance.id.clone(),
            version: target.to_owned(),
        })
        .into_iter()
        .collect()
}

// ---------------------------------------------------------------------------
// Drill: archive verification and seal-and-extend drills on idle logs.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DrillPolicy {
    /// Segments drilled per round, across the pool.
    pub(crate) per_round: usize,
}

/// A keeper's drill sample for `round`: its `k` live copies of lowest
/// `H(round ‖ segment)`, with the members worth asking. Computed during the
/// roster observation from the listing it already reads.
pub(crate) fn sample(round: u64, keeper: KeeperId, copies: &[Listed], k: usize) -> Vec<(u64, Candidate)> {
    let mut out: Vec<(u64, Candidate)> = copies
        .iter()
        .filter(|copy| copy.live)
        .map(|copy| {
            let mut ask: BTreeSet<KeeperId> = copy.ensemble.iter().copied().collect();
            ask.insert(keeper);
            (
                rank(b"logkeeper/drill/v1\0", &round.to_be_bytes(), copy.segment),
                Candidate {
                    segment: copy.segment,
                    ask: ask.into_iter().collect(),
                },
            )
        })
        .collect();
    out.sort();
    out.truncate(k);
    out
}

/// The round's drills: the `per_round` lowest-ranked sampled segments this
/// replica owns, each verified against the archive and then drilled through
/// the custody path (which leaves it alone unless it is released).
pub(crate) fn drill(
    samples: impl IntoIterator<Item = (u64, Candidate)>,
    policy: &DrillPolicy,
    partition: &Partition,
) -> Vec<Act> {
    let mut chosen: BTreeMap<StreamId, (u64, Candidate)> = BTreeMap::new();
    for (score, candidate) in samples {
        if !partition.owns_segment(candidate.segment) {
            continue;
        }
        chosen
            .entry(candidate.segment)
            .and_modify(|(_, known)| {
                let ask: BTreeSet<KeeperId> = known.ask.iter().chain(&candidate.ask).copied().collect();
                known.ask = ask.into_iter().collect();
            })
            .or_insert((score, candidate));
    }
    let mut ranked: Vec<(u64, Candidate)> = chosen.into_values().collect();
    ranked.sort();
    ranked
        .into_iter()
        .take(policy.per_round)
        .flat_map(|(_, candidate)| {
            [
                Act::Verify {
                    candidate: candidate.clone(),
                },
                Act::Drill { candidate },
            ]
        })
        .collect()
}
