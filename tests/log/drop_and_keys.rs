use std::sync::Arc;

use bytes::Bytes;
use logkeeper::{KeeperSet, Log, MemoryRegisters};
use logkeeper_contract::{
    Birth,
    Lsn, Next, NodeId, Record, Refusal, RootBasis, Unknown, UnknownCause, WriteError, root_digest,
};
use logkeeper_proto::Event;
use logkeeper_testkit::MemorySegmentKeys;

use super::support::{Q, World, cell, hot, hot_parts, key, members, pool, rec, wake};

// ---- IDEAL §0.1 & §0.2 tests: per-segment keys, D_seg, drop checkpoint ----

/// Keepers store ciphertext only, never see plaintext, and hold no keys;
/// `Log::read` fetches `K_S` and opens payloads transparently.
#[tokio::test(start_paused = true)]
async fn keepers_store_ciphertext_only_and_never_see_plaintext() {
    let world = World::new(Q);
    let db = world.db(60);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    let secret = b"TOP-SECRET-CUSTOMER-PII-1234567890";
    let a1 = w
        .append(Lsn(1),
            vec![
                Record::plain(Bytes::from_static(secret), [0; 32]),
                Record::plain(Bytes::from_static(secret), [0; 32]),
            ],
        )
        .await
        .unwrap();

    // Check every keeper's WAL: plaintext must never appear, and two identical
    // plaintexts must produce distinct ciphertexts (random nonce).
    let mut seen_ciphertexts = Vec::new();
    for keeper in members(&segment) {
        for event in world.keepers.wal(keeper) {
            if let Event::Accepted { records, .. } = event {
                assert_eq!(records.len(), 2);
                assert_ne!(
                    records[0].bytes, records[1].bytes,
                    "random nonces produce distinct ciphertexts"
                );
                for r in &records {
                    assert!(
                        !r.bytes.windows(secret.len()).any(|w| w == secret),
                        "plaintext leaked into keeper WAL"
                    );
                }
                seen_ciphertexts.push(records);
            }
        }
    }
    assert!(!seen_ciphertexts.is_empty());

    // Reader opens ciphertext transparently and gets the matching ciphertext chain.
    let reader = world.log(2);
    let page = reader.read(&segment, Lsn(1), 10).await.unwrap();
    assert_eq!(page.records.len(), 2);
    assert_eq!(page.records[0].1.bytes.as_ref(), secret);
    assert_eq!(page.records[1].1.bytes.as_ref(), secret);
    assert_eq!(page.chain, a1.chain);
}

