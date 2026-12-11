use bytes::Bytes;
use logkeeper::KeeperPort;
use logkeeper_contract::{
    Checkpoint, Lsn, Next, NodeId, Refusal, RootBasis, Unknown, UnknownCause, WriteError,
    root_digest,
};
use logkeeper_proto::{SegReply, SegRequest};

use super::support::{Q, World, cell, hot, hot_parts, key, members, pool, rec, wake};

/// Chaos regression (seed 42): `Log::trim` must not trim ahead of a lagging
/// keeper; otherwise a subsequent single-keeper WAL loss on one of the two
/// ahead keepers leaves the lagging keeper unrepairable (the surviving ahead
/// keeper trimmed the bridge records).
#[tokio::test(start_paused = true)]
async fn trim_does_not_strand_lagging_keeper_on_single_keeper_wal_loss() {
    let world = World::new(Q);
    let db = world.db(70);
    let writer = world.log(1);
    let successor = world.log(2);

    let (head, w) = wake(&writer, &db, 1).await;
    let seg = hot(&head);
    let k0 = seg.genesis.members[0].keeper;
    let k1 = seg.genesis.members[1].keeper;

    // Append LSN 1 to all three keepers.
    w.send(Lsn(1), vec![rec(b"one")]).unwrap().await.unwrap();
    // Isolate k0 while appending LSNs 2..=3 to {k1, k2}, then flush a
    // checkpoint at LSN 3 and call `trim`.
    world.keepers.stop(k0);
    let a2 = w
        .send(Lsn(2), vec![rec(b"two"), rec(b"three")])
        .unwrap()
        .await
        .unwrap();
    let root = Bytes::from_static(b"root@3");
    let cp = w
        .checkpoint(Lsn(3), root_digest(&root), Lsn(0))
        .unwrap();
    world.roots.put(
        root,
        db.clone(),
        Lsn(3),
        a2.chain,
        RootBasis::Checkpoint(Box::new(cp.clone())),
    );
    writer.trim(&seg, &cp).await.unwrap();

    // k0 returns (still lagging at accepted=1), while k1 suffers single-keeper
    // WAL loss. Successor seals after silence: k2 must still hold 2..=3 so
    // tail repair onto k0 succeeds.
    world.keepers.restart(k0);
    world.keepers.restart_without_wal(k1);
    drop(w);
    drop(writer);
    tokio::time::sleep(Q * 2).await;

    let moved = successor
        .seal(
            &db,
            head.version,
            Next::Hot {
                checkpoint: Some(cp),
            },
        )
        .await
        .expect("tail repair onto lagging keeper must succeed after single-keeper WAL loss")
        .into_head();
    assert_eq!(hot(&moved).genesis.base, Lsn(4));
}

/// Registers a root for `cp` so `Checkpoint::verify` can fetch it.
fn put_root(world: &World, cp: &Checkpoint, bytes: &'static [u8]) {
    world.roots.put(
        Bytes::from_static(bytes),
        cp.db.clone(),
        cp.through,
        cp.chain,
        RootBasis::Checkpoint(Box::new(cp.clone())),
    );
}

/// `checkpoint` over a sealed predecessor (RTDB resumes a pending cut across
/// a self-seal): a roll at `E(S1) = 3`, then `checkpoint(S2, 3)` is `Sealed`
/// over S1's header with the link's quorum fence certificate, verifies, and
/// lets `drop_segment(S1)` delete `K_S`.
#[tokio::test(start_paused = true)]
async fn checkpoint_covers_a_cut_at_the_end_of_a_sealed_predecessor() {
    use logkeeper_contract::CheckpointEvidence;
    let world = World::new(Q);
    let db = world.db(81);
    let writer = world.log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    w1.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    let end = w1
        .send(Lsn(2), vec![rec(b"b"), rec(b"c")])
        .unwrap()
        .await
        .unwrap();
    // The cut is taken at 3; the writer then rolls before checkpointing it.
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    assert_eq!(s2.genesis.base, Lsn(4));
    // S2's own path still refuses positions it does not hold.
    assert_eq!(
        w2.checkpoint(Lsn(4), [0; 32], Lsn(0)),
        Err(Refusal::NotFound)
    );
    let root = Bytes::from_static(b"root@3");
    let cp = w2
        .checkpoint(Lsn(3), root_digest(&root), Lsn(0))
        .unwrap();
    let CheckpointEvidence::Sealed { genesis, .. } = &cp.evidence else {
        panic!("expected Sealed evidence, got {:?}", cp.evidence);
    };
    assert_eq!(genesis.id(), s1.id);
    assert_eq!(cp.chain, end.chain);
    put_root(&world, &cp, b"root@3");
    cp.verify(world.keepers.identities().as_ref(), world.roots.as_ref())
        .unwrap();
    writer.drop_segment(&s1, &cp).await.unwrap();
    assert_eq!(
        world.log(2).read(&s1, Lsn(1), 10).await,
        Err(Refusal::Punctured)
    );
}

