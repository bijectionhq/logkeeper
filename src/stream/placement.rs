//! Placement: which keepers hold a new segment, when a segment is due to
//! move, and when a keeper holds nothing that still votes.
//!
//! Membership never changes inside a segment (SPEC §5.3). Every placement
//! decision here produces the ensemble of a *successor* segment, which a
//! holder or the reconciler's custody class installs with `Extend`.
//! Everything in this file is pure and deterministic: no I/O, clocks or
//! randomness.
//!
//! **Layout (OD-SP4, IMPLEMENTATION I10).** An ensemble of `n` voters holds
//! at most `zone_cap(n) = n / 2` members per zone, which is exactly what
//! `authority::domain_ok(zones, n / 2)` admits, so the loss of one zone never
//! costs a majority. Members are spread first and stacked second: every zone
//! receives one member before any zone receives a second. With three zones
//! this gives 1/1/1 for data journals (`DATA_VOTERS`) and 2/2/1 for the
//! region anchor journal (`ANCHOR_VOTERS`); with four zones, 1/1/1 and
//! 2/1/1/1.
//!
//! **Choice.** Rendezvous hashing on the segment's log id: zones are ranked by
//! `H(log ‖ zone)` and keepers inside a zone by `H(log ‖ keeper)`. Retries of
//! one decision choose the same keepers, distinct logs spread over equal
//! candidates, and adding a keeper moves nothing that is already placed.
//!
//! **Replacement.** A successor keeps every healthy member of its
//! predecessor and replaces only the members that are due, all at once, so
//! one extend restores full redundancy whatever the number of bad members.

use std::collections::{BTreeMap, BTreeSet};

use journal_history::{
    KeeperId, StreamId,
    attest::RosterEntry,
    kernel::{Ensemble, Genesis, Zone, authority::domain_ok},
};
use sha2::{Digest as _, Sha256};

pub(crate) use journal_history::kernel::{ANCHOR_VOTERS, DATA_VOTERS};

/// The most members of an `n`-voter ensemble that one zone may hold: the
/// largest count whose loss still leaves a majority.
pub(crate) const fn zone_cap(n: u8) -> u8 {
    n / 2
}

/// A fresh ensemble of `n` voters for `log`, from the current roster minus
/// `exclude`. `None` when the roster cannot satisfy the per-zone cap.
pub(crate) fn place<'a>(
    roster: impl IntoIterator<Item = &'a RosterEntry>,
    log: StreamId,
    n: u8,
    exclude: &[KeeperId],
) -> Option<Ensemble> {
    fill(roster, log, n, Vec::new(), exclude)
}

/// The successor ensemble of `tail`: keep every member that is not due under
/// `status`, refresh a rekeyed member's key in place, and fill the remaining
/// slots from the roster with the same rendezvous order as [`place`].
/// `exclude` adds keepers that must not be chosen (for example keepers the
/// caller knows to be overloaded or unreachable). `None` when no ensemble
/// satisfies the per-zone cap; the segment then runs degraded on its
/// current members and the caller retries on the next event.
pub(crate) fn next_ensemble<'a>(
    roster: impl IntoIterator<Item = &'a RosterEntry>,
    log: StreamId,
    tail: &Genesis,
    status: &SegmentStatus,
    exclude: &[KeeperId],
) -> Option<Ensemble> {
    let roster: Vec<&RosterEntry> = roster.into_iter().collect();
    let dues = dues(tail, status);
    let mut keep: Ensemble = Vec::with_capacity(tail.members.len());
    let mut excluded: Vec<KeeperId> = exclude.to_vec();
    for (member, zone) in &tail.members {
        match dues.iter().find(|due| due.keeper() == member.keeper) {
            None => keep.push((*member, zone.clone())),
            Some(Due::Rekeyed(keeper)) => {
                // Same keeper, same zone, its current key from the roster.
                if let Some(entry) = roster.iter().find(|entry| entry.member.keeper == *keeper) {
                    keep.push((entry.member, entry.zone.clone()));
                } else {
                    excluded.push(*keeper);
                }
            }
            Some(due) => excluded.push(due.keeper()),
        }
    }
    fill(roster, log, tail.params.n, keep, &excluded)
}

