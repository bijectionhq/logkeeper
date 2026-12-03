//! Conformance for the log contract (`crate::next::log`, SPEC r4 §2 to §4).
//!
//! Every check runs against a [`LogHarness`]: a source of handles that act
//! as distinct node keys of one `{cell, pool}`, plus one handle outside it.
//! Logkeeper runs the suite over its `Log` on in-process keepers; the
//! contract runs it over `MemoryLog`. Faults that only keepers can have
//! (partial fences, minority fences, lost beacons) are tested by Logkeeper.

use std::time::Duration;

use bytes::Bytes;

use crate::next::log::{
    BatchSeal, DurableRoot, HeadVersion, Signature, root_digest,
    DbRef, Digest32, EMPTY_CHAIN, Feed, Fresh, Head, LogApi, LogError, LogResult, LossEvidence,
    Lsn, Next, Predecessor, Record, RootBasis, SegmentRef, Versioned, chain_base, chain_fold,
    chain_fold_leaves, leaf_digest,
};

/// A source of handles for one world.
pub trait LogHarness {
    type Log: LogApi + 'static;

    /// A handle acting as node `n` (a distinct key per `n`) in the scope.
    fn node(&self, n: u8) -> Self::Log;
    /// A handle whose certificate names another pool.
    fn outsider(&self) -> Self::Log;
    /// A database in the scope, distinct per `n`.
    fn db(&self, n: u128) -> DbRef;
    /// Writer silence `q` of this world.
    fn quiet(&self) -> Duration;
    /// The key digest of node `n`.
    fn key(&self, n: u8) -> [u8; 32];
    /// The verifier of this world's keeper identities (fence replies).
    fn verifier(&self) -> std::sync::Arc<dyn crate::next::log::IdentityVerifier>;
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
    cold_reroots_move_strictly_forward(harness).await;
    a_pool_move_repairs_forward_from_end(harness).await;
    predecessors_are_walkable(harness).await;
    a_declared_loss_needs_evidence(harness).await;
    fresh_genesis_and_reseal_through_the_api(harness).await;
    drop_segment_is_guarded(harness).await;
    a_feed_walks_down_to_the_history(harness).await;
    a_fork_from_a_flush_walks_at_most_16_links(harness).await;
    checkpoints_bound_the_fork_walk(harness).await;
}

fn record(bytes: &'static [u8]) -> Record {
    Record::plain(Bytes::from_static(bytes))
}

/// The chain digest of `segment` after `records`, its records from `base`.
fn chain_of(segment: &SegmentRef, records: &[Record]) -> Digest32 {
    chain_fold(chain_base(segment.id), records)
}

/// Parent roots, as a caller's fetch hook: by database and digest.
struct Roots(Vec<crate::next::log::FetchedRoot>);

impl crate::next::log::RootFetch for Roots {
    fn fetch_root(
        &self,
        parent: &DbRef,
        digest: &[u8; 32],
    ) -> Option<crate::next::log::FetchedRoot> {
        self.0
            .iter()
            .find(|root| {
                root.db == *parent && crate::next::log::root_digest(&root.bytes) == *digest
            })
            .or_else(|| {
                // A root object of another database under the digest asked.
                self.0
                    .iter()
                    .find(|root| crate::next::log::root_digest(&root.bytes) == *digest)
            })
            .cloned()
    }
}

/// The fence certificate of a `Segment` basis.
fn certificate_of(basis: &mut RootBasis) -> &mut crate::next::log::FenceCertificate {
    match basis {
        RootBasis::Segment { certificate, .. } => certificate,
        other => panic!("expected a segment basis, got {other:?}"),
    }
}

fn hot(head: &Versioned<Head>) -> SegmentRef {
    match &head.value {
        Head::Hot { genesis, .. } => SegmentRef::new(genesis.clone()),
        other => panic!("expected a hot head, got {other:?}"),
    }
}

