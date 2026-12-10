use std::time::Duration;

use bytes::Bytes;
use logkeeper::LogConfig;
use logkeeper_contract::{Birth, Lsn, Next, Refusal, Unknown, UnknownCause, WriteError};

use super::support::{Q, World, hot, hot_parts, members, rec, wake};

/// Q9: an idle writer beacons every `q/3`, so one dropped beacon never
/// makes it look silent: a non-writer fence keeps refusing.
#[tokio::test(start_paused = true)]
async fn one_dropped_beacon_does_not_let_a_fence_in() {
    let quiet = Duration::from_millis(300);
    let world = World::new(quiet);
    let db = world.db(7);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w
        .append(Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    // One beacon round (one message per member) is lost.
    world.keepers.drop_beacons(3);
    let other = world.log(2);
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        match other.fence(&segment).await {
            Err(WriteError::Definite(Refusal::NotSilent { .. })) => {}
            other => panic!("a live writer looked silent: {other:?}"),
        }
    }
    assert!(!w.needs_reseal());
}

#[test]
fn the_beacon_interval_is_bounded_by_q_and_the_delay() {
    let mut config = LogConfig::new(Duration::from_millis(300));
    assert_eq!(config.beacon_interval, Duration::from_millis(100));
    assert!(config.validate().is_ok());
    config.delay_bound = Duration::from_millis(150);
    assert!(config.validate().is_err(), "2 · 100 + 150 > 300");
}

