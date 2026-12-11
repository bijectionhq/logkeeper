//! The fault models' semantics, one test per hook.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use logkeeper_contract::{
    Birth,
    CellId, Clock, DbId, DbRef, EndCause, Ending, Head, Heads, KeeperId, LossEvidence, Lsn,
    Maintenance, Next, NoRoots, NodeId, PoolId, HeadReads, SegmentReads, Record, Refusal, Scope, UnknownCause,
    Versioned, WriteError, Writer, ColdImage, Cut, DurablePoint, EMPTY_CHAIN, FetchedRoot,
    Predecessor, RootBasis, RootFetch, root_digest,
};

use crate::test_support::block_on;
use crate::{MemoryLog, MemoryLogWorld};

const KEY: [u8; 32] = [1; 32];

fn db() -> DbRef {
    DbRef {
        cell: CellId::new("cell").unwrap(),
        pool: PoolId::new("pool").unwrap(),
        db: DbId(1),
    }
}

fn node(world: &Arc<Mutex<MemoryLogWorld>>, n: u8) -> MemoryLog {
    MemoryLog::handle(
        world,
        [n; 32],
        NodeId(u128::from(n)),
        CellId::new("cell").unwrap(),
        PoolId::new("pool").unwrap(),
        Arc::new(NoRoots),
    )
}

fn record(bytes: &'static [u8]) -> Record {
    Record::plain(bytes, [0; 32])
}

/// A world, node 1's handle, and node 1's writer of a hot head of `db()`.
async fn hot() -> (Arc<Mutex<MemoryLogWorld>>, MemoryLog, Versioned<Head>, Box<dyn Writer>) {
    let world = MemoryLog::world(Duration::from_secs(60));
    let log = node(&world, 1);
    let cold = Heads::birth(&log, &db(), Birth::empty(db().db, Bytes::from_static(b"r"))).await.unwrap();
    let (head, writer) = Heads::seal(&log, &db(), cold.version, Next::Hot { checkpoint: None })
        .await
        .unwrap()
        .into_parts();
    (world, log, head, writer.unwrap())
}

fn hooks(world: &Arc<Mutex<MemoryLogWorld>>) -> std::sync::MutexGuard<'_, MemoryLogWorld> {
    world.lock().unwrap()
}

#[test]
fn a_lost_quorum_fails_fences_and_seals_and_declares_a_covered_loss() {
    block_on(async {
        let (world, log, head, writer) = hot().await;
        let segment = writer.segment().clone();
        hooks(&world).lose_quorum(segment.id);

        // Before any fence, an append reaches no quorum.
        assert_eq!(
            async { writer.send(Lsn(1), vec![record(b"a")])?.await }.await.err(),
            Some(WriteError::unknown(UnknownCause::Append))
        );
        assert_eq!(SegmentReads::query(&log, &segment).await.unwrap().commit, Lsn(0));

        assert_eq!(
            Maintenance::fence(&log, &segment).await.err(),
            Some(WriteError::unknown(UnknownCause::Keepers))
        );
        // The surviving member fenced.
        assert_eq!(
            async { writer.send(Lsn(1), vec![record(b"a")])?.await }.await.err(),
            Some(WriteError::Definite(Refusal::Fenced))
        );

        assert_eq!(
            Heads::seal(&log, &db(), head.version, Next::Hot { checkpoint: None }).await.err(),
            Some(WriteError::Definite(Refusal::Unreachable))
        );
        let uncovered = Ending::Lost {
            evidence: LossEvidence {
                keepers: vec![KeeperId(1)],
                statement: Bytes::from_static(b"one gone"),
            },
            durable: None,
            successor: None,
        };
        assert_eq!(
            Heads::seal(&log, &db(), head.version, Next::End(uncovered)).await.err(),
            Some(WriteError::Definite(Refusal::UnprovenLoss))
        );

        let covered = Ending::Lost {
            evidence: LossEvidence {
                keepers: vec![KeeperId(1), KeeperId(2)],
                statement: Bytes::from_static(b"two gone"),
            },
            durable: None,
            successor: None,
        };
        let ended = Heads::seal(&log, &db(), head.version, Next::End(covered))
            .await
            .unwrap()
            .into_head();
        match ended.value {
            Head::End { end, cause, .. } => {
                // Lost before any checkpoint: at the birth basis (empty).
                assert_eq!(end, Lsn(0));
                assert_eq!(cause, EndCause::Lost { successor: None });
            }
            other => panic!("expected an ended head, got {other:?}"),
        }
    });
}

