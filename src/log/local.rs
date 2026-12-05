use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Weak};

use logkeeper_contract::{DbRef, Lsn, SegmentId};

use crate::writer::WriterCore;

const MAX_FENCED_ENDS: usize = 4096;

enum LocalSegment {
    Writing(Weak<WriterCore>),
    Fenced(Lsn),
    Orphan { db: DbRef, base: Lsn },
}

/// One entry per known local segment. Only the reconstructible fence ends
/// participate in eviction. The queue holds their insertion order.
#[derive(Default)]
pub(super) struct LocalSegments {
    entries: HashMap<SegmentId, LocalSegment>,
    fences: VecDeque<SegmentId>,
}

impl LocalSegments {
    pub(super) fn writer(&self, id: SegmentId) -> Option<Arc<WriterCore>> {
        match self.entries.get(&id)? {
            LocalSegment::Writing(writer) => writer.upgrade(),
            _ => None,
        }
    }

    pub(super) fn install(&mut self, id: SegmentId, writer: &Arc<WriterCore>) {
        self.forget(id);
        self.entries.insert(id, LocalSegment::Writing(Arc::downgrade(writer)));
    }

    pub(super) fn release(&mut self, id: SegmentId) {
        if let Some(LocalSegment::Writing(writer)) = self.entries.get(&id)
            && writer.upgrade().is_none_or(|writer| writer.released())
        {
            self.entries.remove(&id);
        }
    }

    /// The winning CAS takes the retired writer for predecessor evidence.
    pub(super) fn settle(&mut self, id: SegmentId, end: Option<Lsn>) -> Option<Arc<WriterCore>> {
        let writer = self.writer(id);
        self.forget(id);
        if let Some(end) = end {
            self.remember_end(id, end);
        }
        writer
    }

    pub(super) fn end(&self, id: SegmentId) -> Option<Lsn> {
        match self.entries.get(&id)? {
            LocalSegment::Fenced(end) => Some(*end),
            _ => None,
        }
    }

    /// A read may learn a cut while the local winner still needs the old writer.
    pub(super) fn remember_end(&mut self, id: SegmentId, end: Lsn) {
        if self.entries.contains_key(&id) {
            return;
        }
        if self.fences.len() == MAX_FENCED_ENDS {
            let oldest = self.fences.pop_front().expect("full fence cache");
            self.entries.remove(&oldest);
        }
        self.entries.insert(id, LocalSegment::Fenced(end));
        self.fences.push_back(id);
    }

    pub(super) fn orphan(&mut self, db: &DbRef, id: SegmentId, base: Lsn) {
        self.entries.entry(id).or_insert_with(|| LocalSegment::Orphan { db: db.clone(), base });
    }

    pub(super) fn orphan_base(&self, db: &DbRef, id: SegmentId) -> Option<Lsn> {
        match self.entries.get(&id)? {
            LocalSegment::Orphan { db: owner, base } if owner == db => Some(*base),
            _ => None,
        }
    }

    pub(super) fn forget_orphan(&mut self, db: &DbRef, id: SegmentId) {
        if self.orphan_base(db, id).is_some() {
            self.entries.remove(&id);
        }
    }

    pub(super) fn forget(&mut self, id: SegmentId) {
        if matches!(self.entries.remove(&id), Some(LocalSegment::Fenced(_))) {
            self.fences.retain(|fenced| *fenced != id);
        }
    }
}

#[cfg(test)]
mod tests {
    use logkeeper_contract::{CellId, DbId, PoolId};

    use super::*;

    #[test]
    fn fence_eviction_keeps_other_local_states() {
        let db = DbRef {
            cell: CellId::new("cell").unwrap(),
            pool: PoolId::new("pool").unwrap(),
            db: DbId(1),
        };
        let mut local = LocalSegments::default();
        local.orphan(&db, SegmentId(0), Lsn(4));
        local.entries.insert(SegmentId(1), LocalSegment::Writing(Weak::new()));
        local.remember_end(SegmentId(0), Lsn(2));
        local.remember_end(SegmentId(1), Lsn(2));
        for n in 2..(MAX_FENCED_ENDS as u128 + 3) {
            local.remember_end(SegmentId(n), Lsn(5));
        }
        assert_eq!(local.orphan_base(&db, SegmentId(0)), Some(Lsn(4)));
        assert!(matches!(local.entries.get(&SegmentId(1)), Some(LocalSegment::Writing(_))));
        assert_eq!(local.end(SegmentId(2)), None);
        assert_eq!(local.end(SegmentId(3)), Some(Lsn(5)));

        local.settle(SegmentId(1), Some(Lsn(7)));
        local.release(SegmentId(1));
        assert_eq!(local.end(SegmentId(1)), Some(Lsn(7)));
        local.forget(SegmentId(1));
        assert_eq!(local.end(SegmentId(1)), None);
        assert_eq!(local.entries.len(), MAX_FENCED_ENDS);
    }
}
