//! Conformance for the log contract (`logkeeper_contract::next::log`, `IDEAL.md` §0).
//!
//! Every check runs against a [`LogHarness`]: a source of handles that act
//! as distinct node keys of one `{cell, pool}`, plus one handle outside it.
//! Logkeeper runs the suite over its `Log` on in-process keepers; the
//! contract runs it over `MemoryLog`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;

use logkeeper_contract::next::log::{
    BatchSeal, Checkpoint, CheckpointEvidence, DbRef, Digest32, EMPTY_CHAIN, Feed, FetchedRoot,
    Fresh, Head, HeadVersion, LogApi, LogError, LogResult, LossEvidence, Lsn, Next, Predecessor,
    QUORUM, Record, RootBasis, RootFetch, Scope, SegmentRef, SignKind, Signature, Signer,
    Versioned, Witnessed, chain_base, chain_fold_leaves, fork_chain, leaf_digest, root_digest,
    verify_signature,
};

/// A source of handles for one world.
pub trait LogHarness {
    type Log: LogApi + 'static;

    fn node(&self, n: u8) -> Self::Log;
    fn outsider(&self) -> Self::Log;
    fn db(&self, n: u128) -> DbRef;
    fn quiet(&self) -> Duration;
    fn key(&self, n: u8) -> [u8; 32];
    fn verifier(&self) -> Arc<dyn logkeeper_contract::next::log::IdentityVerifier>;
}

/// Runs every check.
pub async fn run<H: LogHarness>(harness: &H) {
    create_is_create_only(harness).await;
    head_versions_rise_by_one_per_cas(harness).await;
    wake_append_query_read(harness).await;
    seal_from_a_stale_version_conflicts(harness).await;
    concurrent_seals_one_wins(harness).await;
    park_requires_through_equal_end(harness).await;
    fence_is_seen_by_query(harness).await;
    end_is_terminal(harness).await;
    non_writer_fence_waits_for_silence(harness).await;
    outsiders_are_refused(harness).await;
    masking_survives_parking(harness).await;
    cold_reroots_move_strictly_forward_and_collapse(harness).await;
    a_pool_move_and_fork_use_one_checkpoint(harness).await;
    predecessors_are_walkable(harness).await;
    a_declared_loss_needs_evidence(harness).await;
    fresh_genesis_and_reseal_through_the_api(harness).await;
    handover_checkpoints_verify_before_fencing(harness).await;
    drop_segment_requires_verified_covering_checkpoint(harness).await;
    a_writer_checkpoints_a_cut_in_its_sealed_predecessor(harness).await;
    a_feed_walks_down_to_the_history(harness).await;
    a_witness_is_write_free_signed_and_nonce_bound(harness).await;
}

fn record(bytes: &'static [u8]) -> Record {
    Record::plain(Bytes::from_static(bytes))
}

/// Shared mutable root store implementing [`RootFetch`].
#[derive(Clone, Default)]
struct Roots(Arc<Mutex<Vec<FetchedRoot>>>);

impl Roots {
    fn put(&self, root: FetchedRoot) {
        self.0.lock().unwrap().push(root);
    }

    fn record_head(&self, db: &DbRef, head: &Head) {
        if let Head::Cold {
            root,
            through,
            chain,
            basis,
            ..
        } = head
        {
            self.put(FetchedRoot {
                bytes: root.clone(),
                db: db.clone(),
                through: *through,
                chain: *chain,
                basis: basis.clone(),
            });
        } else if let Head::End {
            root: Some(root),
            end,
            chain,
            basis,
            ..
        } = head
        {
            self.put(FetchedRoot {
                bytes: root.clone(),
                db: db.clone(),
                through: *end,
                chain: *chain,
                basis: basis.clone(),
            });
        }
    }
}

impl RootFetch for Roots {
    fn fetch_root(&self, db: &DbRef, digest: &[u8; 32]) -> Option<FetchedRoot> {
        let guard = self.0.lock().unwrap();
        guard
            .iter()
            .find(|r| r.db == *db && root_digest(&r.bytes) == *digest)
            .or_else(|| guard.iter().find(|r| root_digest(&r.bytes) == *digest))
            .cloned()
    }
}

fn hot(head: &Versioned<Head>) -> SegmentRef {
    match &head.value {
        Head::Hot { genesis, .. } => SegmentRef::new(genesis.clone()),
        other => panic!("expected a hot head, got {other:?}"),
    }
}

pub async fn create_is_create_only<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(100);
    let created = log.create(&db, Bytes::from_static(b"root")).await.unwrap();
    assert!(matches!(
        &created.value,
        Head::Cold {
            through: Lsn(0),
            chain: EMPTY_CHAIN,
            basis: RootBasis::Empty,
            last_masking: Lsn(0),
            ..
        }
    ));
    assert_eq!(log.head(&db).await.unwrap(), Some(created.clone()));
    assert_eq!(
        harness
            .node(2)
            .create(&db, Bytes::from_static(b"other"))
            .await,
        Err(LogError::Exists)
    );
    let unknown = harness.db(101);
    assert_eq!(log.head(&unknown).await.unwrap(), None);
}