/// `create` writes `Cold{root, through: 0}` once; a second create refuses.
pub async fn create_is_create_only<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(100);
    let created = log.create(&db, Bytes::from_static(b"root")).await.unwrap();
    assert!(matches!(
        &created.value,
        Head::Cold {
            through: Lsn(0),
            chain: EMPTY_CHAIN,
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

/// Wake, append, query, read; a re-wake continues the positions.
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
    assert!(matches!(
        segment.genesis.predecessor,
        Predecessor::Root {
            through: Lsn(0),
            chain: EMPTY_CHAIN,
            ..
        }
    ));
    assert_eq!(
        log.append(&segment, Lsn(1), vec![record(b"a"), record(b"b")])
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
    assert_eq!(
        log.append(&segment, Lsn(5), vec![record(b"x")]).await,
        Err(LogError::Gap { accepted: Lsn(2) })
    );
    assert_eq!(
        log.append(&segment, Lsn(3), vec![record(b"c")])
            .await
            .map(|a| a.end),
        Ok(Lsn(3))
    );
    let query = log.query(&segment).await.unwrap();
    assert!(!query.fenced);
    assert_eq!(query.target, Lsn(3));
    assert!(query.committed());
    let page = log.read(&segment, Lsn(2), 10).await.unwrap();
    assert_eq!(
        page.records
            .iter()
            .map(|(at, r)| (at.0, r.bytes.clone()))
            .collect::<Vec<_>>(),
        vec![(2, Bytes::from_static(b"b")), (3, Bytes::from_static(b"c"))]
    );
    // A planned self-seal: the old segment ends at 3, the new one starts at 4.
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
}

/// A seal names the version it read; any other version conflicts.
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
    // `Next::Hot` must name the sealer.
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

/// T1: of two concurrent wakes from one version, exactly one CAS wins; the
/// loser's segment is empty and the loser cannot append to anything.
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
    // The loser may not append to the winner's segment.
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

/// Park requires `through == E` exactly (Q3): typed refusals both ways.
pub async fn park_requires_through_equal_end<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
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
    let records = [record(b"a"), record(b"b")];
    log.append(&segment, Lsn(1), records.to_vec())
        .await
        .unwrap();
    let chain = chain_of(&segment, &records);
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
    // The refused seal fenced the segment (step 1 ran) but did not move the head.
    let still = log.head(&db).await.unwrap().unwrap();
    assert_eq!(still.version, head.version);
    assert_eq!(
        log.seal(&db, head.version, park(3)).await,
        Err(LogError::RootBeyondTail { end: Lsn(2) })
    );
    // The chain at `through` must be the recovered chain at `E`.
    let wrong = chain_of(&segment, &records[..1]);
    assert_eq!(
        log.seal(
            &db,
            head.version,
            Next::Cold {
                root: Bytes::from_static(b"r1"),
                through: Lsn(2),
                chain: wrong,
                leaves: Vec::new(),
                last_masking: Lsn(0),
            },
        )
        .await,
        Err(LogError::ChainMismatch { chain })
    );
    let parked = log.seal(&db, head.version, park(2)).await.unwrap();
    assert!(matches!(
        parked.value,
        Head::Cold {
            through: Lsn(2),
            chain: c,
            ..
        } if c == chain
    ));
    // Wake again: positions continue at 3.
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
    // The wake carries the root's chain into the genesis.
    assert!(matches!(
        hot(&woke).genesis.predecessor,
        Predecessor::Root { through: Lsn(2), chain: c, .. } if c == chain
    ));
}

/// T2's premise: after a fence, a query reports fenced and appends refuse.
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
        Ok((Lsn(1), true)),
        "a fence returns a quorum's signed replies, E their max"
    );
    let query = harness.node(2).query(&segment).await.unwrap();
    assert!(query.fenced);
    assert!(!query.committed());
    assert!(matches!(
        log.append(&segment, Lsn(2), vec![record(b"b")]).await,
        Err(LogError::Fenced) | Err(LogError::Unavailable)
    ));
}

/// `End` is terminal.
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

/// A non-writer fence of a live writer refuses until `q` of silence.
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

/// A caller outside the pool is refused before any effect.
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

