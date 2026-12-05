use std::time::Duration;

use bytes::Bytes;
use logkeeper::KeeperPort;
use logkeeper_contract::{
    Answer, Feed, Fresh, Head, Lsn, Next, NodeId, ReadResult, Record, Refusal, RootBasis, Unknown,
    UnknownCause, WriteError, root_digest,
};
use logkeeper_proto::{SegReply, SegRequest};

use super::support::{Q, World, cell, hot, hot_parts, key, members, pool, rec, wake};

/// T2: a reader never answers a target that is not committed. A record
/// accepted by one keeper only (the writer then dies) is never served;
/// after a failover the reader answers on the new head.
#[tokio::test(start_paused = true)]
async fn t2_a_reader_never_answers_an_uncommitted_target() {
    let world = World::new(Q);
    let db = world.db(3);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w
        .append(Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    let m = members(&segment);
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    assert_eq!(
        w
            .append(Lsn(2), vec![rec(b"only-one")])
            .await,
        Err(WriteError::Unknown(Unknown { cause: UnknownCause::Append }))
    );
    assert_eq!(
        world.keepers.state(m[0], segment.id).unwrap().accepted,
        Lsn(2)
    );
    world.keepers.restart(m[1]);
    world.keepers.restart(m[2]);
    // The writer dies: its handle (which keeps its log alive) and its log.
    drop(w);
    drop(writer);

    let reader = world.log(3);
    for _ in 0..8 {
        let query = reader.query(&segment).await.unwrap();
        assert!(!query.fenced);
        if query.target == Lsn(2) {
            assert!(!query.committed(), "target 2 is not committed: {query:?}");
            assert_eq!(query.answerable(Lsn(2)), Answer::Requery);
        }
    }
    match reader.fresh(&db).await {
        Err(Refusal::Unreachable) => {}
        Ok(Fresh::Hot { query, .. }) => {
            assert!(
                query.target <= Lsn(1),
                "answered an uncommitted target: {query:?}"
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    // Failover: after q of silence another node seals.
    tokio::time::sleep(Q * 2).await;
    let other = world.log(2);
    let current = other.head(&db).await.unwrap().unwrap();
    let (moved, _w2) = hot_parts(
        other
            .seal(&db, current.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let recorded = hot(&moved).genesis.predecessor_end();
    assert!(
        recorded == Lsn(1) || recorded == Lsn(2),
        "E covers the commit: {recorded:?}"
    );
    // The old segment is fenced at a quorum: a query of it says so.
    assert!(reader.query(&segment).await.unwrap().fenced);
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot {
            segment: now,
            query,
            ..
        } => {
            assert_eq!(now, hot(&moved));
            assert_eq!(query.target, recorded);
        }
        other => panic!("unexpected {other:?}"),
    }
    let page = reader.read(&segment, Lsn(1), 10).await.unwrap();
    assert!(page.sealed);
    assert_eq!(page.committed, recorded);
    assert_eq!(page.records.len() as u64, recorded.0);
}

/// T2(i): each fresh read sends its own query round after it was invoked;
/// no read reuses an earlier round. An ack that lands between two reads is
/// seen by the second, concurrent or not.
#[tokio::test(start_paused = true)]
async fn t2_a_read_after_an_ack_sees_it() {
    let world = World::new(Q);
    let db = world.db(8);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let reader = world.log(2);
    let target = |fresh: ReadResult<Fresh>| match fresh {
        Ok(Fresh::Hot { query, .. }) => query.target,
        other => panic!("expected a hot read, got {other:?}"),
    };
    assert_eq!(target(reader.fresh(&db).await), Lsn(1));
    // The ack lands between the two reads.
    w.append(Lsn(2), vec![rec(b"b")]).await.unwrap();
    assert_eq!(target(reader.fresh(&db).await), Lsn(2));
    // Concurrent reads invoked after the ack all see it.
    w.append(Lsn(3), vec![rec(b"c")]).await.unwrap();
    let (x, y) = tokio::join!(reader.fresh(&db), reader.fresh(&db));
    assert!(target(x) >= Lsn(3) && target(y) >= Lsn(3));
}

/// T2: a reader holding a cached `Hot` restarts when a responder is
/// fenced: after a seal it re-reads the head.
#[tokio::test(start_paused = true)]
async fn t2_a_fenced_quorum_sends_the_reader_back_to_the_head() {
    let world = World::new(Q);
    let db = world.db(4);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w
        .append(Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    let reader = world.log(3);
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot { query, .. } => assert_eq!(query.target, Lsn(1)),
        other => panic!("unexpected {other:?}"),
    }
    let (moved, w_next) = hot_parts(
        writer
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let query = reader.query(&segment).await.unwrap();
    assert!(query.fenced);
    assert_eq!(query.answerable(Lsn(1)), Answer::Reread);
    let successor = hot(&moved);
    w_next
        .append(Lsn(2), vec![rec(b"b")])
        .await
        .unwrap();
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot { segment, query, .. } => {
            assert_eq!(segment, successor);
            assert_eq!(query.target, Lsn(2));
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// A reader with no memory of the seals finds a sealed segment's recorded
/// end by walking predecessors from the head.
#[tokio::test(start_paused = true)]
async fn reads_of_old_segments_stop_at_the_recorded_end() {
    let world = World::new(Q);
    let db = world.db(9);
    let writer = world.log(1);
    let (first, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&first);
    w1
        .append(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    let (second, w2) = hot_parts(
        writer
            .seal(&db, first.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let s2 = hot(&second);
    w2.append(Lsn(3), vec![rec(b"c")]).await.unwrap();
    let (third, _w3) = hot_parts(
        writer
            .seal(&db, second.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let reader = world.log(5);
    let page = reader.read(&s1, Lsn(1), 10).await.unwrap();
    assert!(page.sealed);
    assert_eq!(page.committed, Lsn(2));
    assert_eq!(page.records.len(), 2);
    let page = reader.read(&s2, Lsn(1), 10).await.unwrap();
    assert_eq!((page.committed, page.records.len()), (Lsn(3), 1));
    assert_eq!(hot(&third).genesis.base, Lsn(4));
}

/// The chain's leaf digest is the history proofs' record digest: one
/// binding of the masking bit (CONTRACT §5a).
#[test]
fn the_chain_leaf_is_the_history_record_digest() {
    for record in [rec(b"x"), Record::masking(Bytes::from_static(b"x"), [0; 32])] {
        assert_eq!(
            logkeeper_contract::leaf_digest(&record),
            logkeeper_history::record_digest(&record)
        );
    }
}

/// Change feeds read the segment chain from keepers and are sent to the
/// write-batch history below it: behind a root, or trimmed.
#[tokio::test(start_paused = true)]
async fn a_change_feed_walks_the_segment_chain_down_to_the_history() {
    let world = World::new(Q);
    let db = world.db(43);
    let writer = world.log(1);
    let (head, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&head);
    let a2 = w1
        .append(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    let root2 = Bytes::from_static(b"r2");
    let cp2 = w1
        .checkpoint(Lsn(2), root_digest(&root2), Lsn(0))
        .unwrap();
    world.roots.put(
        root2,
        db.clone(),
        Lsn(2),
        a2.chain,
        RootBasis::Checkpoint(Box::new(cp2.clone())),
    );
    let w2 = w1.reseal(None).await.unwrap();
    let moved = writer.head(&db).await.unwrap().unwrap();
    let s2 = hot(&moved);
    assert_eq!(w2.segment(), &s2);
    let a3 = w2.append(Lsn(3), vec![rec(b"c")]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;

    let reader = world.log(2);
    let records = |feed| match feed {
        Feed::Records { records, .. } => records
            .into_iter()
            .map(|(at, r)| (at.0, r))
            .collect::<Vec<_>>(),
        other => panic!("expected records, got {other:?}"),
    };
    assert_eq!(
        records(reader.feed(&db, Lsn(1), 16).await.unwrap()),
        vec![(1, rec(b"a")), (2, rec(b"b"))]
    );
    assert_eq!(
        records(reader.feed(&db, Lsn(3), 16).await.unwrap()),
        vec![(3, rec(b"c"))]
    );
    // The first segment trimmed through 2 under a verified checkpoint -> base = 3.
    writer.trim(&s1, &cp2).await.unwrap();
    assert_eq!(
        reader.read(&s1, Lsn(2), 16).await,
        Err(Refusal::Trimmed { base: Lsn(3) })
    );
    assert_eq!(
        reader.feed(&db, Lsn(1), 16).await.unwrap(),
        Feed::History { through: Lsn(2) }
    );
    // A parked database is all history.
    let parked = writer
        .seal(
            &db,
            moved.version,
            Next::Park {
                root: Bytes::from_static(b"r3"),
                through: Lsn(3),
                chain: a3.chain,
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap()
        .into_head();
    assert!(matches!(parked.value, Head::Cold { .. }));
    assert_eq!(
        reader.feed(&db, Lsn(2), 16).await.unwrap(),
        Feed::History { through: Lsn(3) }
    );
}

/// The conformance export: a history of the Log (wake, appends, a fresh
/// read, a failover, a park) recorded, written as JSONL, read back and
/// checked as `contract/replay` checks it.
#[cfg(feature = "stream")]
#[tokio::test(start_paused = true)]
async fn an_exported_history_replays_and_checks() {
    use logkeeper_testkit::conformance::{Call, Recorder, VERSION, check};

    let world = World::new(Q);
    let db = world.db(44);
    let (a, b) = (world.log(1), world.log(2));
    let recorder = Recorder::new();
    let cold = recorder
        .create(&a, &db, Bytes::from_static(b"r"))
        .await
        .unwrap();
    let (woke, writer_a) = hot_parts(
        recorder
            .seal(&a, &db, cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    recorder
        .append(writer_a.as_ref(), Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    recorder
        .fresh(&db, async {
            match b.fresh(&db).await? {
                Fresh::Hot { query, .. } => Ok(query.target),
                Fresh::Settled(head) => Ok(head.value.recorded()),
            }
        })
        .await
        .unwrap();
    // Node a dies: its writer (which keeps its log alive) and its log.
    drop(writer_a);
    drop(a);
    tokio::time::sleep(Q * 2).await;
    let (failed_over, writer_b) = hot_parts(
        recorder
            .seal(&b, &db, woke.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let a3 = recorder
        .append(writer_b.as_ref(), Lsn(3), vec![rec(b"c")])
        .await
        .unwrap();
    recorder
        .seal(
            &b,
            &db,
            failed_over.version,
            Next::Park {
                root: Bytes::from_static(b"r3"),
                through: Lsn(3),
                chain: a3.chain,
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap()
        .into_head();

    let mut export = format!("{{\"version\":{VERSION}}}\n");
    for call in recorder.calls() {
        export.push_str(&serde_json::to_string(&call).unwrap());
        export.push('\n');
    }
    let calls: Vec<Call> = export
        .lines()
        .skip(1)
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(calls, recorder.calls());
    assert_eq!(check(&calls), Ok(()));
}

/// K7 across a restart: `commit_seen` learned only from beacons is not
/// persisted, so a restarted keeper reports less (at least the max commit
/// of its replayed seals). A fresh reader that could answer before the
/// restart then finds no quorum showing `commit ≥ target`, keeps
/// requerying, and never answers at a position no quorum confirms.
#[tokio::test(start_paused = true)]
async fn a_keeper_restart_lowers_beacon_commit_and_readers_wait() {
    let world = World::new(Q);
    let db = world.db(50);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    let m = members(&segment);
    // Position 1 commits on m0 and m1 (m2 never gets it); its seal
    // carries commit 0.
    world.keepers.cut(key(1), m[2], true);
    w
        .append(Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    // The writer's beacon brings commit 1 to m0 and m1.
    tokio::time::sleep(Duration::from_millis(50)).await;
    for keeper in [m[0], m[1]] {
        assert_eq!(world.keepers.state(keeper, segment.id).unwrap().commit, Lsn(1));
    }
    // The writer goes quiet; m0 goes down.
    world.keepers.cut(key(1), m[0], true);
    world.keepers.cut(key(1), m[1], true);
    world.keepers.stop(m[0]);

    // Before the restart, {m1, m2} shows commit 1 = target: a fresh read
    // answers at 1.
    let reader = world.log(3);
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot { query, .. } => assert_eq!((query.target, query.commit), (Lsn(1), Lsn(1))),
        other => panic!("unexpected {other:?}"),
    }

    // m1's commit came only from a beacon: a restart lowers it to what
    // its replayed seals carry.
    world.keepers.stop(m[1]);
    world.keepers.restart(m[1]);
    let restarted = world.keepers.state(m[1], segment.id).unwrap();
    assert_eq!((restarted.accepted, restarted.commit), (Lsn(1), Lsn(0)));

    // {m1, m2} now shows commit 0 < target 1: the reader requeries until
    // its deadline and answers nothing.
    let query = reader.query(&segment).await.unwrap();
    assert!(!query.fenced && query.commit < query.target, "{query:?}");
    assert_eq!(reader.fresh(&db).await.map(|_| ()), Err(Refusal::Unreachable));

    // Once m0 is back, a quorum confirms position 1 again.
    world.keepers.restart(m[0]);
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot { query, .. } => assert_eq!(query.target, Lsn(1)),
        other => panic!("unexpected {other:?}"),
    }
}

/// §0.3 item 1 (single reader rule): if ANY responder in the answering quorum
/// is fenced, the result is `fenced: true` AT ONCE without waiting for the
/// third member. One fenced reply plus one unfenced reply returns `fenced: true`
/// immediately even when the third member is slow/delayed (and unfenced).
#[tokio::test(start_paused = true)]
async fn single_reader_rule_one_fenced_plus_one_unfenced_is_fenced_at_once() {
    let world = World::new(Q);
    let db = world.db(64);
    let writer = world.log(1);
    let (head, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&head);
    w1.append(Lsn(1), vec![rec(b"one")]).await.unwrap();
    let m = members(&s1);

    // Fence m[0] only (partial fence). Delay m[2] (unfenced) by 10s so m[0]
    // (fenced) and m[1] (unfenced) answer first.
    world.keepers.cut(key(1), m[0], true);
    tokio::time::sleep(Q * 2).await;
    let fencer = world.keepers.port(key(9), NodeId(9), cell(), pool());
    let reply = fencer
        .call(m[0], SegRequest::Fence { segment: s1.id })
        .await
        .unwrap();
    assert!(matches!(reply, SegReply::Fenced(_)));
    world.keepers.cut(key(1), m[0], false);
    world.keepers.delay(m[2], Duration::from_secs(10));

    let reader = world.log(3);
    let start = tokio::time::Instant::now();
    let q = reader.query(&s1).await.unwrap();
    let elapsed = start.elapsed();
    assert!(q.fenced, "1 fenced + 1 unfenced must report fenced at once");
    assert!(
        elapsed < Duration::from_secs(1),
        "query must NOT wait for the 3rd member (elapsed {elapsed:?})"
    );
    assert_eq!(q.answerable(Lsn(1)), Answer::Reread);
    // `fresh` refuses to answer while head is still s1.
    assert_eq!(reader.fresh(&db).await, Err(Refusal::Unreachable));

    // Once the writer self-seals onto s2, fresh reads answer immediately from s2.
    world.keepers.delay(m[2], Duration::ZERO);
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    w2.append(Lsn(2), vec![rec(b"two")]).await.unwrap();
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot { segment, query, .. } => {
            assert_eq!(segment, s2);
            assert!(!query.fenced);
            assert_eq!(query.target, Lsn(2));
        }
        other => panic!("expected Fresh::Hot, got {other:?}"),
    }
}

/// IDEAL §0.3 item 1 / §2.3: a fresh read never trusts a cached `Cold` head;
/// once another node wakes the database and appends, `fresh` observes the new
/// `Hot` head and committed position.
#[tokio::test(start_paused = true)]
async fn fresh_never_trusts_a_cached_cold_head() {
    let world = World::new(Q);
    let db = world.db(69);
    let writer = world.log(1);
    let reader = world.log(2);

    let cold = writer
        .create(&db, Bytes::from_static(b"empty"))
        .await
        .unwrap();
    match reader.fresh(&db).await.unwrap() {
        Fresh::Settled(head) => assert_eq!(head.version, cold.version),
        other => panic!("expected Settled(Cold), got {other:?}"),
    }

    // Another node wakes the database and appends LSN 1.
    let (hot_head, w) = hot_parts(
        writer
            .seal(&db, cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let seg = hot(&hot_head);
    w.append(Lsn(1), vec![rec(b"woke")]).await.unwrap();

    // Reader's next fresh read re-reads the head register and sees Hot @ Lsn(1).
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot { head, segment, query } => {
            assert_eq!(head.version, hot_head.version);
            assert_eq!(segment, seg);
            assert!(!query.fenced);
            assert!(query.committed());
            assert_eq!(query.target, Lsn(1));
        }
        other => panic!("expected Fresh::Hot after wake, got {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn live_reader_refuses_mismatching_plaintext_commitments() {
    let world = World::new(Q);
    let db = world.db(423);
    let log = world.log(1);
    let (reader, port) = world.expiring_log(2);
    let (head, writer) = wake(&log, &db, 1).await;
    let segment = hot(&head);
    let mut first = rec(b"a");
    let mut second = rec(b"b");
    first.plain_commit = [1; 32];
    second.plain_commit = [2; 32];
    writer.append(Lsn(1), vec![first, second]).await.unwrap();
    for _ in 0..8 {
        if reader.query(&segment).await.unwrap().commit == Lsn(2) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    assert_eq!(reader.query(&segment).await.unwrap().commit, Lsn(2));
    port.corrupt_commit.store(true, std::sync::atomic::Ordering::Relaxed);

    for error in [
        reader.read(&segment, Lsn(2), 1).await.unwrap_err(),
        reader.plain_batch(&segment, Lsn(2)).await.unwrap_err(),
        reader.seal_holding(&segment, Lsn(2)).await.unwrap_err(),
    ] {
        let Refusal::Equivocated { held: None, sent } = error else {
            panic!("expected a writer-fault incident, got {error:?}");
        };
        assert!(sent.reseals(&writer.committed_seal_holding(Lsn(2)).unwrap()));
    }
}