#[test]
fn a_minority_record_counts_in_the_target_and_a_fence_adopts_it() {
    block_on(async {
        let (world, log, _, writer) = hot().await;
        let segment = writer.segment().clone();
        writer.send(Lsn(1), vec![record(b"a")]).unwrap().await.unwrap();
        hooks(&world).accept_on_minority(segment.id, record(b"b"));

        let query = SegmentReads::query(&log, &segment).await.unwrap();
        assert_eq!((query.target, query.commit), (Lsn(2), Lsn(1)));
        // Never read before a fence adopts it.
        let page = SegmentReads::read(&log, &segment, Lsn(1), 10).await.unwrap();
        assert_eq!(page.records.len(), 1);
        assert_eq!(page.committed, Lsn(1));

        Maintenance::fence(&log, &segment).await.unwrap();
        let query = SegmentReads::query(&log, &segment).await.unwrap();
        assert!(query.fenced);
        assert_eq!((query.target, query.commit), (Lsn(2), Lsn(2)));
        let page = SegmentReads::read(&log, &segment, Lsn(1), 10).await.unwrap();
        assert_eq!(page.records.len(), 2);
        assert_eq!(page.records[1].0, Lsn(2));
        assert_eq!(&page.records[1].1.bytes[..], b"b");
    });
}

#[test]
fn a_committed_append_supersedes_a_minority_record() {
    block_on(async {
        let (world, log, _, writer) = hot().await;
        let segment = writer.segment().clone();
        hooks(&world).accept_on_minority(segment.id, record(b"minority"));
        writer.send(Lsn(1), vec![record(b"quorum")]).unwrap().await.unwrap();
        let query = SegmentReads::query(&log, &segment).await.unwrap();
        assert_eq!((query.target, query.commit), (Lsn(1), Lsn(1)));
    });
}

#[test]
fn a_seal_over_a_short_fence_is_invalid_fence() {
    block_on(async {
        let (world, log, head, writer) = hot().await;
        let segment = writer.segment().clone();
        hooks(&world).short_fence(segment.id, 1);
        assert_eq!(
            Heads::seal(&log, &db(), head.version, Next::Hot { checkpoint: None }).await.err(),
            Some(WriteError::Definite(Refusal::InvalidFence))
        );
        // The head did not move.
        assert_eq!(HeadReads::head(&log, &db()).await.unwrap(), Some(head));
        let certificate = Maintenance::fence(&log, &segment).await.unwrap();
        assert_eq!(certificate.replies.len(), 1);
    });
}

#[test]
fn a_silenced_writer_may_be_fenced_at_once() {
    block_on(async {
        let (world, _, _, writer) = hot().await;
        let other = node(&world, 2);
        let segment = writer.segment().clone();
        assert!(matches!(
            Maintenance::fence(&other, &segment).await,
            Err(WriteError::Definite(Refusal::NotSilent { .. }))
        ));
        hooks(&world).silence(KEY);
        assert!(Maintenance::fence(&other, &segment).await.is_ok());
    });
}

