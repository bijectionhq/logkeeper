//! Conformance for the log contract (`logkeeper_contract::log`, `IDEAL.md` §0).
//!
//! Every check runs against a [`LogHarness`]: a source of handles that act
//! as distinct node keys of one `{cell, pool}`, plus one handle outside it.
//! Logkeeper runs the suite over its `Log` on in-process keepers; the
//! contract runs it over `MemoryLog`. A handle implements the role traits
//! `Heads`, `Reads`, `Maintenance` and `Clock`; every append goes through
//! the `Writer` a `Next::Hot` seal returned (API-v1 §2.2).

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;

use logkeeper_contract::{
    BatchSeal, CheckpointEvidence, DbId, DbRef, Digest32, EndCause, Ending, Feed, FetchedRoot,
    Fresh, Head, Heads, HeadVersion, Lsn, Maintenance, Next, Predecessor, ReadResult, Reads,
    Record, Refusal, RootBasis, Signer, SignKind, WriteError, chain_base, chain_fold_leaves,
    fork_chain, leaf_digest, root_digest, verify_signature,
};

use support::{Roots, hot, hot_seal, hot_with, kept, record, resealed, terminal};

mod heads;
mod support;
mod terminal;
mod witness;

pub use support::LogHarness;

/// Runs every check.
pub async fn run<H: LogHarness>(harness: &H) {
    heads::create_is_create_only(harness).await;
    heads::head_versions_rise_by_one_per_cas(harness).await;
    wake_append_query_read(harness).await;
    heads::seal_from_a_stale_version_conflicts(harness).await;
    heads::concurrent_seals_one_wins(harness).await;
    park_requires_through_equal_end(harness).await;
    fence_is_seen_by_query(harness).await;
    terminal::end_is_terminal(harness).await;
    non_writer_fence_waits_for_silence(harness).await;
    heads::outsiders_are_refused(harness).await;
    masking_survives_parking(harness).await;
    cold_reroots_move_strictly_forward_and_collapse(harness).await;
    a_pool_move_and_fork_use_one_checkpoint(harness).await;
    predecessors_are_walkable(harness).await;
    heads::a_declared_loss_needs_evidence(harness).await;
    fresh_genesis_and_reseal_through_the_api(harness).await;
    handover_checkpoints_verify_before_fencing(harness).await;
    drop_segment_requires_verified_covering_checkpoint(harness).await;
    a_writer_checkpoints_a_cut_in_its_sealed_predecessor(harness).await;
    a_feed_walks_down_to_the_history(harness).await;
    witness::a_witness_is_write_free_signed_and_nonce_bound(harness).await;
    terminal::a_terminal_seal_from_hot_records_the_final_cut(harness).await;
    terminal::a_terminal_seal_from_cold_records_the_parked_cut(harness).await;
    terminal::a_terminal_seal_with_another_end_is_refused_end_mismatch(harness).await;
    terminal::a_wake_of_a_terminal_head_is_refused_ended(harness).await;
    terminal::a_terminal_seal_disposes_of_nothing(harness).await;
    terminal::a_terminal_memo_over_the_limit_is_too_large(harness).await;
    a_move_from_hot_needs_a_checkpoint_at_the_end(harness).await;
    park_with_another_chain_is_a_chain_mismatch(harness).await;
    a_handover_whose_root_does_not_fetch_is_refused_before_fencing(harness).await;
    reads_and_feeds_answer_at_the_final_cut(harness).await;
    heads::seal_of_an_absent_head_writes_nothing(harness).await;
}