/// Masking: `last_masking` rises with a masking record, and a park and
/// wake carries it into the next genesis's `masking_base` (Q17).
pub async fn masking_survives_parking<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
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
    log.append(&segment, Lsn(1), records.clone()).await.unwrap();
    assert_eq!(log.query(&segment).await.unwrap().last_masking, Lsn(2));
    let parked = log
        .seal(
            &db,
            head.version,
            Next::Cold {
                root: Bytes::from_static(b"r1"),
                through: Lsn(3),
                chain: chain_of(&segment, &records),
                leaves: Vec::new(),
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        parked.value,
        Head::Cold {
            last_masking: Lsn(2),
            ..
        }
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

/// S6, split: a cold re-root (a cold `Restored`) must move `through`
/// strictly forward, and the next wake starts at `through + 1`.
pub async fn cold_reroots_move_strictly_forward<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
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
    let records = [record(b"a"), record(b"b")];
    log.append(&hot(&woke), Lsn(1), records.to_vec())
        .await
        .unwrap();
    let parked = log
        .seal(
            &db,
            woke.version,
            Next::Cold {
                root: Bytes::from_static(b"r@2"),
                through: Lsn(2),
                chain: chain_of(&hot(&woke), &records),
                leaves: Vec::new(),
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap();
    // From Cold the root bytes are opaque, so the caller states the leaves
    // it folded: the new chain must be the parked chain with them folded
    // on, so a re-root only adds records.
    let parked_chain = chain_of(&hot(&woke), &records);
    let folded = vec![leaf_digest(&record(b"c"))];
    let reroot = |through, chain, leaves: &Vec<Digest32>| Next::Cold {
        root: Bytes::from_static(b"restored"),
        through: Lsn(through),
        chain,
        leaves: leaves.clone(),
        last_masking: Lsn(through),
    };
    let chain = chain_fold_leaves(parked_chain, &folded);
    for stale in [1, 2] {
        assert_eq!(
            log.seal(&db, parked.version, reroot(stale, chain, &folded))
                .await,
            Err(LogError::StaleRoot { through: Lsn(2) })
        );
    }
    assert_eq!(
        log.seal(&db, parked.version, reroot(4, chain, &folded))
            .await,
        Err(LogError::InvalidBasis),
        "two positions, one leaf"
    );
    assert_eq!(
        log.seal(&db, parked.version, reroot(3, [9; 32], &folded))
            .await,
        Err(LogError::ChainMismatch { chain }),
        "a rewrite: the chain is not the fold"
    );
    let restored = log
        .seal(&db, parked.version, reroot(3, chain, &folded))
        .await
        .unwrap();
    match &restored.value {
        Head::Cold {
            basis: RootBasis::Reroot { prev },
            ..
        } => {
            assert_eq!(prev.through, Lsn(2));
            assert_eq!(prev.chain, parked_chain);
            assert_eq!(prev.leaves, folded);
            assert!(matches!(prev.basis, RootBasis::Segment { end: Lsn(2), .. }));
        }
        other => panic!("expected a re-rooted Cold, got {other:?}"),
    }
    assert!(matches!(
        restored.value,
        Head::Cold {
            through: Lsn(3),
            last_masking: Lsn(3),
            ..
        }
    ));
    let woke = log
        .seal(
            &db,
            restored.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    let segment = hot(&woke);
    assert_eq!(segment.genesis.base, Lsn(4));
    assert_eq!(segment.genesis.masking_base, Lsn(3));
    assert!(matches!(
        &segment.genesis.predecessor,
        Predecessor::Root {
            through: Lsn(3),
            chain: c,
            basis: RootBasis::Reroot { .. },
            ..
        } if *c == chain
    ));
}

/// A pool move: `End{root, end}` in the old pool, then the new pool adopts
/// `Cold{root, through: end}` create-only; a repeat finds `Exists`.
pub async fn a_pool_move_repairs_forward_from_end<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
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
    let records = [Record::masking(Bytes::from_static(b"a"))];
    let appended = log
        .append(&hot(&woke), Lsn(1), records.to_vec())
        .await
        .unwrap();
    assert_eq!(appended.end, Lsn(1));
    assert!(appended.witnessed.acks.len() >= crate::next::log::QUORUM);
    assert!(appended.witnessed.lo <= appended.witnessed.hi);
    let moved = log
        .seal(
            &db,
            woke.version,
            Next::End {
                root: Some(Bytes::from_static(b"r@1")),
                successor: None,
                lost: false,
                evidence: None,
                durable: None,
            },
        )
        .await
        .unwrap();
    let moved_version = moved.version;
    let (root, end, chain, sealed, last_masking) = match moved.value {
        Head::End {
            root: Some(root),
            end,
            chain,
            basis: sealed @ RootBasis::Segment { .. },
            last_masking,
            ..
        } => (root, end, chain, sealed, last_masking),
        other => panic!("expected End with a root, got {other:?}"),
    };
    assert_eq!(end, Lsn(1));
    assert_eq!(
        chain,
        chain_of(&hot(&woke), &records),
        "End carries the chain at E"
    );
    assert_eq!(
        last_masking,
        Lsn(1),
        "End carries the recovered last_masking"
    );
    assert!(
        sealed.names(&hot(&woke).genesis),
        "End names the fenced segment"
    );
    let target = harness.db(211);
    // The receiver checks the fence certificate: an `E` below its max, a
    // chain other than its own, a forged keeper signature, or fewer than a
    // quorum of replies are refused (InvalidFence), and nothing is written.
    let base = chain_base(hot(&woke).id);
    let below = log
        .adopt(&target, root.clone(), Lsn(0), base, sealed.clone(), Lsn(0), moved_version)
        .await;
    assert_eq!(
        below,
        Err(LogError::InvalidFence),
        "E below the certificate's max"
    );
    assert_eq!(
        log.adopt(
            &target,
            root.clone(),
            end,
            base,
            sealed.clone(),
            last_masking, moved_version
        )
        .await,
        Err(LogError::InvalidFence),
        "a chain that is not the certificate's"
    );
    // An orphan root over the same certificate: another `through`.
    assert_eq!(
        log.adopt(
            &target,
            Bytes::from_static(b"orphan"),
            Lsn(2),
            chain,
            sealed.clone(),
            last_masking, moved_version
        )
        .await,
        Err(LogError::InvalidFence),
        "an orphan root whose through is not the basis's end"
    );
    let mut forged = sealed.clone();
    certificate_of(&mut forged).replies[0].signature.signature[0] ^= 1;
    assert_eq!(
        log.adopt(&target, root.clone(), end, chain, forged, last_masking, moved_version)
            .await,
        Err(LogError::InvalidFence),
        "a forged keeper signature"
    );
    let mut minority = sealed.clone();
    certificate_of(&mut minority).replies.truncate(1);
    assert_eq!(
        log.adopt(
            &target,
            root.clone(),
            end,
            chain,
            minority.clone(),
            last_masking, moved_version
        )
        .await,
        Err(LogError::InvalidFence),
        "fewer than a quorum"
    );
    // A minority certificate is admissible only on a declared loss with
    // its evidence (`RootBasis::Lost`): never as a park or a plain end,
    // even one that recovered nothing (`E = base − 1`).
    let at_floor = |mut basis: RootBasis| {
        if let RootBasis::Segment { end, .. } = &mut basis {
            *end = Lsn(0);
        }
        basis
    };
    assert_eq!(
        log.adopt(
            &target,
            root.clone(),
            Lsn(0),
            base,
            at_floor(minority),
            Lsn(0), moved_version
        )
        .await,
        Err(LogError::InvalidFence),
        "a minority certificate outside a declared loss"
    );
    assert_eq!(
        at_floor(sealed.clone()).check(Lsn(0), &base, &*harness.verifier()),
        Err(LogError::InvalidFence)
    );
    assert_eq!(log.head(&target).await, Ok(None));
    // The successor continues A's versions: `adopt` writes `after + 1`.
    let adopted = log
        .adopt(
            &target,
            root.clone(),
            end,
            chain,
            sealed.clone(),
            last_masking,
            moved_version,
        )
        .await
        .unwrap();
    assert_eq!(adopted.version, HeadVersion(moved_version.0 + 1));
    // B wakes above every version A wrote (create, wake, end).
    let b_woke = log
        .seal(
            &target,
            adopted.version,
            Next::Hot {
                writer: harness.key(1),
                checkpoint: None,
            },
        )
        .await
        .unwrap();
    assert!(b_woke.version > moved_version, "B's epochs never restart below A's");
    assert_eq!(b_woke.version, HeadVersion(moved_version.0 + 2));
    assert!(matches!(
        adopted.value,
        Head::Cold {
            through: Lsn(1),
            chain: c,
            last_masking: Lsn(1),
            ..
        } if c == chain
    ));
    assert_eq!(
        log.adopt(&target, root, end, chain, sealed, last_masking, moved_version)
            .await,
        Err(LogError::Exists)
    );
    // A cold drop records the current root.
    let cold = log
        .create(&harness.db(212), Bytes::from_static(b"keep"))
        .await
        .unwrap();
    let dropped = log
        .seal(
            &harness.db(212),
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
        dropped.value,
        Head::End { root: Some(ref r), chain: EMPTY_CHAIN, .. } if r.as_ref() == b"keep"
    ));
    // A fork child: its basis names the parent, the parent's newest root
    // (here a re-root of "keep" folding five records, through 5) and the
    // cap. A stripped basis (`Empty` above 0) is refused.
    let d214 = harness.db(214);
    let leaves = vec![[8; 32]; 5];
    let parent_chain = chain_fold_leaves(EMPTY_CHAIN, &leaves);
    let parent_basis =
        RootBasis::reroot(b"keep", Lsn(0), EMPTY_CHAIN, RootBasis::Empty, leaves.clone());
    let fork_chain = chain_fold_leaves(EMPTY_CHAIN, &leaves[..3]);
    assert_eq!(
        log.adopt(
            &harness.db(213),
            Bytes::from_static(b"m"),
            Lsn(5),
            fork_chain,
            RootBasis::Empty,
            Lsn(3), HeadVersion(0)
        )
        .await,
        Err(LogError::InvalidBasis),
        "a stripped basis"
    );
    let fork_at = |cap: u64, leaves: Vec<Digest32>| RootBasis::Fork {
        parent: harness.db(212),
        from: crate::next::log::ForkFrom::Root(Box::new(crate::next::log::RootPrev {
            root: crate::next::log::root_digest(b"keep@5"),
            through: Lsn(5),
            chain: parent_chain,
            basis: parent_basis.clone(),
            leaves,
        })),
        cap: Lsn(cap),
    };
    let fork = fork_at(3, Vec::new());
    for (through, basis, why) in [
        (Lsn(4), fork.clone(), "the child's through is the cap"),
        (Lsn(6), fork_at(6, Vec::new()), "a cap above the parent root"),
        (Lsn(3), fork_at(3, vec![[8; 32]]), "a fork carries no leaves"),
    ] {
        assert_eq!(
            log.adopt(
                &harness.db(213),
                Bytes::from_static(b"m"),
                through,
                fork_chain,
                basis,
                Lsn(3),
                HeadVersion(0)
            )
            .await,
            Err(LogError::InvalidBasis),
            "{why}"
        );
    }
    // At the parent root's own through, the child's chain is the root's.
    assert_eq!(
        log.adopt(
            &harness.db(214),
            Bytes::from_static(b"m"),
            Lsn(5),
            fork_chain,
            fork_at(5, Vec::new()),
            Lsn(3),
            HeadVersion(0)
        )
        .await,
        Err(LogError::InvalidBasis),
        "not the parent root's chain"
    );
    // Fail early: the parent root is fetched and checked when the child is
    // adopted. Without a hook, `adopt` fails closed.
    let adopt_whole = |basis| {
        log.adopt(
            &d214,
            Bytes::from_static(b"m"),
            Lsn(5),
            parent_chain,
            basis,
            Lsn(3),
            HeadVersion(0),
        )
    };
    assert_eq!(
        adopt_whole(fork_at(5, Vec::new())).await,
        Err(LogError::RootUnavailable),
        "no root hook"
    );
    let parent_root = crate::next::log::FetchedRoot {
        bytes: Bytes::from_static(b"keep@5"),
        db: harness.db(212),
        through: Lsn(5),
        chain: parent_chain,
        basis: parent_basis.clone(),
    };
    log.set_root_fetch(std::sync::Arc::new(Roots(vec![
        parent_root.clone(),
        // A parent root whose chain is not the one a fork below states.
        crate::next::log::FetchedRoot {
            bytes: Bytes::from_static(b"lie"),
            chain: [1; 32],
            ..parent_root.clone()
        },
        // The right root, but another database's object.
        crate::next::log::FetchedRoot {
            bytes: Bytes::from_static(b"elsewhere"),
            db: harness.db(299),
            ..parent_root.clone()
        },
    ])));
    for (bytes, why) in [
        (&b"lie"[..], "a stated parent chain the parent root does not have"),
        (&b"elsewhere"[..], "a root of another database"),
    ] {
        let mut lying = fork_at(5, Vec::new());
        if let RootBasis::Fork {
            from: crate::next::log::ForkFrom::Root(prev),
            ..
        } = &mut lying
        {
            prev.root = crate::next::log::root_digest(bytes);
        }
        assert_eq!(adopt_whole(lying).await, Err(LogError::ForkParent), "{why}");
    }
    assert_eq!(log.head(&d214).await, Ok(None), "refused before it exists");
    // A valid child adopts; a node without the hook fails closed on its
    // wake, and the hooked node wakes it.
    let d215 = harness.db(215);
    let child = log
        .adopt(
            &d215,
            Bytes::from_static(b"m"),
            Lsn(5),
            parent_chain,
            fork_at(5, Vec::new()),
            Lsn(3),
            HeadVersion(0),
        )
        .await
        .unwrap();
    let wake = |writer| Next::Hot {
        writer,
        checkpoint: None,
    };
    assert_eq!(
        harness.node(2).seal(&d215, child.version, wake(harness.key(2))).await,
        Err(LogError::RootUnavailable),
        "a wake without the hook"
    );
    let woke_child = log.seal(&d215, child.version, wake(harness.key(1))).await.unwrap();
    assert!(matches!(woke_child.value, Head::Hot { .. }));
    let whole = log
        .adopt(
            &harness.db(214),
            Bytes::from_static(b"m"),
            Lsn(5),
            parent_chain,
            fork_at(5, Vec::new()),
            Lsn(3),
            HeadVersion(0),
        )
        .await
        .unwrap();
    assert!(matches!(whole.value, Head::Cold { through: Lsn(5), .. }));
    // From Cold, End carries the root's last_masking. A fork child is a
    // new id: it starts at 1.
    let parked = log
        .adopt(
            &harness.db(213),
            Bytes::from_static(b"m"),
            Lsn(3),
            fork_chain,
            fork,
            Lsn(3),
            HeadVersion(0),
        )
        .await
        .unwrap();
    assert_eq!(parked.version, HeadVersion(1));
    assert!(
        matches!(parked.value, Head::Cold { through: Lsn(3), .. }),
        "a cap below the parent root: the child's through is the cap"
    );
    let ended = log
        .seal(
            &harness.db(213),
            parked.version,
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
            end: Lsn(3),
            chain: c,
            last_masking: Lsn(3),
            basis: RootBasis::Fork { .. },
            ..
        } if c == fork_chain
    ));
}

