//! The log over in-process keepers (`IDEAL.md` §0): the contract conformance
//! suite, per-segment keys, `D_seg` rolling, one `Checkpoint`, declared loss,
//! and keeper faults. An integration test because the in-process keepers come
//! from the dev-only `logkeeper-testkit`, which depends on this crate.

#[path = "log/checkpoint.rs"]
mod checkpoint;
#[path = "log/drop_and_keys.rs"]
mod drop_and_keys;
#[path = "log/expiry.rs"]
mod expiry;
#[path = "log/genesis.rs"]
mod genesis;
#[path = "log/placement_and_hints.rs"]
mod placement_and_hints;
#[path = "log/pool_move.rs"]
mod pool_move;
#[path = "log/reads_and_feeds.rs"]
mod reads_and_feeds;
#[path = "log/support.rs"]
mod support;
#[path = "log/witness.rs"]
mod witness;

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use logkeeper::{KeeperPort, LogConfig, MemoryRegisters, RegisterFaults, RegisterStore};
use logkeeper_contract::{
    NO_ROOT, Checkpoint, DbId, DurablePoint, EndCause, Ending, Feed, Fresh, Head, HeadVersion,
    KeeperId, LossEvidence, Lsn, Next, NodeId, Predecessor, Record, Refusal, ResealFailed,
    RootBasis, Sealed, Unknown, UnknownCause, WriteError, fork_chain, root_digest,
};
use logkeeper_proto::{SegReply, SegRequest};
use logkeeper_testkit::conformance::run;

use support::{Q, World, cell, hot, hot_parts, key, members, pool, rec, wake};

#[tokio::test(start_paused = true)]
async fn the_log_conforms_to_the_contract() {
    run(&World::new(Q)).await;
}

/// T1 and the empty loser: of two concurrent seals from one version,
/// exactly one CAS wins; the loser's prepared segment holds nothing and is
/// fenced; only the winner can append.
#[tokio::test(start_paused = true)]
async fn t1_exactly_one_of_two_concurrent_seals_wins_and_the_loser_is_empty() {
    let world = World::new(Q);
    for round in 0..16u128 {
        let db = world.db(1000 + round);
        let (a, b) = (world.log(1), world.log(2));
        let cold = a.create(&db, Bytes::from_static(b"r")).await.unwrap();
        let (ra, rb) = tokio::join!(
            a.seal(&db, cold.version, Next::Hot { checkpoint: None }),
            b.seal(&db, cold.version, Next::Hot { checkpoint: None }),
        );
        let (sealed, loser, winner_log) = match (ra, rb) {
            (Ok(sealed), Err(WriteError::Definite(Refusal::HeadMoved { .. }))) => (sealed, 2u8, a),
            (Err(WriteError::Definite(Refusal::HeadMoved { .. })), Ok(sealed)) => (sealed, 1u8, b),
            other => panic!("round {round}: exactly one seal must win: {other:?}"),
        };
        // Only the winner holds a writer: the loser's seal returned none.
        let (winner, winner_writer) = hot_parts(sealed);
        let segment = hot(&winner);
        assert_eq!(winner_log.head(&db).await.unwrap(), Some(winner.clone()));
        // Every other segment of this database is the loser's: empty, fenced.
        let losers: Vec<_> = world
            .keepers
            .all()
            .into_iter()
            .filter(|(_, id, _)| *id != segment.id)
            .filter(|(_, id, _)| world.keepers.db_of(*id) == Some(db.db))
            .collect();
        assert!(
            !losers.is_empty(),
            "round {round}: the loser prepared a segment"
        );
        for (keeper, id, state) in losers {
            assert_eq!(
                state.accepted,
                Lsn(0),
                "round {round}: loser {loser}'s segment {id} holds records at {keeper:?}"
            );
            assert!(
                state.fenced,
                "round {round}: the loser fenced its own segment"
            );
        }
        assert_eq!(
            winner_writer
                .append(Lsn(1), vec![rec(b"y")])
                .await
                .map(|a| a.end),
            Ok(Lsn(1))
        );
    }
}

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
    w.append(Lsn(1), vec![rec(b"a"), rec(b"b"), rec(b"c")])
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