pub async fn wake_append_query_read<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(110);
    let cold = log.create(&db, Bytes::from_static(b"r0")).await.unwrap();
    let (head, head_w) = hot_seal(&log, &db, cold.version).await;
    assert!(head.version > cold.version);
    let segment = hot(&head);
    assert_eq!(segment.genesis.base, Lsn(1));
    assert!(matches!(segment.genesis.predecessor, Predecessor::Empty));
    let app1 = head_w
        .append(Lsn(1), vec![record(b"a"), record(b"b")])
        .await
        .unwrap();
    assert_eq!(app1.end, Lsn(2));
    assert_eq!(
        head_w.append(Lsn(5), vec![record(b"x")]).await,
        Err(WriteError::Definite(Refusal::Gap { accepted: Lsn(2) }))
    );
    let app2 = head_w
        .append(Lsn(3), vec![record(b"c")])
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
    let (next, next_w) = hot_seal(&log, &db, head.version).await;
    let successor = hot(&next);
    assert_eq!(successor.genesis.base, Lsn(4));
    assert!(matches!(
        successor.genesis.predecessor,
        Predecessor::Segment { end: Lsn(3), .. }
    ));
    assert_eq!(
        head_w.append(Lsn(4), vec![record(b"late")])
            .await
            .ok(),
        None
    );
    assert_eq!(
        next_w.append(Lsn(4), vec![record(b"d")])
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

pub async fn park_requires_through_equal_end<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let db = harness.db(140);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let (head, head_w) = hot_seal(&log, &db, cold.version).await;
    let segment = hot(&head);
    assert_eq!(head_w.segment(), &segment);
    let app1 = head_w
        .append(Lsn(1), vec![record(b"a")])
        .await
        .unwrap();
    let app2 = head_w
        .append(Lsn(2), vec![record(b"b")])
        .await
        .unwrap();
    let chain = app2.chain;
    let park = |through| Next::Park {
        root: Bytes::from_static(b"r1"),
        through: Lsn(through),
        chain,
        last_masking: Lsn(0),
    };
    assert_eq!(
        log.seal(&db, head.version, park(1)).await,
        Err(WriteError::Definite(Refusal::TailBeyondRoot { end: Lsn(2) }))
    );
    assert_eq!(log.head(&db).await.unwrap().unwrap().version, head.version);
    assert_eq!(
        log.seal(&db, head.version, park(3)).await,
        Err(WriteError::Definite(Refusal::RootBeyondTail { end: Lsn(2) }))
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
    let parked = log.seal(&db, head.version, park(2)).await.unwrap().into_head();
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
    let (woke, _woke_w) = hot_seal(&log, &db, parked.version).await;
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
    let (head, head_w) = hot_seal(&log, &db, cold.version).await;
    let segment = hot(&head);
    head_w
        .append(Lsn(1), vec![record(b"a")])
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
        head_w.append(Lsn(2), vec![record(b"b")]).await,
        Err(WriteError::Definite(Refusal::Fenced)) | Err(WriteError::Unknown(_))
    ));
}

pub async fn non_writer_fence_waits_for_silence<H: LogHarness>(harness: &H) {
    let (writer, other) = (harness.node(1), harness.node(2));
    let db = harness.db(170);
    let cold = writer.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let (head, head_w) = hot_seal(&writer, &db, cold.version).await;
    assert_eq!(head_w.segment(), &hot(&head));
    head_w
        .append(Lsn(1), vec![record(b"a")])
        .await
        .unwrap();
    if harness.quiet() > Duration::from_millis(200) {
        let refused = other
            .seal(
                &db,
                head.version,
                Next::Hot {
                    checkpoint: None,
                },
            )
            .await;
        assert!(matches!(
            refused,
            Err(WriteError::Definite(Refusal::NotSilent { .. })) | Err(WriteError::Unknown(_))
        ));
        // Class D (API-v1 §5.1): the head did not move.
        assert_eq!(log_version(&writer, &db).await, head.version);
        // A definite `NotSilent` fenced nothing: the writer appends on.
        if matches!(refused, Err(WriteError::Definite(Refusal::NotSilent { .. }))) {
            assert_eq!(
                head_w
                    .append(Lsn(2), vec![record(b"b")])
                    .await
                    .map(|a| a.end),
                Ok(Lsn(2))
            );
        }
    }
}

async fn log_version<L: Reads + ?Sized>(log: &L, db: &DbRef) -> HeadVersion {
    log.head(db).await.unwrap().unwrap().version
}