/// The head version is `+1` per CAS, by contract: `create` writes 1, every
/// successful seal writes `expected + 1`, and a refused one writes
/// nothing.
pub async fn head_versions_rise_by_one_per_cas<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(270);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    assert_eq!(cold.version, HeadVersion(1));
    let woke = log
        .seal(&db, cold.version, Next::Hot { writer: harness.key(1), checkpoint: None })
        .await
        .unwrap();
    assert_eq!(woke.version, HeadVersion(2));
    log.append(&hot(&woke), Lsn(1), vec![record(b"a")]).await.unwrap();
    assert_eq!(log.head(&db).await.unwrap().unwrap().version, HeadVersion(2), "appends write no head");
    let chain = chain_fold(chain_base(hot(&woke).id), &[record(b"a")]);
    let park = |through| Next::Cold {
        root: Bytes::from_static(b"r@1"),
        through: Lsn(through),
        chain,
        leaves: Vec::new(),
        last_masking: Lsn(0),
    };
    assert!(log.seal(&db, woke.version, park(2)).await.is_err());
    assert!(log.seal(&db, cold.version, park(1)).await.is_err(), "stale");
    let parked = log.seal(&db, woke.version, park(1)).await.unwrap();
    assert_eq!(parked.version, HeadVersion(3));
    let again = log
        .seal(&db, parked.version, Next::Hot { writer: harness.key(1), checkpoint: None })
        .await
        .unwrap();
    assert_eq!(again.version, HeadVersion(4));
}