pub async fn wake_append_query_read<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(110);
    let cold = log.create(&db, Bytes::from_static(b"r0")).await.unwrap();
    let head = log
        .seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    assert!(head.version > cold.version);
    let segment = hot(&head);
    assert_eq!(segment.genesis.base, Lsn(1));
    assert!(matches!(segment.genesis.predecessor, Predecessor::Empty));
    let app1 = log
        .append(&segment, Lsn(1), vec![record(b"a"), record(b"b")])
        .await
        .unwrap();
    assert_eq!(app1.end, Lsn(2));
    assert_eq!(
        log.append(&segment, Lsn(5), vec![record(b"x")]).await,
        Err(LogError::Gap { accepted: Lsn(2) })
    );
    let app2 = log
        .append(&segment, Lsn(3), vec![record(b"c")])
        .await
        .unwrap();
    assert_eq!(app2.end, Lsn(3));
    assert_ne!(app2.chain, app1.chain);
    let query = log.query(&segment).await.unwrap();
    assert!(!query.fenced);
    assert_eq!(query.target, Lsn(3));
    assert!(query.committed());
    let page = log.read(&segment, Lsn(2), 10).await.unwrap();
    assert_eq!(page.chain, app2.chain);
    assert_eq!(
        page.records
            .iter()
            .map(|(at, r)| (at.0, r.bytes.clone()))
            .collect::<Vec<_>>(),
        vec![(2, Bytes::from_static(b"b")), (3, Bytes::from_static(b"c"))]
    );
    let next = log
        .seal(
            &db,
            head.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let successor = hot(&next);
    assert_eq!(successor.genesis.base, Lsn(4));
    assert!(matches!(
        successor.genesis.predecessor,
        Predecessor::Segment { end: Lsn(3), .. }
    ));
    assert_eq!(
        log.append(&segment, Lsn(4), vec![record(b"late")])
            .await
            .ok(),
        None
    );
    assert_eq!(
        log.append(&successor, Lsn(4), vec![record(b"d")])
            .await
            .map(|a| a.end),
        Ok(Lsn(4))
    );
    let sealed = log.read(&segment, Lsn(1), 10).await.unwrap();
    assert!(sealed.sealed);
    assert_eq!(sealed.committed, Lsn(3));
    assert_eq!(sealed.records.len(), 3);
    assert_eq!(sealed.chain, app2.chain);
}

pub async fn seal_from_a_stale_version_conflicts<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(120);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let woke = log
        .seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    match log
        .seal(
            &db,
            cold.version,
            Next::End {
                root: None,
                successor: None,
                lost: false,
                evidence: None,
                durable: None,
            },
        )
        .await
    {
        Err(LogError::Moved { current }) => assert_eq!(*current, woke),
        other => panic!("stale seal: {other:?}"),
    }
    assert_eq!(
        log.seal(
            &db,
            woke.version,
            Next::Hot {
                writer: harness.key(2),
                checkpoint: None,
            }
        )
        .await,
        Err(LogError::NotWriter)
    );
}

pub async fn concurrent_seals_one_wins<H: LogHarness>(harness: &H) {
    let db = harness.db(130);
    let (a, b) = (harness.node(1), harness.node(2));
    let cold = a.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let (ra, rb) = futures_join(
        a.seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        ),
        b.seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(2),
                checkpoint: None,
            },
        ),
    )
    .await;
    let (winner, winner_log, loser_log, loser_key) = match (&ra, &rb) {
        (Ok(head), Err(LogError::Moved { .. })) => (head.clone(), &a, &b, harness.key(2)),
        (Err(LogError::Moved { .. }), Ok(head)) => (head.clone(), &b, &a, harness.key(1)),
        other => panic!("exactly one seal must win: {other:?}"),
    };
    assert_eq!(a.head(&db).await.unwrap(), Some(winner.clone()));
    let segment = hot(&winner);
    assert_ne!(segment.genesis.writer, loser_key);
    assert_eq!(
        loser_log
            .append(&segment, Lsn(1), vec![record(b"no")])
            .await,
        Err(LogError::NotWriter)
    );
    assert_eq!(
        winner_log
            .append(&segment, Lsn(1), vec![record(b"yes")])
            .await
            .map(|a| a.end),
        Ok(Lsn(1))
    );
}

pub async fn park_requires_through_equal_end<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let roots = Roots::default();
    log.set_root_fetch(Arc::new(roots.clone()));
    let db = harness.db(140);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let head = log
        .seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let segment = hot(&head);
    let app1 = log
        .append(&segment, Lsn(1), vec![record(b"a")])
        .await
        .unwrap();
    let app2 = log
        .append(&segment, Lsn(2), vec![record(b"b")])
        .await
        .unwrap();
    let chain = app2.chain;
    let park = |through| Next::Cold {
        root: Bytes::from_static(b"r1"),
        through: Lsn(through),
        chain,
        leaves: Vec::new(),
        last_masking: Lsn(0),
    };
    assert_eq!(
        log.seal(&db, head.version, park(1)).await,
        Err(LogError::TailBeyondRoot { end: Lsn(2) })
    );
    assert_eq!(log.head(&db).await.unwrap().unwrap().version, head.version);
    assert_eq!(
        log.seal(&db, head.version, park(3)).await,
        Err(LogError::RootBeyondTail { end: Lsn(2) })
    );
    assert_eq!(
        log.seal(
            &db,
            head.version,
            Next::Cold {
                root: Bytes::from_static(b"r1"),
                through: Lsn(2),
                chain: app1.chain,
                leaves: Vec::new(),
                last_masking: Lsn(0),
            },
        )
        .await,
        Err(LogError::ChainMismatch { chain })
    );
    let parked = log.seal(&db, head.version, park(2)).await.unwrap();
    roots.record_head(&db, &parked.value);
    assert!(matches!(
        &parked.value,
        Head::Cold {
            through: Lsn(2),
            chain: c,
            basis: RootBasis::Checkpoint(cp),
            ..
        } if *c == chain && cp.through == Lsn(2)
    ));
    let woke = log
        .seal(
            &db,
            parked.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(hot(&woke).genesis.base, Lsn(3));
    assert!(matches!(
        &hot(&woke).genesis.predecessor,
        Predecessor::Checkpoint(cp) if cp.through == Lsn(2) && cp.chain == chain
    ));
}

