use std::{collections::BTreeSet, sync::Arc};

use logkeeper_contract::SourceIncarnation;

type Mark = (i64, SourceIncarnation);

/// One watermark per source and view. Bind replayed marks to the signed
/// membership once, then check each incoming identity as its mark changes.
#[derive(Default)]
pub(super) struct ViewWatermarks {
    members: Option<Arc<[SourceIncarnation]>>,
    matched: BTreeSet<Mark>,
    other: BTreeSet<Mark>,
}

impl ViewWatermarks {
    pub(super) fn bind(&mut self, members: &Arc<[SourceIncarnation]>) {
        if self.members.as_ref().is_some_and(|before| Arc::ptr_eq(before, members)) {
            return;
        }
        let marks = std::mem::take(&mut self.matched).into_iter().chain(std::mem::take(&mut self.other));
        self.members = Some(Arc::clone(members));
        for mark in marks {
            self.insert(mark);
        }
    }

    pub(super) fn complete(&self) -> Option<i64> {
        let members = self.members.as_ref()?;
        // The matched set contains at most one mark for each exact incarnation
        // of this view, so equal cardinality certifies every member.
        if self.matched.len() != members.len() {
            return None;
        }
        self.matched.first().map(|&(time, _)| time)
    }

    pub(super) fn insert(&mut self, mark: Mark) -> bool {
        if self.members.as_ref().is_some_and(|members| members.binary_search(&mark.1).is_ok()) {
            self.matched.insert(mark)
        } else {
            self.other.insert(mark)
        }
    }

    pub(super) fn contains(&self, mark: &Mark) -> bool {
        self.matched.contains(mark) || self.other.contains(mark)
    }

    pub(super) fn remove(&mut self, mark: &Mark) {
        if !self.matched.remove(mark) {
            self.other.remove(mark);
        }
    }

    pub(super) fn pop_first(&mut self) -> Option<Mark> {
        self.other.pop_first().or_else(|| self.matched.pop_first())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.matched.is_empty() && self.other.is_empty()
    }
}