/// A cut below `E(S1)` at a batch end of S1 is `Committed` with S1's own
/// writer seal when this process wrote S1 (a self-seal); it verifies, and
/// covers only through `through`. Not a batch end, below the chain, or past
/// the committed head is refused.
#[tokio::test(start_paused = true)]
async fn checkpoint_covers_a_batch_end_below_the_end_of_a_self_sealed_predecessor() {
    use logkeeper_contract::CheckpointEvidence;
    let world = World::new(Q);
    let db = world.db(82);
    let writer = world.log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    let cut = w1
        .send(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .unwrap()
        .await
        .unwrap();
    w1
        .send(Lsn(3), vec![rec(b"c"), rec(b"d")])
        .unwrap()
        .await
        .unwrap();
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    let cp = w2
        .checkpoint(Lsn(2), root_digest(b"root@2"), Lsn(0))
        .unwrap();
    let CheckpointEvidence::Committed {
        genesis,
        batch_seal,
    } = &cp.evidence
    else {
        panic!("expected Committed evidence, got {:?}", cp.evidence);
    };
    assert_eq!(genesis.id(), s1.id);
    assert_eq!((batch_seal.last, batch_seal.chain), (Lsn(2), cut.chain));
    put_root(&world, &cp, b"root@2");
    cp.verify(world.keepers.identities().as_ref(), world.roots.as_ref())
        .unwrap();
    // It covers S1 only through 2 < E(S1) = 4.
    assert_eq!(
        writer.drop_segment(&s1, &cp).await,
        Err(WriteError::Definite(Refusal::Needed { through: Lsn(4) }))
    );
    // Not a batch end of S1.
    assert_eq!(
        w2.checkpoint(Lsn(3), [0; 32], Lsn(0)),
        Err(Refusal::NotFound)
    );
    // Outside the chain (below S1's base).
    assert_eq!(
        w2.checkpoint(Lsn(0), [0; 32], Lsn(0)),
        Err(Refusal::NotFound)
    );
    // Past the committed head.
    assert_eq!(
        w2.checkpoint(Lsn(9), [0; 32], Lsn(0)),
        Err(Refusal::NotFound)
    );
    // `last_masking` outside `[masking_base, through]`.
    assert_eq!(
        w2.checkpoint(Lsn(2), [0; 32], Lsn(3)),
        Err(Refusal::InvalidBasis)
    );
    // Only the writer of S2 can checkpoint through it: another node holds
    // no `Writer` for S2 at all (API-v1 condition 3).
    assert_eq!(w2.segment(), &s2);
}

/// The writer dies right after its cut at a batch end below `E(S1)`; another
/// node seals S1 and installs S2. The batch seals S1's keepers hold carry
/// `commit < last` (signed before their own batch was acknowledged), so they
/// are no `Committed` evidence and `checkpoint` refuses `Needed { E(S1) }`.
/// The seal the caller captured with `committed_seal` at cut time is: the
/// successor builds a verifying checkpoint from it with `committed_from`,
/// which covers S1 only through the cut; the one through `E(S1)` drops S1.
#[tokio::test(start_paused = true)]
async fn after_failover_a_predecessor_cut_below_its_end_is_needed_at_the_end() {
    let world = World::new(Q);
    let db = world.db(83);
    let writer = world.log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    w1.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    w1.send(Lsn(2), vec![rec(b"b")]).unwrap().await.unwrap();
    // Every keeper stores the seal of every batch end, each with commit < last.
    for keeper in members(&s1) {
        let Ok(SegReply::Records { seals, .. }) = world
            .keepers
            .port(key(1), NodeId(1), cell(), pool())
            .call(
                keeper,
                SegRequest::Read {
                    segment: s1.id,
                    from: Lsn(1),
                    max: 10,
                },
            )
            .await
        else {
            panic!("expected records");
        };
        assert_eq!(
            seals.iter().map(|s| s.last).collect::<Vec<_>>(),
            [Lsn(1), Lsn(2)]
        );
        assert!(seals.iter().all(|s| s.commit < s.last));
    }
    // At cut time (cut at 1, below the eventual E = 2) the caller captures
    // the writer's committed seal with its pending cut.
    assert_eq!(w1.committed_seal(Lsn(3)), Err(Refusal::NotFound));
    // (Another node holds no `Writer` for S1, so it cannot ask at all.)
    let captured = w1.committed_seal(Lsn(1)).unwrap();
    assert_eq!(captured.last, Lsn(1));
    assert!(captured.commit >= Lsn(1));
    // The writer dies: its handle and its log.
    drop(w1);
    drop(writer);
    tokio::time::sleep(Q * 2).await;
    let other = world.log(2);
    let current = other.head(&db).await.unwrap().unwrap();
    let (taken, w2) = hot_parts(
        other
            .seal(
                &db,
                current.version,
                Next::Hot {
                    checkpoint: None,
                },
            )
            .await
            .unwrap(),
    );
    let s2 = hot(&taken);
    let end = s2.genesis.predecessor_end();
    assert_eq!(end, Lsn(2));
    assert_eq!(
        w2.checkpoint(Lsn(1), [0; 32], Lsn(0)),
        Err(Refusal::Needed { through: end })
    );
    // The successor builds the cut's checkpoint itself from the captured
    // seal and S1's header (from the predecessor walk).
    let pred = other.predecessor(&s2).await.unwrap().unwrap();
    assert_eq!(pred.id, s1.id);
    let below = Checkpoint::committed_from(
        pred.genesis.header(),
        Lsn(1),
        captured.chain,
        root_digest(b"root@1"),
        Lsn(0),
        captured,
    );
    put_root(&world, &below, b"root@1");
    below
        .verify(world.keepers.identities().as_ref(), world.roots.as_ref())
        .unwrap();
    // It covers S1 only through 1 < E(S1) = 2.
    assert_eq!(
        other.drop_segment(&s1, &below).await,
        Err(WriteError::Definite(Refusal::Needed { through: end }))
    );
    // A seal for another position does not verify as this cut's evidence.
    let mut forged = below.clone();
    forged.through = Lsn(2);
    assert!(forged.verify_evidence(world.keepers.identities().as_ref()).is_err());
    let cp = w2
        .checkpoint(end, root_digest(b"root@E"), Lsn(0))
        .unwrap();
    put_root(&world, &cp, b"root@E");
    other.drop_segment(&s1, &cp).await.unwrap();
}

/// Repeated self-seals with no appends make empty segments (`base = E + 1`
/// each time). They hold no position, so a cut in the last non-empty
/// segment is found past them, and one checkpoint through `E` covers the
/// non-empty segment and every empty one.
#[tokio::test(start_paused = true)]
async fn empty_self_sealed_segments_do_not_block_coverage() {
    let world = World::new(Q);
    let db = world.db(84);
    let writer = world.log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    w1
        .send(Lsn(1), vec![rec(b"a"), rec(b"b")])
        .unwrap()
        .await
        .unwrap();
    let mut chain = vec![s1.clone()];
    let mut current = w1;
    for _ in 0..3 {
        current = current.reseal(None).await.unwrap();
        let next = current.segment().clone();
        assert_eq!(next.genesis.base, Lsn(3), "an empty segment keeps base");
        chain.push(next);
    }
    let cp = current
        .checkpoint(Lsn(2), root_digest(b"root@2"), Lsn(0))
        .unwrap();
    assert_eq!(cp.genesis().id(), s1.id);
    put_root(&world, &cp, b"root@2");
    for segment in &chain[..3] {
        writer.drop_segment(segment, &cp).await.unwrap();
    }
}

/// A trim below a pending cut leaves the cut's batch seal readable from the
/// keepers: trim removes seals only below its covering checkpoint.
#[tokio::test(start_paused = true)]
async fn a_trim_below_a_pending_cut_keeps_its_seal_readable() {
    let world = World::new(Q);
    let db = world.db(85);
    let writer = world.log(1);
    let (woke, w1) = wake(&writer, &db, 1).await;
    let s1 = hot(&woke);
    let first = w1.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap();
    w1.send(Lsn(2), vec![rec(b"b")]).unwrap().await.unwrap();
    w1.send(Lsn(3), vec![rec(b"c")]).unwrap().await.unwrap();
    let cp = w1
        .checkpoint(Lsn(1), root_digest(b"root@1"), Lsn(0))
        .unwrap();
    assert_eq!(cp.chain, first.chain);
    put_root(&world, &cp, b"root@1");
    writer.trim(&s1, &cp).await.unwrap();
    // The pending cut at 2 (above the newest checkpoint) keeps its seal.
    let port = world.keepers.port(key(1), NodeId(1), cell(), pool());
    let mut holding = 0;
    for keeper in members(&s1) {
        if let Ok(SegReply::Records { seals, .. }) = port
            .call(
                keeper,
                SegRequest::Read {
                    segment: s1.id,
                    from: Lsn(2),
                    max: 10,
                },
            )
            .await
            && seals.iter().any(|s| s.last == Lsn(2))
        {
            holding += 1;
        }
    }
    assert!(holding >= 2, "a quorum holds the seal at 2");
    // And the writer still checkpoints through it after a roll.
    let w2 = w1.reseal(None).await.unwrap();
    let s2 = w2.segment().clone();
    let cp2 = w2
        .checkpoint(Lsn(2), root_digest(b"root@2"), Lsn(0))
        .unwrap();
    put_root(&world, &cp2, b"root@2");
    cp2.verify(world.keepers.identities().as_ref(), world.roots.as_ref())
        .unwrap();
    // A batch end of S2 that no quorum acknowledged is not committed yet:
    // `Uncommitted { commit }`, with S2's commit at its
    // predecessor's end 3.
    let m = members(&s2);
    world.keepers.stop(m[1]);
    world.keepers.stop(m[2]);
    assert_eq!(
        async { w2.send(Lsn(4), vec![rec(b"d")])?.await }.await,
        Err(WriteError::Unknown(Unknown {
            cause: UnknownCause::Append
        }))
    );
    assert_eq!(
        w2.committed_seal(Lsn(4)),
        Err(Refusal::Uncommitted { commit: Lsn(3) })
    );
    assert_eq!(
        w2.checkpoint(Lsn(4), root_digest(b"root@4"), Lsn(0)),
        Err(Refusal::Uncommitted { commit: Lsn(3) })
    );
}
