//! The fault models' state in the reference world (`world.rs` holds it;
//! `faults.rs` sets it; the reference operations read it).

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use logkeeper_contract::{KeeperId, KeyDigest, QUORUM, Record, SegmentId, UnknownCause, WriteError};

/// The fault models' state, one per world; empty by default.
#[derive(Default)]
pub(super) struct Hooks {
    /// `lose_quorum`: two members destroyed.
    pub(super) lost_quorum: HashSet<SegmentId>,
    /// `accept_on_minority`: records (sealed under `K_S`) one member
    /// accepted above the committed end, in position order.
    pub(super) minority: HashMap<SegmentId, Vec<Record>>,
    /// `short_fence`: how many signed replies a fence certificate keeps.
    pub(super) short_fence: HashMap<SegmentId, usize>,
    /// `silence`: writers the keepers treat as silent for `q`.
    pub(super) silent: HashSet<KeyDigest>,
    /// `set_time`: the keepers' wall clock in µs (`None`: the system clock).
    pub(super) time: Option<i64>,
    /// `skew`: one keeper's clock offset in µs.
    pub(super) skew: HashMap<KeeperId, i64>,
    /// Each segment's birth on the keepers' wall clock (µs).
    pub(super) born: HashMap<SegmentId, i64>,
    /// `limit_appends`: appends left before every append of the writer is
    /// `Unknown(Append)`.
    pub(super) budget: HashMap<KeyDigest, usize>,
    /// `lose_member`: degraded segments.
    pub(super) degraded: HashSet<SegmentId>,
    /// `expire`: segments a keeper expired before any append.
    pub(super) expired: HashSet<SegmentId>,
    /// `forge_resign`: segments whose next append of two or more records
    /// finds the members holding an impostor's seals.
    pub(super) forged: HashSet<SegmentId>,
    /// Segments whose writer saw `Equivocated`: compromised, every later
    /// append is `Definite(Fenced)`.
    pub(super) compromised: HashSet<SegmentId>,
}

fn system_micros() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX))
}

impl Hooks {
    /// The keepers' wall clock, unskewed (µs).
    pub(super) fn wall_micros(&self) -> i64 {
        self.time.unwrap_or_else(system_micros)
    }

    /// `keeper`'s wall clock (µs): append acks, witness answers.
    pub(super) fn keeper_micros(&self, keeper: KeeperId) -> i64 {
        self.wall_micros()
            .saturating_add(self.skew.get(&keeper).copied().unwrap_or(0))
    }

    /// `keeper`'s wall clock in ms: a fence reply's `at_ms`.
    pub(super) fn keeper_ms(&self, keeper: KeeperId) -> u64 {
        u64::try_from(self.keeper_micros(keeper) / 1000).unwrap_or(0)
    }

    /// Records `segment`'s birth on the keepers' clock (a seal installed it).
    pub(super) fn born(&mut self, segment: SegmentId) {
        let now = self.wall_micros();
        self.born.insert(segment, now);
    }

    /// `segment`'s age for `D_seg` once `set_time` ran (the keepers' clock
    /// since its birth); `None` before, for the monotonic age.
    pub(super) fn age(&self, segment: SegmentId) -> Option<Duration> {
        let now = self.time?;
        let born = self.born.get(&segment)?;
        Some(Duration::from_micros(
            u64::try_from(now.saturating_sub(*born)).unwrap_or(0),
        ))
    }

    /// Whether no quorum of `segment`'s members survives.
    pub(super) fn lost_quorum(&self, segment: SegmentId) -> bool {
        self.lost_quorum.contains(&segment)
    }

    /// Whether the keepers treat `writer` as silent.
    pub(super) fn silent(&self, writer: &KeyDigest) -> bool {
        self.silent.contains(writer)
    }

    /// How many signed replies a fence certificate of `segment` carries.
    pub(super) fn fence_replies(&self, segment: SegmentId) -> usize {
        self.short_fence.get(&segment).copied().unwrap_or(QUORUM)
    }

    /// The minority's records of `segment`, adopted by a fence.
    pub(super) fn take_minority(&mut self, segment: SegmentId) -> Vec<Record> {
        self.minority.remove(&segment).unwrap_or_default()
    }

    /// How many records one member holds above `segment`'s committed end.
    pub(super) fn minority_len(&self, segment: SegmentId) -> u64 {
        self.minority.get(&segment).map_or(0, |records| records.len() as u64)
    }

    /// Whether `segment` was expired by `expire`.
    pub(super) fn expired(&self, segment: SegmentId) -> bool {
        self.expired.contains(&segment)
    }

    /// Whether `segment`'s writer saw `Equivocated` (`forge_resign`).
    pub(super) fn compromised(&self, segment: SegmentId) -> bool {
        self.compromised.contains(&segment)
    }

    /// Whether `segment` lost a member (`lose_member`).
    pub(super) fn degraded(&self, segment: SegmentId) -> bool {
        self.degraded.contains(&segment)
    }

    /// The outcome of a non-empty append `writer` sends to `segment` when no
    /// quorum can acknowledge it: two members lost, or the writer's append
    /// budget spent.
    pub(super) fn append_fault(&self, segment: SegmentId, writer: &KeyDigest) -> Option<WriteError> {
        (self.lost_quorum.contains(&segment) || self.budget.get(writer) == Some(&0))
            .then(|| WriteError::unknown(UnknownCause::Append))
    }

    /// A committed append of `writer` to `segment`: it spends the writer's
    /// budget, and the quorum's batch supersedes a minority's records.
    pub(super) fn appended(&mut self, segment: SegmentId, writer: &KeyDigest) {
        if let Some(left) = self.budget.get_mut(writer) {
            *left = left.saturating_sub(1);
        }
        self.minority.remove(&segment);
    }
}
