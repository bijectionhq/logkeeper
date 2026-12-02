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

use journal_history::kernel::Genesis;

use super::{checkpoint::PackedEntry, kernel::Life, sigma::StoredEntry};
use crate::stream::kwire::Certified;

/// The kernel metadata and the physical representation of its accepted log.
/// The separate store fields carry the history layer's opaque attachment and
/// the genesis needed to serve a departed copy's chain.
#[derive(Clone)]
pub(super) struct Image {
    pub meta: Life,
    pub entries: Vec<StoredEntry>,
    pub packed: Vec<Option<PackedEntry>>,
    pub store: Store,
}

#[derive(Clone, Default)]
pub(super) struct Store {
    pub certified: Option<Certified>,
    pub departed_genesis: Option<Genesis>,
}

impl Default for Image {
    fn default() -> Self {
        Self {
            meta: Life::Absent,
            entries: Vec::new(),
            packed: Vec::new(),
            store: Store::default(),
        }
    }
}

impl Image {
    pub fn lose(&mut self) {
        self.meta = Life::Gone;
        self.entries.clear();
        self.packed.clear();
        self.store = Store::default();
    }
}
