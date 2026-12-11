use std::sync::Arc;

use bytes::Bytes;

use logkeeper_contract::{
    Birth, CheckpointEvidence, ColdImage, Cut, DbId, Digest32, EndCause, Ending, FeedKey,
    FetchedRoot, Head, HeadReads, HeadVersion, Heads, Lsn, Next, Predecessor, Record, Refusal,
    RootBasis, SegmentReads, WriteError, chain_fold_leaves, fork_chain, leaf_digest, root_digest,
};

use super::support::{LogHarness, Roots, hot, hot_seal, hot_with, record};

pub async fn park_requires_through_equal_end<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let db = harness.db(140);
    let cold = log
        .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
        .await
        .unwrap();
    let (head, head_w) = hot_seal(&log, &db, cold.version).await;
    let segment = hot(&head);
    assert_eq!(head_w.segment(), &segment);
    let app1 = head_w.send(Lsn(1), vec![record(b"a")]).unwrap().await.unwrap();
    let app2 = head_w.send(Lsn(2), vec![record(b"b")]).unwrap().await.unwrap();
    let chain = app2.chain;
    let park = |through| Next::Park {
        root: Bytes::from_static(b"r1"),
        through: Lsn(through),
        chain,
        last_masking: Lsn(0),
    };
    assert_eq!(
        log.seal(&db, head.version, park(1)).await,
        Err(WriteError::Definite(Refusal::TailBeyondRoot {
            end: Lsn(2)
        }))
    );
    assert_eq!(log.head(&db).await.unwrap().unwrap().version, head.version);
    assert_eq!(
        log.seal(&db, head.version, park(3)).await,
        Err(WriteError::Definite(Refusal::RootBeyondTail {
            end: Lsn(2)
        }))
    );
    assert_eq!(
        log.seal(
            &db,
            head.version,
            Next::Park {
                root: Bytes::from_static(b"r1"),
                through: Lsn(2),
                chain: app1.chain,
                last_masking: Lsn(0),
            },
        )
        .await,
        Err(WriteError::Definite(Refusal::ChainMismatch { chain }))
    );
    let parked = log
        .seal(&db, head.version, park(2))
        .await
        .unwrap()
        .into_head();
    roots.record_head(&db, &parked.value);
    assert!(matches!(
        &parked.value,
        Head::Cold(ColdImage {
            basis: RootBasis::Checkpoint(cp),
            cut: Cut { through: Lsn(2), chain: c, .. },
            ..
        }) if *c == chain && cp.through == Lsn(2)
    ));
    let (woke, _woke_w) = hot_seal(&log, &db, parked.version).await;
    assert_eq!(hot(&woke).genesis.base, Lsn(3));
    assert!(matches!(
        &hot(&woke).genesis.predecessor,
        Predecessor::Checkpoint(cp) if cp.through == Lsn(2) && cp.chain == chain
    ));
}