/// The head carries its segment's genesis; older segments are reached
/// through `predecessor`.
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

/// A declared loss needs evidence naming a lost quorum of the segment's
/// members, and evidence comes only with `lost`.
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
    let members = hot(&woke).genesis.members.clone();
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
    // A durable root comes only with a declared loss.
    let durable = DurableRoot {
        root: root_digest(b"r"),
        through: hot(&woke).genesis.base,
        chain: [1; 32],
        seal: BatchSeal {
            last: hot(&woke).genesis.base,
            chain: [1; 32],
            commit: hot(&woke).genesis.base,
            signature: Signature([0; 64]),
        },
        last_masking: Lsn(0),
    };
    assert_eq!(
        log.seal(
            &db,
            woke.version,
            Next::End {
                root: Some(Bytes::from_static(b"r")),
                successor: None,
                lost: false,
                evidence: None,
                durable: Some(durable),
            }
        )
        .await,
        Err(LogError::InvalidBasis)
    );
    // A quorum still answers here: nothing is lost. The declaration is
    // refused (`NotLost`) and nothing is written; the head stays `Hot`.
    assert_eq!(
        log.seal(&db, woke.version, end(true, Some(evidence(2)))).await,
        Err(LogError::NotLost)
    );
    let still = log.head(&db).await.unwrap().unwrap();
    assert_eq!(still.version, woke.version, "nothing written");
    // The caller fails over normally instead: same database, no loss.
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

