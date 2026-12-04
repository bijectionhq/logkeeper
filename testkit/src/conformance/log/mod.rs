//! Conformance for the log contract (`logkeeper_contract::log`, `IDEAL.md` §0).
//!
//! Every check runs against a [`LogHarness`]: a source of handles that act
//! as distinct node keys of one `{cell, pool}`, plus one handle outside it.
//! Logkeeper runs the suite over its `Log` on in-process keepers; the
//! contract runs it over `MemoryLog`. A handle implements the role traits
//! `Heads`, `Reads`, `Maintenance` and `Clock`; every append goes through
//! the `Writer` a `Next::Hot` seal returned (API-v1 §2.2).

use std::sync::Arc;

use bytes::Bytes;

use logkeeper_contract::{
    CheckpointEvidence, DbId, Digest32, EndCause, Ending, FetchedRoot, Head, Heads, HeadVersion,
    Lsn, Maintenance, Next, Predecessor, Reads, Record, Refusal, RootBasis, WriteError, chain_base,
    chain_fold_leaves, fork_chain, leaf_digest, root_digest,
};

use support::{Roots, hot, hot_seal, hot_with, kept, record, terminal};

mod heads;
mod reads;
mod support;
mod terminal;
mod witness;
mod writer;

pub use support::LogHarness;

/// Runs every check.
pub async fn run<H: LogHarness>(harness: &H) {
    heads::create_is_create_only(harness).await;
    heads::head_versions_rise_by_one_per_cas(harness).await;
    reads::wake_append_query_read(harness).await;
    heads::seal_from_a_stale_version_conflicts(harness).await;
    heads::concurrent_seals_one_wins(harness).await;
    park_requires_through_equal_end(harness).await;
    writer::fence_is_seen_by_query(harness).await;
    terminal::end_is_terminal(harness).await;
    writer::non_writer_fence_waits_for_silence(harness).await;
    heads::outsiders_are_refused(harness).await;
    reads::masking_survives_parking(harness).await;
    cold_reroots_move_strictly_forward_and_collapse(harness).await;
    a_pool_move_and_fork_use_one_checkpoint(harness).await;
    reads::predecessors_are_walkable(harness).await;
    heads::a_declared_loss_needs_evidence(harness).await;
    writer::fresh_genesis_and_reseal_through_the_api(harness).await;
    writer::handover_checkpoints_verify_before_fencing(harness).await;
    drop_segment_requires_verified_covering_checkpoint(harness).await;
    writer::a_writer_checkpoints_a_cut_in_its_sealed_predecessor(harness).await;
    reads::a_feed_walks_down_to_the_history(harness).await;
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
    reads::reads_and_feeds_answer_at_the_final_cut(harness).await;
    heads::seal_of_an_absent_head_writes_nothing(harness).await;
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