pub async fn cold_reroots_move_strictly_forward_and_collapse<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let db = harness.db(200);
    let cold = log
        .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
        .await
        .unwrap();
    let (woke, woke_w) = hot_seal(&log, &db, cold.version).await;
    let app = woke_w
        .send(Lsn(1), vec![record(b"a"), record(b"b")])
        .unwrap()
        .await
        .unwrap();
    let parked_chain = app.chain;
    let parked = log
        .seal(
            &db,
            woke.version,
            Next::Park {
                root: Bytes::from_static(b"r@2"),
                through: Lsn(2),
                chain: parked_chain,
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap()
        .into_head();
    roots.record_head(&db, &parked.value);
    let folded1 = vec![leaf_digest(&record(b"c"))];
    let reroot = |through, chain, leaves: &Vec<Digest32>| Next::Reroot {
        root: Bytes::from_static(b"restored"),
        through: Lsn(through),
        chain,
        leaves: leaves.clone(),
        last_masking: Lsn(through),
    };
    let chain1 = chain_fold_leaves(parked_chain, &folded1);
    for stale in [1, 2] {
        assert_eq!(
            log.seal(&db, parked.version, reroot(stale, chain1, &folded1))
                .await,
            Err(WriteError::Definite(Refusal::StaleRoot { through: Lsn(2) }))
        );
    }
    assert_eq!(
        log.seal(&db, parked.version, reroot(4, chain1, &folded1))
            .await,
        Err(WriteError::Definite(Refusal::InvalidBasis)),
    );
    assert_eq!(
        log.seal(&db, parked.version, reroot(3, [9; 32], &folded1))
            .await,
        Err(WriteError::Definite(Refusal::ChainMismatch {
            chain: chain1
        })),
    );
    let restored1 = log
        .seal(&db, parked.version, reroot(3, chain1, &folded1))
        .await
        .unwrap()
        .into_head();
    roots.record_head(&db, &restored1.value);
    match &restored1.value {
        Head::Cold(ColdImage {
            basis: RootBasis::Reroot { prev, leaves },
            ..
        }) => {
            assert_eq!(prev.through, Lsn(2));
            assert_eq!(prev.chain, parked_chain);
            assert_eq!(leaves, &folded1);
        }
        other => panic!("expected Reroot, got {other:?}"),
    }
    // Second cold re-root collapses onto the same `prev` checkpoint.
    let folded2 = vec![leaf_digest(&record(b"d"))];
    let chain2 = chain_fold_leaves(chain1, &folded2);
    let restored2 = log
        .seal(&db, restored1.version, reroot(4, chain2, &folded2))
        .await
        .unwrap()
        .into_head();
    roots.record_head(&db, &restored2.value);
    match &restored2.value {
        Head::Cold(ColdImage {
            basis: RootBasis::Reroot { prev, leaves },
            ..
        }) => {
            assert_eq!(prev.through, Lsn(2));
            assert_eq!(leaves, &[folded1[0], folded2[0]]);
        }
        other => panic!("expected collapsed Reroot, got {other:?}"),
    }
    let (woke2, _woke2_w) = hot_seal(&log, &db, restored2.version).await;
    let segment = hot(&woke2);
    assert_eq!(segment.genesis.base, Lsn(5));
    assert_eq!(segment.genesis.masking_base, Lsn(4));
    assert!(matches!(
        &segment.genesis.predecessor,
        Predecessor::Root {
            through: Lsn(4),
            chain: c,
            basis: RootBasis::Reroot { .. },
            ..
        } if *c == chain2
    ));
}

pub async fn a_pool_move_and_fork_use_one_checkpoint<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let db = harness.db(210);
    let cold = log
        .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
        .await
        .unwrap();
    let (woke, woke_w) = hot_seal(&log, &db, cold.version).await;
    assert_eq!(woke_w.segment(), &hot(&woke));
    let app = woke_w
        .send(
            Lsn(1),
            vec![
                Record::masking(Bytes::from_static(b"a"), [0; 32]),
                record(b"b"),
                record(b"c"),
            ],
        )
        .unwrap()
        .await
        .unwrap();
    assert_eq!(app.end, Lsn(3));
    assert!(app.witnessed.acks.len() >= logkeeper_contract::QUORUM);
    assert!(app.witnessed.lo <= app.witnessed.hi);

    // Flush checkpoint at 3 (Committed) and fork from it before parking.
    let flush_root_bytes = Bytes::from_static(b"flush@3");
    let flush_cp = woke_w
        .checkpoint(Lsn(3), root_digest(&flush_root_bytes), Lsn(1))
        .unwrap();
    roots.put(FetchedRoot {
        bytes: flush_root_bytes.clone(),
        db: db.clone(),
        through: Lsn(3),
        chain: app.chain,
        basis: RootBasis::Checkpoint(Box::new(flush_cp.clone())),
    });

    // Fork at cap = 2: fresh chain seeded by fork_chain(parent, 2), masking = min(1, 2) = 1.
    let child_db = harness.db(213);
    let expected_chain = fork_chain(&flush_cp, Lsn(2));
    // Wrong chain or wrong masking_base refused.
    assert_eq!(
        log.birth(
            &child_db,
            Birth {
                feed_key: FeedKey::for_database(child_db.db),
                after: HeadVersion(0),
                image: ColdImage {
                    root: Bytes::from_static(b"fork-root"),
                    basis: RootBasis::Fork {
                        parent: Box::new(flush_cp.clone()),
                        cap: Lsn(2),
                    },
                    cut: Cut {
                        through: Lsn(2),
                        chain: app.chain,
                        last_masking: Lsn(1),
                    },
                },
            },
        )
        .await,
        Err(WriteError::Definite(Refusal::InvalidBasis)),
        "fork chain must be fork_chain(parent, cap)"
    );
    assert_eq!(
        log.birth(
            &child_db,
            Birth {
                feed_key: FeedKey::for_database(child_db.db),
                after: HeadVersion(0),
                image: ColdImage {
                    root: Bytes::from_static(b"fork-root"),
                    basis: RootBasis::Fork {
                        parent: Box::new(flush_cp.clone()),
                        cap: Lsn(2),
                    },
                    cut: Cut {
                        through: Lsn(2),
                        chain: expected_chain,
                        last_masking: Lsn(2),
                    },
                },
            },
        )
        .await,
        Err(WriteError::Definite(Refusal::InvalidBasis)),
        "fork masking_base must be min(parent.last_masking, cap)"
    );
    // Node without RootFetch fails closed on adopt.
    assert_eq!(
        harness
            .node(2)
            .birth(
                &child_db,
                Birth {
                    feed_key: FeedKey::for_database(child_db.db),
                    after: HeadVersion(0),
                    image: ColdImage {
                        root: Bytes::from_static(b"fork-root"),
                        basis: RootBasis::Fork {
                            parent: Box::new(flush_cp.clone()),
                            cap: Lsn(2),
                        },
                        cut: Cut {
                            through: Lsn(2),
                            chain: expected_chain,
                            last_masking: Lsn(1),
                        },
                    },
                },
            )
            .await,
        Err(WriteError::Definite(Refusal::RootUnavailable)),
    );
    let forked = log
        .birth(
            &child_db,
            Birth {
                feed_key: FeedKey::for_database(child_db.db),
                after: HeadVersion(0),
                image: ColdImage {
                    root: Bytes::from_static(b"fork-root"),
                    basis: RootBasis::Fork {
                        parent: Box::new(flush_cp.clone()),
                        cap: Lsn(2),
                    },
                    cut: Cut {
                        through: Lsn(2),
                        chain: expected_chain,
                        last_masking: Lsn(1),
                    },
                },
            },
        )
        .await
        .unwrap();
    assert_eq!(forked.version, HeadVersion(1));
    // Wake the fork child: starts at cap + 1 = 3 with masking_base = 1.
    let (woke_child, _woke_child_w) = hot_seal(&log, &child_db, forked.version).await;
    assert_eq!(hot(&woke_child).genesis.base, Lsn(3));
    assert_eq!(hot(&woke_child).genesis.masking_base, Lsn(1));

    // Pool move from Hot: the flush checkpoint is exact at E = 3, and its
    // fetched root becomes the End's root.
    let target = harness.db(211);
    let moved = log
        .seal(
            &db,
            woke.version,
            Next::End(Ending::Moved {
                to: (target.pool.clone(), target.db),
                checkpoint: Some(flush_cp.clone()),
            }),
        )
        .await
        .unwrap()
        .into_head();
    roots.record_head(&db, &moved.value);
    let moved_version = moved.version;
    let (root, end, chain, basis, last_masking) = match moved.value {
        Head::End {
            root: Some(root),
            end,
            chain,
            basis: basis @ RootBasis::Checkpoint(_),
            last_masking,
            cause: EndCause::Moved { to, last: None },
        } if to == (target.pool.clone(), target.db) => (root, end, chain, basis, last_masking),
        other => panic!("expected a moved End with a Checkpoint basis, got {other:?}"),
    };
    assert_eq!(root, flush_root_bytes);
    assert_eq!(end, Lsn(3));
    assert_eq!(chain, app.chain);
    assert_eq!(last_masking, Lsn(1));

    // Tampered fence certificate in Checkpoint is refused on adopt.
    let mut forged = basis.clone();
    if let RootBasis::Checkpoint(ref mut cp) = forged
        && let CheckpointEvidence::Sealed {
            ref mut fence_certificate,
            ..
        } = cp.evidence
    {
        let signature = &mut fence_certificate.replies[0].signature;
        let mut invalid = signature.signature().to_vec();
        invalid[0] ^= 1;
        *signature = logkeeper_contract::IdentitySignature::new(
            signature.chain().to_vec(),
            signature.scheme,
            invalid,
        )
        .unwrap();
    }
    assert_eq!(
        log.birth(
            &target,
            Birth {
                feed_key: FeedKey::for_database(target.db),
                after: moved_version,
                image: ColdImage {
                    root: root.clone(),
                    basis: forged,
                    cut: Cut {
                        through: end,
                        chain,
                        last_masking,
                    },
                },
            },
        )
        .await,
        Err(WriteError::Definite(Refusal::InvalidBasis)),
        "cp.db != target"
    );
    // Retarget cp.db to target still fails signature because genesis.db != target.
    let mut forged_db = basis.clone();
    if let RootBasis::Checkpoint(ref mut cp) = forged_db {
        cp.db = target.clone();
    }
    assert_eq!(
        log.birth(
            &target,
            Birth {
                feed_key: FeedKey::for_database(target.db),
                after: moved_version,
                image: ColdImage {
                    root: root.clone(),
                    basis: forged_db,
                    cut: Cut {
                        through: end,
                        chain,
                        last_masking,
                    },
                },
            },
        )
        .await,
        Err(WriteError::Definite(Refusal::InvalidBasis)),
    );
    // Same database id in another pool would have the same db id; here check `Exists` on db itself.
    assert_eq!(
        log.birth(
            &db,
            Birth {
                feed_key: FeedKey::for_database(db.db),
                after: moved_version,
                image: ColdImage {
                    root,
                    basis,
                    cut: Cut {
                        through: end,
                        chain,
                        last_masking,
                    },
                },
            },
        )
        .await,
        Err(WriteError::Definite(Refusal::Exists))
    );
}

