//! Versioned, signed pool directory records for LKVIEW-v1.

pub(crate) mod codec;

use std::fmt::Write;

use logkeeper_contract::{AdvanceStream, Digest32, RangeTransition, FeedKeyRange, IdentitySignature, KeeperId, Scope, SourceIncarnation};

pub(crate) const SNAPSHOT_INTERVAL: u64 = 64;

/// The identity of a range, including the view in which it was created.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RangeId {
    pub bounds: FeedKeyRange,
    pub birth: u64,
}

/// An immutable view-chain position and the digest of its signed record.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewLink {
    pub epoch: u64,
    pub digest: Digest32,
}

/// The complete directory at one position. Members are ordered by keeper ID
/// and ranges by their start key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewSnapshot {
    /// Ordered immutable range changes, required when a source reopens
    /// after a snapshot and must finish its old range boundaries.
    pub transitions: Vec<RangeChange>,
    pub members: Vec<SourceIncarnation>,
    pub ranges: Vec<RangeId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangeChange {
    pub view: u64,
    pub before: Vec<RangeId>,
    pub after: Vec<RangeId>,
}

impl RangeChange {
    pub fn scoped(&self, scope: &Scope) -> RangeTransition {
        let stream = |range: &RangeId| AdvanceStream { scope: scope.clone(), birth: range.birth, range: range.bounds.clone() };
        RangeTransition {
            scope: scope.clone(), view: self.view,
            predecessors: self.before.iter().map(stream).collect(),
            successors: self.after.iter().map(stream).collect(),
        }
    }

    fn valid(&self, epoch: u64) -> bool {
        if self.view <= 1 || self.view > epoch || !matches!((self.before.len(), self.after.len()), (1, 2) | (2, 1))
            || self.after.iter().any(|range| range.birth != self.view)
        {
            return false;
        }
        let bounds = partition(&self.before, self.view - 1);
        bounds.is_some() && bounds == partition(&self.after, self.view)
    }
}

/// Membership and range changes at a single epoch. Range transitions replace
/// a contiguous set of live ranges with a new partition of the same keys.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewChanges {
    pub join: Vec<SourceIncarnation>,
    pub remove: Vec<SourceIncarnation>,
    pub close: Vec<RangeId>,
    pub open: Vec<RangeId>,
}

/// An authenticated, immutable directory change. At every 64th epoch the
/// same signature also binds the resulting full directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewDelta {
    pub scope: Scope,
    pub epoch: u64,
    pub previous: ViewLink,
    pub proposer: KeeperId,
    pub signed_ms: u64,
    pub changes: ViewChanges,
    pub snapshot: Option<ViewSnapshot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedView {
    delta: ViewDelta,
    signature: IdentitySignature,
}

impl ViewDelta {
    fn valid(&self) -> bool {
        !self.scope.pool.is_reserved()
            && self.previous.epoch.checked_add(1) == Some(self.epoch)
            && (self.previous.epoch == 0) == (self.previous.digest == [0; 32])
            && self.snapshot.is_some() == self.epoch.is_multiple_of(SNAPSHOT_INTERVAL)
            && self.changes.valid(self.epoch)
            && self.snapshot.as_ref().is_none_or(|snapshot| snapshot.valid(self.epoch))
    }
}

impl ViewSnapshot {
    pub(crate) fn valid(&self, epoch: u64) -> bool {
        ordered_members(&self.members)
            && self.transitions.windows(2).all(|pair| pair[0].view < pair[1].view)
            && self.transitions.iter().all(|change| change.valid(epoch))
            && partition(&self.ranges, epoch).is_some_and(|bounds| bounds == FeedKeyRange::default())
    }

    pub(crate) fn apply(&self, proposer: KeeperId, changes: &ViewChanges, epoch: u64) -> Option<Self> {
        if !changes.valid(epoch) {
            return None;
        }
        if changes.join.iter().any(|add| add.keeper != proposer || add.incarnation >> 64 != u128::from(epoch)
            || changes.remove.iter().any(|remove| remove.keeper == add.keeper))
        {
            return None;
        }
        let member = self.members.binary_search_by_key(&proposer, |member| member.keeper).is_ok();
        if !member && (changes.join.len() != 1 || changes.join[0].keeper != proposer
            || !changes.remove.is_empty() || (epoch != 1 && !changes.close.is_empty()))
        {
            return None;
        }

        let mut next = self.clone();
        for remove in &changes.remove {
            let index = next.members.binary_search_by_key(&remove.keeper, |member| member.keeper).ok()?;
            if next.members[index] != *remove {
                return None;
            }
            next.members.remove(index);
        }
        for add in &changes.join {
            let index = next.members.binary_search_by_key(&add.keeper, |member| member.keeper).err()?;
            next.members.insert(index, *add);
        }
        if !changes.open.is_empty() {
            let index = if epoch == 1 {
                0
            } else {
                next.ranges.binary_search_by(|range| range.bounds.start.cmp(&changes.open[0].bounds.start)).ok()?
            };
            let end = index.checked_add(changes.close.len())?;
            if next.ranges.get(index..end)? != changes.close.as_slice() {
                return None;
            }
            next.ranges.splice(index..end, changes.open.iter().cloned());
            if epoch > 1 {
                next.transitions.push(RangeChange { view: epoch, before: changes.close.clone(), after: changes.open.clone() });
            }
        }
        next.valid(epoch).then_some(next)
    }
}

impl ViewChanges {
    fn valid(&self, epoch: u64) -> bool {
        if !ordered_members(&self.join) || !ordered_members(&self.remove)
            || self.open.iter().any(|range| range.birth != epoch)
        {
            return false;
        }
        if epoch == 1 {
            return self.close.is_empty() && self.remove.is_empty() && self.open.len() == 1
                && partition(&self.open, epoch) == Some(FeedKeyRange::default());
        }
        if self.open.is_empty() {
            return self.close.is_empty() && !(self.join.is_empty() && self.remove.is_empty());
        }
        if !matches!((self.close.len(), self.open.len()), (1, 2) | (2, 1)) { return false; }
        let removed = partition(&self.close, epoch - 1);
        removed.is_some() && removed == partition(&self.open, epoch)
    }
}

fn ordered_members(members: &[SourceIncarnation]) -> bool {
    members.iter().all(|member| member.incarnation != 0)
        && members.windows(2).all(|pair| pair[0].keeper < pair[1].keeper)
}

fn partition(ranges: &[RangeId], epoch: u64) -> Option<FeedKeyRange> {
    if ranges.iter().any(|range| range.birth == 0 || range.birth > epoch || !range.bounds.valid())
        || !ranges.windows(2).all(|pair| pair[0].bounds.end.as_ref() == Some(&pair[1].bounds.start))
    {
        return None;
    }
    Some(FeedKeyRange { start: ranges.first()?.bounds.start.clone(), end: ranges.last()?.bounds.end.clone() })
}
pub(crate) fn directory_prefix(scope: &Scope) -> String {
    format!("dir/{}/{}", component(scope.cell.as_str()), component(scope.pool.as_str()))
}

fn component(name: &str) -> String {
    let mut key = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
            || (byte == b'.' && !matches!(name, "." | ".."))
        {
            key.push(char::from(byte));
        } else {
            write!(key, "%{byte:02X}").expect("writing to a String");
        }
    }
    key
}