/// §0.1 & §0.2: dropping a segment requires a verified `Checkpoint` with
/// `through >= E(S)` on a fenced segment, deletes `K_S` first, and then asks
/// keepers to drop bytes. Any missing/forged/insufficient checkpoint refuses
/// and leaves `K_S` intact; after a valid drop, reads return `Punctured` even
/// if a minority keeper kept stray ciphertext bytes.
#[tokio::test(start_paused = true)]
async fn drop_requires_covering_checkpoint_and_deletes_segment_key() {
    let world = World::new(Q);
    let db = world.db(62);
    let writer = world.log(1);
    let (head, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&head);
    let a1 = w1.append(Lsn(1), vec![rec(b"one")]).await.unwrap();
    let _a2 = w1.append(Lsn(2), vec![rec(b"two")]).await.unwrap();

    // Flush checkpoint at 1 (below E(s1) = 2).
    let root1 = Bytes::from_static(b"root@1");
    let cp1 = w1
        .checkpoint(Lsn(1), root_digest(&root1), Lsn(0))
        .unwrap();
    world.roots.put(
        root1,
        db.clone(),
        Lsn(1),
        a1.chain,
        RootBasis::Checkpoint(Box::new(cp1.clone())),
    );
    // Flush checkpoint at 2 (covers E(s1) = 2).
    let root2 = Bytes::from_static(b"root@2");
    let cp2 = w1
        .checkpoint(Lsn(2), root_digest(&root2), Lsn(0))
        .unwrap();
    world.roots.put(
        root2,
        db.clone(),
        Lsn(2),
        _a2.chain,
        RootBasis::Checkpoint(Box::new(cp2.clone())),
    );

    // Active unfenced head segment cannot be dropped, even with cp2.
    assert!(matches!(
        writer.drop_segment(&s1, &cp2).await,
        Err(WriteError::Definite(Refusal::Needed { .. }))
    ));

    // Roll onto s2 so s1 is fenced with E(s1) = 2.
    let _w2 = w1.reseal(Some(cp2.clone())).await.unwrap();

    // Checkpoint with through < E(s1) refuses Needed and keeps K_S alive.
    assert!(matches!(
        writer.drop_segment(&s1, &cp1).await,
        Err(WriteError::Definite(Refusal::Needed { .. }))
    ));
    // Forged checkpoint (tampered chain) refuses InvalidBasis and keeps K_S alive.
    let mut forged = cp2.clone();
    forged.chain[0] ^= 1;
    assert_eq!(
        writer.drop_segment(&s1, &forged).await,
        Err(WriteError::Definite(Refusal::InvalidBasis))
    );
    // Wrong db refuses InvalidBasis.
    let mut wrong_db = cp2.clone();
    wrong_db.db = world.db(999);
    assert_eq!(
        writer.drop_segment(&s1, &wrong_db).await,
        Err(WriteError::Definite(Refusal::InvalidBasis))
    );
    // Still readable because K_S was untouched by refused drops.
    let reader = world.log(2);
    assert_eq!(reader.read(&s1, Lsn(1), 10).await.unwrap().records.len(), 2);

    // Stop one keeper before drop so it retains stray ciphertext bytes!
    let m = members(&s1);
    world.keepers.stop(m[2]);

    // Valid covering checkpoint succeeds: K_S is deleted, live keepers drop bytes.
    writer.drop_segment(&s1, &cp2).await.unwrap();
    // Restart the offline keeper that still holds stray ciphertext bytes.
    world.keepers.restart(m[2]);
    // Reading s1 refuses Punctured because K_S is gone, even with stray bytes on m[2]!
    assert_eq!(reader.read(&s1, Lsn(1), 10).await, Err(Refusal::Punctured));
}