/// Complete `keep` to `n` members. Candidates are roster entries outside
/// `keep` and `exclude`; a candidate whose key equals a kept member's key is
/// refused too (one key never votes twice).
fn fill<'a>(
    roster: impl IntoIterator<Item = &'a RosterEntry>,
    log: StreamId,
    n: u8,
    mut keep: Ensemble,
    exclude: &[KeeperId],
) -> Option<Ensemble> {
    let n_members = usize::from(n);
    let cap = usize::from(zone_cap(n));
    if n == 0 || n % 2 == 0 || keep.len() > n_members {
        return None;
    }

    let mut per_zone: BTreeMap<String, usize> = BTreeMap::new();
    for (_, zone) in &keep {
        *per_zone.entry(zone.clone()).or_default() += 1;
    }
    if per_zone.values().any(|&count| count > cap) {
        return None;
    }

    // Candidates grouped by zone, each zone ranked by H(log ‖ keeper).
    let mut zones: BTreeMap<&str, Vec<(u64, &RosterEntry)>> = BTreeMap::new();
    for entry in roster {
        let keeper = entry.member.keeper;
        let taken = keep.iter().any(|(member, _)| {
            member.keeper == keeper || member.key == entry.member.key
        });
        if keeper.0 == 0 || taken || exclude.contains(&keeper) || entry.zone.is_empty() {
            continue;
        }
        zones
            .entry(entry.zone.as_str())
            .or_default()
            .push((score(log, b"keeper", &keeper.0.to_be_bytes()), entry));
    }
    for ranked in zones.values_mut() {
        ranked.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then(a.1.member.keeper.cmp(&b.1.member.keeper))
        });
        ranked.dedup_by_key(|(_, entry)| entry.member.keeper);
    }

    // Zones with candidates, ranked by H(log ‖ zone).
    let mut order: Vec<&str> = zones.keys().copied().collect();
    order.sort_by(|a, b| {
        score(log, b"zone", b.as_bytes())
            .cmp(&score(log, b"zone", a.as_bytes()))
            .then(a.cmp(b))
    });

    // Spread first, then stack: level 1 gives every zone one member,
    // level 2 a second, up to the cap.
    let mut next: BTreeMap<&str, usize> = BTreeMap::new();
    let mut chosen_keys: BTreeSet<[u8; 32]> = keep.iter().map(|(member, _)| member.key).collect();
    'levels: for level in 1..=cap {
        for zone in &order {
            if keep.len() == n_members {
                break 'levels;
            }
            let ranked = &zones[zone];
            let used = per_zone.entry((*zone).to_owned()).or_default();
            let cursor = next.entry(*zone).or_default();
            while *used < level && *cursor < ranked.len() && keep.len() < n_members {
                let entry = ranked[*cursor].1;
                *cursor += 1;
                if chosen_keys.insert(entry.member.key) {
                    keep.push((entry.member, entry.zone.clone()));
                    *used += 1;
                }
            }
        }
    }

    let zones_of: Vec<&Zone> = keep.iter().map(|(_, zone)| zone).collect();
    (keep.len() == n_members && domain_ok(&zones_of, zone_cap(n))).then_some(keep)
}

fn score(log: StreamId, tag: &[u8], id: &[u8]) -> u64 {
    let digest = Sha256::new()
        .chain_update(b"logkeeper/place/v1\0")
        .chain_update(tag)
        .chain_update(log.0.to_be_bytes())
        .chain_update(id)
        .finalize();
    u64::from_be_bytes(digest[..8].try_into().expect("a SHA-256 digest has 32 bytes"))
}

/// What one observer knows about one member of a tail segment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MemberStatus {
    Healthy,
    /// The keeper has not answered for `for_ms` (keeper-wide, not per stream).
    Silent { for_ms: u64 },
    /// The keeper answered without a live copy: `NotMember`, `Gone` or
    /// `Expired`.
    NotFound,
    /// The keeper is no longer in the current roster (a `Retire` committed).
    Retired,
    /// The roster names the keeper with a different key than the segment.
    Rekeyed,
    /// The keeper breaches a per-keeper limit: the custody class sets it
    /// from its health view, a writer from the keeper's `Shed` mark
    /// (`Observed.overloaded`).
    Overloaded,
}

/// The status of every member of a tail segment, in `tail.members` order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SegmentStatus {
    pub(crate) members: Vec<MemberStatus>,
    /// How long a member must stay silent before it is due.
    pub(crate) silent_after_ms: u64,
}

