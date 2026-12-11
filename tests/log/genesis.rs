use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use logkeeper::{KeeperPort, KeeperSet, Log};
use logkeeper_contract::{
    Birth, ColdImage, Cut, FeedKey,
    DbRef, EndCause, FenceCertificate, Head, HeadVersion, Lsn, Next, NoRoots, NodeId, Predecessor,
    Refusal, RootBasis, SignedFenced, Unknown, UnknownCause, WriteError, fork_chain, root_digest,
};
use logkeeper_proto::{SegReply, SegRequest};
use logkeeper_testkit::MemorySegmentKeys;

use super::support::{Q, World, cell, hot, key, members, pool, rec, wake};

#[tokio::test]
async fn genesis_uses_the_nodes_wall_clock() {
    let world = World::new(Q);
    let issued = SystemTime::now() - Duration::from_secs(5);
    let log = world.log(1).with_wall_clock(move || issued);

    let (head, writer) = wake(&log, &world.db(1), 1).await;
    assert_eq!(hot(&head).genesis.nonce >> 64, issued.duration_since(UNIX_EPOCH).unwrap().as_millis());
    writer.append(Lsn(1), vec![rec(b"record")]).await.unwrap();
}

#[tokio::test]
async fn a_stripped_or_minority_head_is_refused_by_the_wake_path() {
    use logkeeper::{Condition, RegisterStore, head_key};
    use logkeeper_contract::{CheckpointEvidence, HeadRecord, HeadVersion};
    let world = World::new(Q);
    let writer = world.log(1);
    let plant = |db: &DbRef, head: Head| {
        let record = HeadRecord {
            db: db.clone(),
            feed_key: head.segment().map_or_else(
                || logkeeper_contract::FeedKey::for_database(db.db),
                |segment| segment.genesis.feed_key,
            ),
            version: HeadVersion(1),
            nonce: 7,
            head,
            annex: Bytes::new(),
        };
        let registers = world.registers.clone();
        async move {
            registers
                .put(
                    &head_key(&record.db),
                    Bytes::from(record.bytes()),
                    Condition::Absent,
                )
                .await
                .unwrap();
        }
    };
    let db = world.db(40);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    let a1 = w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let chain = a1.chain;
    let parked = writer
        .seal(
            &db,
            head.version,
            Next::Park {
                root: Bytes::from_static(b"r@1"),
                through: Lsn(1),
                chain,
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap()
        .into_head();
    let Head::Cold(ColdImage { basis, .. }) = parked.value.clone() else {
        panic!()
    };
    let RootBasis::Checkpoint(ref cp) = basis else {
        panic!()
    };
    let CheckpointEvidence::Sealed {
        ref fence_certificate,
        ..
    } = cp.evidence
    else {
        panic!()
    };
    let mut minority = fence_certificate.clone();
    minority.replies.truncate(1);
    let minority_cp = |target_db: &DbRef| {
        let mut c = (**cp).clone();
        c.db = target_db.clone();
        if let CheckpointEvidence::Sealed {
            genesis,
            fence_certificate,
        } = &mut c.evidence
        {
            genesis.db = target_db.clone();
            *fence_certificate = minority.clone();
        }
        RootBasis::Checkpoint(Box::new(c))
    };
    let cold = |basis| Head::Cold(ColdImage {
        root: Bytes::from_static(b"r@1"),
        basis,
        cut: Cut { through: Lsn(1), chain, last_masking: Lsn(0) },
    });
    let target0 = world.db(41);
    plant(&target0, cold(RootBasis::Empty)).await;
    let cur0 = writer.head(&target0).await.unwrap().unwrap();
    assert_eq!(
        writer
            .seal(
                &target0,
                cur0.version,
                Next::Hot { checkpoint: None }
            )
            .await,
        Err(WriteError::Definite(Refusal::InvalidBasis))
    );
    let target1 = world.db(42);
    plant(&target1, cold(minority_cp(&target1))).await;
    let cur1 = writer.head(&target1).await.unwrap().unwrap();
    assert_eq!(
        writer
            .seal(
                &target1,
                cur1.version,
                Next::Hot { checkpoint: None }
            )
            .await,
        Err(WriteError::Definite(Refusal::InvalidFence))
    );

    let end = |basis, cause| Head::End {
        end: Lsn(1),
        root: Some(Bytes::from_static(b"r@1")),
        chain,
        basis,
        cause,
        last_masking: Lsn(0),
    };
    let terminal = || EndCause::Terminal {
        last: None,
        memo: Bytes::new(),
    };
    assert_eq!(
        end(minority_cp(&db), terminal()).check_basis(&db, &*world.keepers.identities(), None),
        Err(Refusal::InvalidFence)
    );
    // A `Lost` cause over a basis that is not `Lost`.
    assert_eq!(
        end(basis.clone(), EndCause::Lost { successor: None })
            .check_basis(&db, &*world.keepers.identities(), None),
        Err(Refusal::UnprovenLoss)
    );
    assert_eq!(
        end(basis, terminal()).check_basis(&db, &*world.keepers.identities(), None),
        Ok(())
    );
}

/// Step 0: the new writer checks the recorded end against what the old
/// writer signed and what the fence quorum signed. A genesis whose `E` is
/// below its fence certificate's max `accepted`, whose certificate carries
/// a forged keeper signature or fewer than a quorum, whose `E` is below a
/// commit index the old writer signed, or whose `E` is not bound to the old
/// writer's seal there, is refused before the new writer appends.
#[tokio::test(start_paused = true)]
async fn a_successor_below_a_signed_commit_is_refused_by_the_new_writer() {
    let world = World::new(Q);
    let db = world.db(41);
    let writer = world.log(1);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    for (at, bytes) in [(1, b"a"), (2, b"b"), (3, b"c")] {
        w
            .append(Lsn(at), vec![rec(bytes)])
            .await
            .unwrap();
    }
    // A beacon carries the signed commit index 3.
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(w);
    drop(writer);
    tokio::time::sleep(Q * 2).await;
    let m = members(&segment);
    assert_eq!(
        world.keepers.state(m[0], segment.id).unwrap().commit,
        Lsn(3)
    );

    let sealer = world.log(2);
    let certificate = sealer.fence(&segment).await.unwrap();
    assert_eq!(certificate.end().map(|(end, _)| end), Some(Lsn(3)));
    assert_eq!(
        certificate
            .check(&segment, &*world.keepers.identities())
            .map(|(end, _, quorum)| (end, quorum)),
        Ok((Lsn(3), true))
    );
    let port = world.keepers.port(key(2), NodeId(2), cell(), pool());
    let Ok(SegReply::Records { seals, .. }) = port
        .call(
            m[0],
            SegRequest::Read {
                segment: segment.id,
                from: Lsn(1),
                max: 16,
            },
        )
        .await
    else {
        panic!("a read of the predecessor")
    };
    let seal_at = |p: u64| *seals.iter().find(|s| s.last == Lsn(p)).unwrap();
    let with_fence = |end: u64,
                      seal: logkeeper_contract::BatchSeal,
                      fence: FenceCertificate| {
        let mut genesis = hot(&head).genesis;
        genesis.base = Lsn(end + 1);
        genesis.nonce += 1;
        genesis.predecessor = Predecessor::Segment {
            id: segment.id,
            base: segment.genesis.base,
            end: Lsn(end),
            members: segment.genesis.members.clone(),
            chain: seal.chain,
            seal: Some(seal),
            fence,
            checkpoint: None,
        };
        genesis
    };
    let successor = |end: u64, seal| with_fence(end, seal, certificate.clone());
    // A buggy fencer's E = 1, below the certificate's max 3: refused.
    assert_eq!(
        sealer.admit_successor(&successor(1, seal_at(1)), &segment).await,
        Err(Refusal::InvalidFence)
    );
    // A forged keeper signature, or fewer than a quorum: refused.
    let mut forged = certificate.clone();
    forged.replies[0].signature.signature[0] ^= 1;
    assert_eq!(
        sealer.admit_successor(&with_fence(3, seal_at(3), forged), &segment).await,
        Err(Refusal::InvalidFence)
    );
    // A reply signed by a key the cell CA never issued for that keeper.
    let mut impostor = certificate.clone();
    impostor.replies[0] = SignedFenced::sign(
        &logkeeper_testkit::TestIdentities::untrusted(impostor.replies[0].keeper, 9),
        segment.id,
        Lsn(3),
        seal_at(3).chain,
        impostor.replies[0].at_ms,
    )
    .unwrap();
    assert_eq!(
        sealer.admit_successor(&with_fence(3, seal_at(3), impostor), &segment).await,
        Err(Refusal::InvalidFence)
    );
    let mut minority = certificate.clone();
    minority.replies.truncate(1);
    assert_eq!(
        sealer.admit_successor(&with_fence(3, seal_at(3), minority), &segment).await,
        Err(Refusal::InvalidFence)
    );
    // Keepers that signed `accepted = 1` (they lost the tail): the
    // certificate admits E = 1, but the old writer signed commit 3.
    let lost_tail = FenceCertificate {
        replies: m[..2]
            .iter()
            .map(|k| {
                SignedFenced::sign(
                    &world.keepers.identities().issue(*k),
                    segment.id,
                    Lsn(1),
                    seal_at(1).chain,
                    1_000,
                )
                .unwrap()
            })
            .collect(),
    };
    assert_eq!(
        sealer.admit_successor(&with_fence(1, seal_at(1), lost_tail), &segment).await,
        Err(Refusal::Corrupted)
    );
    // E = 3 bound to the seal at 1: refused.
    let mut unbound = successor(3, seal_at(3));
    if let Predecessor::Segment { seal, .. } = &mut unbound.predecessor {
        *seal = Some(seal_at(1));
    }
    assert_eq!(
        sealer.admit_successor(&unbound, &segment).await,
        Err(Refusal::Corrupted)
    );
    // The true end is admitted.
    assert_eq!(
        sealer.admit_successor(&successor(3, seal_at(3)), &segment).await,
        Ok(())
    );
}

// ---- API-v1 condition 4: the root store is a constructor argument ----

/// API-v1 condition 4 fixes the root store
/// when a log is built. A handle built over `NoRoots` fails closed on every
/// verification that needs a root and writes nothing; one built over the
/// store verifies the same fork.
#[tokio::test]
async fn the_root_fetch_is_fixed_at_construction() {
    let world = World::new(Q);
    let writer = world.log(1);
    let db = world.db(49);
    let (head, w) = wake(&writer, &db, 1).await;
    let segment = hot(&head);
    let app = w.append(Lsn(1), vec![rec(b"a")]).await.unwrap();
    let root = Bytes::from_static(b"r@1");
    let cp = w
        .checkpoint(Lsn(1), root_digest(&root), Lsn(0))
        .unwrap();
    world.roots.put(
        root,
        db.clone(),
        Lsn(1),
        app.chain,
        RootBasis::Checkpoint(Box::new(cp.clone())),
    );
    let child = world.db(149);
    let fork = || RootBasis::Fork {
        parent: Box::new(cp.clone()),
        cap: Lsn(1),
    };
    let rootless = world.log_with(2, pool(), Arc::new(NoRoots));
    assert_eq!(
        rootless
            .birth(
                &child,
                Birth {
                    feed_key: FeedKey::for_database(child.db),
                    after: HeadVersion(0),
                    image: ColdImage {
                        root: Bytes::from_static(b"fork"),
                        basis: fork(),
                        cut: Cut {
                            through: Lsn(1),
                            chain: fork_chain(&cp, Lsn(1)),
                            last_masking: Lsn(0),
                        },
                    },
                },
            )
            .await,
        Err(WriteError::Definite(Refusal::RootUnavailable))
    );
    assert_eq!(rootless.head(&child).await.unwrap(), None);
    let rooted = world.log_with(3, pool(), world.roots.clone());
    let adopted = rooted
        .birth(
            &child,
            Birth {
                feed_key: FeedKey::for_database(child.db),
                after: HeadVersion(0),
                image: ColdImage {
                    root: Bytes::from_static(b"fork"),
                    basis: fork(),
                    cut: Cut {
                        through: Lsn(1),
                        chain: fork_chain(&cp, Lsn(1)),
                        last_masking: Lsn(0),
                    },
                },
            },
        )
        .await
        .unwrap();
    assert_eq!(adopted.version, HeadVersion(1));
    assert_eq!(rootless.head(&child).await.unwrap(), Some(adopted));
}

/// IDEAL §0.1: head CAS waits for `K_S` creation — if writing `K_S` to the key
/// home fails, no segment becomes head without its key and the unused keeper
/// genesis is fenced.
#[tokio::test(start_paused = true)]
async fn failed_k_s_create_never_installs_segment_as_head() {
    use logkeeper_contract::{
        DbRef, HeadVersion, Key32, ListedSegmentKey, SegmentId, SegmentKey, SegmentKeyError,
        SegmentKeys,
    };

    struct FailingCreateKeys(Arc<MemorySegmentKeys>);

    impl SegmentKeys for FailingCreateKeys {
        fn create<'a>(
            &'a self,
            _db: &'a DbRef,
            _segment: SegmentId,
            _expected: HeadVersion,
            _key: &'a Key32,
        ) -> logkeeper_contract::BoxFuture<'a, Result<(), SegmentKeyError>> {
            Box::pin(async { Err(SegmentKeyError::Unavailable("key home write failed".into())) })
        }

        fn get<'a>(
            &'a self,
            db: &'a DbRef,
            segment: SegmentId,
        ) -> logkeeper_contract::BoxFuture<'a, Result<SegmentKey, SegmentKeyError>> {
            self.0.get(db, segment)
        }

        fn delete<'a>(
            &'a self,
            db: &'a DbRef,
            segment: SegmentId,
        ) -> logkeeper_contract::BoxFuture<'a, Result<(), SegmentKeyError>> {
            self.0.delete(db, segment)
        }

        fn list<'a>(
            &'a self,
            db: &'a DbRef,
        ) -> logkeeper_contract::BoxFuture<'a, Result<Vec<ListedSegmentKey>, SegmentKeyError>> {
            self.0.list(db)
        }
    }

    let world = World::new(Q);
    let keys = Arc::new(FailingCreateKeys(world.segment_keys.clone()));
    let writer = Log::new(
        world.keepers.port(key(1), NodeId(1), cell(), pool()),
        world.registers.clone(),
        keys,
        KeeperSet::new(world.keepers.members()),
        cell(),
        pool(),
        world.config.clone(),
        world.keepers.identities(),
        Arc::new(NoRoots),
    )
    .unwrap();
    let db = world.db(68);
    let cold = writer
        .birth(&db, Birth::empty(db.db, Bytes::from_static(b"empty")))
        .await
        .unwrap();

    let err = writer
        .seal(&db, cold.version, Next::Hot { checkpoint: None })
        .await
        .unwrap_err();
    assert_eq!(err, WriteError::Unknown(Unknown { cause: UnknownCause::Keepers }));
    // Head register was never advanced to Hot without K_S.
    let after = writer.head(&db).await.unwrap().unwrap();
    assert_eq!(after.version, cold.version);
    assert!(matches!(after.value, Head::Cold(_)));
    // Any keeper that took the parallel genesis was fenced by `prepare`.
    let created = world.keepers.all();
    assert!(!created.is_empty(), "parallel keeper genesis ran");
    for (_, _, state) in created {
        assert!(state.is_fenced(), "unused genesis without K_S must be fenced");
    }
}