#[test]
fn the_set_clock_and_skew_drive_acks_witness_and_fence_times() {
    block_on(async {
        const T: i64 = 1_800_000_000_000_000;
        let world = MemoryLog::world(Duration::from_secs(60));
        {
            let mut w = hooks(&world);
            w.set_time(T);
            w.skew(KeeperId(2), 5_000);
        }
        let log = node(&world, 1);
        let cold = Heads::birth(&log, &db(), Birth::empty(db().db, Bytes::from_static(b"r"))).await.unwrap();
        let writer = Heads::seal(&log, &db(), cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap()
            .into_parts()
            .1
            .unwrap();
        let appended = writer.send(Lsn(1), vec![record(b"a")]).unwrap().await.unwrap();
        assert_eq!(
            appended.witnessed.acks,
            vec![(KeeperId(1), T), (KeeperId(2), T + 5_000)]
        );

        let scope = Scope {
            cell: db().cell,
            pool: db().pool,
        };
        let witnessed = Clock::witness(&log, &scope, [0; 32]).await.unwrap();
        let times: Vec<(KeeperId, i64)> =
            witnessed.answers.iter().map(|a| (a.keeper, a.at_us)).collect();
        assert_eq!(
            times,
            vec![(KeeperId(1), T), (KeeperId(2), T + 5_000), (KeeperId(3), T)]
        );

        let certificate = Maintenance::fence(&log, writer.segment()).await.unwrap();
        let at: Vec<u64> = certificate.replies.iter().map(|r| r.at_ms).collect();
        assert_eq!(at, vec![(T / 1000) as u64, ((T + 5_000) / 1000) as u64]);
    });
}

#[test]
fn the_set_clock_ages_a_segment_past_d_seg() {
    block_on(async {
        const T: i64 = 1_800_000_000_000_000;
        let world = MemoryLog::world(Duration::from_secs(60));
        {
            let mut w = hooks(&world);
            w.set_time(T);
            w.set_segment_lifetime(Duration::from_secs(10));
        }
        let log = node(&world, 1);
        let cold = Heads::birth(&log, &db(), Birth::empty(db().db, Bytes::from_static(b"r"))).await.unwrap();
        let writer = Heads::seal(&log, &db(), cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap()
            .into_parts()
            .1
            .unwrap();
        writer.send(Lsn(1), vec![record(b"a")]).unwrap().await.unwrap();
        assert!(!writer.needs_reseal());

        hooks(&world).set_time(T + 11_000_000);
        assert!(writer.needs_reseal());
        assert_eq!(
            async { writer.send(Lsn(2), vec![record(b"b")])?.await }.await.err(),
            Some(WriteError::Definite(Refusal::Expired))
        );
    });
}

#[test]
fn a_spent_append_budget_is_unknown_and_a_reseal_recovers_below_it() {
    block_on(async {
        let (world, log, _, writer) = hot().await;
        let segment = writer.segment().clone();
        hooks(&world).limit_appends(KEY, 1);
        writer.send(Lsn(1), vec![record(b"a")]).unwrap().await.unwrap();
        assert_eq!(
            async { writer.send(Lsn(2), vec![record(b"b")])?.await }.await.err(),
            Some(WriteError::unknown(UnknownCause::Append))
        );
        assert_eq!(SegmentReads::query(&log, &segment).await.unwrap().commit, Lsn(1));

        // The reseal recovers E = 1 < at = 2: the next segment starts at 2.
        let writer = writer.reseal(None).await.unwrap();
        assert_eq!(writer.segment().genesis.base, Lsn(2));
        // The budget is the writer key's, so it still holds; lifting it
        // lets appends commit again.
        assert_eq!(
            async { writer.send(Lsn(2), vec![record(b"b")])?.await }.await.err(),
            Some(WriteError::unknown(UnknownCause::Append))
        );
        hooks(&world).limit_appends(KEY, usize::MAX);
        assert_eq!(writer.send(Lsn(2), vec![record(b"b")]).unwrap().await.unwrap().end, Lsn(2));
    });
}

#[test]
fn a_lost_member_degrades_the_segment_while_appends_commit() {
    block_on(async {
        let (world, _, _, writer) = hot().await;
        assert!(!writer.needs_reseal());
        hooks(&world).lose_member(writer.segment().id);
        assert!(writer.needs_reseal());
        assert_eq!(writer.send(Lsn(1), vec![record(b"a")]).unwrap().await.unwrap().end, Lsn(1));
    });
}

#[test]
fn an_expired_empty_segment_is_a_fenced_tombstone() {
    block_on(async {
        let (world, log, _, writer) = hot().await;
        let segment = writer.segment().clone();
        hooks(&world).expire(segment.id);
        assert!(writer.needs_reseal());
        assert_eq!(
            async { writer.send(Lsn(1), vec![record(b"a")])?.await }.await.err(),
            Some(WriteError::Definite(Refusal::Expired))
        );
        let query = SegmentReads::query(&log, &segment).await.unwrap();
        assert!(query.fenced);
        assert_eq!(query.commit, Lsn(segment.genesis.base.0 - 1));
    });
}

#[test]
#[should_panic(expected = "expire: only a segment nothing was appended to")]
fn expire_refuses_a_segment_with_records() {
    block_on(async {
        let (world, _, _, writer) = hot().await;
        writer.send(Lsn(1), vec![record(b"a")]).unwrap().await.unwrap();
        hooks(&world).expire(writer.segment().id);
    });
}

#[test]
fn untouched_hooks_leave_a_sealed_writer_alone() {
    block_on(async {
        let (_, _, _, writer) = hot().await;
        assert!(!writer.needs_reseal());
        let appended = writer.send(Lsn(1), vec![record(b"a")]).unwrap().await.unwrap();
        assert_eq!(appended.end, Lsn(1));
        assert_eq!(appended.witnessed.acks.len(), 2);
    });
}

#[test]
fn the_writer_fences_its_own_segment_at_once_and_again() {
    block_on(async {
        // `quiet` is 60 s: only the writer's own key is admitted at once.
        let (_, log, _, writer) = hot().await;
        let segment = writer.segment().clone();
        writer.send(Lsn(1), vec![record(b"a")]).unwrap().await.unwrap();
        let first = Maintenance::fence(&log, &segment).await.unwrap();
        let again = Maintenance::fence(&log, &segment).await.unwrap();
        assert_eq!(first.replies[0].accepted, Lsn(1));
        assert_eq!(again.replies[0].accepted, Lsn(1));
    });
}

#[test]
fn a_writer_opens_on_an_expired_segment_and_its_first_append_is_expired() {
    block_on(async {
        let (world, log, _, writer) = hot().await;
        let segment = writer.segment().id;
        drop(writer);
        hooks(&world).expire(segment);
        let writer = log.writer_of(&db()).unwrap();
        assert_eq!(writer.segment().id, segment);
        assert_eq!(
            async { writer.send(Lsn(1), vec![record(b"a")])?.await }.await.err(),
            Some(WriteError::Definite(Refusal::Expired))
        );
    });
}

/// Roots a test can add and forget.
#[derive(Default)]
struct Roots(Mutex<Vec<FetchedRoot>>);

impl RootFetch for Roots {
    fn fetch_root(&self, db: &DbRef, digest: &[u8; 32]) -> Option<FetchedRoot> {
        let roots = self.0.lock().unwrap();
        roots
            .iter()
            .find(|r| r.db == *db && root_digest(&r.bytes) == *digest)
            .cloned()
    }
}

/// W2d-successor-effects ruling (API-v1 §4.2, SPEC §9), on the reference:
/// a covered loss with `durable: None` after waking from a parked head
/// settles on the parked checkpoint with its fetched root and passes its own
/// basis check; when the root's fetch fails definitely, it falls back to the
/// birth basis (`Empty`).
#[test]
fn a_loss_after_waking_from_a_parked_head_settles_on_its_root_or_the_birth_basis() {
    block_on(async {
        for fetchable in [true, false] {
            let world = MemoryLog::world(Duration::from_secs(60));
            let roots = Arc::new(Roots::default());
            let log = MemoryLog::handle(
                &world,
                [1; 32],
                NodeId(1),
                CellId::new("cell").unwrap(),
                PoolId::new("pool").unwrap(),
                roots.clone(),
            );
            let cold = Heads::birth(&log, &db(), Birth::empty(db().db, Bytes::from_static(b"r")))
                .await
                .unwrap();
            let (head, first) = Heads::seal(&log, &db(), cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap()
                .into_parts();
            let first = first.unwrap();
            let appended = first.send(Lsn(1), vec![record(b"a"), record(b"b")]).unwrap().await.unwrap();
            let root = Bytes::from_static(b"parked@2");
            let parked = Heads::seal(
                &log,
                &db(),
                head.version,
                Next::Park {
                    root: root.clone(),
                    through: Lsn(2),
                    chain: appended.chain,
                    last_masking: Lsn(0),
                },
            )
            .await
            .unwrap()
            .into_head();
            let Head::Cold(ColdImage { basis, cut: Cut { through, chain, .. }, .. }) = parked.value.clone() else {
                panic!("expected a parked head, got {:?}", parked.value)
            };
            roots.0.lock().unwrap().push(FetchedRoot {
                bytes: root.clone(),
                db: db(),
                through,
                chain,
                basis,
            });
            let (woke, writer) = Heads::seal(&log, &db(), parked.version, Next::Hot { checkpoint: None })
                .await
                .unwrap()
                .into_parts();
            let writer = writer.unwrap();
            let segment = writer.segment().clone();
            assert!(matches!(&segment.genesis.predecessor, Predecessor::Checkpoint(_)));
            if !fetchable {
                roots.0.lock().unwrap().clear();
            }
            hooks(&world).lose_quorum(segment.id);
            let covered = Ending::Lost {
                evidence: LossEvidence {
                    keepers: vec![KeeperId(1), KeeperId(2)],
                    statement: Bytes::from_static(b"two gone after a parked wake"),
                },
                durable: None,
                successor: None,
            };
            let ended = Heads::seal(&log, &db(), woke.version, Next::End(covered))
                .await
                .unwrap()
                .into_head();
            let Head::End {
                cause: EndCause::Lost { successor: None },
                end,
                root: ended_root,
                chain: ended_chain,
                basis: RootBasis::Lost { durable, .. },
                ..
            } = ended.value.clone()
            else {
                panic!("expected a declared loss, got {:?}", ended.value)
            };
            if fetchable {
                assert!(matches!(&durable, DurablePoint::Checkpoint(cp) if cp.through == through));
                assert_eq!((end, ended_chain, ended_root), (through, chain, Some(root)));
            } else {
                assert_eq!(durable, DurablePoint::Empty);
                assert_eq!((end, ended_chain, ended_root), (Lsn(0), EMPTY_CHAIN, None));
            }
            let identities = hooks(&world).identities();
            assert_eq!(
                ended.value.check_basis(&db(), &*identities, Some(&*roots)),
                Ok(())
            );
            drop((first, writer));
        }
    });
}

/// The successor-basis ruling (API-v1 §4.2), on the reference: a cold head
/// born after a declared loss carries the loss's `RootBasis::Lost`. Ending it
/// `Terminal`, `Moved` or `Split` without a wake commits an `End` with the
/// same basis and the same verified evidence, which passes its own basis
/// check. Without covering evidence the birth is refused `UnprovenLoss`, so
/// no such end exists.
#[test]
fn an_end_of_a_cold_head_born_after_a_loss_keeps_its_loss_evidence() {
    block_on(async {
        let (world, log, head, writer) = hot().await;
        let segment = writer.segment().clone();
        hooks(&world).lose_quorum(segment.id);
        let covered = Ending::Lost {
            evidence: LossEvidence {
                keepers: vec![KeeperId(1), KeeperId(2)],
                statement: Bytes::from_static(b"two gone before a successor birth"),
            },
            durable: None,
            successor: None,
        };
        let lost = Heads::seal(&log, &db(), head.version, Next::End(covered))
            .await
            .unwrap()
            .into_head();
        let Head::End { basis: lost_basis @ RootBasis::Lost { .. }, end, chain, .. } = lost.value.clone() else {
            panic!("expected a declared loss, got {:?}", lost.value)
        };
        let born = |n: u128, basis: RootBasis| {
            let child = DbRef { db: DbId(n), ..db() };
            let birth = Birth {
                image: ColdImage {
                    root: Bytes::from_static(b"reborn"),
                    basis,
                    cut: Cut { through: end, chain, last_masking: Lsn(0) },
                },
                ..Birth::empty(child.db, Bytes::new())
            };
            (child, birth)
        };
        let identities = hooks(&world).identities();
        for (n, next) in [
            (3, Next::End(Ending::Terminal { expected_end: end, memo: Bytes::from_static(b"done") })),
            (4, Next::End(Ending::Moved { to: (PoolId::new("elsewhere").unwrap(), DbId(40)), checkpoint: None })),
            (
                5,
                Next::End(Ending::Split {
                    successors: vec![
                        (DbRef { db: DbId(50), ..db() }, [5; 32]),
                        (DbRef { db: DbId(51), ..db() }, [6; 32]),
                    ],
                    expected_end: end,
                }),
            ),
        ] {
            let (child, birth) = born(n, lost_basis.clone());
            let cold = Heads::birth(&log, &child, birth).await.unwrap();
            let ended = Heads::seal(&log, &child, cold.version, next.clone())
                .await
                .unwrap_or_else(|e| panic!("{next:?} of a cold head born after a loss: {e:?}"))
                .into_head();
            let Head::End { basis, cause, .. } = &ended.value else {
                panic!("expected an end, got {:?}", ended.value)
            };
            assert!(!matches!(cause, EndCause::Lost { .. }));
            assert_eq!(basis, &lost_basis, "{next:?} keeps the loss evidence");
            assert_eq!(ended.value.check_basis(&child, &*identities, None), Ok(()));
        }

        // The same flow with the evidence stripped is refused at birth.
        let RootBasis::Lost { durable, .. } = lost_basis else { unreachable!() };
        let stripped = RootBasis::Lost {
            durable,
            evidence: LossEvidence {
                keepers: vec![KeeperId(1)],
                statement: Bytes::from_static(b"one gone"),
            },
        };
        let (child, birth) = born(6, stripped);
        assert_eq!(
            Heads::birth(&log, &child, birth).await.err(),
            Some(WriteError::Definite(Refusal::UnprovenLoss))
        );
        drop(writer);
    });
}