/// SPEC-REVIEW-1 item 7: K_S is created before the Hot CAS, is NEVER deleted on
/// a failed or ambiguous CAS by the genesis path, and orphaned K_S below an
/// installed head and outside its chain are deleted only after a later winning CAS.
#[tokio::test(start_paused = true)]
async fn ambiguous_or_failed_cas_never_deletes_k_s_and_later_cas_cleans_orphans() {
    use logkeeper::{Condition, RegisterError, RegisterStore, Tag};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct AmbiguousPutRegisters {
        inner: Arc<MemoryRegisters>,
        fail_after_write: AtomicBool,
        wrote: AtomicBool,
    }

    impl RegisterStore for AmbiguousPutRegisters {
        fn get<'a>(
            &'a self,
            key: &'a str,
        ) -> logkeeper_contract::BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>>
        {
            if self.fail_after_write.load(Ordering::Relaxed)
                && self.wrote.load(Ordering::Relaxed)
            {
                return Box::pin(async { Err(RegisterError::Ambiguous) });
            }
            self.inner.get(key)
        }

        fn put<'a>(
            &'a self,
            key: &'a str,
            body: Bytes,
            condition: Condition,
        ) -> logkeeper_contract::BoxFuture<'a, Result<Tag, RegisterError>> {
            Box::pin(async move {
                let tag = self.inner.put(key, body, condition).await?;
                if self.fail_after_write.load(Ordering::Relaxed) {
                    self.wrote.store(true, Ordering::Relaxed);
                    return Err(RegisterError::Ambiguous);
                }
                Ok(tag)
            })
        }
    }

    let world = World::new(Q);
    let regs = Arc::new(AmbiguousPutRegisters {
        inner: world.registers.clone(),
        fail_after_write: AtomicBool::new(false),
        wrote: AtomicBool::new(false),
    });
    let make_log = |who: u8| {
        let log = Log::new(
            world.keepers.port(key(who), NodeId(u128::from(who)), cell(), pool()),
            regs.clone(),
            world.segment_keys.clone(),
            KeeperSet::new(world.keepers.members()),
            cell(),
            pool(),
            world.config.clone(),
            world.keepers.identities(),
            world.roots.clone(),
        )
        .unwrap();
        log
    };

    let db = world.db(66);
    let w1 = make_log(1);
    let w2 = make_log(2);
    let cold = w1.birth(&db, Birth::empty(db.db, Bytes::from_static(b"empty"))).await.unwrap();

    // 1. Ambiguous CAS that ACTUALLY succeeded in the register: seal returns
    //    Unknown(Register), but K_S MUST stay live and the installed segment MUST NOT be fenced!
    regs.fail_after_write.store(true, Ordering::Relaxed);
    assert_eq!(
        w1.seal(
            &db,
            cold.version,
            Next::Hot {
                checkpoint: None,
            }
        )
        .await,
        Err(WriteError::Unknown(Unknown { cause: UnknownCause::Register }))
    );
    regs.fail_after_write.store(false, Ordering::Relaxed);
    let installed = w1.head(&db).await.unwrap().unwrap();
    let s_ambig = hot(&installed);
    assert!(
        world.segment_keys.has_live(s_ambig.id),
        "ambiguous CAS that became head MUST keep K_S live"
    );
    assert!(
        !w1.query(&s_ambig).await.unwrap().fenced,
        "ambiguous CAS that became head MUST NOT be fenced by the genesis path"
    );

    // 2. Failed CAS (`Moved`): w2 races against w1 using stale version `cold.version`
    //    while w1 advances the head. First capture what K_S keys exist before & after.
    tokio::time::sleep(Q * 2).await;
    let (moved_by_w1, _held_by_w1) = hot_parts(
        w1.seal(
            &db,
            installed.version,
            Next::Hot {
                checkpoint: None,
            },
        )
        .await
        .unwrap(),
    );
    let s_winner = hot(&moved_by_w1);
    assert!(world.segment_keys.has_live(s_winner.id));
    // s_ambig was in the head chain of s_winner -> s_ambig's K_S MUST stay live!
    assert!(world.segment_keys.has_live(s_ambig.id));

    // Now have w2 attempt a seal at a stale version (guaranteed `!won` -> Moved).
    // Even if w2 prepares a segment before losing the CAS, w2 MUST NOT delete its K_S
    // on the genesis path; instead w2 records it as an orphan and deletes it only after
    // a subsequent winning CAS by w2!
    let before_orphan = w2.head(&db).await.unwrap().unwrap();
    let s_before = hot(&before_orphan);
    tokio::time::sleep(Q * 2).await;
    // Race w1 and w2 at `before_orphan.version`: one wins, one loses (`Moved`).
    let (r1, r2) = tokio::join!(
        w1.seal(
            &db,
            before_orphan.version,
            Next::Hot {
                checkpoint: None,
            }
        ),
        w2.seal(
            &db,
            before_orphan.version,
            Next::Hot {
                checkpoint: None,
            }
        ),
    );
    let (loser_log, winner_log, winner_sealed) = match (r1, r2) {
        (Ok(h), Err(WriteError::Definite(Refusal::HeadMoved { .. }))) => (w2, w1, h),
        (Err(WriteError::Definite(Refusal::HeadMoved { .. })), Ok(h)) => (w1, w2, h),
        other => panic!("expected one win and one Moved, got {other:?}"),
    };
    let (winner_head, winner_writer) = hot_parts(winner_sealed);
    let s_won = hot(&winner_head);
    assert_ne!(s_won.id, s_before.id);
    // Find the loser's orphan segment id from the keeper state (it is fenced and not s_won/s_before/s_ambig).
    let orphan_id = world
        .keepers
        .all()
        .into_iter()
        .map(|(_, seg, _)| seg)
        .find(|seg| *seg != s_ambig.id && *seg != s_before.id && *seg != s_won.id)
        .expect("loser prepared an orphan segment");
    // The loser's failed CAS deleted nothing (`orphan_gc.rs` checks a failed
    // or ambiguous CAS deletes no key); the winner's own winning seal may
    // already have collected the loser's K_S (KS-ORPHAN-v1: it expected the
    // version the winner moved past, and no head names it).
    assert!(
        world.segment_keys.has_live(orphan_id) || world.segment_keys.is_deleted(orphan_id),
        "the loser's K_S was created"
    );

    // Winner crashes (stops beacons); after silence, the loser wins a CAS
    // installing `s_next`, and `drop_orphans` deletes the orphaned K_S below it.
    drop(winner_writer);
    drop(winner_log);
    tokio::time::sleep(Q * 2).await;
    let (next_head, _w_next) = hot_parts(
        loser_log
            .seal(
                &db,
                winner_head.version,
                Next::Hot {
                    checkpoint: None,
                },
            )
            .await
            .unwrap(),
    );
    let s_next = hot(&next_head);
    assert!(world.segment_keys.has_live(s_next.id));
    assert!(
        world.segment_keys.is_deleted(orphan_id),
        "winning CAS cleans up orphaned K_S below it and outside its head chain"
    );
    // Active head chain segments were NOT touched.
    assert!(world.segment_keys.has_live(s_won.id));
}

