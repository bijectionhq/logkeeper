use logkeeper::KeeperPort;
use logkeeper_contract::{
    Fresh, Lsn, Next, NodeId, Predecessor, Record, Refusal, Unknown, UnknownCause, WriteError,
};
use logkeeper_proto::{SegReply, SegRequest};

use super::support::{Q, World, cell, hot, hot_parts, key, members, pool, rec, wake};

/// A fence that reaches only a minority refuses: the head does not move,
/// nothing is truncated, and after the keepers return the recovered end is
/// the same.
#[tokio::test(start_paused = true)]
async fn a_fence_on_a_surviving_minority_refuses() {
    let world = World::new(Q);
    let db = world.db(1);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w.send(Lsn(1), vec![rec(b"a"), rec(b"b"), rec(b"c")])
        .unwrap()
        .await
        .unwrap();
    let m = members(&segment);
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    tokio::time::sleep(Q * 2).await;
    let other = world.log(2);
    assert_eq!(other.fence(&segment).await, Err(WriteError::Unknown(Unknown { cause: UnknownCause::Keepers })));
    assert_eq!(
        other
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await,
        Err(WriteError::Unknown(Unknown { cause: UnknownCause::Keepers }))
    );
    assert_eq!(writer.fence(&segment).await, Err(WriteError::Unknown(Unknown { cause: UnknownCause::Keepers })));
    let still = writer.head(&db).await.unwrap().unwrap();
    assert_eq!(still, head, "the head must not move");
    assert_eq!(
        world.keepers.state(m[0], segment.id).unwrap().accepted,
        Lsn(3),
        "nothing truncated"
    );
    world.keepers.restart(m[1]);
    world.keepers.restart(m[2]);
    tokio::time::sleep(Q * 2).await;
    let (moved, _w2) = hot_parts(
        other
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    let successor = hot(&moved);
    assert_eq!(
        successor.genesis.base,
        Lsn(4),
        "the same E = 3 as before the outage"
    );
    assert!(matches!(
        successor.genesis.predecessor,
        Predecessor::Segment { end: Lsn(3), .. }
    ));
}

#[tokio::test(start_paused = true)]
async fn a_certified_fence_opens_its_recovered_tail_before_head_publication() {
    let world = World::new(Q);
    let db = world.db(26);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w.send(Lsn(1), vec![rec(b"a"), rec(b"b")]).unwrap().await.unwrap();
    let fence = writer.fence(&segment).await.unwrap();
    let (end, chain) = fence.end().unwrap();
    assert_eq!(end, Lsn(2));
    assert_eq!(writer.read(&segment, Lsn(1), 2).await, Err(Refusal::Fenced));
    assert!(matches!(writer.fenced_prefix(&segment, Lsn(1), chain, &fence), Err(Refusal::InvalidFence)));
    assert!(matches!(writer.fenced_prefix(&segment, end, [0; 32], &fence), Err(Refusal::InvalidFence)));

    let prefix = writer.fenced_prefix(&segment, end, chain, &fence).unwrap();
    let page = prefix.read(Lsn(1), 2).await.unwrap();
    assert_eq!(page.records.iter().map(|(_, record)| record.bytes.as_ref()).collect::<Vec<_>>(), [b"a", b"b"]);
    assert_eq!(page.committed, end);
    assert_eq!(page.chain, chain);
    assert_eq!(prefix.plain_batch(end).await.unwrap().seal.last, end);
    assert!(prefix.read(Lsn(3), 1).await.unwrap().records.is_empty());
    assert_eq!(prefix.plain_batch(Lsn(3)).await, Err(Refusal::NotFound));
    assert_eq!(writer.head(&db).await.unwrap().unwrap(), head);
}

/// Q1: a fencer fences one of three keepers and dies. Readers answer from
/// the all-unfenced quorum; the writer's next append sees `Fenced`, it
/// self-seals, and both writes and reads go on.
#[tokio::test(start_paused = true)]
async fn partial_fence_liveness_writer_self_seals_and_readers_answer() {
    let world = World::new(Q);
    let db = world.db(5);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w
        .send(Lsn(1), vec![rec(b"a")])
        .unwrap()
        .await
        .unwrap();
    let m = members(&segment);
    // The writer is cut off from m0 long enough to look silent there.
    world.keepers.cut(key(1), m[0], true);
    tokio::time::sleep(Q * 2).await;
    // A fencer reaches m0 alone, then dies.
    let fencer = world.keepers.port(key(9), NodeId(9), cell(), pool());
    let reply = fencer
        .call(
            m[0],
            SegRequest::Fence {
                segment: segment.id,
            },
        )
        .await
        .unwrap();
    assert!(matches!(reply, SegReply::State(state) if state.is_fenced()));
    drop(fencer);
    world.keepers.cut(key(1), m[0], false);

    // Under the single reader rule, any fenced responder in the quorum makes
    // the query fenced immediately; the writer's next append sees `Fenced` from
    // m0, it self-seals onto a new segment, and both writes and reads go on.
    let reader = world.log(3);
    assert_eq!(
        w
            .send(Lsn(2), vec![rec(b"b")])
            .unwrap()
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    assert!(w.needs_reseal());
    assert_eq!(
        async { w.send(Lsn(3), vec![rec(b"c")])?.await }.await,
        Err(WriteError::Definite(Refusal::Fenced))
    );
    // Self-seal: fence as writer, recover, new members, CAS.
    let w_next = w.reseal(None).await.unwrap();
    let successor = w_next.segment().clone();
    assert_eq!(successor.genesis.base, Lsn(3));
    assert_eq!(
        w_next
            .send(Lsn(3), vec![rec(b"c")])
            .unwrap()
            .await
            .map(|a| a.end),
        Ok(Lsn(3))
    );
    match reader.fresh(&db).await.unwrap() {
        Fresh::Hot { segment, query, .. } => {
            assert_eq!(segment, successor);
            assert_eq!(query.target, Lsn(3));
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// Step 0: tail re-replication copies only what the writer signed. A
/// malicious in-scope repairer offering a forged record, or a genuine
/// record with its masking bit flipped, is refused; an honest seal then
/// recovers the writer's own records.
#[tokio::test(start_paused = true)]
async fn a_malicious_repairer_cannot_inject_records() {
    let world = World::new(Q);
    let db = world.db(40);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w
        .send(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .unwrap()
        .await
        .unwrap();
    let m = members(&segment);
    world.keepers.stop(m[2]);
    w
        .send(Lsn(3), vec![rec(b"c")])
        .unwrap()
        .await
        .unwrap();
    drop(w);
    drop(writer);
    // Let the writer's lane to the stopped member give up first.
    tokio::time::sleep(Q).await;
    world.keepers.restart(m[2]);
    tokio::time::sleep(Q * 2).await;

    let genuine = world.keepers.state(m[0], segment.id).unwrap().tip.unwrap();
    assert_eq!(genuine.last, Lsn(3));
    let attacker = world.keepers.port(key(9), NodeId(9), cell(), pool());
    assert!(matches!(
        attacker
            .call(
                m[2],
                SegRequest::Fence {
                    segment: segment.id
                }
            )
            .await,
        Ok(SegReply::State(state)) if state.is_fenced()
    ));
    let repair = |record: Record| SegRequest::Repair {
        segment: segment.id,
        at: Lsn(3),
        records: vec![record],
        seals: vec![genuine],
    };
    // The writer's own sealed record at 3, as a member holds it.
    let Ok(SegReply::Records { records, .. }) = attacker
        .call(
            m[0],
            SegRequest::Read {
                segment: segment.id,
                from: Lsn(3),
                max: 1,
            },
        )
        .await
    else {
        panic!("a read of the genuine record")
    };
    let genuine_record = records[0].1.clone();
    assert!(!genuine_record.masking && genuine_record.masking_matches_sealed());
    // Its masking bit flipped alone: the bit disagrees with the sealed bytes'
    // leading byte, refused before any chain check.
    let mut flipped = genuine_record.clone();
    flipped.masking = true;
    assert_eq!(
        attacker.call(m[2], repair(flipped)).await,
        Ok(SegReply::Refused(logkeeper_proto::SegRefusal::Malformed))
    );
    // Flipped consistently (bit and leading byte): the leaf, so the chain,
    // no longer meets the writer's seal.
    let mut bytes = genuine_record.bytes.to_vec();
    bytes[0] = 1;
    let relabelled = Record::sealed(bytes, [0; 32]).unwrap();
    assert!(relabelled.masking);
    for forged in [logkeeper_testkit::sealed_fixture(false, b"evil"), relabelled] {
        assert_eq!(
            attacker.call(m[2], repair(forged)).await,
            Ok(SegReply::Refused(logkeeper_proto::SegRefusal::Forged))
        );
    }
    assert_eq!(
        world.keepers.state(m[2], segment.id).unwrap().accepted,
        Lsn(2)
    );

    // An honest seal recovers E = 3 with the writer's own record.
    let other = world.log(2);
    let moved = other
        .seal(&db, head.version, Next::Hot { checkpoint: None })
        .await
        .unwrap()
        .into_head();
    assert_eq!(hot(&moved).genesis.base, Lsn(4));
    let page = other.read(&segment, Lsn(1), 16).await.unwrap();
    assert_eq!(
        page.records.into_iter().map(|(_, r)| r).collect::<Vec<_>>(),
        vec![rec(b"a"), rec(b"b"), rec(b"c")]
    );
}

/// The design partner's condition 5 on the seal path: the fence was sent
/// and reached no quorum, so the seal is `Unknown(Keepers)`, not a definite
/// `Unreachable`; the head is unchanged (the spec's
/// `..._is_unreachable_and_writes_nothing`, renamed).
#[tokio::test(start_paused = true)]
async fn a_seal_whose_fence_reaches_no_quorum_is_unknown_and_writes_nothing() {
    let world = World::new(Q);
    let db = world.db(96);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    let m = members(&segment);
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    tokio::time::sleep(Q * 2).await;
    let sealer = world.log(2);
    assert_eq!(
        sealer
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await,
        Err(WriteError::Unknown(Unknown {
            cause: UnknownCause::Keepers
        }))
    );
    assert_eq!(sealer.head(&db).await.unwrap(), Some(head));
}