/// A fork from an awake parent's flush root `F` (`ForkFrom::Flush`): `F`
/// is proved by the writer's seal in the Hot segment, which is continuous
/// with the parent's last checked root through at most 16 certified
/// segment links. 16 links pass; 17 are refused with `ChainTooLong`, the
/// whole walk given or cut at 16.
pub async fn a_fork_from_a_flush_walks_at_most_16_links<H: LogHarness>(harness: &H) {
    use crate::next::log::{MAX_FORK_WALK, RootPrev};
    let log = harness.node(1);
    let db = harness.db(280);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    let mut head = log
        .seal(&db, cold.version, Next::Hot { writer: harness.key(1), checkpoint: None })
        .await
        .unwrap();
    // Newest first: every segment the parent wrote.
    let mut segments = vec![hot(&head).genesis];
    let prior = RootPrev {
        root: root_digest(b"r"),
        through: Lsn(0),
        chain: EMPTY_CHAIN,
        basis: RootBasis::Empty,
        leaves: Vec::new(),
    };
    for _ in 0..MAX_FORK_WALK {
        head = log.reseal(&db).await.unwrap();
        segments.insert(0, hot(&head).genesis);
    }
    assert_eq!(segments.len(), MAX_FORK_WALK + 1);
    let child = flush_fork(harness, &log, &db, 281, &segments, MAX_FORK_WALK, Some(&prior))
        .await
        .unwrap();
    assert!(matches!(child.value, Head::Cold { .. }), "16 links pass");
    head = log.reseal(&db).await.unwrap();
    segments.insert(0, hot(&head).genesis);
    let too_long = Err(LogError::ChainTooLong {
        links: 17,
        max: 16,
    });
    assert_eq!(
        flush_fork(harness, &log, &db, 282, &segments, MAX_FORK_WALK + 1, Some(&prior)).await,
        too_long,
        "17 links given"
    );
    assert_eq!(
        flush_fork(harness, &log, &db, 283, &segments, MAX_FORK_WALK, Some(&prior)).await,
        too_long,
        "17 links, cut at 16"
    );
}

