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
    Versioned, WriteError, Writer,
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
            writer.append(Lsn(1), vec![record(b"a")]).await.err(),
            Some(WriteError::unknown(UnknownCause::Append))
        );
        assert_eq!(SegmentReads::query(&log, &segment).await.unwrap().commit, Lsn(0));

        assert_eq!(
            Maintenance::fence(&log, &segment).await.err(),
            Some(WriteError::unknown(UnknownCause::Keepers))
        );
        // The surviving member fenced.
        assert_eq!(
            writer.append(Lsn(1), vec![record(b"a")]).await.err(),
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
        writer.append(Lsn(1), vec![record(b"a")]).await.unwrap();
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
        writer.append(Lsn(1), vec![record(b"quorum")]).await.unwrap();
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
        let appended = writer.append(Lsn(1), vec![record(b"a")]).await.unwrap();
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
        writer.append(Lsn(1), vec![record(b"a")]).await.unwrap();
        assert!(!writer.needs_reseal());

        hooks(&world).set_time(T + 11_000_000);
        assert!(writer.needs_reseal());
        assert_eq!(
            writer.append(Lsn(2), vec![record(b"b")]).await.err(),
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
        writer.append(Lsn(1), vec![record(b"a")]).await.unwrap();
        assert_eq!(
            writer.append(Lsn(2), vec![record(b"b")]).await.err(),
            Some(WriteError::unknown(UnknownCause::Append))
        );
        assert_eq!(SegmentReads::query(&log, &segment).await.unwrap().commit, Lsn(1));

        // The reseal recovers E = 1 < at = 2: the next segment starts at 2.
        let writer = writer.reseal(None).await.unwrap();
        assert_eq!(writer.segment().genesis.base, Lsn(2));
        // The budget is the writer key's, so it still holds; lifting it
        // lets appends commit again.
        assert_eq!(
            writer.append(Lsn(2), vec![record(b"b")]).await.err(),
            Some(WriteError::unknown(UnknownCause::Append))
        );
        hooks(&world).limit_appends(KEY, usize::MAX);
        assert_eq!(writer.append(Lsn(2), vec![record(b"b")]).await.unwrap().end, Lsn(2));
    });
}

#[test]
fn a_lost_member_degrades_the_segment_while_appends_commit() {
    block_on(async {
        let (world, _, _, writer) = hot().await;
        assert!(!writer.needs_reseal());
        hooks(&world).lose_member(writer.segment().id);
        assert!(writer.needs_reseal());
        assert_eq!(writer.append(Lsn(1), vec![record(b"a")]).await.unwrap().end, Lsn(1));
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
            writer.append(Lsn(1), vec![record(b"a")]).await.err(),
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
        writer.append(Lsn(1), vec![record(b"a")]).await.unwrap();
        hooks(&world).expire(writer.segment().id);
    });
}

#[test]
fn untouched_hooks_leave_a_sealed_writer_alone() {
    block_on(async {
        let (_, _, _, writer) = hot().await;
        assert!(!writer.needs_reseal());
        let appended = writer.append(Lsn(1), vec![record(b"a")]).await.unwrap();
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
        writer.append(Lsn(1), vec![record(b"a")]).await.unwrap();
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
            writer.append(Lsn(1), vec![record(b"a")]).await.err(),
            Some(WriteError::Definite(Refusal::Expired))
        );
    });
}