pub async fn masking_survives_parking<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let db = harness.db(190);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let (head, head_w) = hot_seal(&log, &db, cold.version).await;
    let segment = hot(&head);
    let records = vec![
        record(b"a"),
        Record::masking(Bytes::from_static(b"erase")),
        record(b"c"),
    ];
    let app = head_w.append(Lsn(1), records.clone()).await.unwrap();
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
            Next::Park {
                root: Bytes::from_static(b"r1"),
                through: Lsn(3),
                chain: app.chain,
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap()
        .into_head();
    roots.record_head(&db, &parked.value);
    assert!(matches!(
        &parked.value,
        Head::Cold {
            last_masking: Lsn(2),
            basis: RootBasis::Checkpoint(cp),
            ..
        } if cp.last_masking == Lsn(2)
    ));
    let (woke, _woke_w) = hot_seal(&log, &db, parked.version).await;
    assert_eq!(hot(&woke).genesis.masking_base, Lsn(2));
}

pub async fn cold_reroots_move_strictly_forward_and_collapse<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let db = harness.db(200);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let (woke, woke_w) = hot_seal(&log, &db, cold.version).await;
    let app = woke_w
        .append(Lsn(1), vec![record(b"a"), record(b"b")])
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
        Err(WriteError::Definite(Refusal::ChainMismatch { chain: chain1 })),
    );
    let restored1 = log
        .seal(&db, parked.version, reroot(3, chain1, &folded1))
        .await
        .unwrap()
        .into_head();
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
        .unwrap()
        .into_head();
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
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let (woke, woke_w) = hot_seal(&log, &db, cold.version).await;
    assert_eq!(woke_w.segment(), &hot(&woke));
    let app = woke_w
        .append(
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
        Err(WriteError::Definite(Refusal::InvalidBasis)),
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
        Err(WriteError::Definite(Refusal::InvalidBasis)),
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
        Err(WriteError::Definite(Refusal::RootUnavailable)),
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
            cause: EndCause::Moved { to },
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
        fence_certificate.replies[0].signature.signature[0] ^= 1;
    }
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
        Err(WriteError::Definite(Refusal::InvalidBasis)),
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
        Err(WriteError::Definite(Refusal::InvalidBasis)),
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
        Err(WriteError::Definite(Refusal::Exists))
    );
}

pub async fn predecessors_are_walkable<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(220);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let (first, first_w) = hot_seal(&log, &db, cold.version).await;
    let s1 = hot(&first);
    assert_eq!(log.predecessor(&s1).await, Ok(None));
    first_w.append(Lsn(1), vec![record(b"a")]).await.unwrap();
    let (second, _second_w) = hot_seal(&log, &db, first.version).await;
    let s2 = hot(&second);
    assert_eq!(log.predecessor(&s2).await, Ok(Some(s1)));
}

pub async fn handover_checkpoints_verify_before_fencing<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let db = harness.db(290);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let (head, head_w) = hot_seal(&log, &db, cold.version).await;
    let seg = hot(&head);
    let app = head_w
        .append(Lsn(1), vec![record(b"a"), record(b"b")])
        .await
        .unwrap();
    let root_bytes = Bytes::from_static(b"flush-0");
    let cp = head_w
        .checkpoint(Lsn(2), root_digest(&root_bytes), Lsn(0))
        .unwrap();
    // Only a batch end can be checkpointed.
    assert_eq!(
        head_w.checkpoint(Lsn(1), root_digest(&root_bytes), Lsn(0)),
        Err(Refusal::NotFound)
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
    // Before root is fetchable, handover checkpoint refuses RootUnavailable,
    // before any fence: the writer comes back.
    let (error, head_w) = kept(head_w.reseal(Some(cp.clone())).await);
    assert_eq!(error, WriteError::Definite(Refusal::RootUnavailable));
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
    let (error, head_w) = kept(head_w.reseal(Some(forged)).await);
    assert_eq!(error, WriteError::Definite(Refusal::InvalidBasis));
    assert_eq!(log.head(&db).await.unwrap(), Some(head.clone()));
    // Valid handover checkpoint lands on the successor's Predecessor::Segment.
    let next_w = resealed(head_w.reseal(Some(cp.clone())).await);
    let next = log.head(&db).await.unwrap().unwrap();
    assert_eq!(next_w.segment(), &hot(&next));
    assert!(matches!(
        &hot(&next).genesis.predecessor,
        Predecessor::Segment { checkpoint: Some(c), .. } if **c == cp
    ));
}