/// Two of three keepers lost before a flush is a declared loss: the one
/// CAS without a quorum fence, recorded as `End{lost}`.
#[tokio::test(start_paused = true)]
async fn losing_two_keepers_is_a_declared_loss() {
    let world = World::new(Q);
    let db = world.db(2);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w
        .append(Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    let m = members(&segment);
    world.keepers.stop(m[0]);
    world.keepers.stop(m[1]);
    assert_eq!(
        writer
            .seal(
                &db,
                head.version,
                Next::End(Ending::Terminal {
                    expected_end: Lsn(1),
                    memo: Bytes::new(),
                })
            )
            .await,
        Err(WriteError::Unknown(Unknown { cause: UnknownCause::Keepers })),
        "without the declaration a minority fence refuses"
    );
    let lost = |evidence| {
        Next::End(Ending::Lost {
            evidence,
            durable: None,
            successor: Some((pool(), DbId(3))),
        })
    };
    let named = |keepers: &[KeeperId]| LossEvidence {
        keepers: keepers.to_vec(),
        statement: Bytes::from_static(b"terminated"),
    };
    // (A loss without evidence is no longer expressible: `Ending::Lost` requires it.)
    for evidence in [named(&m[..1]), named(&[m[0], m[0]])] {
        assert_eq!(
            writer.seal(&db, head.version, lost(evidence)).await,
            Err(WriteError::Definite(Refusal::UnprovenLoss)),
            "a declared loss needs evidence naming two members"
        );
    }
    let ended = writer
        .seal(&db, head.version, lost(named(&m[..2])))
        .await
        .unwrap()
        .into_head();
    let Head::End {
        cause: EndCause::Lost { .. },
        end: Lsn(0),
        chain,
        basis,
        ..
    } = ended.value.clone()
    else {
        panic!("expected a declared loss, got {:?}", ended.value)
    };
    // Design Partner Ruling 5: created database lost before any flush retains
    // its birth basis (`DurablePoint::Empty`).
    assert!(matches!(
        &basis,
        RootBasis::Lost {
            durable: DurablePoint::Empty,
            evidence,
        } if evidence.keepers == m[..2]
    ));
    assert_eq!(
        ended
            .value
            .check_basis(&db, &*world.keepers.identities(), Some(world.roots.as_ref())),
        Ok(())
    );
    let successor = world.db(3);
    writer
        .adopt(
            &successor,
            Bytes::from_static(b"r"),
            Lsn(0),
            chain,
            basis,
            Lsn(0),
            HeadVersion(0),
        )
        .await
        .unwrap();
}

/// Design Partner Ruling 5: a declared loss keeps the newest durable flush
/// checkpoint (`Checkpoint`), or—if never flushed—the database's birth basis
/// (`Empty` or `Fork`). Forged checkpoints are refused before anything is fenced.
#[tokio::test(start_paused = true)]
async fn a_declared_loss_keeps_the_newest_durable_checkpoint_or_fork_birth() {
    let world = World::new(Q);
    let db = world.db(2);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    let records = [rec(b"a"), rec(b"b"), rec(b"c"), rec(b"d")];
    let a1 = w
        .append(Lsn(1), records[..2].to_vec())
        .await
        .unwrap();
    let a2 = w
        .append(Lsn(3), records[2..3].to_vec())
        .await
        .unwrap();
    let r = Lsn(3);
    let chain = a2.chain;
    let root = Bytes::from_static(b"root@3");
    let cp = w
        .checkpoint(r, root_digest(&root), Lsn(0))
        .unwrap();
    assert_eq!((cp.through, cp.chain), (r, chain));
    world.roots.put(
        root.clone(),
        db.clone(),
        r,
        chain,
        RootBasis::Checkpoint(Box::new(cp.clone())),
    );
    assert_eq!(
        w.checkpoint(Lsn(1), root_digest(&root), Lsn(0)),
        Err(Refusal::NotFound),
        "1 is no batch end"
    );
    // Acknowledged above the root, then two keepers are lost.
    w
        .append(Lsn(4), records[3..].to_vec())
        .await
        .unwrap();
    let m = members(&segment);
    world.keepers.stop(m[0]);
    world.keepers.stop(m[1]);
    let evidence = LossEvidence {
        keepers: m[..2].to_vec(),
        statement: Bytes::from_static(b"terminated"),
    };
    // The durable checkpoint is verified against its fetched root, whose
    // bytes become the ended head's root.
    let declare = |durable: Option<Checkpoint>| {
        Next::End(Ending::Lost {
            evidence: evidence.clone(),
            durable,
            successor: Some((pool(), DbId(3))),
        })
    };
    let mut bad_chain = cp.clone();
    bad_chain.chain = [7; 32];
    let mut wrong_key = cp.clone();
    wrong_key.evidence = logkeeper_contract::CheckpointEvidence::Committed {
        genesis: segment.genesis.header(),
        batch_seal: logkeeper::sign_seal(
            &logkeeper_contract::Signer::from_seed(&[9; 32]),
            segment.id,
            r,
            chain,
            r,
        ),
    };
    let mut wrong_through = cp.clone();
    wrong_through.through = Lsn(2);
    wrong_through.chain = a1.chain;
    for entry in [bad_chain, wrong_key, wrong_through] {
        assert_eq!(
            writer
                .seal(&db, head.version, declare(Some(entry)))
                .await,
            Err(WriteError::Definite(Refusal::InvalidBasis))
        );
    }
    // (A caller-given root beside `durable`, and a durable checkpoint without
    // a declared loss, are no longer expressible: the root is the one
    // `durable`'s verification fetched, and `durable` exists only in `Lost`.)
    let ended = writer
        .seal(&db, head.version, declare(Some(cp.clone())))
        .await
        .unwrap()
        .into_head();
    let Head::End {
        cause: EndCause::Lost { .. },
        end,
        chain: ended_chain,
        basis,
        root: Some(ended_root),
        ..
    } = ended.value.clone()
    else {
        panic!("expected a declared loss, got {:?}", ended.value)
    };
    assert_eq!((end, ended_chain, ended_root), (r, chain, root.clone()));
    assert_eq!(ended.value.recorded(), r);
    assert_eq!(
        ended
            .value
            .check_basis(&db, &*world.keepers.identities(), Some(world.roots.as_ref())),
        Ok(())
    );
    // The successor adopts the durable checkpoint root.
    let mut succ_basis = basis;
    if let RootBasis::Lost {
        durable: DurablePoint::Checkpoint(ref mut inner),
        ..
    } = succ_basis
    {
        // Same-db adoption check: `check_basis` verifies `cp.db.same_database(db)`; for a
        // cross-db fork child test, adopt a fork child from `cp`, wake it, lose
        // 2 keepers without flushing, and verify Ruling 5 keeps `DurablePoint::Fork`.
        assert_eq!(inner.db, db);
    }
    let child_db = world.db(3);
    let child_root = Bytes::from_static(b"child-fork-root");
    let child_cold = writer
        .adopt(
            &child_db,
            child_root.clone(),
            Lsn(2),
            fork_chain(&cp, Lsn(2)),
            RootBasis::Fork {
                parent: Box::new(cp.clone()),
                cap: Lsn(2),
            },
            Lsn(0),
            HeadVersion(0),
        )
        .await
        .unwrap();
    // Restart stopped keepers so child can wake onto fresh members.
    world.keepers.restart(m[0]);
    world.keepers.restart(m[1]);
    let (child_hot, child_w) = hot_parts(
        writer
            .seal(
                &child_db,
                child_cold.version,
                Next::Hot {
                    checkpoint: None,
                },
            )
            .await
            .unwrap(),
    );
    let child_seg = hot(&child_hot);
    child_w
        .append(Lsn(3), vec![rec(b"unflushed")])
        .await
        .unwrap();
    let cm = members(&child_seg);
    world.keepers.stop(cm[0]);
    world.keepers.stop(cm[1]);
    let child_lost = writer
        .seal(
            &child_db,
            child_hot.version,
            Next::End(Ending::Lost {
                evidence: LossEvidence {
                    keepers: cm[..2].to_vec(),
                    statement: Bytes::from_static(b"two-az-loss"),
                },
                durable: None,
                successor: None,
            }),
        )
        .await
        .unwrap()
        .into_head();
    let Head::End {
        cause: EndCause::Lost { successor: None },
        end: child_end,
        basis: child_basis,
        ..
    } = child_lost.value.clone()
    else {
        panic!("expected lost fork child, got {:?}", child_lost.value);
    };
    assert_eq!(child_end, Lsn(2));
    assert!(matches!(
        child_basis,
        RootBasis::Lost {
            durable: DurablePoint::Fork { cap: Lsn(2), .. },
            ..
        }
    ));
    assert_eq!(
        child_lost.value.check_basis(
            &child_db,
            &*world.keepers.identities(),
            Some(world.roots.as_ref())
        ),
        Ok(())
    );
}

/// API-v1 §5.1 (`FormatUnsupported`, class D): a head record of another
/// format is refused before any fence. The hot segment's keepers are not
/// fenced and the register keeps its bytes.
#[tokio::test(start_paused = true)]
async fn a_head_of_another_format_is_refused_before_any_fence() {
    use logkeeper::{Condition, RegisterStore, head_key};
    let world = World::new(Q);
    let db = world.db(46);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w
        .append(Lsn(1), vec![rec(b"a")])
        .await
        .unwrap();
    // Rewrite the register under the previous head format's tag.
    let key = head_key(&db);
    let (bytes, tag) = world.registers.get(&key).await.unwrap().unwrap();
    let mut old = b"logkeeper/head/v13\0".to_vec();
    old.extend_from_slice(&bytes[logkeeper_contract::HEAD_TAG.len()..]);
    world
        .registers
        .put(&key, Bytes::from(old.clone()), Condition::Matches(tag))
        .await
        .unwrap();
    tokio::time::sleep(Q * 2).await;
    let other = world.log(2);
    assert_eq!(
        other
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await,
        Err(WriteError::Definite(Refusal::FormatUnsupported))
    );
    for keeper in members(&segment) {
        assert!(
            !world.keepers.state(keeper, segment.id).unwrap().fenced,
            "{keeper:?} was fenced"
        );
    }
    let (after, _) = world.registers.get(&key).await.unwrap().unwrap();
    assert_eq!(after.as_ref(), old.as_slice(), "the register is unchanged");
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
        .append(Lsn(1), vec![rec(b"a")])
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
    assert!(matches!(reply, SegReply::Fenced(_)));
    drop(fencer);
    world.keepers.cut(key(1), m[0], false);

    // Under the single reader rule, any fenced responder in the quorum makes
    // the query fenced immediately; the writer's next append sees `Fenced` from
    // m0, it self-seals onto a new segment, and both writes and reads go on.
    let reader = world.log(3);
    assert_eq!(
        w
            .append(Lsn(2), vec![rec(b"b")])
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    assert!(w.needs_reseal());
    assert_eq!(
        w.append(Lsn(3), vec![rec(b"c")]).await,
        Err(WriteError::Definite(Refusal::Fenced))
    );
    // Self-seal: fence as writer, recover, new members, CAS.
    let w_next = w.reseal(None).await.unwrap();
    let successor = w_next.segment().clone();
    assert_eq!(successor.genesis.base, Lsn(3));
    assert_eq!(
        w_next
            .append(Lsn(3), vec![rec(b"c")])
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

/// Q3: park needs `through == E` exactly. An append that timed out after
/// one keeper accepted it is adopted by recovery, so the park refuses with
/// `TailBeyondRoot{end}`; the caller folds the extra tail and retries.
#[tokio::test(start_paused = true)]
async fn park_refuses_a_root_below_the_adopted_tail() {
    let world = World::new(Q);
    let db = world.db(6);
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
            .append(Lsn(2), vec![rec(b"timed-out")])
            .await,
        Err(WriteError::Unknown(Unknown { cause: UnknownCause::Append }))
    );
    world.keepers.restart(m[1]);
    world.keepers.restart(m[2]);
    let chain = world.keepers.state(m[0], segment.id).unwrap().tip.unwrap().chain;
    let park = |through| Next::Park {
        root: Bytes::from_static(b"root@1"),
        through: Lsn(through),
        chain,
        last_masking: Lsn(0),
    };
    assert_eq!(
        writer.seal(&db, head.version, park(1)).await,
        Err(WriteError::Definite(Refusal::TailBeyondRoot { end: Lsn(2) }))
    );
    let parked = writer.seal(&db, head.version, park(2)).await.unwrap().into_head();
    assert!(matches!(
        parked.value,
        Head::Cold {
            through: Lsn(2),
            ..
        }
    ));
}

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

/// Q8: throttling is `Busy`, and an ambiguous put is settled by the nonce.
#[tokio::test(start_paused = true)]
async fn register_throttling_is_busy_and_ambiguity_is_settled() {
    let world = World::new(Q);
    let db = world.db(8);
    let log = world.log(1);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    world.registers.fault(RegisterFaults {
        busy: 1,
        ambiguous: 0,
    });
    assert_eq!(
        log.seal(
            &db,
            cold.version,
            Next::End(Ending::Terminal {
                expected_end: Lsn(0),
                memo: Bytes::new(),
            })
        )
        .await,
        Err(WriteError::Definite(Refusal::Busy))
    );
    world.registers.fault(RegisterFaults {
        busy: 0,
        ambiguous: 1,
    });
    let ended = log
        .seal(
            &db,
            cold.version,
            Next::End(Ending::Terminal {
                expected_end: Lsn(0),
                memo: Bytes::new(),
            }),
        )
        .await
        .unwrap()
        .into_head();
    assert!(matches!(
        ended.value,
        Head::End {
            cause: EndCause::Terminal { last: None, .. },
            ..
        }
    ));
    assert!(world.registers.keys()[0].starts_with("head/pool/"));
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
        .append(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    let m = members(&segment);
    world.keepers.stop(m[2]);
    w
        .append(Lsn(3), vec![rec(b"c")])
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
        Ok(SegReply::Fenced(_))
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
    let relabelled = Record::sealed(bytes).unwrap();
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

/// W (SPEC r4 §2.3, the writer rule): a node appends nothing to a segment
/// before it observed its own head CAS naming it succeed. A CAS loser and a
/// reader of the head are refused locally, and no keeper hears of it.
#[tokio::test(start_paused = true)]
async fn no_append_before_the_writers_own_cas() {
    let world = World::new(Q);
    let db = world.db(47);
    let (winner, loser) = (world.log(1), world.log(2));
    let cold = winner.create(&db, Bytes::from_static(b"root")).await.unwrap();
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

// ---- TERM-v1: reads at the final cut, disposal only on drop (API-v1 §4.4, §4.6) ----

/// TM4: a record that only a minority accepted above the fenced end `E` is
/// never served after a terminal seal at `E`, from any node; its keeper keeps
/// the stray bytes until the drop.
#[tokio::test]
async fn a_terminal_seal_ignores_a_minority_record_above_the_end() {
    let world = World::new(Q);
    let db = world.db(47);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    let m = members(&segment);
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    // Position 2 reaches m0 only: no quorum acknowledges it.
    world.keepers.cut(key(1), m[1], true);
    world.keepers.cut(key(1), m[2], true);
    assert!(w
        .append(Lsn(2), vec![rec(b"minority")])
        .await
        .is_err());
    assert_eq!(world.keepers.state(m[0], segment.id).unwrap().accepted, Lsn(2));
    // The sealer cannot reach m0; m1 and m2 have heard nothing for 2q.
    world.keepers.cut(key(2), m[0], true);
    tokio::time::sleep(Q * 2).await;
    let sealer = world.log(2);
    let ended = sealer
        .seal(
            &db,
            head.version,
            Next::End(Ending::Terminal {
                expected_end: Lsn(1),
                memo: Bytes::new(),
            }),
        )
        .await
        .unwrap()
        .into_head();
    assert!(matches!(ended.value, Head::End { end: Lsn(1), .. }));
    world.keepers.cut(key(2), m[0], false);
    world.keepers.cut(key(1), m[1], false);
    world.keepers.cut(key(1), m[2], false);
    for reader in [sealer, world.log(3)] {
        let page = reader.read(&segment, Lsn(1), 10).await.unwrap();
        assert_eq!(page.records, vec![(Lsn(1), rec(b"a"))]);
        assert_eq!((page.committed, page.sealed), (Lsn(1), true));
        assert_eq!(
            reader.read(&segment, Lsn(2), 10).await.unwrap().records,
            Vec::new()
        );
        assert_eq!(
            reader.feed(&db, Lsn(2), 10).await,
            Ok(Feed::Records {
                records: Vec::new(),
                committed: Lsn(1),
            })
        );
    }
    assert_eq!(world.keepers.state(m[0], segment.id).unwrap().accepted, Lsn(2));
}

/// TM5 (API-v1 §4.6): a terminal seal disposes of nothing. `K_S` stays live
/// and every member keeps the bytes; reads work from a fresh node. The
/// rootless basis checkpoint (`NO_ROOT`) cannot cover the drop; the dropper
/// flushes a root at `E` and re-wraps the same evidence, and only that drop
/// deletes `K_S`, after which reads are `Punctured`.
#[tokio::test]
async fn a_terminal_log_stays_readable_until_dropped() {
    let world = World::new(Q);
    let db = world.db(48);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    let app = w
        .append(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    let ended = writer
        .seal(
            &db,
            head.version,
            Next::End(Ending::Terminal {
                expected_end: Lsn(2),
                memo: Bytes::from_static(b"\x01memo"),
            }),
        )
        .await
        .unwrap()
        .into_head();
    assert!(world.segment_keys.has_live(segment.id));
    for keeper in members(&segment) {
        assert_eq!(world.keepers.state(keeper, segment.id).unwrap().accepted, Lsn(2));
    }
    let reader = world.log(3);
    assert_eq!(reader.read(&segment, Lsn(1), 10).await.unwrap().records.len(), 2);

    let Head::End {
        basis: RootBasis::Checkpoint(basis_cp),
        ..
    } = &ended.value
    else {
        panic!("expected a terminal End over a sealed checkpoint: {ended:?}");
    };
    assert_eq!(basis_cp.root, NO_ROOT);
    assert_eq!(
        writer.drop_segment(&segment, basis_cp).await,
        Err(WriteError::Definite(Refusal::RootUnavailable))
    );
    assert!(world.segment_keys.has_live(segment.id));
    assert_eq!(reader.read(&segment, Lsn(1), 10).await.unwrap().records.len(), 2);

    let root = Bytes::from_static(b"final@2");
    let coverage = Checkpoint {
        root: root_digest(&root),
        ..(**basis_cp).clone()
    };
    world.roots.put(
        root,
        db.clone(),
        Lsn(2),
        app.chain,
        RootBasis::Checkpoint(Box::new(coverage.clone())),
    );
    writer.drop_segment(&segment, &coverage).await.unwrap();
    assert!(world.segment_keys.is_deleted(segment.id));
    assert_eq!(reader.read(&segment, Lsn(1), 10).await, Err(Refusal::Punctured));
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
    assert_eq!(
        w1.append(Lsn(1), vec![rec(b"u3")]).await,
        Err(WriteError::Definite(Refusal::Expired))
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

// ---- API-v1 §5.1: every Definite refusal changes nothing (c5) ----

/// A register store over `inner` with switchable faults: `fail_get` fails
/// every read (`RegisterError::Failed`); `ambiguous_put` answers every put
/// `Ambiguous` without writing it, and from then on fails every read, so
/// the nonce re-read cannot settle it.
struct FaultyRegisters {
    inner: Arc<MemoryRegisters>,
    fail_get: std::sync::atomic::AtomicBool,
    ambiguous_put: std::sync::atomic::AtomicBool,
    put_tried: std::sync::atomic::AtomicBool,
}

impl FaultyRegisters {
    fn over(inner: Arc<MemoryRegisters>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            fail_get: Default::default(),
            ambiguous_put: Default::default(),
            put_tried: Default::default(),
        })
    }
}

impl logkeeper::RegisterStore for FaultyRegisters {
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> logkeeper_contract::BoxFuture<
        'a,
        Result<Option<(Bytes, logkeeper::Tag)>, logkeeper::RegisterError>,
    > {
        use std::sync::atomic::Ordering::Relaxed;
        if self.fail_get.load(Relaxed)
            || (self.ambiguous_put.load(Relaxed) && self.put_tried.load(Relaxed))
        {
            return Box::pin(async { Err(logkeeper::RegisterError::Failed("unreachable".into())) });
        }
        self.inner.get(key)
    }

    fn put<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        condition: logkeeper::Condition,
    ) -> logkeeper_contract::BoxFuture<'a, Result<logkeeper::Tag, logkeeper::RegisterError>> {
        use std::sync::atomic::Ordering::Relaxed;
        if self.ambiguous_put.load(Relaxed) {
            self.put_tried.store(true, Relaxed);
            return Box::pin(async { Err(logkeeper::RegisterError::Ambiguous) });
        }
        self.inner.put(key, bytes, condition)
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
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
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

/// `Unreachable`, class D, the seal half: the register cannot be read, so the
/// seal refuses `Definite(Unreachable)` before sending anything to any
/// member: no keeper of the hot segment is fenced and the head is unchanged.
#[tokio::test(start_paused = true)]
async fn a_seal_whose_register_is_unreachable_sends_nothing() {
    let world = World::new(Q);
    let db = world.db(97);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    tokio::time::sleep(Q * 2).await;
    let registers = FaultyRegisters::over(world.registers.clone());
    registers
        .fail_get
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let sealer = world.log_over(2, registers);
    assert_eq!(
        sealer
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await,
        Err(WriteError::Definite(Refusal::Unreachable))
    );
    for keeper in members(&segment) {
        assert!(!world.keepers.state(keeper, segment.id).unwrap().fenced);
    }
    assert_eq!(writer.head(&db).await.unwrap(), Some(head));
}

/// API-v1 §5.3: a head CAS answered `Ambiguous` that the nonce re-read
/// cannot settle is `Unknown(Register)`. Reading the head afterwards
/// decides: still at `expected`, so nothing landed and the same seal is
/// safe to retry (the CAS admits one winner).
#[tokio::test(start_paused = true)]
async fn an_ambiguous_cas_that_never_settles_is_unknown() {
    use std::sync::atomic::Ordering::Relaxed;
    let world = World::new(Q);
    let db = world.db(98);
    let registers = FaultyRegisters::over(world.registers.clone());
    let writer = world.log_over(1, registers.clone());
    let cold = writer.create(&db, Bytes::from_static(b"r")).await.unwrap();
    registers.ambiguous_put.store(true, Relaxed);
    assert_eq!(
        writer
            .seal(&db, cold.version, Next::Hot { checkpoint: None })
            .await,
        Err(WriteError::Unknown(Unknown {
            cause: UnknownCause::Register
        }))
    );
    registers.ambiguous_put.store(false, Relaxed);
    registers.put_tried.store(false, Relaxed);
    let now = world.log(2).head(&db).await.unwrap().unwrap();
    assert_eq!(now, cold, "the ambiguous put never landed");
    let (woke, _writer) = hot_parts(
        writer
            .seal(&db, now.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    assert_eq!(woke.version, HeadVersion(cold.version.0 + 1));
}

// ---- API-v1 conditions 3 and 4: the Writer capability (c7) ----

/// API-v1 condition 3: `seal(Next::Hot)` returns the head and the only
/// writer of its segment, and appends go through that writer alone and
/// land; every other next (a park, a terminal end) returns
/// `Sealed::Settled`, and a seal over the held writer fences it.
#[tokio::test(start_paused = true)]
async fn seal_hot_returns_the_only_writer() {
    let world = World::new(Q);
    let db = world.db(99);
    let log = world.log(1);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let sealed = log
        .seal(&db, cold.version, Next::Hot { checkpoint: None })
        .await
        .unwrap();
    assert!(matches!(&sealed, Sealed::Hot { .. }));
    let (head, writer) = hot_parts(sealed);
    let segment = hot(&head);
    assert_eq!(writer.segment(), &segment);
    assert_eq!(log.head(&db).await.unwrap(), Some(head.clone()));
    let appended = writer
        .append(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .await
        .unwrap();
    assert_eq!(appended.end, Lsn(2));
    let holding = members(&segment)
        .into_iter()
        .filter(|k| world.keepers.state(*k, segment.id).unwrap().accepted == Lsn(2))
        .count();
    assert!(holding >= 2, "a quorum holds the writer's batch");

    let parked = log
        .seal(
            &db,
            head.version,
            Next::Park {
                root: Bytes::from_static(b"r@2"),
                through: Lsn(2),
                chain: appended.chain,
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap();
    assert!(matches!(&parked, Sealed::Settled(h) if matches!(h.value, Head::Cold { through: Lsn(2), .. })));
    // The park fenced the writer's segment: its handle refuses definitely.
    assert_eq!(
        writer.append(Lsn(3), vec![rec(b"c")]).await,
        Err(WriteError::Definite(Refusal::Fenced))
    );
    let parked = parked.into_head();
    let Head::Cold {
        root,
        through,
        chain,
        basis,
        ..
    } = parked.value.clone()
    else {
        panic!("expected a parked head, got {:?}", parked.value)
    };
    world.roots.put(root, db.clone(), through, chain, basis);
    let ended = log
        .seal(
            &db,
            parked.version,
            Next::End(Ending::Terminal {
                expected_end: Lsn(2),
                memo: Bytes::new(),
            }),
        )
        .await
        .unwrap();
    assert!(matches!(ended, Sealed::Settled(_)));
}

/// A seal over a writer this process holds marks it fenced before it fences
/// the segment: the held writer's next append is `Definite(Fenced)` before
/// anything is sent (no keeper's `accepted` moves), and it needs a reseal;
/// the new writer appends at `E + 1`.
#[tokio::test(start_paused = true)]
async fn a_seal_over_a_held_writer_makes_its_appends_definitely_fenced() {
    let world = World::new(Q);
    let db = world.db(100);
    let log = world.log(1);
    let (head, held) = wake(&log, &db, 1).await;
    let segment = hot(&head);
    held.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let (_next, successor) = hot_parts(
        log.seal(&db, head.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    assert_eq!(
        held.append(Lsn(2), vec![rec(b"late")]).await,
        Err(WriteError::Definite(Refusal::Fenced))
    );
    world.assert_none_above(&segment, Lsn(1));
    assert!(held.needs_reseal());
    assert_eq!(
        successor
            .append(Lsn(2), vec![rec(b"b")])
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
}

/// Dropping a writer stops its beacons and does not fence its segment: right
/// after the drop the segment is unfenced, and after `2q` of silence another
/// node fences and seals it without `NotSilent` (a live writer's beacons, every
/// `q/3`, would refuse it). The keys the drop zeroizes are observable only
/// indirectly here: the handle takes its core's secrets on drop (`src/writer.rs`)
/// and `Signer` is `ZeroizeOnDrop` (the compile-time bound in
/// `contract/src/sign.rs::tests::a_signer_is_zeroize_on_drop`).
#[tokio::test(start_paused = true)]
async fn a_dropped_writer_zeroizes_its_keys_and_stops_beaconing() {
    let world = World::new(Q);
    let db = world.db(101);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db, 1).await;
    let segment = hot(&head);
    writer.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    drop(writer);
    let reader = world.log(3);
    assert!(
        !reader.query(&segment).await.unwrap().fenced,
        "dropping a writer does not fence its segment"
    );
    for keeper in members(&segment) {
        assert!(!world.keepers.state(keeper, segment.id).unwrap().fenced);
    }
    tokio::time::sleep(Q * 2).await;
    let other = world.log(2);
    let (moved, _successor) = hot_parts(
        other
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    assert_eq!(hot(&moved).genesis.predecessor_end(), Lsn(1));
}

/// `Writer::reseal` returns its writer when the refusal was decided before
/// any fence request was sent: a handover checkpoint whose root does not
/// fetch is `RootUnavailable`, nothing is fenced, the head is unchanged, and
/// the returned writer keeps appending at the next position.
#[tokio::test(start_paused = true)]
async fn a_refused_reseal_before_the_fence_returns_the_writer() {
    let world = World::new(Q);
    let db = world.db(102);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db, 1).await;
    let segment = hot(&head);
    writer.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    // Its root was never flushed: the handover cannot verify.
    let cp = writer
        .checkpoint(Lsn(1), root_digest(b"never-flushed"), Lsn(0))
        .unwrap();
    let ResealFailed { error, writer } = writer.reseal(Some(cp)).await.unwrap_err();
    assert!(
        matches!(
            error,
            WriteError::Definite(Refusal::RootUnavailable | Refusal::InvalidBasis)
        ),
        "{error:?}"
    );
    let writer = writer.expect("refused before any fence: the writer comes back");
    assert_eq!(writer.segment(), &segment);
    assert!(!writer.needs_reseal());
    for keeper in members(&segment) {
        assert!(!world.keepers.state(keeper, segment.id).unwrap().fenced);
    }
    assert_eq!(log.head(&db).await.unwrap(), Some(head));
    assert_eq!(
        writer
            .append(Lsn(2), vec![rec(b"b")])
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
}

/// TM3: a terminal head is never resealed. The writer of the final segment
/// (fenced by the terminal seal) asks to reseal and gets
/// `Definite(Ended { current })` and no writer back; the head stays ended.
#[tokio::test(start_paused = true)]
async fn a_reseal_of_a_terminal_head_is_ended_and_returns_no_writer() {
    let world = World::new(Q);
    let db = world.db(103);
    let log = world.log(1);
    let (head, writer) = wake(&log, &db, 1).await;
    writer.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let ended = log
        .seal(
            &db,
            head.version,
            Next::End(Ending::Terminal {
                expected_end: Lsn(1),
                memo: Bytes::new(),
            }),
        )
        .await
        .unwrap()
        .into_head();
    let failed = writer.reseal(None).await.unwrap_err();
    assert_eq!(
        failed.error,
        WriteError::Definite(Refusal::Ended {
            current: Box::new(ended.clone())
        })
    );
    assert!(failed.writer.is_none());
    assert_eq!(log.head(&db).await.unwrap(), Some(ended));
}