/// SPEC-REVIEW-1 item 9: drop fails closed — if deleting `K_S` fails, the
/// segment is not reported dropped, keeper bytes remain intact, and retrying
/// `drop_segment` once the key home recovers succeeds.
#[tokio::test(start_paused = true)]
async fn drop_segment_fails_closed_when_key_delete_fails_and_retries() {
    use logkeeper_contract::{
        DbRef, HeadVersion, Key32, ListedSegmentKey, SegmentId, SegmentKey, SegmentKeyError,
        SegmentKeys,
    };
    use std::sync::atomic::{AtomicBool, Ordering};

    struct FailingDeleteKeys {
        inner: Arc<MemorySegmentKeys>,
        fail_delete: AtomicBool,
    }

    impl SegmentKeys for FailingDeleteKeys {
        fn create<'a>(
            &'a self,
            db: &'a DbRef,
            segment: SegmentId,
            expected: HeadVersion,
            key: &'a Key32,
        ) -> logkeeper_contract::BoxFuture<'a, Result<(), SegmentKeyError>> {
            self.inner.create(db, segment, expected, key)
        }

        fn get<'a>(
            &'a self,
            db: &'a DbRef,
            segment: SegmentId,
        ) -> logkeeper_contract::BoxFuture<'a, Result<SegmentKey, SegmentKeyError>> {
            self.inner.get(db, segment)
        }

        fn delete<'a>(
            &'a self,
            db: &'a DbRef,
            segment: SegmentId,
        ) -> logkeeper_contract::BoxFuture<'a, Result<(), SegmentKeyError>> {
            if self.fail_delete.load(Ordering::Relaxed) {
                return Box::pin(async {
                    Err(SegmentKeyError::Unavailable("key home unreachable".into()))
                });
            }
            self.inner.delete(db, segment)
        }

        fn list<'a>(
            &'a self,
            db: &'a DbRef,
        ) -> logkeeper_contract::BoxFuture<'a, Result<Vec<ListedSegmentKey>, SegmentKeyError>> {
            self.inner.list(db)
        }
    }

    let world = World::new(Q);
    let keys = Arc::new(FailingDeleteKeys {
        inner: world.segment_keys.clone(),
        fail_delete: AtomicBool::new(true),
    });
    let writer = Log::new(
        world.keepers.port(key(1), NodeId(1), cell(), pool()),
        world.registers.clone(),
        keys.clone(),
        KeeperSet::new(world.keepers.members()),
        cell(),
        pool(),
        world.config.clone(),
        world.keepers.identities(),
        world.roots.clone(),
    )
    .unwrap();

    let db = world.db(67);
    let (head, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&head);
    let a1 = w1.append(Lsn(1), vec![rec(b"keep-me")]).await.unwrap();
    let root = Bytes::from_static(b"root@1");
    let cp = w1
        .checkpoint(Lsn(1), root_digest(&root), Lsn(0))
        .unwrap();
    world.roots.put(
        root,
        db.clone(),
        Lsn(1),
        a1.chain,
        RootBasis::Checkpoint(Box::new(cp.clone())),
    );
    let _w2 = w1.reseal(Some(cp.clone())).await.unwrap();

    // Delete fails -> drop_segment fails closed (`Unknown(Keepers)`: the delete was
    // sent; retry) and keepers keep bytes.
    assert_eq!(writer.drop_segment(&s1, &cp).await, Err(WriteError::Unknown(Unknown { cause: UnknownCause::Keepers })));
    assert!(world.segment_keys.has_live(s1.id));
    assert_eq!(writer.read(&s1, Lsn(1), 10).await.unwrap().records.len(), 1);

    // Key home recovers -> retry succeeds, K_S is deleted, reads return Punctured.
    keys.fail_delete.store(false, Ordering::Relaxed);
    writer.drop_segment(&s1, &cp).await.unwrap();
    assert!(world.segment_keys.is_deleted(s1.id));
    assert_eq!(writer.read(&s1, Lsn(1), 10).await, Err(Refusal::Punctured));
}