pub async fn fence_is_seen_by_query<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(150);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let head = log
        .seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let segment = hot(&head);
    log.append(&segment, Lsn(1), vec![record(b"a")])
        .await
        .unwrap();
    let certificate = log.fence(&segment).await.unwrap();
    assert_eq!(
        certificate
            .check(&segment, &*harness.verifier())
            .map(|(end, _, quorum)| (end, quorum)),
        Ok((Lsn(1), true))
    );
    let query = harness.node(2).query(&segment).await.unwrap();
    assert!(query.fenced);
    assert!(!query.committed());
    assert!(matches!(
        log.append(&segment, Lsn(2), vec![record(b"b")]).await,
        Err(LogError::Fenced) | Err(LogError::Unavailable)
    ));
}

pub async fn end_is_terminal<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(160);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let ended = log
        .seal(
            &db,
            cold.version,
            Next::End {
                root: None,
                successor: None,
                lost: false,
                evidence: None,
                durable: None,
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        ended.value,
        Head::End {
            end: Lsn(0),
            lost: false,
            ..
        }
    ));
    assert_eq!(
        log.seal(
            &db,
            ended.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            }
        )
        .await,
        Err(LogError::Ended)
    );
}

pub async fn non_writer_fence_waits_for_silence<H: LogHarness>(harness: &H) {
    let (writer, other) = (harness.node(1), harness.node(2));
    let db = harness.db(170);
    let cold = writer.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let head = writer
        .seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let segment = hot(&head);
    writer
        .append(&segment, Lsn(1), vec![record(b"a")])
        .await
        .unwrap();
    if harness.quiet() > Duration::from_millis(200) {
        assert!(matches!(
            other
                .seal(
                    &db,
                    head.version,
                    Next::Hot {
                        writer: harness.key(2),
                        checkpoint: None,
                    }
                )
                .await,
            Err(LogError::NotSilent { .. }) | Err(LogError::Unavailable)
        ));
    }
}

pub async fn outsiders_are_refused<H: LogHarness>(harness: &H) {
    let db = harness.db(180);
    assert_eq!(
        harness
            .outsider()
            .create(&db, Bytes::from_static(b"r"))
            .await,
        Err(LogError::NotInScope)
    );
}

