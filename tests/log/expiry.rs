use logkeeper_contract::ColdImage;
use std::time::Duration;

use bytes::Bytes;
use logkeeper::KeeperPort;
use logkeeper_contract::{Head, Lsn, Next, NodeId, Record, Refusal, RootBasis, WriteError};
use logkeeper_proto::{SegReply, SegRequest};

use super::support::{Q, World, cell, hot, hot_parts, key, members, pool, rec, wake};

const EXPIRY: Duration = Duration::from_secs(60);

/// Keeper expiry (SPEC r4 §5.5): a waker wins its CAS and never appends;
/// its keepers expire the empty segment to tombstones. Its first append is
/// refused like a fence, it self-seals onto a fresh segment, and commits.
#[tokio::test(start_paused = true)]
async fn an_expired_empty_segment_makes_the_writer_self_seal() {
    let world = World::with_expiry(Q, EXPIRY);
    let db = world.db(45);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    tokio::time::sleep(EXPIRY + Q).await;
    let port = world.keepers.port(key(1), NodeId(1), cell(), pool());
    for keeper in members(&segment) {
        let Ok(SegReply::State(state)) = port.call(
            keeper,
            SegRequest::Query { segment: segment.id },
        ).await else {
            panic!("expected a keeper state after expiry");
        };
        assert!(state.is_fenced() && state.accepted == segment.genesis.predecessor_end());
    }
    assert_eq!(
        async { w.send(Lsn(1), vec![rec(b"a")])?.await }.await,
        Err(WriteError::Definite(Refusal::Expired))
    );
    assert!(w.needs_reseal());
    let w_fresh = w.reseal(None).await.unwrap();
    let fresh = w_fresh.segment().clone();
    assert_ne!(fresh.id, segment.id);
    assert_eq!(fresh.genesis.base, Lsn(1));
    assert_eq!(
        w_fresh
            .send(Lsn(1), vec![rec(b"a")])
            .unwrap()
            .await
            .map(|a| a.end),
        Ok(Lsn(1))
    );
    // A late genesis for the expired id is refused.
    assert_eq!(
        port.call(
            members(&segment)[0],
            SegRequest::Genesis {
                genesis: segment.genesis.clone()
            }
        )
        .await,
        Ok(SegReply::Refused(logkeeper_proto::SegRefusal::Fenced))
    );
}

/// A segment holding a record is never expired, however long it idles.
#[tokio::test(start_paused = true)]
async fn a_segment_with_a_record_is_never_expired() {
    let world = World::with_expiry(Q, EXPIRY);
    let db = world.db(46);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    w
        .send(Lsn(1), vec![rec(b"a")])
        .unwrap()
        .await
        .unwrap();
    tokio::time::sleep(EXPIRY * 3).await;
    for keeper in members(&segment) {
        let state = world.keepers.state(keeper, segment.id).unwrap();
        assert!(!state.is_fenced() && state.accepted == Lsn(1));
    }
    assert_eq!(
        w
            .send(Lsn(2), vec![rec(b"b")])
            .unwrap()
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
}

/// An empty segment younger than the expiry period is kept.
#[tokio::test(start_paused = true)]
async fn a_segment_younger_than_the_expiry_is_kept() {
    let world = World::with_expiry(Q, EXPIRY);
    let db = world.db(47);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    tokio::time::sleep(EXPIRY / 2).await;
    for keeper in members(&segment) {
        assert!(!world.keepers.state(keeper, segment.id).unwrap().is_fenced());
    }
    assert_eq!(
        w
            .send(Lsn(1), vec![rec(b"a")])
            .unwrap()
            .await
            .map(|a| a.end),
        Ok(Lsn(1))
    );
}

/// K4, K7 across a drop: a tombstone keeps the live segment's `accepted`,
/// `commit_seen` and `last_masking`, so no scalar a keeper reports for a
/// segment decreases when it is dropped, by `drop_segment` or by expiry.
#[tokio::test(start_paused = true)]
async fn a_tombstone_reports_no_scalar_below_its_live_segment() {
    use logkeeper_proto::SegState;
    let scalars = |s: &SegState| [s.accepted, s.commit, s.last_masking, s.base];
    let no_decrease = |before: &SegState, after: &SegState| {
        assert!(after.is_fenced());
        for (b, a) in scalars(before).iter().zip(scalars(after)) {
            assert!(a >= *b, "{before:?} -> {after:?}");
        }
    };
    let world = World::with_expiry(Q, EXPIRY);
    let port = world.keepers.port(key(1), NodeId(1), cell(), pool());
    let query = |segment| SegRequest::Query { segment };

    // drop_segment.
    let db = world.db(48);
    let writer = world.log(1);
    let (first, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&first);
    let masking = Record::masking(Bytes::from_static(b"m"), [0; 32]);
    w1
        .send(Lsn(1), vec![rec(b"a"), masking, rec(b"b")])
        .unwrap()
        .await
        .unwrap();
    // Piggybacks commit 3.
    w1.send(Lsn(4), vec![rec(b"c")]).unwrap().await.unwrap();
    let (second, w2) = hot_parts(
        writer
            .seal(&db, first.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let s2 = hot(&second);
    w2.send(Lsn(5), vec![rec(b"d")]).unwrap().await.unwrap();
    let chain = members(&s2)
        .into_iter()
        .find_map(|k| world.keepers.state(k, s2.id)?.tip)
        .unwrap()
        .chain;
    let parked = writer
        .seal(
            &db,
            second.version,
            Next::Park {
                root: Bytes::from_static(b"r5"),
                through: Lsn(5),
                chain,
                last_masking: Lsn(2),
            },
        )
        .await
        .unwrap()
        .into_head();
    let Head::Cold(ColdImage {
        basis: RootBasis::Checkpoint(cp),
        ..
    }) = parked.value
    else {
        panic!("expected Checkpoint basis");
    };
    world.roots.put(
        Bytes::from_static(b"r5"),
        db.clone(),
        Lsn(5),
        chain,
        RootBasis::Checkpoint(cp.clone()),
    );
    let before: Vec<_> = members(&s1)
        .into_iter()
        .map(|k| (k, world.keepers.state(k, s1.id).unwrap()))
        .collect();
    assert!(before.iter().any(|(_, s)| s.last_masking == Lsn(2) && s.commit >= Lsn(3)));
    writer.drop_segment(&s1, &cp).await.unwrap();
    for (keeper, live) in &before {
        let Ok(SegReply::State(tomb)) = port.call(*keeper, query(s1.id)).await else {
            panic!("expected a tombstone");
        };
        assert!(tomb.is_fenced());
        assert_eq!(tomb.accepted, live.accepted);
        no_decrease(live, &tomb);
    }

    // Expiry.
    let db = world.db(49);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    let before: Vec<_> = members(&segment)
        .into_iter()
        .map(|k| (k, world.keepers.state(k, segment.id).unwrap()))
        .collect();
    tokio::time::sleep(EXPIRY + Q).await;
    for (keeper, live) in &before {
        let Ok(SegReply::State(tomb)) = port.call(*keeper, query(segment.id)).await else {
            panic!("expected a tombstone");
        };
        no_decrease(live, &tomb);
    }
}
