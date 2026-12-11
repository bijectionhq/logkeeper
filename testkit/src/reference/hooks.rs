//! Test hooks over the reference log, for consumers' tests (RTDB's): what a
//! test reaches through a handle ([`MemoryLog::writer_of`]), a second world
//! sharing keeper identities ([`MemoryLog::world_sharing`]), and the world
//! inspections and fault models a test drives through the world
//! `Arc<Mutex<MemoryLogWorld>>`. They exist only in this dev-only crate: a
//! production `logkeeper::Log` has none of them (`writer_of` above all: the
//! only writer of a real segment is the one its seal returned).

use std::{
    mem::ManuallyDrop,
    sync::{Arc, Mutex},
    time::Duration,
};

use logkeeper_contract::{
    BatchSeal, BoxFuture, Checkpoint, DbRef, Digest32, Head, Lsn, Pending,
    ReadResult, Record, Refusal, ResealFailed, SegmentId, SegmentRef, WriteResult,
    Writer,
};

use super::{MemoryLog, MemoryLogWorld, MemoryWriter, members};
use crate::TestIdentities;

impl MemoryLog {
    /// A writer of `db`'s current head, for tests that lost the one their
    /// seal returned: the head must be `Hot` and its writer key this
    /// handle's key.
    ///
    /// - another scope: `NotInScope`; no head: `NotFound`; an ended head:
    ///   `Ended { current }`;
    /// - `Hot` under another key, or `Cold` (no writer to hand out):
    ///   `NotWriter`.
    ///
    /// The writer re-arms this handle's capability for the segment (an
    /// earlier writer that was dropped disarmed it). Dropping the returned
    /// writer does not disarm it again, so a writer from the seal stays
    /// usable alongside any number of these; `reseal` on either consumes it
    /// as usual. Whether the segment was fenced meanwhile is told, as for
    /// any writer, by `append` (`Fenced`) and `needs_reseal`. Opening a
    /// writer never checks the segment's keeper state: on an expired
    /// segment (`MemoryLogWorld::expire`) it succeeds, and the expiry
    /// surfaces at the first append as `Definite(Expired)`.
    pub fn writer_of(&self, db: &DbRef) -> ReadResult<Box<dyn Writer>> {
        self.scoped_own(db)?;
        let head = logkeeper_contract::Versioned::from(self.lock().head_record(db)?.cloned().ok_or(Refusal::NotFound)?);
        match &head.value {
            Head::End { .. } => Err(Refusal::Ended {
                current: Box::new(head),
            }),
            Head::Hot { genesis, .. } if genesis.writer == self.key => {
                let segment = SegmentRef::new(genesis.clone());
                self.owned
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .insert(segment.id);
                Ok(Box::new(HeldWriter {
                    inner: ManuallyDrop::new(MemoryWriter::new(self.clone(), segment)),
                }))
            }
            Head::Hot { .. } | Head::Cold(_) => Err(Refusal::NotWriter),
        }
    }

    /// A second, empty world (no heads, no segments, its own key home) whose
    /// keepers sign with `identities`' keeper keys and whose handles verify
    /// with `identities`: a basis or certificate the first world signed is
    /// admitted here (pool-move tests across two registers).
    pub fn world_sharing(quiet: Duration, identities: Arc<TestIdentities>) -> Arc<Mutex<MemoryLogWorld>> {
        let world = MemoryLog::world(quiet);
        {
            let mut state = world.lock().unwrap_or_else(|p| p.into_inner());
            state.signers = members()
                .into_iter()
                .map(|m| (m.keeper, identities.issue(m.keeper)))
                .collect();
            state.identities = identities;
        }
        world
    }
}

impl MemoryLogWorld {
    /// Whether `segment`'s data key `K_S` is still held by the world's key
    /// home (`drop_segment` deletes it; a segment never created holds none).
    /// The same answer as `segment_keys().has_live(segment)`.
    pub fn holds_key(&self, segment: SegmentId) -> bool {
        self.segment_keys.has_live(segment)
    }
}