/// API-v1 §3.2: a move from Hot needs a checkpoint exact at `E`. Without
/// one it is refused `InvalidBasis` before any fence (the writer keeps
/// appending); one below `E` is `TailBeyondRoot { end: E }`, head unchanged.
pub async fn a_move_from_hot_needs_a_checkpoint_at_the_end<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let db = harness.db(307);
    let (woke, writer, segment, app) = hot_with(&log, &db, vec![record(b"a")]).await;
    let to = (db.pool.clone(), DbId(308));
    assert_eq!(
        log.seal(
            &db,
            woke.version,
            Next::End(Ending::Moved {
                to: to.clone(),
                checkpoint: None,
            }),
        )
        .await,
        Err(WriteError::Definite(Refusal::InvalidBasis))
    );
    assert!(!log.query(&segment).await.unwrap().fenced);
    let app2 = writer.send(Lsn(2), vec![record(b"b")]).unwrap().await.unwrap();
    assert_eq!(app2.end, Lsn(2));
    let root = Bytes::from_static(b"r@1");
    let cp = writer
        .checkpoint(Lsn(1), root_digest(&root), Lsn(0))
        .unwrap();
    roots.put(FetchedRoot {
        bytes: root,
        db: db.clone(),
        through: Lsn(1),
        chain: app.chain,
        basis: RootBasis::Checkpoint(Box::new(cp.clone())),
    });
    assert_eq!(
        log.seal(
            &db,
            woke.version,
            Next::End(Ending::Moved {
                to,
                checkpoint: Some(cp),
            }),
        )
        .await,
        Err(WriteError::Definite(Refusal::TailBeyondRoot {
            end: Lsn(2)
        }))
    );
    assert_eq!(log.head(&db).await.unwrap(), Some(woke));
}

/// `ChainMismatch`, class D: a park at `E` with another chain is refused with
/// the recovered chain, and the head is unchanged.
pub async fn park_with_another_chain_is_a_chain_mismatch<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(309);
    let (woke, _writer, _, app) = hot_with(&log, &db, vec![record(b"a")]).await;
    assert_eq!(
        log.seal(
            &db,
            woke.version,
            Next::Park {
                root: Bytes::from_static(b"r@1"),
                through: Lsn(1),
                chain: [9; 32],
                last_masking: Lsn(0),
            },
        )
        .await,
        Err(WriteError::Definite(Refusal::ChainMismatch {
            chain: app.chain
        }))
    );
    assert_eq!(log.head(&db).await.unwrap(), Some(woke));
}