/// W (SPEC r4 §2.3, the writer rule): a node appends nothing to a segment
/// before it observed its own head CAS naming it succeed. A CAS loser and a
/// reader of the head are refused locally, and no keeper hears of it.
#[tokio::test(start_paused = true)]
async fn no_append_before_the_writers_own_cas() {
    let world = World::new(Q);
    let db = world.db(47);
    let (winner, loser) = (world.log(1), world.log(2));
    let cold = winner.birth(&db, Birth::empty(db.db, Bytes::from_static(b"root"))).await.unwrap();
    let (won, w) = hot_parts(
        winner
            .seal(&db, cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    // The CAS loser gets no writer at all (API-v1 condition 3): it cannot
    // even ask to append, so no keeper hears of it.
    assert!(matches!(
        loser
            .seal(&db, cold.version, Next::Hot { checkpoint: None })
            .await,
        Err(WriteError::Definite(Refusal::HeadMoved { .. }))
    ));
    let segment = hot(&won);
    for keeper in members(&segment) {
        let state = world.keepers.state(keeper, segment.id).unwrap();
        assert_eq!(state.accepted, segment.genesis.predecessor_end());
    }
    assert_eq!(
        w
            .append(Lsn(1), vec![rec(b"a")])
            .await
            .map(|a| a.end),
        Ok(Lsn(1))
    );
}

/// §0.1: a writer rolls onto a fresh segment and fresh key `K_S` at least
/// every `D_seg` (`segment_lifetime`). Once `D_seg` elapses, `needs_reseal`
/// becomes true, `append` refuses `Expired`, and `reseal` installs a fresh
/// segment with a distinct `K_S`.
#[tokio::test(start_paused = true)]
async fn writer_rolls_segment_and_key_every_d_seg() {
    let mut world = World::new(Q);
    world.config.segment_lifetime = Duration::from_secs(3600);
    let db = world.db(61);
    let writer = world.log(1);
    let (head, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&head);
    w1.append(Lsn(1), vec![rec(b"before")]).await.unwrap();
    assert!(!w1.needs_reseal());

    tokio::time::sleep(Duration::from_secs(3600)).await;
    assert!(w1.needs_reseal());
    assert_eq!(
        w1.append(Lsn(2), vec![rec(b"too-late")]).await,
        Err(WriteError::Definite(Refusal::Expired))
    );

    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    assert_ne!(s2.id, s1.id);
    assert_eq!(s2.genesis.base, Lsn(2));
    assert!(!w2.needs_reseal());
    let a2 = w2.append(Lsn(2), vec![rec(b"after")]).await.unwrap();
    assert_eq!(a2.end, Lsn(2));
}

/// Final Decision (1): the writer ALSO rolls `K_S` at `max_segment_records`
/// (`2^30` by default, AES-256-GCM random-nonce safety bound), in addition to `D_seg`.
#[tokio::test(start_paused = true)]
async fn writer_rolls_segment_and_key_at_max_segment_records() {
    let mut world = World::new(Q);
    world.config.max_segment_records = 3;
    let db = world.db(63);
    let writer = world.log(1);
    let (head, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&head);

    assert!(!w1.needs_reseal());
    w1
        .append(Lsn(1), vec![rec(b"r1"), rec(b"r2")])
        .await
        .unwrap();
    assert!(!w1.needs_reseal());
    // A batch that would exceed max_segment_records is refused before sealing.
    assert_eq!(
        w1
            .append(Lsn(3), vec![rec(b"r3"), rec(b"r4")])
            .await,
        Err(WriteError::Definite(Refusal::Expired))
    );
    assert!(w1.needs_reseal());

    // Resealing installs a fresh segment with a fresh K_S and accepts new records.
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    assert_ne!(s1.id, s2.id);
    assert!(!w2.needs_reseal());
    w2
        .append(Lsn(3), vec![rec(b"r3"), rec(b"r4"), rec(b"r5")])
        .await
        .unwrap();
    assert!(w2.needs_reseal());
    assert_eq!(
        w2.append(Lsn(6), vec![rec(b"r6")]).await,
        Err(WriteError::Definite(Refusal::Expired))
    );
    let page = writer.read(&s2, Lsn(3), 10).await.unwrap();
    assert_eq!(page.records.len(), 3);
    assert_eq!(page.records[0].1.bytes, Bytes::from_static(b"r3"));
    assert_eq!(page.records[2].1.bytes, Bytes::from_static(b"r5"));
}

/// SPEC-REVIEW-1 item 8: the `2^30` (`max_segment_records`) bound counts
/// encryptions under `K_S`, including unacknowledged/failed appends, not just
/// accepted positions.
#[tokio::test(start_paused = true)]
async fn max_segment_records_counts_unacknowledged_encryptions() {
    let mut world = World::new(Q);
    world.config.max_segment_records = 2;
    let db = world.db(65);
    let writer = world.log(1);
    let (head, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&head);
    let m = members(&s1);

    // Stop a quorum so the append encrypts 2 records under K_S and fails
    // without being acknowledged.
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    assert_eq!(
        w1
            .append(Lsn(1), vec![rec(b"u1"), rec(b"u2")])
            .await,
        Err(WriteError::Unknown(Unknown { cause: UnknownCause::Append }))
    );
    // Zero positions were committed, yet 2 encryptions occurred under K_S -> must roll!
    assert!(w1.needs_reseal());
    world.keepers.restart(m[1]);
    world.keepers.restart(m[2]);
    // The failed append broke the writer; it keeps reporting that refusal
    // rather than masking it as `Expired`.
    assert_eq!(
        w1.append(Lsn(1), vec![rec(b"u3")]).await,
        Err(WriteError::Definite(Refusal::Unreachable))
    );
    // The roll happens on reseal: a fresh segment under a new key, based
    // after whatever the reseal recovered, accepts the next position.
    let w2 = w1.reseal(None).await.unwrap();
    assert_ne!(w2.segment().id, s1.id);
    let base = w2.segment().genesis.base;
    assert_eq!(
        w2.append(base, vec![rec(b"u3")]).await.map(|a| a.end),
        Ok(base)
    );
}

/// `Expired` from the pre-send roll check: nothing was sent, so no keeper
/// holds the batch, and it can be retried on a new segment at the same position.
#[tokio::test(start_paused = true)]
async fn a_pre_send_roll_is_expired_and_no_keeper_holds_the_batch() {
    let mut world = World::new(Q);
    world.config.max_segment_records = 2;
    let db = world.db(80);
    let writer = world.log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    w1.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    assert_eq!(
        w1
            .append(Lsn(2), vec![rec(b"b"), rec(b"c")])
            .await,
        Err(WriteError::Definite(Refusal::Expired))
    );
    for keeper in members(&s1) {
        assert_eq!(world.keepers.state(keeper, s1.id).unwrap().accepted, Lsn(1));
    }
    assert!(w1.needs_reseal());
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    assert_eq!(s2.genesis.base, Lsn(2));
    assert_eq!(
        w2
            .append(Lsn(2), vec![rec(b"b"), rec(b"c")])
            .await
            .map(|a| a.end),
        Ok(Lsn(3))
    );
}

/// Every member refuses the batch `Expired`: `append` is `Expired`, and no
/// keeper holds it.
#[tokio::test(start_paused = true)]
async fn every_member_expiring_is_expired() {
    let world = World::new(Q);
    let db = world.db(81);
    let (writer, port) = world.expiring_log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    w1.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    port.expire.lock().extend(members(&s1));
    assert_eq!(
        w1.append(Lsn(2), vec![rec(b"b")]).await,
        Err(WriteError::Definite(Refusal::Expired))
    );
    for keeper in members(&s1) {
        assert_eq!(world.keepers.state(keeper, s1.id).unwrap().accepted, Lsn(1));
    }
    assert!(w1.needs_reseal());
    port.expire.lock().clear();
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    assert_eq!(s2.genesis.base, Lsn(2));
    assert_eq!(
        w2
            .append(Lsn(2), vec![rec(b"b")])
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
}

/// One member accepts and the others refuse `Expired`: the batch may still
/// land through a later fence, so `append` is `Unknown(Append)`, not
/// `Expired`. After the reseal, the recovered end says whether it landed.
#[tokio::test(start_paused = true)]
async fn a_minority_accept_among_expiries_is_unknown() {
    let world = World::new(Q);
    let db = world.db(82);
    let (writer, port) = world.expiring_log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    w1.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let m = members(&s1);
    port.expire.lock().extend([m[1], m[2]]);
    assert_eq!(
        w1.append(Lsn(2), vec![rec(b"b")]).await,
        Err(WriteError::Unknown(Unknown { cause: UnknownCause::Append }))
    );
    assert_eq!(world.keepers.state(m[0], s1.id).unwrap().accepted, Lsn(2));
    assert!(w1.needs_reseal());
    port.expire.lock().clear();
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    let landed = s2.genesis.base == Lsn(3);
    assert!(landed || s2.genesis.base == Lsn(2), "{:?}", s2.genesis.base);
    let page = writer.read(&s1, Lsn(1), 10).await.unwrap();
    let held: Vec<_> = page.records.iter().map(|(_, r)| r.bytes.clone()).collect();
    if landed {
        assert_eq!(held, vec![Bytes::from_static(b"a"), Bytes::from_static(b"b")]);
        assert_eq!(
            w2.append(Lsn(2), vec![rec(b"b")]).await,
            Err(WriteError::Definite(Refusal::Gap { accepted: Lsn(2) }))
        );
    } else {
        assert_eq!(held, vec![Bytes::from_static(b"a")]);
        assert_eq!(
            w2
                .append(Lsn(2), vec![rec(b"b")])
                .await
                .map(|a| a.end),
            Ok(Lsn(2))
        );
    }
}

/// `Fenced`, class D: once the writer's own segment is fenced, its next
/// append refuses `Definite(Fenced)` before sending: no keeper's `accepted`
/// moves.
#[tokio::test(start_paused = true)]
async fn a_fenced_writer_refuses_definitely_before_sending() {
    let world = World::new(Q);
    let db = world.db(90);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    writer.fence(&segment).await.unwrap();
    assert_eq!(
        w.append(Lsn(2), vec![rec(b"b")]).await,
        Err(WriteError::Definite(Refusal::Fenced))
    );
    world.assert_none_above(&segment, Lsn(1));
}

/// OQ-7, a BEHAVIOUR CHANGE: a member answers `Fenced` while another accepted
/// the batch without a quorum. That batch may still land through the
/// fencer's repair, so the append is `Unknown(Append)`, not `Fenced`. The
/// reseal's recovered end decides (§5.3): the batch landed iff `E >= last`.
#[tokio::test(start_paused = true)]
async fn a_fenced_reply_with_a_minority_accept_is_unknown() {
    let world = World::new(Q);
    let db = world.db(91);
    let (writer, port) = world.expiring_log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    w1.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let m = members(&s1);
    port.fence.lock().insert(m[1]);
    port.expire.lock().insert(m[2]);
    assert_eq!(
        w1.append(Lsn(2), vec![rec(b"b")]).await,
        Err(WriteError::Unknown(Unknown {
            cause: UnknownCause::Append
        }))
    );
    assert_eq!(world.keepers.state(m[0], s1.id).unwrap().accepted, Lsn(2));
    assert!(w1.needs_reseal());
    port.fence.lock().clear();
    port.expire.lock().clear();
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    let end = s2.genesis.predecessor_end();
    let landed = end >= Lsn(2);
    assert!(landed || end == Lsn(1), "{end:?}");
    let held = writer.read(&s1, Lsn(1), 10).await.unwrap().records.len();
    assert_eq!(held, if landed { 2 } else { 1 });
}

/// `Gap`, class C: an append out of turn refuses before sending; no
/// keeper's `accepted` moves, and the writer keeps appending in turn.
#[tokio::test(start_paused = true)]
async fn append_out_of_turn_is_a_gap_and_sends_nothing() {
    let world = World::new(Q);
    let db = world.db(92);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    for at in [Lsn(1), Lsn(3), Lsn(9)] {
        assert_eq!(
            w.append(at, vec![rec(b"x")]).await,
            Err(WriteError::Definite(Refusal::Gap { accepted: Lsn(1) }))
        );
    }
    world.assert_none_above(&segment, Lsn(1));
    assert!(!w.needs_reseal());
    assert_eq!(
        w
            .append(Lsn(2), vec![rec(b"b")])
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
}

/// `TooLarge`, class C: a batch over `MAX_APPEND_RECORDS` refuses before
/// sending; no keeper's `accepted` moves.
#[tokio::test(start_paused = true)]
async fn an_oversized_batch_is_too_large_and_sends_nothing() {
    let world = World::new(Q);
    let db = world.db(94);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let max = logkeeper_contract::MAX_APPEND_RECORDS;
    assert_eq!(
        w
            .append(Lsn(2), vec![rec(b"x"); max + 1])
            .await,
        Err(WriteError::Definite(Refusal::TooLarge { max }))
    );
    world.assert_none_above(&segment, Lsn(1));
    assert!(!w.needs_reseal());
}

/// `Unreachable`, class D, the append half: a writer broken by an earlier
/// unknown append refuses its next append `Definite(Unreachable)` before
/// sending anything, even once every member is back: no `accepted` moves.
#[tokio::test(start_paused = true)]
async fn a_degraded_writer_refuses_definitely_before_sending() {
    let world = World::new(Q);
    let db = world.db(95);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let m = members(&segment);
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    assert_eq!(
        w.append(Lsn(2), vec![rec(b"b")]).await,
        Err(WriteError::Unknown(Unknown {
            cause: UnknownCause::Append
        }))
    );
    world.keepers.restart(m[1]);
    world.keepers.restart(m[2]);
    assert!(w.needs_reseal());
    assert_eq!(
        w.append(Lsn(3), vec![rec(b"c")]).await,
        Err(WriteError::Definite(Refusal::Unreachable))
    );
    world.assert_none_above(&segment, Lsn(2));
}

/// HEADS-v1, "Equivocation reaches the writer": one member holds the batch
/// under another key holder's seals and refuses the writer's seal
/// `Equivocated`, another accepts it, and the third never answers. No
/// quorum, and a member may hold the batch, so the outcome cannot be
/// definite: `Unknown(UnknownCause::Equivocated { held, sent })`, the
/// evidence verifying and equivocating with the sent seal. The writer is
/// compromised: its next append refuses `Fenced` before sending.
#[tokio::test(start_paused = true)]
async fn one_member_equivocating_and_one_accepting_is_unknown_equivocated() {
    let world = World::new(Q);
    let db = world.db(940);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let m = members(&segment);
    let stolen = writer.writer_signer(segment.id).unwrap();
    world.keepers.forge_appends(segment.id, stolen, &[m[1]]);
    world.keepers.stop(m[2]);
    let error = w.append(Lsn(2), vec![rec(b"b"), rec(b"c")]).await.unwrap_err();
    let WriteError::Unknown(Unknown {
        cause: UnknownCause::Equivocated {
            held: Some(held),
            sent,
        },
    }) = &error
    else {
        panic!("expected Unknown(Equivocated {{ held: Some(_), .. }}), got {error:?}");
    };
    assert_eq!((sent.previous_last, sent.last), (Lsn(1), Lsn(3)));
    assert_eq!((held.previous_last, held.last), (Lsn(2), Lsn(3)));
    assert!(held.equivocates(sent));
    // The accepting member holds the batch: not "nothing appended".
    assert_eq!(world.keepers.state(m[0], segment.id).unwrap().accepted, Lsn(3));
    assert!(w.needs_reseal());
    world.keepers.restart(m[2]);
    assert_eq!(
        w.append(Lsn(4), vec![rec(b"d")]).await,
        Err(WriteError::Definite(Refusal::Fenced))
    );
    world.assert_none_above(&segment, Lsn(3));
}

/// HEADS-v1, "Equivocation reaches the writer": every member holds the
/// batch under another key holder's seals, so every member refuses the
/// writer's seal and none stored anything of this call:
/// `Definite(Equivocated { held: Some(_), sent })`. Later appends refuse
/// `Fenced` before sending, whatever their position.
#[tokio::test(start_paused = true)]
async fn every_member_equivocating_is_definite_and_later_appends_refuse() {
    let world = World::new(Q);
    let db = world.db(941);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let stolen = writer.writer_signer(segment.id).unwrap();
    world.keepers.forge_appends(segment.id, stolen, &members(&segment));
    let accepted = |keeper| {
        world
            .keepers
            .wal(keeper)
            .iter()
            .filter(|event| matches!(event, logkeeper_proto::Event::Accepted { .. }))
            .count()
    };
    let wal: Vec<_> = members(&segment).into_iter().map(accepted).collect();
    let error = w.append(Lsn(2), vec![rec(b"b"), rec(b"c")]).await.unwrap_err();
    let WriteError::Definite(Refusal::Equivocated {
        held: Some(held),
        sent,
    }) = &error
    else {
        panic!("expected Definite(Equivocated {{ held: Some(_), .. }}), got {error:?}");
    };
    assert!(held.equivocates(sent));
    // Each member stored only the impostor's two batches, nothing of the
    // writer's refused request.
    for (keeper, before) in members(&segment).into_iter().zip(wal) {
        assert_eq!(accepted(keeper), before + 2, "{keeper:?}");
    }
    assert!(w.needs_reseal());
    for at in [Lsn(4), Lsn(2)] {
        assert_eq!(
            w.append(at, vec![rec(b"d")]).await,
            Err(WriteError::Definite(Refusal::Fenced))
        );
    }
    world.assert_none_above(&segment, Lsn(3));
}

/// HEADS-v1, "Equivocation reaches the writer": a quorum acknowledges the
/// batch and one member answers `Equivocated`. The append landed, so it
/// succeeds, but the writer is compromised all the same: its next append
/// refuses `Fenced` before sending.
#[tokio::test(start_paused = true)]
async fn an_equivocation_beside_a_quorum_still_compromises_the_writer() {
    let world = World::new(Q);
    let db = world.db(942);
    let writer = world.log(1);
    let (woke, w) = wake(&writer, &db, 1).await;
    let segment = hot(&woke);
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let m = members(&segment);
    let stolen = writer.writer_signer(segment.id).unwrap();
    world.keepers.forge_appends(segment.id, stolen, &[m[2]]);
    assert_eq!(
        w.append(Lsn(2), vec![rec(b"b"), rec(b"c")]).await.map(|a| a.end),
        Ok(Lsn(3))
    );
    // The late `Equivocated` reply is handled after the quorum returned.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(w.needs_reseal());
    assert_eq!(
        w.append(Lsn(4), vec![rec(b"d")]).await,
        Err(WriteError::Definite(Refusal::Fenced))
    );
    world.assert_none_above(&segment, Lsn(3));
}

#[tokio::test(start_paused = true)]
async fn missing_slots_use_the_head_chain_to_distinguish_a_fence() {
    let world = World::new(Q);
    let (writer, port) = world.expiring_log(1);
    let (head, old_writer) = wake(&writer, &world.db(91), 1).await;
    let segment = hot(&head);

    // A separate node instance of the writer can seal without mutating
    // old_writer's local state. The successor contains the quorum certificate.
    let coordinator = world.log(1);
    let (new_head, new_writer) = hot_parts(
        coordinator.seal(segment.db(), head.version, Next::Hot { checkpoint: None })
            .await.unwrap(),
    );
    let next = hot(&new_head);
    port.missing.lock().extend(members(&segment));
    assert_eq!(
        old_writer.append(Lsn(1), vec![rec(b"late")]).await,
        Err(WriteError::Definite(Refusal::Fenced)),
    );

    let db = world.db(92);
    port.missing.lock().clear();
    let (head, current) = wake(&writer, &db, 1).await;
    port.missing.lock().extend(members(&hot(&head)));
    assert_eq!(
        current.append(Lsn(1), vec![rec(b"unresolved")]).await,
        Err(WriteError::Unknown(Unknown { cause: UnknownCause::Append })),
    );
    assert_ne!(segment.id, next.id);
    drop(new_writer);
}