impl SegmentStatus {
    /// Statuses for `tail` from the current roster and keeper-wide facts.
    /// `observed(keeper)` is `Some(true)` for a live copy, `Some(false)` for
    /// an answer without one, `None` for no answer.
    pub(crate) fn assess<'a>(
        tail: &Genesis,
        roster: impl IntoIterator<Item = &'a RosterEntry>,
        observed: impl Fn(KeeperId) -> Option<bool>,
        silent_for_ms: impl Fn(KeeperId) -> u64,
        overloaded: &BTreeSet<KeeperId>,
        silent_after_ms: u64,
    ) -> Self {
        let current: BTreeMap<KeeperId, [u8; 32]> = roster
            .into_iter()
            .map(|entry| (entry.member.keeper, entry.member.key))
            .collect();
        let members = tail
            .members
            .iter()
            .map(|(member, _)| {
                let keeper = member.keeper;
                match (current.get(&keeper), observed(keeper)) {
                    (None, _) => MemberStatus::Retired,
                    (_, Some(false)) => MemberStatus::NotFound,
                    (_, None) => MemberStatus::Silent {
                        for_ms: silent_for_ms(keeper),
                    },
                    (Some(key), Some(true)) if *key != member.key => MemberStatus::Rekeyed,
                    (Some(_), Some(true)) if overloaded.contains(&keeper) => {
                        MemberStatus::Overloaded
                    }
                    (Some(_), Some(true)) => MemberStatus::Healthy,
                }
            })
            .collect();
        Self {
            members,
            silent_after_ms,
        }
    }
}

/// Why a segment must be extended away from one of its members.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) enum Due {
    NotFound(KeeperId),
    Silent(KeeperId),
    Retired(KeeperId),
    Rekeyed(KeeperId),
    Overloaded(KeeperId),
}

impl Due {
    pub(crate) fn keeper(self) -> KeeperId {
        match self {
            Self::Silent(keeper)
            | Self::NotFound(keeper)
            | Self::Retired(keeper)
            | Self::Rekeyed(keeper)
            | Self::Overloaded(keeper) => keeper,
        }
    }

    /// Loss of a vote: the segment runs below full redundancy until it moves.
    pub(crate) fn costs_a_vote(self) -> bool {
        matches!(self, Self::Silent(_) | Self::NotFound(_) | Self::Retired(_))
    }
}

fn due_of(keeper: KeeperId, status: MemberStatus, silent_after_ms: u64) -> Option<Due> {
    match status {
        MemberStatus::Healthy => None,
        MemberStatus::Silent { for_ms } if for_ms >= silent_after_ms => Some(Due::Silent(keeper)),
        MemberStatus::Silent { .. } => None,
        MemberStatus::NotFound => Some(Due::NotFound(keeper)),
        MemberStatus::Retired => Some(Due::Retired(keeper)),
        MemberStatus::Rekeyed => Some(Due::Rekeyed(keeper)),
        MemberStatus::Overloaded => Some(Due::Overloaded(keeper)),
    }
}

/// Every member of `tail` that is due, most severe first (`Due` order),
/// then in member order. A status list that does not match the members is
/// treated as all-healthy: the caller observed some other segment.
pub(crate) fn dues(tail: &Genesis, status: &SegmentStatus) -> Vec<Due> {
    if status.members.len() != tail.members.len() {
        return Vec::new();
    }
    let mut dues: Vec<Due> = tail
        .members
        .iter()
        .zip(&status.members)
        .filter_map(|((member, _), &member_status)| {
            due_of(member.keeper, member_status, status.silent_after_ms)
        })
        .collect();
    dues.sort_by_key(|due| match due {
        Due::NotFound(_) => 0,
        Due::Silent(_) => 1,
        Due::Retired(_) => 2,
        Due::Rekeyed(_) => 3,
        Due::Overloaded(_) => 4,
    });
    dues
}

/// The most severe reason `tail` must move, if any. Every cause leads to one
/// `StartExtend` onto [`next_ensemble`].
pub(crate) fn due(tail: &Genesis, status: &SegmentStatus) -> Option<Due> {
    dues(tail, status).first().copied()
}

/// Whether a segment whose members are `status` can still commit: a
/// majority of its members are neither lost nor retired-and-unreachable.
/// Without it no extend can be chosen and the segment waits for keepers to
/// return (or for `recover`).
pub(crate) fn can_extend(n: u8, status: &SegmentStatus) -> bool {
    let usable = status
        .members
        .iter()
        .filter(|member| match member {
            MemberStatus::NotFound => false,
            MemberStatus::Silent { for_ms } => *for_ms < status.silent_after_ms,
            _ => true,
        })
        .count();
    journal_history::kernel::authority::majority(n, usable)
}

/// One copy a draining keeper still lists.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HostedState {
    /// The keeper holds nothing for the segment.
    Absent,
    /// The copy is `Gone`: it may answer, but never votes again.
    Gone,
    /// A live copy. `forgettable` is the keeper's own verdict on
    /// `forget_segment_admits` (a `Forget` answered `segment: true`).
    Live { forgettable: bool },
}

/// A keeper is drained when no copy it holds can still vote: each is absent,
/// gone, or admissible for forgetting. Only then may it be terminated.
pub(crate) fn drained(hosted: impl IntoIterator<Item = HostedState>) -> bool {
    hosted.into_iter().all(|state| match state {
        HostedState::Absent | HostedState::Gone => true,
        HostedState::Live { forgettable } => forgettable,
    })
}