pub async fn masking_survives_parking<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let roots = Roots::default();
    log.set_root_fetch(Arc::new(roots.clone()));
    let db = harness.db(190);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let head = log
        .seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let segment = hot(&head);
    let records = vec![
        record(b"a"),
        Record::masking(Bytes::from_static(b"erase")),
        record(b"c"),
    ];
    let app = log.append(&segment, Lsn(1), records.clone()).await.unwrap();
    assert_eq!(log.query(&segment).await.unwrap().last_masking, Lsn(2));
    // Each record reads back with its own masking bit, which the log carries
    // as its sealed bytes' leading byte (bound by the leaf digest) and in the
    // AEAD AAD: readers derive and check it, and open the plaintext.
    let page = log.read(&segment, Lsn(1), 16).await.unwrap();
    assert_eq!(page.chain, app.chain);
    assert_eq!(
        page.records,
        records
            .into_iter()
            .enumerate()
            .map(|(i, r)| (Lsn(1 + i as u64), r))
            .collect::<Vec<_>>()
    );
    let parked = log
        .seal(
            &db,
            head.version,
            Next::Cold {
                root: Bytes::from_static(b"r1"),
                through: Lsn(3),
                chain: app.chain,
                leaves: Vec::new(),
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap();
    roots.record_head(&db, &parked.value);
    assert!(matches!(
        &parked.value,
        Head::Cold {
            last_masking: Lsn(2),
            basis: RootBasis::Checkpoint(cp),
            ..
        } if cp.last_masking == Lsn(2)
    ));
    let woke = log
        .seal(
            &db,
            parked.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(hot(&woke).genesis.masking_base, Lsn(2));
}

pub async fn cold_reroots_move_strictly_forward_and_collapse<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let roots = Roots::default();
    log.set_root_fetch(Arc::new(roots.clone()));
    let db = harness.db(200);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let woke = log
        .seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let app = log
        .append(&hot(&woke), Lsn(1), vec![record(b"a"), record(b"b")])
        .await
        .unwrap();
    let parked_chain = app.chain;
    let parked = log
        .seal(
            &db,
            woke.version,
            Next::Cold {
                root: Bytes::from_static(b"r@2"),
                through: Lsn(2),
                chain: parked_chain,
                leaves: Vec::new(),
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap();
    roots.record_head(&db, &parked.value);
    let folded1 = vec![leaf_digest(&record(b"c"))];
    let reroot = |through, chain, leaves: &Vec<Digest32>| Next::Cold {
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
            Err(LogError::StaleRoot { through: Lsn(2) })
        );
    }
    assert_eq!(
        log.seal(&db, parked.version, reroot(4, chain1, &folded1))
            .await,
        Err(LogError::InvalidBasis),
    );
    assert_eq!(
        log.seal(&db, parked.version, reroot(3, [9; 32], &folded1))
            .await,
        Err(LogError::ChainMismatch { chain: chain1 }),
    );
    let restored1 = log
        .seal(&db, parked.version, reroot(3, chain1, &folded1))
        .await
        .unwrap();
    roots.record_head(&db, &restored1.value);
    match &restored1.value {
        Head::Cold {
            basis: RootBasis::Reroot { prev, leaves },
            ..
        } => {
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
        .unwrap();
    roots.record_head(&db, &restored2.value);
    match &restored2.value {
        Head::Cold {
            basis: RootBasis::Reroot { prev, leaves },
            ..
        } => {
            assert_eq!(prev.through, Lsn(2));
            assert_eq!(leaves, &[folded1[0], folded2[0]]);
        }
        other => panic!("expected collapsed Reroot, got {other:?}"),
    }
    let woke2 = log
        .seal(
            &db,
            restored2.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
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
    let log = harness.node(1);
    let roots = Roots::default();
    log.set_root_fetch(Arc::new(roots.clone()));
    let db = harness.db(210);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let woke = log
        .seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let seg = hot(&woke);
    let app = log
        .append(
            &seg,
            Lsn(1),
            vec![
                Record::masking(Bytes::from_static(b"a")),
                record(b"b"),
                record(b"c"),
            ],
        )
        .await
        .unwrap();
    assert_eq!(app.end, Lsn(3));
    assert!(app.witnessed.acks.len() >= logkeeper_contract::next::log::QUORUM);
    assert!(app.witnessed.lo <= app.witnessed.hi);

    // Flush checkpoint at 3 (Committed) and fork from it before parking.
    let flush_root_bytes = Bytes::from_static(b"flush@3");
    let flush_cp = log
        .checkpoint(&seg, Lsn(3), root_digest(&flush_root_bytes), Lsn(1))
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
        log.adopt(
            &child_db,
            Bytes::from_static(b"fork-root"),
            Lsn(2),
            app.chain,
            RootBasis::Fork {
                parent: Box::new(flush_cp.clone()),
                cap: Lsn(2),
            },
            Lsn(1),
            HeadVersion(0),
        )
        .await,
        Err(LogError::InvalidBasis),
        "fork chain must be fork_chain(parent, cap)"
    );
    assert_eq!(
        log.adopt(
            &child_db,
            Bytes::from_static(b"fork-root"),
            Lsn(2),
            expected_chain,
            RootBasis::Fork {
                parent: Box::new(flush_cp.clone()),
                cap: Lsn(2),
            },
            Lsn(2),
            HeadVersion(0),
        )
        .await,
        Err(LogError::InvalidBasis),
        "fork masking_base must be min(parent.last_masking, cap)"
    );
    // Node without RootFetch fails closed on adopt.
    assert_eq!(
        harness
            .node(2)
            .adopt(
                &child_db,
                Bytes::from_static(b"fork-root"),
                Lsn(2),
                expected_chain,
                RootBasis::Fork {
                    parent: Box::new(flush_cp.clone()),
                    cap: Lsn(2),
                },
                Lsn(1),
                HeadVersion(0),
            )
            .await,
        Err(LogError::RootUnavailable),
    );
    let forked = log
        .adopt(
            &child_db,
            Bytes::from_static(b"fork-root"),
            Lsn(2),
            expected_chain,
            RootBasis::Fork {
                parent: Box::new(flush_cp.clone()),
                cap: Lsn(2),
            },
            Lsn(1),
            HeadVersion(0),
        )
        .await
        .unwrap();
    assert_eq!(forked.version, HeadVersion(1));
    // Wake the fork child: starts at cap + 1 = 3 with masking_base = 1.
    let woke_child = log
        .seal(
            &child_db,
            forked.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(hot(&woke_child).genesis.base, Lsn(3));
    assert_eq!(hot(&woke_child).genesis.masking_base, Lsn(1));

    // Pool move via End with root.
    let moved = log
        .seal(
            &db,
            woke.version,
            Next::End {
                root: Some(Bytes::from_static(b"r@3")),
                successor: None,
                lost: false,
                evidence: None,
                durable: None,
            },
        )
        .await
        .unwrap();
    roots.record_head(&db, &moved.value);
    let moved_version = moved.version;
    let (root, end, chain, basis, last_masking) = match moved.value {
        Head::End {
            root: Some(root),
            end,
            chain,
            basis: basis @ RootBasis::Checkpoint(_),
            last_masking,
            ..
        } => (root, end, chain, basis, last_masking),
        other => panic!("expected End with Checkpoint basis, got {other:?}"),
    };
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
        fence_certificate.replies[0].signature.signature[0] ^= 1;
    }
    let target = harness.db(211);
    assert_eq!(
        log.adopt(
            &target,
            root.clone(),
            end,
            chain,
            forged,
            last_masking,
            moved_version
        )
        .await,
        Err(LogError::InvalidBasis),
        "cp.db != target"
    );
    // Retarget cp.db to target still fails signature because genesis.db != target.
    let mut forged_db = basis.clone();
    if let RootBasis::Checkpoint(ref mut cp) = forged_db {
        cp.db = target.clone();
    }
    assert_eq!(
        log.adopt(
            &target,
            root.clone(),
            end,
            chain,
            forged_db,
            last_masking,
            moved_version
        )
        .await,
        Err(LogError::InvalidBasis),
    );
    // Same database id in another pool would have the same db id; here check `Exists` on db itself.
    assert_eq!(
        log.adopt(
            &db,
            root,
            end,
            chain,
            basis,
            last_masking,
            moved_version
        )
        .await,
        Err(LogError::Exists)
    );
}

pub async fn head_versions_rise_by_one_per_cas<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let roots = Roots::default();
    log.set_root_fetch(Arc::new(roots.clone()));
    let db = harness.db(270);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    assert_eq!(cold.version, HeadVersion(1));
    let woke = log
        .seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(woke.version, HeadVersion(2));
    let app = log
        .append(&hot(&woke), Lsn(1), vec![record(b"a")])
        .await
        .unwrap();
    assert_eq!(log.head(&db).await.unwrap().unwrap().version, HeadVersion(2));
    let park = |through| Next::Cold {
        root: Bytes::from_static(b"r@1"),
        through: Lsn(through),
        chain: app.chain,
        leaves: Vec::new(),
        last_masking: Lsn(0),
    };
    assert!(log.seal(&db, woke.version, park(2)).await.is_err());
    assert!(log.seal(&db, cold.version, park(1)).await.is_err());
    let parked = log.seal(&db, woke.version, park(1)).await.unwrap();
    roots.record_head(&db, &parked.value);
    assert_eq!(parked.version, HeadVersion(3));
    let again = log
        .seal(
            &db,
            parked.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(again.version, HeadVersion(4));
}

pub async fn predecessors_are_walkable<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(220);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let first = log
        .seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let s1 = hot(&first);
    assert_eq!(log.predecessor(&s1).await, Ok(None));
    log.append(&s1, Lsn(1), vec![record(b"a")]).await.unwrap();
    let second = log
        .seal(
            &db,
            first.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let s2 = hot(&second);
    assert_eq!(log.predecessor(&s2).await, Ok(Some(s1)));
}

pub async fn a_declared_loss_needs_evidence<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(230);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let woke = log
        .seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let seg = hot(&woke);
    let members = seg.genesis.members.clone();
    let evidence = |n: usize| LossEvidence {
        keepers: members.iter().take(n).map(|m| m.keeper).collect(),
        statement: Bytes::from_static(b"terminated"),
    };
    let end = |lost, evidence| Next::End {
        root: None,
        successor: None,
        lost,
        evidence,
        durable: None,
    };
    for next in [
        end(true, None),
        end(true, Some(evidence(1))),
        end(false, Some(evidence(2))),
    ] {
        assert_eq!(
            log.seal(&db, woke.version, next).await,
            Err(LogError::UnprovenLoss)
        );
    }
    // A durable checkpoint comes only with a declared loss.
    let fake_cp = Checkpoint::committed(
        &seg,
        seg.genesis.base,
        [1; 32],
        root_digest(b"r"),
        Lsn(0),
        BatchSeal {
            last: seg.genesis.base,
            chain: [1; 32],
            commit: seg.genesis.base,
            signature: Signature([0; 64]),
        },
    );
    assert_eq!(
        log.seal(
            &db,
            woke.version,
            Next::End {
                root: Some(Bytes::from_static(b"r")),
                successor: None,
                lost: false,
                evidence: None,
                durable: Some(fake_cp),
            }
        )
        .await,
        Err(LogError::InvalidBasis)
    );
    // Quorum still reachable -> NotLost.
    assert_eq!(
        log.seal(&db, woke.version, end(true, Some(evidence(2))))
            .await,
        Err(LogError::NotLost)
    );
    assert_eq!(log.head(&db).await.unwrap().unwrap().version, woke.version);
    let failed_over = harness
        .node(2)
        .seal(
            &db,
            woke.version,
            Next::Hot {
                writer: harness.key(2),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        &failed_over.value,
        Head::Hot { genesis, .. } if matches!(genesis.predecessor, Predecessor::Segment { .. })
    ));
}

pub async fn handover_checkpoints_verify_before_fencing<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let roots = Roots::default();
    log.set_root_fetch(Arc::new(roots.clone()));
    let db = harness.db(290);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let head = log
        .seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let seg = hot(&head);
    let app = log
        .append(&seg, Lsn(1), vec![record(b"a"), record(b"b")])
        .await
        .unwrap();
    let root_bytes = Bytes::from_static(b"flush-0");
    let cp = log
        .checkpoint(&seg, Lsn(2), root_digest(&root_bytes), Lsn(0))
        .unwrap();
    // Only a batch end can be checkpointed.
    assert_eq!(
        log.checkpoint(&seg, Lsn(1), root_digest(&root_bytes), Lsn(0)),
        Err(LogError::NotFound)
    );
    // Committed BatchSeal verifies under SignKind::Batch, never SignKind::Checkpoint.
    if let CheckpointEvidence::Committed {
        ref genesis,
        ref batch_seal,
    } = cp.evidence
    {
        let payload = BatchSeal::payload(seg.id, Lsn(2), &app.chain, batch_seal.commit);
        assert!(verify_signature(
            &genesis.segment_key,
            SignKind::Batch,
            &payload,
            &batch_seal.signature.0
        ));
        assert!(!verify_signature(
            &genesis.segment_key,
            SignKind::Checkpoint,
            &payload,
            &batch_seal.signature.0
        ));
    }
    // Before root is fetchable, handover checkpoint refuses RootUnavailable.
    assert_eq!(
        log.reseal(&db, Some(cp.clone())).await,
        Err(LogError::RootUnavailable)
    );
    roots.put(FetchedRoot {
        bytes: root_bytes,
        db: db.clone(),
        through: Lsn(2),
        chain: app.chain,
        basis: RootBasis::Checkpoint(Box::new(cp.clone())),
    });
    // Forged checkpoint (stranger key) refused before fencing.
    let mut forged = cp.clone();
    let stranger = Signer::from_seed(&[0x5a; 32]);
    if let CheckpointEvidence::Committed {
        ref mut batch_seal, ..
    } = forged.evidence
    {
        *batch_seal = BatchSeal::sign_batch(&stranger, seg.id, Lsn(2), app.chain, Lsn(2));
    }
    assert_eq!(
        log.reseal(&db, Some(forged)).await,
        Err(LogError::InvalidBasis)
    );
    // Valid handover checkpoint lands on the successor's Predecessor::Segment.
    let next = log.reseal(&db, Some(cp.clone())).await.unwrap();
    assert!(matches!(
        &hot(&next).genesis.predecessor,
        Predecessor::Segment { checkpoint: Some(c), .. } if **c == cp
    ));
}

pub async fn fresh_genesis_and_reseal_through_the_api<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let roots = Roots::default();
    log.set_root_fetch(Arc::new(roots.clone()));
    let db = harness.db(240);
    assert_eq!(log.fresh(&db).await, Err(LogError::NotFound));
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    assert!(matches!(log.fresh(&db).await, Ok(Fresh::Settled(head)) if head == cold));
    let woke = log
        .seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let s1 = hot(&woke);
    assert_eq!(log.genesis(s1.id, &s1.genesis.members).await, Ok(s1.clone()));
    log.append(&s1, Lsn(1), vec![record(b"a"), record(b"b")])
        .await
        .unwrap();
    match log.fresh(&db).await.unwrap() {
        Fresh::Hot {
            head,
            segment,
            query,
        } => {
            assert_eq!(head, woke);
            assert_eq!(segment, s1);
            assert_eq!(query.target, Lsn(2));
            assert!(query.committed());
        }
        other => panic!("expected hot fresh read, got {other:?}"),
    }
    assert!(!log.needs_reseal(s1.id));
    assert_eq!(
        harness.node(2).reseal(&db, None).await,
        Err(LogError::NotWriter)
    );
    assert_eq!(
        log.fence(&s1).await.map(|c| c.end().map(|(end, _)| end)),
        Ok(Some(Lsn(2)))
    );
    assert_eq!(
        log.append(&s1, Lsn(3), vec![record(b"c")]).await,
        Err(LogError::Fenced)
    );
    assert!(log.needs_reseal(s1.id));
    let resealed = log.reseal(&db, None).await.unwrap();
    let s2 = hot(&resealed);
    assert_eq!(s2.genesis.base, Lsn(3));
    let app = log.append(&s2, Lsn(3), vec![record(b"c")]).await.unwrap();
    assert_eq!(app.end, Lsn(3));
    let parked = log
        .seal(
            &db,
            resealed.version,
            Next::Cold {
                root: Bytes::from_static(b"r3"),
                through: Lsn(3),
                chain: app.chain,
                leaves: Vec::new(),
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap();
    assert!(matches!(log.fresh(&db).await, Ok(Fresh::Settled(head)) if head == parked));
}

/// `drop_segment` requires a verified Checkpoint with `through >= E(S)` on a
/// fenced segment, deletes `K_S`, then asks keepers to drop bytes (`IDEAL.md` §0.1).
pub async fn drop_segment_requires_verified_covering_checkpoint<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let roots = Roots::default();
    log.set_root_fetch(Arc::new(roots.clone()));
    let db = harness.db(250);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let first = log
        .seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let s1 = hot(&first);
    let app1 = log
        .append(&s1, Lsn(1), vec![record(b"a")])
        .await
        .unwrap();
    let app2 = log
        .append(&s1, Lsn(2), vec![record(b"b")])
        .await
        .unwrap();
    let root1_bytes = Bytes::from_static(b"r@1");
    let cp1 = log
        .checkpoint(&s1, Lsn(1), root_digest(&root1_bytes), Lsn(0))
        .unwrap();
    roots.put(FetchedRoot {
        bytes: root1_bytes,
        db: db.clone(),
        through: Lsn(1),
        chain: app1.chain,
        basis: RootBasis::Checkpoint(Box::new(cp1.clone())),
    });

    // Cannot drop while s1 is the active Hot head.
    assert!(matches!(
        log.drop_segment(&s1, &cp1).await,
        Err(LogError::Needed { .. })
    ));

    let second = log
        .seal(
            &db,
            first.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let s2 = hot(&second);
    assert!(log.query(&s1).await.unwrap().fenced);
    // Refused: cp1.through (1) < E(s1) (2).
    assert!(matches!(
        log.drop_segment(&s1, &cp1).await,
        Err(LogError::Needed { through: Lsn(2) })
    ));
    // s1 is still readable because K_S was NOT deleted.
    assert_eq!(log.read(&s1, Lsn(1), 10).await.unwrap().records.len(), 2);

    let app3 = log
        .append(&s2, Lsn(3), vec![record(b"c")])
        .await
        .unwrap();
    let parked = log
        .seal(
            &db,
            second.version,
            Next::Cold {
                root: Bytes::from_static(b"r@3"),
                through: Lsn(3),
                chain: app3.chain,
                leaves: Vec::new(),
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap();
    roots.record_head(&db, &parked.value);
    let cp3 = parked.value.checkpoint().unwrap().clone();
    assert_eq!(cp3.through, Lsn(3));
    assert_ne!(app2.chain, app3.chain);

    // Wrong database checkpoint is refused.
    let mut wrong_db = cp3.clone();
    wrong_db.db = harness.db(999);
    assert_eq!(
        log.drop_segment(&s1, &wrong_db).await,
        Err(LogError::InvalidBasis)
    );

    // Valid covering checkpoint drops s1 and s2 (deleting K_S first).
    assert_eq!(log.drop_segment(&s1, &cp3).await, Ok(()));
    assert_eq!(log.drop_segment(&s2, &cp3).await, Ok(()));
    // Idempotent.
    assert_eq!(log.drop_segment(&s2, &cp3).await, Ok(()));
    // Reading dropped segment fails (key punctured or segment gone).
    assert!(matches!(
        log.read(&s1, Lsn(1), 10).await,
        Err(LogError::Punctured | LogError::NotFound | LogError::Unavailable)
    ));
    let _ = chain_base(s1.id);
}

/// `checkpoint` over a sealed predecessor of the writer's own chain: a cut
/// at `E(S1)` is `Sealed` (the link's quorum fence certificate), a batch end
/// below `E(S1)` is `Committed` (S1's writer seal, this handle wrote S1);
/// both verify, and the one through `E(S1)` drops S1. A position that is not
/// a batch end, or below the chain, is `NotFound`.
pub async fn a_writer_checkpoints_a_cut_in_its_sealed_predecessor<H: LogHarness>(harness: &H) {
    use logkeeper_contract::next::log::CheckpointEvidence;
    let log = harness.node(1);
    let roots = Roots::default();
    log.set_root_fetch(Arc::new(roots.clone()));
    let db = harness.db(252);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let first = log
        .seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let s1 = hot(&first);
    let cut = log.append(&s1, Lsn(1), vec![record(b"a")]).await.unwrap();
    let end = log
        .append(&s1, Lsn(2), vec![record(b"b"), record(b"c")])
        .await
        .unwrap();
    let s2 = hot(&log.reseal(&db, None).await.unwrap());
    let put = |cp: &logkeeper_contract::next::log::Checkpoint, bytes: &'static [u8], chain| {
        roots.put(FetchedRoot {
            bytes: Bytes::from_static(bytes),
            db: db.clone(),
            through: cp.through,
            chain,
            basis: RootBasis::Checkpoint(Box::new(cp.clone())),
        });
    };
    let below = log
        .checkpoint(&s2, Lsn(1), root_digest(b"p@1"), Lsn(0))
        .unwrap();
    assert!(matches!(
        below.evidence,
        CheckpointEvidence::Committed { .. }
    ));
    assert_eq!(below.genesis().id(), s1.id);
    put(&below, b"p@1", cut.chain);
    let at_end = log
        .checkpoint(&s2, Lsn(3), root_digest(b"p@3"), Lsn(0))
        .unwrap();
    assert!(matches!(at_end.evidence, CheckpointEvidence::Sealed { .. }));
    assert_eq!(at_end.genesis().id(), s1.id);
    put(&at_end, b"p@3", end.chain);
    assert_eq!(
        log.checkpoint(&s2, Lsn(2), [0; 32], Lsn(0)),
        Err(LogError::NotFound)
    );
    assert_eq!(
        log.checkpoint(&s2, Lsn(0), [0; 32], Lsn(0)),
        Err(LogError::NotFound)
    );
    assert_eq!(
        log.drop_segment(&s1, &below).await,
        Err(LogError::Needed { through: Lsn(3) })
    );
    // A seal captured at cut time builds the same verifying checkpoint
    // without the writer (`committed_from` over S1's header).
    assert_eq!(log.committed_seal(&s1, Lsn(1)), Err(LogError::NotWriter));
    let s3 = hot(&log.reseal(&db, None).await.unwrap());
    let cut3 = log
        .append(&s3, Lsn(4), vec![record(b"d")])
        .await
        .unwrap();
    log.append(&s3, Lsn(5), vec![record(b"e")]).await.unwrap();
    assert_eq!(log.committed_seal(&s3, Lsn(3)), Err(LogError::NotFound));
    let seal = log.committed_seal(&s3, Lsn(4)).unwrap();
    assert_eq!((seal.last, seal.chain), (Lsn(4), cut3.chain));
    let built = logkeeper_contract::next::log::Checkpoint::committed_from(
        s3.genesis.header(),
        Lsn(4),
        seal.chain,
        root_digest(b"p@4"),
        Lsn(0),
        seal,
    );
    put(&built, b"p@4", cut3.chain);
    assert!(built.verify_evidence(harness.verifier().as_ref()).is_ok());
    assert_eq!(log.drop_segment(&s1, &at_end).await, Ok(()));
}

pub async fn a_feed_walks_down_to_the_history<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let reader = harness.node(2);
    let db = harness.db(260);
    assert_eq!(reader.feed(&db, Lsn(1), 16).await, Err(LogError::NotFound));
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    assert_eq!(
        reader.feed(&db, Lsn(1), 16).await,
        Ok(Feed::Records {
            records: Vec::new(),
            committed: Lsn(0)
        })
    );
    let first = log
        .seal(
            &db,
            cold.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let s1 = hot(&first);
    let app2 = log
        .append(&s1, Lsn(1), vec![record(b"a"), record(b"b")])
        .await
        .unwrap();
    let root2 = Bytes::from_static(b"r2");
    let cp2 = log
        .checkpoint(&s1, Lsn(2), root_digest(&root2), Lsn(0))
        .unwrap();
    let roots = Arc::new(Roots::default());
    log.set_root_fetch(roots.clone());
    // Refused before root is fetchable (checkpoint-gated trim).
    assert_eq!(log.trim(&s1, &cp2).await, Err(LogError::RootUnavailable));
    roots.put(FetchedRoot {
        bytes: root2,
        db: db.clone(),
        through: Lsn(2),
        chain: app2.chain,
        basis: RootBasis::Checkpoint(Box::new(cp2.clone())),
    });
    let second = log.reseal(&db, None).await.unwrap();
    let s2 = hot(&second);
    let app3 = log.append(&s2, Lsn(3), vec![record(b"c")]).await.unwrap();
    let records = |feed: LogResult<Feed>| match feed {
        Ok(Feed::Records { records, .. }) => records,
        other => panic!("expected records, got {other:?}"),
    };
    assert_eq!(
        records(reader.feed(&db, Lsn(1), 16).await),
        vec![(Lsn(1), record(b"a")), (Lsn(2), record(b"b"))]
    );
    assert_eq!(
        records(reader.feed(&db, Lsn(3), 16).await),
        vec![(Lsn(3), record(b"c"))]
    );
    // Wrong-db checkpoint is refused on trim.
    let mut wrong_db = cp2.clone();
    wrong_db.db = harness.db(99);
    assert_eq!(log.trim(&s1, &wrong_db).await, Err(LogError::InvalidBasis));
    // Overflowing `through` (u64::MAX, where through + 1 would overflow) is refused on trim.
    let mut overflow = cp2.clone();
    overflow.through = Lsn(u64::MAX);
    assert_eq!(log.trim(&s1, &overflow).await, Err(LogError::InvalidBasis));
    // Verified checkpoint trims prefix <= 2 (lowest retained position base = 3).
    log.trim(&s1, &cp2).await.unwrap();
    assert_eq!(
        reader.read(&s1, Lsn(2), 16).await,
        Err(LogError::Trimmed { base: Lsn(3) })
    );
    assert_eq!(
        reader.feed(&db, Lsn(1), 16).await,
        Ok(Feed::History { through: Lsn(2) })
    );
    log.seal(
        &db,
        second.version,
        Next::Cold {
            root: Bytes::from_static(b"r3"),
            through: Lsn(3),
            chain: app3.chain,
            leaves: Vec::new(),
            last_masking: Lsn(0),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        reader.feed(&db, Lsn(2), 16).await,
        Ok(Feed::History { through: Lsn(3) })
    );
}

/// `witness`: keeper-witnessed time with no database, no segment and no
/// write; every answer is a keeper's signature over `(cell, keeper, zone,
/// at_us, nonce)`, a quorum of zones is needed, a replay under another
/// nonce or cell fails, and a scope of another cell is refused.
pub async fn a_witness_is_write_free_signed_and_nonce_bound<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(300);
    let scope = Scope {
        cell: db.cell.clone(),
        pool: db.pool.clone(),
    };
    let nonce = [0x5a; 32];
    let verifier = harness.verifier();
    let witnessed = log.witness(&scope, nonce).await.unwrap();
    let time = &witnessed.time;
    assert!(0 < time.lo && time.lo <= time.hi);
    assert_eq!(time.acks.len(), witnessed.answers.len());
    assert!(Witnessed::zones(&witnessed.answers) >= QUORUM);
    assert_eq!(
        witnessed.check(&scope.cell, &nonce, verifier.as_ref()),
        Ok(time.clone())
    );
    // Nothing was written: the database still has no head.
    assert_eq!(log.head(&db).await, Ok(None));

    // A replay under another nonce, or for another cell, does not verify.
    let other = logkeeper_contract::next::CellId::new("another-cell").unwrap();
    assert!(witnessed.answers.iter().all(|a| {
        a.verifies(&scope.cell, &nonce, verifier.as_ref())
            && !a.verifies(&scope.cell, &[0xa5; 32], verifier.as_ref())
            && !a.verifies(&other, &nonce, verifier.as_ref())
    }));
    assert_eq!(
        witnessed.check(&scope.cell, &[0xa5; 32], verifier.as_ref()),
        Err(LogError::Corrupted)
    );
    // A stated time that is not the answers' is refused.
    let mut moved = witnessed.clone();
    moved.time.hi += 1;
    assert_eq!(
        moved.check(&scope.cell, &nonce, verifier.as_ref()),
        Err(LogError::Corrupted)
    );
    // An answer's clock is bound by its signature.
    let mut forged = witnessed.clone();
    forged.answers[0].at_us += 1;
    let forged = Witnessed::of(forged.answers);
    assert_eq!(
        forged.check(&scope.cell, &nonce, verifier.as_ref()),
        Err(LogError::Corrupted)
    );
    // One zone is not a quorum.
    let one = Witnessed::of(witnessed.answers[..1].to_vec());
    assert_eq!(
        one.check(&scope.cell, &nonce, verifier.as_ref()),
        Err(LogError::Unavailable)
    );
    // A duplicated keeper is refused.
    let mut twice = witnessed.answers.clone();
    twice.push(twice[0].clone());
    assert_eq!(
        Witnessed::of(twice).check(&scope.cell, &nonce, verifier.as_ref()),
        Err(LogError::Corrupted)
    );

    // Any pool of the cell may ask; another cell is refused.
    let elsewhere = harness.outsider().witness(&scope, nonce).await.unwrap();
    assert!(elsewhere.check(&scope.cell, &nonce, verifier.as_ref()).is_ok());
    let foreign = Scope {
        cell: other,
        pool: scope.pool.clone(),
    };
    assert_eq!(
        log.witness(&foreign, nonce).await,
        Err(LogError::NotInScope)
    );
}

async fn futures_join<A: std::future::Future, B: std::future::Future>(
    a: A,
    b: B,
) -> (A::Output, B::Output) {
    let mut a = std::pin::pin!(a);
    let mut b = std::pin::pin!(b);
    let (mut ra, mut rb) = (None, None);
    std::future::poll_fn(|cx| {
        if ra.is_none()
            && let std::task::Poll::Ready(v) = a.as_mut().poll(cx)
        {
            ra = Some(v);
        }
        if rb.is_none()
            && let std::task::Poll::Ready(v) = b.as_mut().poll(cx)
        {
            rb = Some(v);
        }
        if ra.is_some() && rb.is_some() {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    (
        ra.expect("polled to completion"),
        rb.expect("polled to completion"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use logkeeper_contract::next::log::DbId;
    use crate::MemoryLog;
    use logkeeper_contract::next::{CellId, NodeId, PoolId};

    struct Reference {
        world: Arc<Mutex<crate::MemoryLogWorld>>,
    }

    impl LogHarness for Reference {
        type Log = MemoryLog;
        fn node(&self, n: u8) -> MemoryLog {
            MemoryLog::handle(
                &self.world,
                self.key(n),
                NodeId(u128::from(n)),
                CellId::new("cell").unwrap(),
                PoolId::new("pool").unwrap(),
            )
        }
        fn outsider(&self) -> MemoryLog {
            MemoryLog::handle(
                &self.world,
                [0xee; 32],
                NodeId(99),
                CellId::new("cell").unwrap(),
                PoolId::new("elsewhere").unwrap(),
            )
        }
        fn db(&self, n: u128) -> DbRef {
            DbRef {
                cell: CellId::new("cell").unwrap(),
                pool: PoolId::new("pool").unwrap(),
                db: DbId(n),
            }
        }
        fn quiet(&self) -> Duration {
            Duration::from_secs(60)
        }
        fn key(&self, n: u8) -> [u8; 32] {
            [n; 32]
        }
        fn verifier(&self) -> Arc<dyn logkeeper_contract::next::log::IdentityVerifier> {
            self.world.lock().unwrap().identities()
        }
    }

    #[test]
    fn the_reference_log_conforms() {
        crate::test_support::block_on(run(&Reference {
            world: MemoryLog::world(Duration::from_secs(60)),
        }));
    }
}
