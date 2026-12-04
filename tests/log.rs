//! The log over in-process keepers (`IDEAL.md` §0): the contract conformance
//! suite, per-segment keys, `D_seg` rolling, one `Checkpoint`, declared loss,
//! and keeper faults. An integration test because the in-process keepers come
//! from the dev-only `logkeeper-testkit`, which depends on this crate.

#[path = "log/append_and_outcome.rs"]
mod append_and_outcome;
#[path = "log/checkpoint.rs"]
mod checkpoint;
#[path = "log/declared_loss.rs"]
mod declared_loss;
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

use bytes::Bytes;
use logkeeper::{KeeperPort, MemoryRegisters, RegisterFaults, RegisterStore};
use logkeeper_contract::{
    NO_ROOT, Checkpoint, EndCause, Ending, Feed, Fresh, Head, HeadVersion, Lsn, Next, NodeId,
    Predecessor, Record, Refusal, ResealFailed, RootBasis, Sealed, Unknown, UnknownCause,
    WriteError, root_digest,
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