pub async fn fresh_genesis_and_reseal_through_the_api<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let db = harness.db(240);
    assert_eq!(log.fresh(&db).await, Err(Refusal::NotFound));
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    assert!(matches!(log.fresh(&db).await, Ok(Fresh::Settled(head)) if head == cold));
    let (woke, woke_w) = hot_seal(&log, &db, cold.version).await;
    let s1 = hot(&woke);
    assert_eq!(log.genesis(s1.id, &s1.genesis.members).await, Ok(s1.clone()));
    woke_w
        .append(Lsn(1), vec![record(b"a"), record(b"b")])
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
    assert!(!woke_w.needs_reseal());
    // Another node gets a writer only by sealing, and not from a stale version.
    assert!(matches!(
        harness
            .node(2)
            .seal(&db, cold.version, Next::Hot { checkpoint: None })
            .await,
        Err(WriteError::Definite(Refusal::HeadMoved { .. }))
    ));
    assert_eq!(
        log.fence(&s1).await.map(|c| c.end().map(|(end, _)| end)),
        Ok(Some(Lsn(2)))
    );
    assert_eq!(
        woke_w.append(Lsn(3), vec![record(b"c")]).await,
        Err(WriteError::Definite(Refusal::Fenced))
    );
    assert!(woke_w.needs_reseal());
    let next_w = resealed(woke_w.reseal(None).await);
    let resealed = log.head(&db).await.unwrap().unwrap();
    let s2 = hot(&resealed);
    assert_eq!(next_w.segment(), &s2);
    assert_eq!(s2.genesis.base, Lsn(3));
    let app = next_w.append(Lsn(3), vec![record(b"c")]).await.unwrap();
    assert_eq!(app.end, Lsn(3));
    let parked = log
        .seal(
            &db,
            resealed.version,
            Next::Park {
                root: Bytes::from_static(b"r3"),
                through: Lsn(3),
                chain: app.chain,
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap()
        .into_head();
    assert!(matches!(log.fresh(&db).await, Ok(Fresh::Settled(head)) if head == parked));
}

/// `drop_segment` requires a verified Checkpoint with `through >= E(S)` on a
/// fenced segment, deletes `K_S`, then asks keepers to drop bytes (`IDEAL.md` §0.1).
pub async fn drop_segment_requires_verified_covering_checkpoint<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let db = harness.db(250);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let (first, first_w) = hot_seal(&log, &db, cold.version).await;
    let s1 = hot(&first);
    let app1 = first_w
        .append(Lsn(1), vec![record(b"a")])
        .await
        .unwrap();
    let app2 = first_w
        .append(Lsn(2), vec![record(b"b")])
        .await
        .unwrap();
    let root1_bytes = Bytes::from_static(b"r@1");
    let cp1 = first_w
        .checkpoint(Lsn(1), root_digest(&root1_bytes), Lsn(0))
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
        Err(WriteError::Definite(Refusal::Needed { .. }))
    ));

    let (second, second_w) = hot_seal(&log, &db, first.version).await;
    let s2 = hot(&second);
    assert!(log.query(&s1).await.unwrap().fenced);
    // Refused: cp1.through (1) < E(s1) (2).
    assert!(matches!(
        log.drop_segment(&s1, &cp1).await,
        Err(WriteError::Definite(Refusal::Needed { through: Lsn(2) }))
    ));
    // s1 is still readable because K_S was NOT deleted.
    assert_eq!(log.read(&s1, Lsn(1), 10).await.unwrap().records.len(), 2);

    let app3 = second_w
        .append(Lsn(3), vec![record(b"c")])
        .await
        .unwrap();
    let parked = log
        .seal(
            &db,
            second.version,
            Next::Park {
                root: Bytes::from_static(b"r@3"),
                through: Lsn(3),
                chain: app3.chain,
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap()
        .into_head();
    roots.record_head(&db, &parked.value);
    let cp3 = parked.value.checkpoint().unwrap().clone();
    assert_eq!(cp3.through, Lsn(3));
    assert_ne!(app2.chain, app3.chain);

    // Wrong database checkpoint is refused.
    let mut wrong_db = cp3.clone();
    wrong_db.db = harness.db(999);
    assert_eq!(
        log.drop_segment(&s1, &wrong_db).await,
        Err(WriteError::Definite(Refusal::InvalidBasis))
    );

    // Valid covering checkpoint drops s1 and s2 (deleting K_S first).
    assert_eq!(log.drop_segment(&s1, &cp3).await, Ok(()));
    assert_eq!(log.drop_segment(&s2, &cp3).await, Ok(()));
    // Idempotent.
    assert_eq!(log.drop_segment(&s2, &cp3).await, Ok(()));
    // Reading dropped segment fails (key punctured or segment gone).
    assert!(matches!(
        log.read(&s1, Lsn(1), 10).await,
        Err(Refusal::Punctured | Refusal::NotFound | Refusal::Unreachable)
    ));
    let _ = chain_base(s1.id);
}

/// `checkpoint` over a sealed predecessor of the writer's own chain: a cut
/// at `E(S1)` is `Sealed` (the link's quorum fence certificate), a batch end
/// below `E(S1)` is `Committed` (S1's writer seal, this handle wrote S1);
/// both verify, and the one through `E(S1)` drops S1. A position that is not
/// a batch end, or below the chain, is `NotFound`.
pub async fn a_writer_checkpoints_a_cut_in_its_sealed_predecessor<H: LogHarness>(harness: &H) {
    use logkeeper_contract::CheckpointEvidence;
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let db = harness.db(252);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let (first, first_w) = hot_seal(&log, &db, cold.version).await;
    let s1 = hot(&first);
    let cut = first_w.append(Lsn(1), vec![record(b"a")]).await.unwrap();
    let end = first_w
        .append(Lsn(2), vec![record(b"b"), record(b"c")])
        .await
        .unwrap();
    // The self-seal consumes S1's writer; S2's writer remembers S1.
    let second_w = resealed(first_w.reseal(None).await);
    let s2 = second_w.segment().clone();
    assert_eq!(log.head(&db).await.unwrap().map(|h| hot(&h)), Some(s2.clone()));
    let put = |cp: &logkeeper_contract::Checkpoint, bytes: &'static [u8], chain| {
        roots.put(FetchedRoot {
            bytes: Bytes::from_static(bytes),
            db: db.clone(),
            through: cp.through,
            chain,
            basis: RootBasis::Checkpoint(Box::new(cp.clone())),
        });
    };
    let below = second_w
        .checkpoint(Lsn(1), root_digest(b"p@1"), Lsn(0))
        .unwrap();
    assert!(matches!(
        below.evidence,
        CheckpointEvidence::Committed { .. }
    ));
    assert_eq!(below.genesis().id(), s1.id);
    put(&below, b"p@1", cut.chain);
    let at_end = second_w
        .checkpoint(Lsn(3), root_digest(b"p@3"), Lsn(0))
        .unwrap();
    assert!(matches!(at_end.evidence, CheckpointEvidence::Sealed { .. }));
    assert_eq!(at_end.genesis().id(), s1.id);
    put(&at_end, b"p@3", end.chain);
    assert_eq!(
        second_w.checkpoint(Lsn(2), [0; 32], Lsn(0)),
        Err(Refusal::NotFound)
    );
    assert_eq!(
        second_w.checkpoint(Lsn(0), [0; 32], Lsn(0)),
        Err(Refusal::NotFound)
    );
    assert_eq!(
        log.drop_segment(&s1, &below).await,
        Err(WriteError::Definite(Refusal::Needed { through: Lsn(3) }))
    );
    // A seal captured at cut time builds the same verifying checkpoint
    // without the writer (`committed_from` over S1's header).
    // (S1 has no writer any more: its seal can only have been captured.)
    let third_w = resealed(second_w.reseal(None).await);
    let s3 = third_w.segment().clone();
    let cut3 = third_w
        .append(Lsn(4), vec![record(b"d")])
        .await
        .unwrap();
    third_w.append(Lsn(5), vec![record(b"e")]).await.unwrap();
    assert_eq!(third_w.committed_seal(Lsn(3)), Err(Refusal::NotFound));
    let seal = third_w.committed_seal(Lsn(4)).unwrap();
    assert_eq!((seal.last, seal.chain), (Lsn(4), cut3.chain));
    let built = logkeeper_contract::Checkpoint::committed_from(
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
    let roots = Arc::new(Roots::default());
    let log = harness.node_with(1, roots.clone());
    let reader = harness.node(2);
    let db = harness.db(260);
    assert_eq!(reader.feed(&db, Lsn(1), 16).await, Err(Refusal::NotFound));
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    assert_eq!(
        reader.feed(&db, Lsn(1), 16).await,
        Ok(Feed::Records {
            records: Vec::new(),
            committed: Lsn(0)
        })
    );
    let (first, first_w) = hot_seal(&log, &db, cold.version).await;
    let s1 = hot(&first);
    let app2 = first_w
        .append(Lsn(1), vec![record(b"a"), record(b"b")])
        .await
        .unwrap();
    let root2 = Bytes::from_static(b"r2");
    let cp2 = first_w
        .checkpoint(Lsn(2), root_digest(&root2), Lsn(0))
        .unwrap();
    // Refused before root is fetchable (checkpoint-gated trim).
    assert_eq!(log.trim(&s1, &cp2).await, Err(WriteError::Definite(Refusal::RootUnavailable)));
    roots.put(FetchedRoot {
        bytes: root2,
        db: db.clone(),
        through: Lsn(2),
        chain: app2.chain,
        basis: RootBasis::Checkpoint(Box::new(cp2.clone())),
    });
    let second_w = resealed(first_w.reseal(None).await);
    let second = log.head(&db).await.unwrap().unwrap();
    let s2 = hot(&second);
    assert_eq!(second_w.segment(), &s2);
    let app3 = second_w.append(Lsn(3), vec![record(b"c")]).await.unwrap();
    let records = |feed: ReadResult<Feed>| match feed {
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
    assert_eq!(log.trim(&s1, &wrong_db).await, Err(WriteError::Definite(Refusal::InvalidBasis)));
    // Overflowing `through` (u64::MAX, where through + 1 would overflow) is refused on trim.
    let mut overflow = cp2.clone();
    overflow.through = Lsn(u64::MAX);
    assert_eq!(log.trim(&s1, &overflow).await, Err(WriteError::Definite(Refusal::InvalidBasis)));
    // Verified checkpoint trims prefix <= 2 (lowest retained position base = 3).
    log.trim(&s1, &cp2).await.unwrap();
    assert_eq!(
        reader.read(&s1, Lsn(2), 16).await,
        Err(Refusal::Trimmed { base: Lsn(3) })
    );
    assert_eq!(
        reader.feed(&db, Lsn(1), 16).await,
        Ok(Feed::History { through: Lsn(2) })
    );
    log.seal(
        &db,
        second.version,
        Next::Park {
            root: Bytes::from_static(b"r3"),
            through: Lsn(3),
            chain: app3.chain,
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
    let app2 = writer.append(Lsn(2), vec![record(b"b")]).await.unwrap();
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
        Err(WriteError::Definite(Refusal::TailBeyondRoot { end: Lsn(2) }))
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
        Err(WriteError::Definite(Refusal::ChainMismatch { chain: app.chain }))
    );
    assert_eq!(log.head(&db).await.unwrap(), Some(woke));
}

/// `RootUnavailable`, class D: a handover checkpoint whose root does not
/// fetch is refused before any fence: the head is unchanged, the segment is
/// not fenced and the writer keeps appending.
pub async fn a_handover_whose_root_does_not_fetch_is_refused_before_fencing<H: LogHarness>(harness: &H) {
    let log = harness.node_with(1, Arc::new(Roots::default()));
    let db = harness.db(310);
    let (woke, writer, segment, _) = hot_with(&log, &db, vec![record(b"a")]).await;
    let cp = writer
        .checkpoint(Lsn(1), root_digest(b"never-flushed"), Lsn(0))
        .unwrap();
    assert_eq!(
        log.seal(&db, woke.version, Next::Hot { checkpoint: Some(cp.clone()) })
            .await,
        Err(WriteError::Definite(Refusal::RootUnavailable))
    );
    // The handover through the writer is refused the same way, before any
    // fence, and hands the writer back.
    let (error, writer) = kept(writer.reseal(Some(cp)).await);
    assert_eq!(error, WriteError::Definite(Refusal::RootUnavailable));
    assert_eq!(log.head(&db).await.unwrap(), Some(woke));
    assert!(!log.query(&segment).await.unwrap().fenced);
    assert_eq!(
        writer.append(Lsn(2), vec![record(b"b")])
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
}

/// TM4 (API-v1 §4.4): after a terminal seal from Hot, reads, fresh reads and
/// feeds keep answering at the final cut `end`, from any node: the feed walks
/// down from `last`, the fenced final segment, through its predecessors, and
/// never returns a record above `end`. A terminal end from Cold feeds history.
pub async fn reads_and_feeds_answer_at_the_final_cut<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(311);
    let (woke, first_w, first, _) = hot_with(&log, &db, vec![record(b"a"), record(b"b")]).await;
    let last_w = resealed(first_w.reseal(None).await);
    let resealed = log.head(&db).await.unwrap().unwrap();
    assert_eq!(resealed.version, HeadVersion(woke.version.0 + 1));
    let last = hot(&resealed);
    assert_eq!(last_w.segment(), &last);
    assert_eq!(last.genesis.base, Lsn(3));
    last_w.append(Lsn(3), vec![record(b"c")]).await.unwrap();
    let ended = log.seal(&db, resealed.version, terminal(3, b"")).await.unwrap().into_head();
    let rec = |at: u64, bytes: &'static [u8]| (Lsn(at), record(bytes));
    for reader in [harness.node(1), harness.node(2)] {
        assert!(matches!(reader.fresh(&db).await, Ok(Fresh::Settled(head)) if head == ended));
        assert_eq!(
            reader.feed(&db, Lsn(1), 16).await,
            Ok(Feed::Records {
                records: vec![rec(1, b"a"), rec(2, b"b")],
                committed: Lsn(2),
            })
        );
        assert_eq!(
            reader.feed(&db, Lsn(3), 16).await,
            Ok(Feed::Records {
                records: vec![rec(3, b"c")],
                committed: Lsn(3),
            })
        );
        assert_eq!(
            reader.feed(&db, Lsn(4), 16).await,
            Ok(Feed::Records {
                records: Vec::new(),
                committed: Lsn(3),
            })
        );
        let page = reader.read(&last, Lsn(1), 16).await.unwrap();
        assert_eq!(page.records, vec![rec(3, b"c")]);
        assert_eq!((page.committed, page.sealed), (Lsn(3), true));
        let page = reader.read(&first, Lsn(1), 16).await.unwrap();
        assert_eq!(page.records, vec![rec(1, b"a"), rec(2, b"b")]);
        assert_eq!((page.committed, page.sealed), (Lsn(2), true));
        assert_eq!(reader.predecessor(&last).await, Ok(Some(first.clone())));
    }

    // From Cold: no final segment, so a feed below the end is history.
    let cold_db = harness.db(312);
    let cold = log.create(&cold_db, Bytes::from_static(b"r")).await.unwrap();
    let ended = log.seal(&cold_db, cold.version, terminal(0, b"")).await.unwrap().into_head();
    assert!(matches!(
        ended.value,
        Head::End { cause: EndCause::Terminal { last: None, .. }, .. }
    ));
    assert_eq!(
        log.feed(&cold_db, Lsn(0), 16).await,
        Ok(Feed::History { through: Lsn(0) })
    );
    assert_eq!(
        log.feed(&cold_db, Lsn(1), 16).await,
        Ok(Feed::Records {
            records: Vec::new(),
            committed: Lsn(0),
        })
    );
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use logkeeper_contract::{CellId, DbId, DbRef, NoRoots, NodeId, PoolId, RootFetch};

    use super::{LogHarness, run};
    use crate::MemoryLog;

    struct Reference {
        world: Arc<Mutex<crate::MemoryLogWorld>>,
    }

    impl LogHarness for Reference {
        type Log = MemoryLog;
        fn node_with(&self, n: u8, roots: Arc<dyn RootFetch>) -> MemoryLog {
            MemoryLog::handle(
                &self.world,
                self.key(n),
                NodeId(u128::from(n)),
                CellId::new("cell").unwrap(),
                PoolId::new("pool").unwrap(),
                roots,
            )
        }
        fn outsider(&self) -> MemoryLog {
            MemoryLog::handle(
                &self.world,
                [0xee; 32],
                NodeId(99),
                CellId::new("cell").unwrap(),
                PoolId::new("elsewhere").unwrap(),
                Arc::new(NoRoots),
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
        fn verifier(&self) -> Arc<dyn logkeeper_contract::IdentityVerifier> {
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
