//! The durable lifecycle of a stream copy.

#[derive(Clone, Debug, Default)]
#[cfg(test)]
pub(super) enum FixtureLife<S> {
    #[default]
    Absent,
    Live(S),
    Gone,
}

#[cfg(test)]
impl<S> FixtureLife<S> {
    pub fn is_gone(&self) -> bool {
        matches!(self, Self::Gone)
    }

    pub fn lose(&mut self) {
        *self = Self::Gone;
    }

    pub fn apply(&mut self, next: Self) {
        if !self.is_gone() {
            *self = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gone_absorbs_an_old_join_or_synchronization() {
        let mut life = FixtureLife::<_>::Live(1);
        life.lose();
        life.apply(FixtureLife::Live(0));
        assert!(life.is_gone());
    }
}

use journal_history::{
    Lsn,
    kernel::{Link, Maintenance},
    merkle::Frontier,
};

use super::{
    chain::authenticated::StoreImage, checkpoint::PackedEntry, kernel::Life, sigma::StoredEntry,
};

/// The kernel metadata and the physical representation of its accepted log.
///
/// `entries[i]` is segment entry `forgotten.entries + i`: a `forget_leaves`
/// drops a committed, trimmed and archived prefix of records, keeping its
/// links and the segment tree's frontier (annex 2 §2.3, EG13.4).
#[derive(Clone)]
pub(super) struct Image {
    pub meta: Life,
    pub entries: Vec<StoredEntry>,
    pub packed: Vec<Option<PackedEntry>>,
    pub forgotten: Forgotten,
    /// `last_masking` of this copy (CONTRACT §5a): the genesis's
    /// `masking_base`, raised by every masking record body accepted. Never
    /// lowered: a truncated tail's masking record stays counted, which only
    /// over-reports, and trim and forget keep it.
    pub last_masking: Lsn,
    pub store: Store,
}

/// What a `forget_leaves` left of the dropped prefix.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Forgotten {
    /// Entries dropped from the front of the log.
    pub entries: u64,
    /// Records among them: their leaves are summarized by `frontier`.
    pub records: u64,
    /// The dropped links with their entry indices, for the chain and views.
    pub links: Vec<(u64, Link)>,
    /// The segment tree's frontier over the dropped records.
    pub frontier: Frontier,
}

#[derive(Clone, Default)]
pub(super) struct Store {
    pub certified: StoreImage,
}

impl Default for Image {
    fn default() -> Self {
        Self {
            meta: Life::Absent,
            entries: Vec::new(),
            packed: Vec::new(),
            forgotten: Forgotten::default(),
            last_masking: Lsn(0),
            store: Store::default(),
        }
    }
}

impl Image {
    pub fn lose(&mut self) {
        self.meta = Life::Gone;
        self.entries.clear();
        self.packed.clear();
        self.forgotten = Forgotten::default();
        self.last_masking = Lsn(0);
        self.store = Store::default();
    }

    /// Whether `action` can be applied to this image as logged. The planner
    /// checks admissibility before logging; replay trusts the WAL.
    pub fn applies(&self, action: &Maintenance) -> bool {
        match action {
            Maintenance::ForgetLeaves { through, .. } => {
                matches!(&self.meta, Life::Live(state) if through.0 >= state.genesis.base.0)
            }
            Maintenance::ForgetSegment { .. } => matches!(self.meta, Life::Live(_)),
            Maintenance::RaiseCreateFloor { .. } => false,
        }
    }

    /// The virtual position of the record before `entries[0]`.
    pub fn first_position(&self) -> Lsn {
        let base = match &self.meta {
            Life::Live(state) => state.genesis.base.0,
            _ => 0,
        };
        Lsn(base + self.forgotten.records)
    }
}
