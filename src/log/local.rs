use std::collections::{HashMap, VecDeque, hash_map::Entry};
use std::sync::{Arc, Weak};

use logkeeper_contract::Zone;
use logkeeper_contract::{DbRef, Head, Lsn, SegmentId};

use crate::writer::WriterCore;

const MAX_FENCED_ENDS: usize = 4096;

pub(super) fn writer_epoch(head: &Head) -> Option<SegmentId> {
    match head {
        Head::Hot { segment, .. } => Some(*segment),
        Head::Cold(_) | Head::End { .. } => None,
    }
}

enum LocalSegment {
    Writing(Weak<WriterCore>),
    Fenced(Lsn),
    Orphan { db: DbRef, base: Lsn },
}

/// One entry per known local segment. Only fence ends with durable retirement evidence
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

    /// A delayed installer cannot replace locally observed retirement.
    pub(super) fn install(&mut self, id: SegmentId, writer: &Arc<WriterCore>) -> bool {
        let Entry::Vacant(slot) = self.entries.entry(id) else {
            return false;
        };
        slot.insert(LocalSegment::Writing(Arc::downgrade(writer)));
        true
    }

    pub(super) fn release(&mut self, id: SegmentId) {
        if let Some(LocalSegment::Writing(writer)) = self.entries.get(&id)
            && writer.upgrade().is_none_or(|writer| writer.released())
        {
            self.entries.remove(&id);
        }
    }

    /// The winning CAS takes the retired writer for predecessor evidence.
    pub(super) fn settle(
        &mut self,
        current: Option<SegmentId>,
        id: SegmentId,
        end: Option<Lsn>,
    ) -> Option<Arc<WriterCore>> {
        if current == Some(id) {
            return None;
        }
        let writer = self.writer(id);
        if matches!(self.entries.get(&id), Some(LocalSegment::Writing(_))) {
            self.entries.remove(&id);
        }
        if let Some(end) = end {
            self.remember_retired_end(current, id, end);
        }
        writer
    }

    pub(super) fn end(&self, id: SegmentId) -> Option<Lsn> {
        match self.entries.get(&id)? {
            LocalSegment::Fenced(end) => Some(*end),
            _ => None,
        }
    }

    /// Admit an end from a successful CAS or the observed durable head chain.
    /// A cut of the current epoch cannot participate in FIFO eviction. A read
    /// also cannot displace the local writer before the winning CAS takes it.
    pub(super) fn remember_retired_end(
        &mut self,
        current: Option<SegmentId>,
        id: SegmentId,
        end: Lsn,
    ) {
        if current == Some(id) || self.entries.contains_key(&id) {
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
        self.entries
            .entry(id)
            .or_insert_with(|| LocalSegment::Orphan {
                db: db.clone(),
                base,
            });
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

    pub(super) fn forget_end(&mut self, id: SegmentId) {
        if self.end(id).is_some() {
            self.entries.remove(&id);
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
        local
            .entries
            .insert(SegmentId(1), LocalSegment::Writing(Weak::new()));
        local.remember_retired_end(None, SegmentId(0), Lsn(2));
        local.remember_retired_end(None, SegmentId(1), Lsn(2));
        for n in 2..(MAX_FENCED_ENDS as u128 + 3) {
            local.remember_retired_end(None, SegmentId(n), Lsn(5));
        }
        assert_eq!(local.orphan_base(&db, SegmentId(0)), Some(Lsn(4)));
        assert!(matches!(
            local.entries.get(&SegmentId(1)),
            Some(LocalSegment::Writing(_))
        ));
        assert_eq!(local.end(SegmentId(2)), None);
        assert_eq!(local.end(SegmentId(3)), Some(Lsn(5)));

        local.settle(None, SegmentId(1), Some(Lsn(7)));
        local.release(SegmentId(1));
        assert_eq!(local.end(SegmentId(1)), Some(Lsn(7)));
        local.forget_end(SegmentId(1));
        assert_eq!(local.end(SegmentId(1)), None);
        assert_eq!(local.entries.len(), MAX_FENCED_ENDS);
    }

    #[tokio::test(start_paused = true)]
    async fn evicted_fence_end_cannot_reopen_the_writer_epoch() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        use bytes::Bytes;
        use logkeeper_contract::{
            BoxFuture, EMPTY_CHAIN, FeedKey, HeadRecord, HeadVersion, KeeperId, Key32, KeyDigest,
            LOG_FORMAT, Member, NoRoots, NodeId, Predecessor, Record, Refusal, RootBasis,
            SegmentGenesis, SegmentRef, Signer, WriteError,
        };
        use logkeeper_contract::{ColdImage, Cut};
        use logkeeper_proto::{SegReply, SegRequest};
        use logkeeper_testkit::{MemorySegmentKeys, TestIdentities};

        use crate::log::{KeeperSet, Log, LogConfig};
        use crate::register::{Condition, MemoryRegisters, Objects, head_key};
        use crate::{KeeperPort, PortError};

        #[derive(Default)]
        struct Port(AtomicUsize);

        impl KeeperPort for Port {
            fn key(&self) -> KeyDigest {
                [1; 32]
            }

            fn node(&self) -> NodeId {
                NodeId(1)
            }

            fn call(
                &self,
                _: KeeperId,
                request: SegRequest,
            ) -> BoxFuture<'_, Result<SegReply, PortError>> {
                if matches!(request, SegRequest::Append { .. }) {
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
                Box::pin(async { Err(PortError::Unreachable) })
            }
        }

        let db = DbRef {
            cell: CellId::new("cell").unwrap(),
            pool: PoolId::new("pool").unwrap(),
            db: DbId(1),
        };
        let port = Arc::new(Port::default());
        let registers = Arc::new(MemoryRegisters::new());
        let members: Vec<_> = (1..=3)
            .map(|id| Member {
                keeper: KeeperId(id),
                zone: Zone::new(format!("z{id}")).unwrap(),
            })
            .collect();
        let log = Log::new(
            port.clone(),
            registers.clone(),
            Arc::new(MemorySegmentKeys::new()),
            KeeperSet::new(members.clone()),
            db.cell.clone(),
            logkeeper_contract::DomainId::new("domain").unwrap(),
            db.pool.clone(),
            LogConfig::new(Duration::from_secs(30)),
            Arc::new(TestIdentities::new()),
            Arc::new(NoRoots),
        )
        .unwrap();
        let signer = Signer::from_seed(&[7; 32]);
        let feed_key = FeedKey::for_database(db.db);
        let segment = SegmentRef::new(SegmentGenesis {
            format: LOG_FORMAT,
            db: db.clone(),
            domain: log.heads.domain.clone(),
            feed_key: feed_key.clone(),
            writer: port.key(),
            writer_node: port.node(),
            segment_key: signer.public_key(),
            base: Lsn(1),
            predecessor: Predecessor::Empty,
            members,
            masking_base: Lsn(0),
            nonce: 1,
        });
        let mut record = HeadRecord {
            db: db.clone(),
            feed_key,
            version: HeadVersion(1),
            nonce: 2,
            head: Head::hot(segment.genesis.clone()),
            annex: Bytes::new(),
        };
        let key = head_key(&db);
        let tag = registers
            .put_if(&key, record.bytes().into(), Condition::Absent)
            .await
            .unwrap();
        let older = |n: usize| SegmentId(segment.id.0 ^ n as u128);
        {
            let epoch = writer_epoch(&record.head);
            let mut local = log.segments.local.lock();
            for n in 1..=MAX_FENCED_ENDS {
                local.remember_retired_end(epoch, older(n), Lsn(0));
            }
            // A proposed successor's fence evidence cannot push the current
            // epoch into the eviction queue before its head CAS succeeds.
            local.remember_retired_end(epoch, segment.id, Lsn(0));
            assert_eq!(local.end(segment.id), None);
            assert_eq!(local.end(older(1)), Some(Lsn(0)));
        }
        let writer = log.install(segment.clone(), signer, Key32::new([2; 32]), Vec::new());

        // Publish the result of a fence and CAS by a different handle. The
        // client's writer still believes it is live when it attempts the append.
        record.version = HeadVersion(2);
        record.nonce = 3;
        record.head = Head::Cold(ColdImage {
            root: Bytes::new(),
            basis: RootBasis::Empty,
            cut: Cut {
                through: Lsn(0),
                chain: EMPTY_CHAIN,
                last_masking: Lsn(0),
            },
        });
        registers
            .put_if(&key, record.bytes().into(), Condition::Matches(tag))
            .await
            .unwrap();
        let epoch = writer_epoch(&record.head);
        log.segments
            .local
            .lock()
            .settle(epoch, segment.id, Some(Lsn(0)));
        use logkeeper_contract::Writer;
        let delayed = log.install(
            segment.clone(),
            Signer::from_seed(&[7; 32]),
            Key32::new([2; 32]),
            Vec::new(),
        );
        assert!(delayed.needs_reseal());
        drop(delayed);
        {
            let mut local = log.segments.local.lock();
            assert_eq!(local.end(segment.id), Some(Lsn(0)));
            for n in MAX_FENCED_ENDS + 1..=2 * MAX_FENCED_ENDS {
                local.remember_retired_end(epoch, older(n), Lsn(0));
            }
            assert_eq!(local.end(segment.id), None);
        }

        assert!(!writer.needs_reseal());
        assert_eq!(
            async {
                writer
                    .send(Lsn(1), vec![Record::plain(Bytes::new(), [0; 32])])?.await
            }.await,
            Err(WriteError::Definite(Refusal::Fenced)),
        );
        assert!(writer.needs_reseal());
        assert_eq!(port.0.load(Ordering::SeqCst), 0);
    }
}
