use bytes::Bytes;
use logkeeper_contract::{
    Birth, ColdImage, Cut, FeedKey,
    Checkpoint, DbId, DurablePoint, EndCause, Ending, Head, HeadVersion, KeeperId, LossEvidence,
    Lsn, Next, Predecessor, Refusal, RootBasis, Unknown, UnknownCause, WriteError, fork_chain,
    root_digest, EMPTY_CHAIN,
};

use super::support::{Q, World, hot, hot_parts, members, pool, rec, wake};

/// Two of three keepers lost before a flush is a declared loss: the one
/// CAS without a quorum fence, recorded as `Head::End { cause: EndCause::Lost { .. }, .. }`.
#[tokio::test(start_paused = true)]
async fn losing_two_keepers_is_a_declared_loss() {
    let world = World::new(Q);
    let db = world.db(2);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    w
        .send(Lsn(1), vec![rec(b"a")])
        .unwrap()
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
        .birth(
            &successor,
            Birth {
                feed_key: FeedKey::for_database(successor.db),
                after: HeadVersion(0),
                image: ColdImage {
                    root: Bytes::from_static(b"r"),
                    basis,
                    cut: Cut {
                        through: Lsn(0),
                        chain,
                        last_masking: Lsn(0),
                    },
                },
            },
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
        .send(Lsn(1), records[..2].to_vec())
        .unwrap()
        .await
        .unwrap();
    let a2 = w
        .send(Lsn(3), records[2..3].to_vec())
        .unwrap()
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
        .send(Lsn(4), records[3..].to_vec())
        .unwrap()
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
            segment.genesis.predecessor_end(),
            logkeeper_contract::chain_base(segment.id),
            chain,
            [0; 32],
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
        .birth(
            &child_db,
            Birth {
                feed_key: FeedKey::for_database(child_db.db),
                after: HeadVersion(0),
                image: ColdImage {
                    root: child_root.clone(),
                    basis: RootBasis::Fork {
                        parent: Box::new(cp.clone()),
                        cap: Lsn(2),
                    },
                    cut: Cut {
                        through: Lsn(2),
                        chain: fork_chain(&cp, Lsn(2)),
                        last_masking: Lsn(0),
                    },
                },
            },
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
        .send(Lsn(3), vec![rec(b"unflushed")])
        .unwrap()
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

/// W2d-successor-effects ruling (API-v1 §4.2, SPEC §9): a covered loss with
/// `durable: None` after waking from a parked (checkpointed `Cold`) head
/// settles on the parked checkpoint, its root fetched before the CAS, and the
/// committed head passes its own basis check. When that root's fetch fails
/// definitely, the loss falls back to the birth basis (`Empty`).
#[tokio::test(start_paused = true)]
async fn a_loss_after_waking_from_a_parked_head_keeps_its_fetched_root_or_falls_back_to_empty() {
    for fetchable in [true, false] {
        let world = World::new(Q);
        let db = world.db(5);
        let log = world.log(1);
        let (head, first) = wake(&log, &db, 1).await;
        let appended = first
            .send(Lsn(1), vec![rec(b"a"), rec(b"b")])
            .unwrap()
            .await
            .unwrap();
        let root = Bytes::from_static(b"parked@2");
        let parked = log
            .seal(
                &db,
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
        let Head::Cold(ColdImage {
            basis,
            cut: Cut { through, chain, .. },
            ..
        }) = parked.value.clone()
        else {
            panic!("expected a parked head, got {:?}", parked.value)
        };
        world.roots.put(root.clone(), db.clone(), through, chain, basis);
        let (woke, writer) = hot_parts(
            log.seal(&db, parked.version, Next::Hot { checkpoint: None })
                .await
                .unwrap(),
        );
        let segment = hot(&woke);
        assert!(matches!(&segment.genesis.predecessor, Predecessor::Checkpoint(_)));
        writer.send(Lsn(3), vec![rec(b"c")]).unwrap().await.unwrap();
        if !fetchable {
            world.roots.forget_all();
        }
        let m = members(&segment);
        world.keepers.stop(m[0]);
        world.keepers.stop(m[1]);
        let ended = log
            .seal(
                &db,
                woke.version,
                Next::End(Ending::Lost {
                    evidence: LossEvidence {
                        keepers: m[..2].to_vec(),
                        statement: Bytes::from_static(b"lost after a parked wake"),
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
        assert_eq!(
            ended
                .value
                .check_basis(&db, &*world.keepers.identities(), Some(world.roots.as_ref())),
            Ok(())
        );
        drop((first, writer));
    }
}

/// The successor-basis ruling (API-v1 §4.2): the basis is a fact about the
/// database's origin, and ending it does not change that. A cold (parked)
/// head born after a declared loss carries the loss's `RootBasis::Lost`;
/// ending it `Terminal`, `Moved` or `Split` without a wake commits an `End`
/// with the same basis and the same verified evidence, which passes its own
/// basis check. The same flow with the evidence stripped is refused
/// `UnprovenLoss` at birth, so no such end can be committed.
#[tokio::test(start_paused = true)]
async fn an_end_of_a_cold_head_born_after_a_declared_loss_keeps_its_evidence() {
    let world = World::new(Q);
    let db = world.db(2);
    let log = world.log(1);
    let (head, w) = wake(&log, &db, 1).await;
    let m = members(&hot(&head));
    world.keepers.stop(m[0]);
    world.keepers.stop(m[1]);
    let ended = log
        .seal(
            &db,
            head.version,
            Next::End(Ending::Lost {
                evidence: LossEvidence {
                    keepers: m[..2].to_vec(),
                    statement: Bytes::from_static(b"terminated"),
                },
                durable: None,
                successor: None,
            }),
        )
        .await
        .unwrap()
        .into_head();
    let Head::End {
        basis: lost_basis @ RootBasis::Lost { .. },
        end,
        chain,
        ..
    } = ended.value.clone()
    else {
        panic!("expected a declared loss, got {:?}", ended.value)
    };
    let birth = |successor: &logkeeper_contract::DbRef, basis: RootBasis| Birth {
        feed_key: FeedKey::for_database(successor.db),
        after: HeadVersion(0),
        image: ColdImage {
            root: Bytes::from_static(b"reborn"),
            basis,
            cut: Cut {
                through: end,
                chain,
                last_masking: Lsn(0),
            },
        },
    };
    for (n, next) in [
        (
            3,
            Next::End(Ending::Terminal {
                expected_end: end,
                memo: Bytes::from_static(b"done"),
            }),
        ),
        (
            4,
            Next::End(Ending::Moved {
                to: (pool(), DbId(40)),
                checkpoint: None,
            }),
        ),
        (
            5,
            Next::End(Ending::Split {
                successors: vec![(world.db(50), [5; 32]), (world.db(51), [6; 32])],
                expected_end: end,
            }),
        ),
    ] {
        let successor = world.db(n);
        let cold = log
            .birth(&successor, birth(&successor, lost_basis.clone()))
            .await
            .unwrap();
        let sealed = log
            .seal(&successor, cold.version, next.clone())
            .await
            .unwrap_or_else(|e| panic!("{next:?} of a cold head born after a loss: {e:?}"))
            .into_head();
        let Head::End { basis, cause, .. } = &sealed.value else {
            panic!("expected an end, got {:?}", sealed.value)
        };
        assert!(!matches!(cause, EndCause::Lost { .. }));
        assert_eq!(basis, &lost_basis, "{next:?} keeps the loss evidence");
        assert_eq!(
            sealed
                .value
                .check_basis(&successor, &*world.keepers.identities(), Some(world.roots.as_ref())),
            Ok(())
        );
    }

    let RootBasis::Lost { durable, .. } = lost_basis else {
        unreachable!()
    };
    let stripped = RootBasis::Lost {
        durable,
        evidence: LossEvidence {
            keepers: m[..1].to_vec(),
            statement: Bytes::from_static(b"terminated"),
        },
    };
    let successor = world.db(6);
    assert_eq!(
        log.birth(&successor, birth(&successor, stripped)).await,
        Err(WriteError::Definite(Refusal::UnprovenLoss))
    );
    drop(w);
}