/// A writer from [`MemoryLog::writer_of`]: a reference writer whose drop
/// leaves the handle's capability armed. The inner writer is never dropped
/// (its drop would disarm the capability), so each `writer_of` leaks one
/// handle clone, the world included: test-only, and bounded by the calls.
struct HeldWriter {
    inner: ManuallyDrop<MemoryWriter>,
}

impl Writer for HeldWriter {
    fn segment(&self) -> &SegmentRef {
        Writer::segment(&*self.inner)
    }

    fn send(&self, at: Lsn, records: Vec<Record>) -> WriteResult<Pending> {
        Writer::send(&*self.inner, at, records)
    }

    fn ready(&self) -> BoxFuture<'_, ()> {
        Writer::ready(&*self.inner)
    }

    fn checkpoint(&self, through: Lsn, root: Digest32, last_masking: Lsn) -> ReadResult<Checkpoint> {
        Writer::checkpoint(&*self.inner, through, root, last_masking)
    }

    fn committed_seal(&self, through: Lsn) -> ReadResult<BatchSeal> {
        Writer::committed_seal(&*self.inner, through)
    }

    fn committed_seal_holding(&self, at: Lsn) -> ReadResult<BatchSeal> {
        Writer::committed_seal_holding(&*self.inner, at)
    }

    fn needs_reseal(&self) -> bool {
        Writer::needs_reseal(&*self.inner)
    }

    /// The reference writer's reseal, which consumes (and so drops) the
    /// inner writer; a writer handed back by a failed reseal is an ordinary
    /// reference writer.
    fn reseal(
        self: Box<Self>,
        checkpoint: Option<Checkpoint>,
    ) -> BoxFuture<'static, Result<Box<dyn Writer>, ResealFailed>> {
        let HeldWriter { inner } = *self;
        Box::new(ManuallyDrop::into_inner(inner)).reseal(checkpoint)
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use bytes::Bytes;
    use logkeeper_contract::{
        Birth, CellId, DbId, DbRef, Ending, Head, HeadReads, Heads, Lsn, Maintenance, Next,
        NoRoots, NodeId, PoolId, Record, Refusal, WriteError,
    };

    use crate::MemoryLog;
    use crate::test_support::block_on;

    fn db(n: u128) -> DbRef {
        DbRef {
            cell: CellId::new("cell").unwrap(),
            pool: PoolId::new("pool").unwrap(),
            db: DbId(n),
        }
    }

    fn node(world: &Arc<std::sync::Mutex<crate::MemoryLogWorld>>, n: u8) -> MemoryLog {
        MemoryLog::handle(
            world,
            [n; 32],
            NodeId(u128::from(n)),
            CellId::new("cell").unwrap(),
            PoolId::new("pool").unwrap(),
            Arc::new(NoRoots),
        )
    }

    #[test]
    fn writer_of_hands_out_the_writer_of_this_keys_hot_head_only() {
        block_on(async {
            let world = MemoryLog::world(Duration::from_secs(60));
            let (log, other) = (node(&world, 1), node(&world, 2));
            let db = db(1);
            assert_eq!(log.writer_of(&db).err(), Some(Refusal::NotFound));

            let cold = Heads::birth(&log, &db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
            assert_eq!(log.writer_of(&db).err(), Some(Refusal::NotWriter));

            let (hot, sealed) = Heads::seal(&log, &db, cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap()
                .into_parts();
            let sealed = sealed.unwrap();
            assert_eq!(other.writer_of(&db).err(), Some(Refusal::NotWriter));

            // A temporary writer appends, and dropping it leaves the seal's
            // writer armed.
            let held = log.writer_of(&db).unwrap();
            assert_eq!(held.segment().id, sealed.segment().id);
            held.send(Lsn(1), vec![Record::plain(&b"a"[..], [0; 32])]).unwrap().await.unwrap();
            drop(held);
            let appended = sealed.send(Lsn(2), vec![Record::plain(&b"b"[..], [0; 32])]).unwrap().await.unwrap();
            assert_eq!(appended.end, Lsn(2));

            // After the seal's writer is dropped, writer_of re-arms.
            drop(sealed);
            let held = log.writer_of(&db).unwrap();
            assert_eq!(
                held.send(Lsn(3), vec![Record::plain(&b"c"[..], [0; 32])]).unwrap().await.unwrap().end,
                Lsn(3)
            );

            // An ended head is `Ended`.
            let ended = Heads::seal(
                    &log,
                    &db,
                    hot.version,
                    Next::End(Ending::Terminal {
                        expected_end: Lsn(3),
                        memo: Bytes::new(),
                    }),
                )
                .await
                .unwrap()
                .into_head();
            assert_eq!(
                log.writer_of(&db).err(),
                Some(Refusal::Ended {
                    current: Box::new(ended)
                })
            );
            // And the held writer's segment is fenced.
            assert_eq!(
                async { held.send(Lsn(4), vec![Record::plain(&b"d"[..], [0; 32])])?.await }.await.err(),
                Some(WriteError::Definite(Refusal::Fenced))
            );
        });
    }

    #[test]
    fn writer_of_refuses_another_scope() {
        let world = MemoryLog::world(Duration::from_secs(60));
        let log = node(&world, 1);
        let elsewhere = DbRef {
            pool: PoolId::new("elsewhere").unwrap(),
            ..db(1)
        };
        assert_eq!(log.writer_of(&elsewhere).err(), Some(Refusal::NotInScope));
    }

    #[test]
    fn a_held_writer_reseals_onto_a_new_segment() {
        block_on(async {
            let world = MemoryLog::world(Duration::from_secs(60));
            let log = node(&world, 1);
            let db = db(1);
            let cold = Heads::birth(&log, &db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
            let sealed = Heads::seal(&log, &db, cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap()
                .into_parts()
                .1
                .unwrap();
            let first = sealed.segment().id;
            let held = log.writer_of(&db).unwrap();
            let next = held.reseal(None).await.unwrap();
            assert_ne!(next.segment().id, first);
            match HeadReads::head(&log, &db).await.unwrap().unwrap().value {
                Head::Hot { segment, .. } => assert_eq!(segment, next.segment().id),
                other => panic!("expected a hot head, got {other:?}"),
            }
        });
    }

    #[test]
    fn holds_key_follows_the_key_home() {
        block_on(async {
            let world = MemoryLog::world(Duration::from_secs(60));
            let log = node(&world, 1);
            let db = db(1);
            let cold = Heads::birth(&log, &db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
            let writer = Heads::seal(&log, &db, cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap()
                .into_parts()
                .1
                .unwrap();
            let segment = writer.segment().id;
            let w = world.lock().unwrap();
            assert!(w.holds_key(segment));
            assert_eq!(w.holds_key(segment), w.segment_keys().has_live(segment));
            assert!(!w.holds_key(logkeeper_contract::SegmentId(7)));
        });
    }

    #[test]
    fn a_sharing_world_is_empty_and_admits_the_first_worlds_fences() {
        block_on(async {
            let first = MemoryLog::world(Duration::from_secs(60));
            let identities = first.lock().unwrap().identities();
            let second = MemoryLog::world_sharing(Duration::from_secs(60), identities.clone());
            assert!(Arc::ptr_eq(&second.lock().unwrap().identities(), &identities));

            let log = node(&first, 1);
            let db = db(1);
            let cold = Heads::birth(&log, &db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
            let writer = Heads::seal(&log, &db, cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap()
                .into_parts()
                .1
                .unwrap();
            let appended = writer.send(Lsn(1), vec![Record::plain(&b"a"[..], [0; 32])]).unwrap().await.unwrap();
            let segment = writer.segment().clone();
            let certificate = Maintenance::fence(&log, &segment).await.unwrap();

            // The second world's register is empty...
            let there = node(&second, 1);
            assert_eq!(HeadReads::head(&there, &db).await, Ok(None));
            // ...and its verifier admits the first world's fence.
            let verifier = second.lock().unwrap().identities();
            assert_eq!(
                certificate.admits(&segment, appended.end, &appended.chain, logkeeper_contract::Admit::Fenced, verifier.as_ref()),
                Ok(())
            );
        });
    }
}