/// Chaos regression (seed 0): reading a dropped segment whose successor was
/// also dropped (so `recorded_end` cannot walk past the tombstoned successor)
/// must return `Refusal::Punctured`, not `Refusal::Fenced`.
#[tokio::test(start_paused = true)]
async fn reading_dropped_segment_after_successor_drop_returns_punctured() {
    let world = World::new(Q);
    let db = world.db(71);
    let writer = world.log(1);
    let reader = world.log(2);

    let (h1, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&h1);
    w1.append(Lsn(1), vec![rec(b"s1")]).await.unwrap();

    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    let a2 = w2.append(Lsn(2), vec![rec(b"s2")]).await.unwrap();
    let root = Bytes::from_static(b"root@2");
    let cp2 = w2
        .checkpoint(Lsn(2), root_digest(&root), Lsn(0))
        .unwrap();
    world.roots.put(
        root,
        db.clone(),
        Lsn(2),
        a2.chain,
        RootBasis::Checkpoint(Box::new(cp2.clone())),
    );
    let _w3 = w2.reseal(Some(cp2.clone())).await.unwrap();

    // Drop both s1 and s2; a fresh reader with no cached `ends` cannot walk
    // through tombstoned s2 to reach s1, yet `read(&s1, ..)` must report Punctured.
    writer.drop_segment(&s1, &cp2).await.unwrap();
    writer.drop_segment(&s2, &cp2).await.unwrap();
    assert_eq!(reader.read(&s1, Lsn(1), 16).await, Err(Refusal::Punctured));
}

/// Chaos regression (seed 561): when a minority keeper missed the quorum fence
/// while offline and returns unfenced before `drop_segment`, `drop_segment`
/// must not return `NotFenced` after deleting `K_S`; instead it treats keeper
/// byte drop as hygiene, fences and drops the lagging minority keeper, and
/// returns `Ok(())`.
#[tokio::test(start_paused = true)]
async fn drop_segment_succeeds_and_fences_lagging_minority_keeper() {
    let world = World::new(Q);
    let db = world.db(72);
    let writer = world.log(1);
    let reader = world.log(2);

    let (h1, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&h1);
    let a1 = w1.append(Lsn(1), vec![rec(b"s1")]).await.unwrap();
    let root = Bytes::from_static(b"root@1");
    let cp1 = w1
        .checkpoint(Lsn(1), root_digest(&root), Lsn(0))
        .unwrap();
    world.roots.put(
        root,
        db.clone(),
        Lsn(1),
        a1.chain,
        RootBasis::Checkpoint(Box::new(cp1.clone())),
    );

    // Take one keeper offline while resealing s1 -> s2 so that keeper never
    // saw the fence on s1.
    let lagging = s1.genesis.members[0].keeper;
    world.keepers.stop(lagging);
    let _w2 = w1.reseal(Some(cp1.clone())).await.unwrap();

    // Lagging keeper returns (still `fenced == false` for s1!).
    world.keepers.restart(lagging);
    assert!(!world.keepers.state(lagging, s1.id).unwrap().is_fenced());

    // Drop s1: admit_drop sees quorum fenced, K_S is deleted, lagging keeper
    // is fenced & dropped as hygiene, and `drop_segment` returns Ok(()).
    writer.drop_segment(&s1, &cp1).await.unwrap();
    assert!(world.segment_keys.is_deleted(s1.id));
    assert!(world.keepers.state(lagging, s1.id).unwrap().is_fenced());
    assert_eq!(reader.read(&s1, Lsn(1), 16).await, Err(Refusal::Punctured));
}