/// A checkpoint at every seal: `Next::Hot.checkpoint` names the sealed
/// segment's newest flush root, and the new genesis's link carries it, so
/// a fork's continuity walk stops there. After 20 seals with a flush
/// before each, a fork from the newest flush root needs no walk and no
/// prior root; `durable_seal` signs only a committed batch end, under its
/// own context; after 20 plain reseals, `ChainTooLong`. A forged checkpoint
/// (another key's seal, `commit < through`, a position that is no batch
/// end, from a Cold head) is refused before anything is fenced.
pub async fn checkpoints_bound_the_fork_walk<H: LogHarness>(harness: &H) {
    use crate::next::log::{MAX_FORK_WALK, RootPrev, Signer};
    let log = harness.node(1);
    let writer = harness.key(1);
    let hot_at = |checkpoint| Next::Hot { writer, checkpoint };
    let db = harness.db(290);
    let cold = log.create(&db, Bytes::from_static(b"r")).await.unwrap();
    assert_eq!(
        log.seal(&db, cold.version, hot_at(Some(DurableRoot {
            root: root_digest(b"x"),
            through: Lsn(1),
            chain: [1; 32],
            seal: BatchSeal {
                last: Lsn(1),
                chain: [1; 32],
                commit: Lsn(1),
                signature: Signature([0; 64]),
            },
            last_masking: Lsn(0),
        })))
        .await,
        Err(LogError::InvalidBasis),
        "a checkpoint names a Hot segment's flush"
    );
    let mut head = log.seal(&db, cold.version, hot_at(None)).await.unwrap();
    for i in 0..20u64 {
        let segment = hot(&head);
        let at = segment.genesis.base;
        log.append(&segment, at, vec![record(b"a"), record(b"b")])
            .await
            .unwrap();
        let end = Lsn(at.0 + 1);
        let seal = log.durable_seal(&segment, end).unwrap();
        let checkpoint = DurableRoot {
            root: root_digest(format!("flush-{i}").as_bytes()),
            through: end,
            chain: seal.chain,
            seal,
            last_masking: Lsn(0),
        };
        if i == 0 {
            // Only a committed batch end, and under its own context: a
            // durable seal is no batch seal.
            assert_eq!(log.durable_seal(&segment, at), Err(LogError::NotFound), "no batch end");
            let key = &segment.genesis.segment_key;
            let (chain, commit) = (seal.chain, seal.commit);
            assert!(crate::next::log::verify_signature(
                key,
                &BatchSeal::durable_message(segment.id, end, &chain, commit),
                &seal.signature.0
            ));
            assert!(!crate::next::log::verify_signature(
                key,
                &BatchSeal::message(segment.id, end, &chain, commit),
                &seal.signature.0
            ));
            let stranger = Signer::from_seed(&[0x5a; 32]);
            let mut other = checkpoint;
            other.seal.signature = Signature(stranger.sign(&BatchSeal::message(
                segment.id,
                end,
                &seal.chain,
                seal.commit,
            )));
            let mut low = checkpoint;
            low.seal.commit = at;
            let mut mid = checkpoint;
            mid.through = at;
            for (forged, why) in [
                (other, "another key's seal"),
                (low, "commit < through"),
                (mid, "no batch end"),
            ] {
                assert_eq!(
                    log.seal(&db, head.version, hot_at(Some(forged))).await,
                    Err(LogError::InvalidBasis),
                    "{why}"
                );
            }
            assert_eq!(
                log.head(&db).await.unwrap().unwrap().version,
                head.version,
                "nothing written"
            );
        }
        head = log
            .seal(&db, head.version, hot_at(Some(checkpoint)))
            .await
            .unwrap();
        assert!(matches!(
            &hot(&head).genesis.predecessor,
            Predecessor::Segment { checkpoint: Some(c), .. } if c.root == checkpoint
        ));
    }
    let newest = vec![hot(&head).genesis];
    assert!(
        flush_fork(harness, &log, &db, 291, &newest, 0, None)
            .await
            .is_ok(),
        "through the nearest checkpoint, one hop"
    );
    // Without checkpoints, 20 links are too many.
    let plain = harness.db(292);
    let cold = log.create(&plain, Bytes::from_static(b"r")).await.unwrap();
    let mut head = log.seal(&plain, cold.version, hot_at(None)).await.unwrap();
    let mut segments = vec![hot(&head).genesis];
    for _ in 0..20 {
        head = log.reseal(&plain).await.unwrap();
        segments.insert(0, hot(&head).genesis);
    }
    let prior = RootPrev {
        root: root_digest(b"r"),
        through: Lsn(0),
        chain: EMPTY_CHAIN,
        basis: RootBasis::Empty,
        leaves: Vec::new(),
    };
    assert_eq!(
        flush_fork(harness, &log, &plain, 293, &segments, 20, Some(&prior)).await,
        Err(LogError::ChainTooLong { links: 20, max: 16 })
    );
    assert_eq!(
        flush_fork(harness, &log, &plain, 294, &segments, MAX_FORK_WALK, Some(&prior)).await,
        Err(LogError::ChainTooLong { links: 17, max: 16 })
    );
}

/// Flushes a root `F` at the next position of `segments[0]` (appending one
/// record there, if not yet) and adopts a fork of `db` from it as
/// `harness.db(n)`, capped at `F`, with the first `walk` older segments as
/// its continuity walk to `prior`.
async fn flush_fork<H: LogHarness>(
    harness: &H,
    log: &H::Log,
    db: &DbRef,
    n: u128,
    segments: &[crate::next::log::SegmentGenesis],
    walk: usize,
    prior: Option<&crate::next::log::RootPrev>,
) -> LogResult<Versioned<Head>> {
    use crate::next::log::ForkFrom;
    let segment = SegmentRef::new(segments[0].clone());
    let at = segment.genesis.base;
    if log.durable_seal(&segment, at).is_err() {
        log.append(&segment, at, vec![record(b"f")]).await?;
    }
    let seal = log.durable_seal(&segment, at)?;
    let durable = DurableRoot {
        root: root_digest(b"F"),
        through: at,
        chain: seal.chain,
        seal,
        last_masking: Lsn(0),
    };
    // The parent's flush root, as the caller's hook fetches it.
    log.set_root_fetch(std::sync::Arc::new(Roots(vec![crate::next::log::FetchedRoot {
        bytes: Bytes::from_static(b"F"),
        db: db.clone(),
        through: at,
        chain: seal.chain,
        basis: RootBasis::Empty,
    }])));
    log.adopt(
        &harness.db(n),
        Bytes::from_static(b"child"),
        at,
        seal.chain,
        RootBasis::Fork {
            parent: db.clone(),
            from: ForkFrom::Flush {
                durable,
                segment: Box::new(segment.genesis.clone()),
                walk: segments[1..=walk].to_vec(),
                prior: prior.map(|p| Box::new(p.clone())),
            },
            cap: at,
        },
        Lsn(0),
        HeadVersion(0),
    )
    .await
}