/// KEYREUSE-v1: every genesis attempt draws its own data key. With one keeper
/// per zone stopped, most wakes lose a genesis attempt and leave an orphan K_S
/// beside the installed segment's. Every K_S ever created wraps a distinct
/// data key, so an orphan K_S opens nothing the installed segment sealed, and
/// dropping the installed K_S erases its records even while orphans live.
#[tokio::test(start_paused = true)]
async fn a_genesis_retry_leaves_an_orphan_k_s_that_decrypts_nothing() {
    use logkeeper_contract::{open_record_payload, seal_record_payload};

    let world = World::new(Q);
    for m in world.keepers.members().iter().filter(|m| m.keeper.0 > 3) {
        world.keepers.stop(m.keeper);
    }
    let writer = world.log(1);
    let mut installed = Vec::new();
    for n in 0..16u128 {
        let db = world.db(7000 + n);
        installed.push(hot(&wake(&writer, &db, 1).await.0).id);
    }
    let created = world.segment_keys.created();
    let orphans: Vec<_> = created
        .iter()
        .filter(|(segment, _)| !installed.contains(segment))
        .collect();
    assert!(
        orphans.len() >= 2,
        "stopped keepers force genesis retries: {} K_S for {} segments",
        created.len(),
        installed.len()
    );
    assert_eq!(
        world.segment_keys.shared_data_key(),
        None,
        "two K_S wrap the same data key"
    );
    for (segment, key) in created.iter().filter(|(s, _)| installed.contains(s)) {
        let sealed = seal_record_payload(key, *segment, Lsn(1), false, b"secret").unwrap();
        assert_eq!(
            open_record_payload(key, *segment, Lsn(1), false, &sealed).unwrap(),
            b"secret"
        );
        for (_, orphan_key) in &orphans {
            assert!(
                open_record_payload(orphan_key, *segment, Lsn(1), false, &sealed).is_err(),
                "an orphan K_S opens the installed segment {segment:?}"
            );
        }
    }
}

/// `Full`, class D: every genesis candidate refuses `Full`, so the CAS is
/// never attempted: the head is unchanged and no keeper holds a segment.
/// (Stand-in: `MemoryKeepers` keepers have no capacity knob, so the port
/// answers each `Genesis` with the keeper's own `Refused(Full)`.)
#[tokio::test(start_paused = true)]
async fn genesis_refused_full_leaves_the_head_unchanged() {
    let world = World::new(Q);
    let db = world.db(93);
    let (writer, port) = world.expiring_log(1);
    let cold = writer.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    port.full.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        writer
            .seal(&db, cold.version, Next::Hot { checkpoint: None })
            .await,
        Err(WriteError::Definite(Refusal::Full))
    );
    assert_eq!(writer.head(&db).await.unwrap(), Some(cold));
    assert!(world.keepers.all().is_empty(), "no keeper holds a segment");
}
