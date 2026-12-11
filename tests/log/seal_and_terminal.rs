use bytes::Bytes;
use logkeeper_contract::{
    Birth, Checkpoint, Ending, Feed, Head, Lsn, NO_ROOT, Next, Refusal, ResealFailed, RootBasis,
    Sealed, Unknown, UnknownCause, WriteError, root_digest,
};
use logkeeper_contract::{ColdImage, Cut};

use super::support::{Q, World, hot, hot_parts, key, members, rec, wake};

/// T1 and the empty loser: of two concurrent seals from one version,
/// exactly one CAS wins; the loser's prepared segment holds nothing and is
/// fenced; only the winner can append.
#[tokio::test(start_paused = true)]
async fn t1_exactly_one_of_two_concurrent_seals_wins_and_the_loser_is_empty() {
    let world = World::new(Q);
    for round in 0..16u128 {
        let db = world.db(1000 + round);
        let (a, b) = (world.log(1), world.log(2));
        let cold = a
            .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
            .await
            .unwrap();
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
                state.is_fenced(),
                "round {round}: the loser fenced its own segment"
            );
        }
        assert_eq!(
            winner_writer
                .send(Lsn(1), vec![rec(b"y")])
                .unwrap()
                .await
                .map(|a| a.end),
            Ok(Lsn(1))
        );
    }
}

/// API-v1 §5.1 (`FormatUnsupported`, class D): a head record of another
/// format is refused before any fence. The hot segment's keepers are not
/// fenced and the register keeps its bytes.
#[tokio::test(start_paused = true)]
async fn a_head_of_another_format_is_refused_before_any_fence() {
    use logkeeper::{Condition, Objects, head_key};
    let world = World::new(Q);
    let db = world.db(46);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    // Rewrite the register under the previous head format's tag.
    let key = head_key(&db);
    let (bytes, tag) = world.registers.get(&key).await.unwrap().unwrap();
    let mut old = b"logkeeper/head/v19\0".to_vec();
    old.extend_from_slice(&19u16.to_be_bytes());
    old.extend_from_slice(&bytes[logkeeper_contract::HEAD_TAG.len() + 2..]);
    world
        .registers
        .put_if(&key, Bytes::from(old.clone()), Condition::Matches(tag))
        .await
        .unwrap();
    tokio::time::sleep(Q * 2).await;
    let other = world.log(2);
    assert_eq!(other.head(&db).await, Err(Refusal::FormatUnsupported));
    assert_eq!(
        other
            .seal(&db, head.version, Next::Hot { checkpoint: None })
            .await,
        Err(WriteError::Definite(Refusal::FormatUnsupported))
    );
    for keeper in members(&segment) {
        assert!(
            !world.keepers.state(keeper, segment.id).unwrap().is_fenced(),
            "{keeper:?} was fenced"
        );
    }
    let (after, _) = world.registers.get(&key).await.unwrap().unwrap();
    assert_eq!(after.as_ref(), old.as_slice(), "the register is unchanged");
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
    w.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    let m = members(&segment);
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    assert_eq!(
        async { w.send(Lsn(2), vec![rec(b"timed-out")])?.await }.await,
        Err(WriteError::Unknown(Unknown {
            cause: UnknownCause::Append
        }))
    );
    world.keepers.restart(m[1]);
    world.keepers.restart(m[2]);
    let chain = world
        .keepers
        .state(m[0], segment.id)
        .unwrap()
        .tip
        .unwrap()
        .chain;
    let park = |through| Next::Park {
        root: Bytes::from_static(b"root@1"),
        through: Lsn(through),
        chain,
        last_masking: Lsn(0),
    };
    assert_eq!(
        writer.seal(&db, head.version, park(1)).await,
        Err(WriteError::Definite(Refusal::TailBeyondRoot {
            end: Lsn(2)
        }))
    );
    let parked = writer
        .seal(&db, head.version, park(2))
        .await
        .unwrap()
        .into_head();
    assert!(matches!(
        parked.value,
        Head::Cold(ColdImage {
            cut: Cut {
                through: Lsn(2),
                ..
            },
            ..
        })
    ));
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
    w.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    // Position 2 reaches m0 only: no quorum acknowledges it.
    world.keepers.cut(key(1), m[1], true);
    world.keepers.cut(key(1), m[2], true);
    assert!(async { w.send(Lsn(2), vec![rec(b"minority")])?.await }.await.is_err());
    assert_eq!(
        world.keepers.state(m[0], segment.id).unwrap().accepted,
        Lsn(2)
    );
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
    assert_eq!(
        world.keepers.state(m[0], segment.id).unwrap().accepted,
        Lsn(2)
    );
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
    let app = w.send(Lsn(1), vec![rec(b"a"), rec(b"b")]).unwrap().await.unwrap();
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
        assert_eq!(
            world.keepers.state(keeper, segment.id).unwrap().accepted,
            Lsn(2)
        );
    }
    let reader = world.log(3);
    assert_eq!(
        reader
            .read(&segment, Lsn(1), 10)
            .await
            .unwrap()
            .records
            .len(),
        2
    );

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
    assert_eq!(
        reader
            .read(&segment, Lsn(1), 10)
            .await
            .unwrap()
            .records
            .len(),
        2
    );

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
    assert_eq!(
        reader.read(&segment, Lsn(1), 10).await,
        Err(Refusal::Punctured)
    );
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
    let cold = log
        .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
        .await
        .unwrap();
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
        .send(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .unwrap()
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
    assert!(
        matches!(&parked, Sealed::Settled(h) if matches!(h.value, Head::Cold(ColdImage { cut: Cut { through: Lsn(2), .. }, .. })))
    );
    // The park fenced the writer's segment: its handle refuses definitely.
    assert_eq!(
        async { writer.send(Lsn(3), vec![rec(b"c")])?.await }.await,
        Err(WriteError::Definite(Refusal::Fenced))
    );
    let parked = parked.into_head();
    let Head::Cold(ColdImage {
        root,
        basis,
        cut: Cut { through, chain, .. },
    }) = parked.value.clone()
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
    held.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    let (_next, successor) = hot_parts(
        log.seal(&db, head.version, Next::Hot { checkpoint: None })
            .await
            .unwrap(),
    );
    assert_eq!(
        async { held.send(Lsn(2), vec![rec(b"late")])?.await }.await,
        Err(WriteError::Definite(Refusal::Fenced))
    );
    world.assert_none_above(&segment, Lsn(1));
    assert!(held.needs_reseal());
    assert_eq!(
        successor
            .send(Lsn(2), vec![rec(b"b")])
            .unwrap()
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
}

/// Dropping a writer stops commit delivery. The segment stays unfenced
/// until another node fences it after the silence bound. The keys the
/// drop zeroizes are observable only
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
    writer.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    drop(writer);
    let reader = world.log(3);
    assert!(
        !reader.query(&segment).await.unwrap().fenced,
        "dropping a writer does not fence its segment"
    );
    for keeper in members(&segment) {
        assert!(!world.keepers.state(keeper, segment.id).unwrap().is_fenced());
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
    writer.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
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
        assert!(!world.keepers.state(keeper, segment.id).unwrap().is_fenced());
    }
    assert_eq!(log.head(&db).await.unwrap(), Some(head));
    assert_eq!(
        async { writer.send(Lsn(2), vec![rec(b"b")])?.await }.await.map(|a| a.end),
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
    writer.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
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