/// Polls two futures to completion together (no runtime dependency).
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

/// `fresh`, `genesis`, `needs_reseal` and `reseal` are part of the API: a
/// fresh read answers from the hot segment's committed query, a fenced
/// writer is told to self-seal and does, and a parked head settles.
pub async fn fresh_genesis_and_reseal_through_the_api<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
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
    assert_eq!(
        log.genesis(s1.id, &s1.genesis.members).await,
        Ok(s1.clone())
    );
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
        other => panic!("expected a hot fresh read, got {other:?}"),
    }
    assert!(!log.needs_reseal(s1.id));
    // Another node may not self-seal this writer's head.
    assert_eq!(harness.node(2).reseal(&db).await, Err(LogError::NotWriter));
    // The writer's own fence: its next append is refused and it must reseal.
    assert_eq!(
        log.fence(&s1).await.map(|c| c.end().map(|(end, _)| end)),
        Ok(Some(Lsn(2)))
    );
    assert_eq!(
        log.append(&s1, Lsn(3), vec![record(b"c")]).await,
        Err(LogError::Fenced)
    );
    assert!(log.needs_reseal(s1.id));
    let resealed = log.reseal(&db).await.unwrap();
    let s2 = hot(&resealed);
    assert_eq!(s2.genesis.base, Lsn(3));
    assert_eq!(
        log.append(&s2, Lsn(3), vec![record(b"c")])
            .await
            .map(|a| a.end),
        Ok(Lsn(3))
    );
    let parked = log
        .seal(
            &db,
            resealed.version,
            Next::Cold {
                root: Bytes::from_static(b"r3"),
                through: Lsn(3),
                chain: chain_of(&s2, &[record(b"c")]),
                leaves: Vec::new(),
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap();
    assert!(matches!(log.fresh(&db).await, Ok(Fresh::Settled(head)) if head == parked));
}

/// `drop_segment` drops only a fenced segment the database no longer
/// needs: never the head's segment, never one the head's predecessor chain
/// reaches before a root, never one past the newest root's `through`.
pub async fn drop_segment_is_guarded<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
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
    log.append(&s1, Lsn(1), vec![record(b"a")]).await.unwrap();
    // The head names it.
    assert!(matches!(
        log.drop_segment(&s1).await,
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
    // Fenced, but the head's predecessor chain still reaches it.
    assert!(log.query(&s1).await.unwrap().fenced);
    assert!(matches!(
        log.drop_segment(&s1).await,
        Err(LogError::Needed { .. })
    ));
    log.append(&s2, Lsn(2), vec![record(b"b")]).await.unwrap();
    // Park at 2: the root covers both segments.
    log.seal(
        &db,
        second.version,
        Next::Cold {
            root: Bytes::from_static(b"r2"),
            through: Lsn(2),
            chain: chain_of(&s2, &[record(b"b")]),
            leaves: Vec::new(),
            last_masking: Lsn(0),
        },
    )
    .await
    .unwrap();
    assert_eq!(log.drop_segment(&s1).await, Ok(()));
    assert_eq!(log.drop_segment(&s2).await, Ok(()));
    // Idempotent.
    assert_eq!(log.drop_segment(&s2).await, Ok(()));
    // A wake starts at 3 from the root; the dropped segments stay dropped.
    let cold = log.head(&db).await.unwrap().unwrap();
    let third = log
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
    let s3 = hot(&third);
    assert_eq!(s3.genesis.base, Lsn(3));
    assert!(matches!(
        log.drop_segment(&s3).await,
        Err(LogError::Needed { .. })
    ));
}

/// `feed` reads committed records down the segment chain and sends a
/// reader to the write-batch history below it: trimmed, or behind a root.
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
    log.append(&s1, Lsn(1), vec![record(b"a"), record(b"b")])
        .await
        .unwrap();
    let second = log.reseal(&db).await.unwrap();
    let s2 = hot(&second);
    log.append(&s2, Lsn(3), vec![record(b"c")]).await.unwrap();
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
    // Trimmed through 2, as after a root at 2.
    log.trim(&s1, Lsn(2)).await.unwrap();
    assert_eq!(
        reader.feed(&db, Lsn(1), 16).await,
        Ok(Feed::History { floor: Lsn(2) })
    );
    // Parked: all history up to `through`.
    log.seal(
        &db,
        second.version,
        Next::Cold {
            root: Bytes::from_static(b"r3"),
            through: Lsn(3),
            chain: chain_of(&s2, &[record(b"c")]),
            leaves: Vec::new(),
            last_masking: Lsn(0),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        reader.feed(&db, Lsn(2), 16).await,
        Ok(Feed::History { floor: Lsn(3) })
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::next::log::DbId;
    use crate::next::log::MemoryLog;
    use crate::next::{CellId, NodeId, PoolId};
    use std::sync::{Arc, Mutex};

    struct Reference {
        world: Arc<Mutex<crate::next::log::MemoryLogWorld>>,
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
        fn verifier(&self) -> Arc<dyn crate::next::log::IdentityVerifier> {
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
