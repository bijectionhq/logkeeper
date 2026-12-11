use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;

use logkeeper_contract::{
    Birth,
    BatchSeal, CheckpointEvidence, DbRef, FetchedRoot, Fresh, Heads, HeadVersion, Lsn, Maintenance,
    Next, Predecessor, HeadReads, SegmentReads, Refusal, RootBasis, Signer, SignKind, WriteError, root_digest,
    verify_signature,
};

use super::support::{LogHarness, Roots, hot, hot_seal, hot_with, kept, record, resealed};

/// API-v1 §5.4: sends claim their positions in call order, several are in
/// flight at once, their outcomes complete in position order, and a send
/// out of turn is a definite `Gap` that claims nothing. The old race: the
/// later of two appends was refused `Gap` when its head read finished first.
pub async fn pipelined_sends_claim_in_call_order_and_commit_in_order<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(181);
    let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    let (head, writer) = hot_seal(&log, &db, cold.version).await;
    // Each append claims its position when called, however its future is
    // then awaited: the later one first here.
    let first = writer.send(Lsn(1), vec![record(b"a")]).unwrap();
    let second = writer.send(Lsn(2), vec![record(b"b")]).unwrap();
    assert_eq!(second.await.map(|appended| appended.end), Ok(Lsn(2)));
    assert_eq!(first.await.map(|appended| appended.end), Ok(Lsn(1)));
    let pending: Vec<_> = (3..=6)
        .map(|at| writer.send(Lsn(at), vec![record(b"p")]).unwrap())
        .collect();
    assert_eq!(
        pending.iter().map(|pending| (pending.at(), pending.last())).collect::<Vec<_>>(),
        (3..=6).map(|at| (Lsn(at), Lsn(at))).collect::<Vec<_>>(),
    );
    for (at, pending) in (3..=6).zip(pending) {
        assert_eq!(pending.await.map(|appended| appended.end), Ok(Lsn(at)));
    }
    assert_eq!(
        async { writer.send(Lsn(9), vec![record(b"out of turn")])?.await }.await,
        Err(WriteError::Definite(Refusal::Gap { accepted: Lsn(6) })),
    );
    assert_eq!(async { writer.send(Lsn(7), vec![record(b"in turn")])?.await }.await.map(|appended| appended.end), Ok(Lsn(7)));
    let query = harness.node(2).query(&hot(&head)).await.unwrap();
    assert_eq!(query.target, Lsn(7));
}

pub async fn a_separate_handles_roll_retires_the_writer_epoch<H: LogHarness>(harness: &H) {
    let owner = harness.node(1);
    let coordinator = harness.node(1);
    let db = harness.db(127);
    let cold = owner.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    let (installed, old) = hot_seal(&owner, &db, cold.version).await;
    let (current, _writer) = hot_seal(&coordinator, &db, installed.version).await;
    assert_ne!(hot(&installed).id, hot(&current).id);
    assert_eq!(
        async { old.send(Lsn(1), vec![record(b"late")])?.await }.await,
        Err(WriteError::Definite(Refusal::Fenced)),
    );
}


pub async fn fence_is_seen_by_query<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(150);
    let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    let (head, head_w) = hot_seal(&log, &db, cold.version).await;
    let segment = hot(&head);
    head_w
        .send(Lsn(1), vec![record(b"a")])
        .unwrap()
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
        async { head_w.send(Lsn(2), vec![record(b"b")])?.await }.await,
        Err(WriteError::Definite(Refusal::Fenced)) | Err(WriteError::Unknown(_))
    ));
}

pub async fn non_writer_fence_waits_for_silence<H: LogHarness>(harness: &H) {
    let (writer, other) = (harness.node(1), harness.node(2));
    let db = harness.db(170);
    let cold = writer.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    let (head, head_w) = hot_seal(&writer, &db, cold.version).await;
    assert_eq!(head_w.segment(), &hot(&head));
    head_w
        .send(Lsn(1), vec![record(b"a")])
        .unwrap()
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
                    .send(Lsn(2), vec![record(b"b")])
                    .unwrap()
                    .await
                    .map(|a| a.end),
                Ok(Lsn(2))
            );
        }
    }
}

pub async fn handover_checkpoints_verify_before_fencing<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let db = harness.db(290);
    let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    let (head, head_w) = hot_seal(&log, &db, cold.version).await;
    let seg = hot(&head);
    let app = head_w
        .send(Lsn(1), vec![record(b"a"), record(b"b")])
        .unwrap()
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
        // HEADS-v1: the one batch `(0, 2]`, after `chain_base`.
        assert_eq!(batch_seal.previous_last, Lsn(0));
        assert_eq!(batch_seal.previous, logkeeper_contract::chain_base(seg.id));
        let payload = BatchSeal::payload(
            seg.id,
            Lsn(2),
            Lsn(0),
            &logkeeper_contract::chain_base(seg.id),
            &app.chain,
            &batch_seal.plain_root,
            batch_seal.commit,
        );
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
        *batch_seal = BatchSeal::sign_batch(
            &stranger,
            seg.id,
            Lsn(2),
            Lsn(0),
            logkeeper_contract::chain_base(seg.id),
            app.chain,
            [0; 32],
            Lsn(2),
        );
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
    let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    assert!(matches!(log.fresh(&db).await, Ok(Fresh::Settled(head)) if head == cold));
    let (woke, woke_w) = hot_seal(&log, &db, cold.version).await;
    let s1 = hot(&woke);
    assert_eq!(log.genesis(s1.id, &s1.genesis.members).await, Ok(s1.clone()));
    woke_w
        .send(Lsn(1), vec![record(b"a"), record(b"b")])
        .unwrap()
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
        async { woke_w.send(Lsn(3), vec![record(b"c")])?.await }.await,
        Err(WriteError::Definite(Refusal::Fenced))
    );
    assert!(woke_w.needs_reseal());
    let next_w = resealed(woke_w.reseal(None).await);
    let resealed = log.head(&db).await.unwrap().unwrap();
    let s2 = hot(&resealed);
    assert_eq!(next_w.segment(), &s2);
    assert_eq!(s2.genesis.base, Lsn(3));
    let app = next_w.send(Lsn(3), vec![record(b"c")]).unwrap().await.unwrap();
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
    let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    let (first, first_w) = hot_seal(&log, &db, cold.version).await;
    let s1 = hot(&first);
    let cut = first_w.send(Lsn(1), vec![record(b"a")]).unwrap().await.unwrap();
    let end = first_w
        .send(Lsn(2), vec![record(b"b"), record(b"c")])
        .unwrap()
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
        .send(Lsn(4), vec![record(b"d")])
        .unwrap()
        .await
        .unwrap();
    third_w.send(Lsn(5), vec![record(b"e")]).unwrap().await.unwrap();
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
        writer.send(Lsn(2), vec![record(b"b")])
            .unwrap()
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
}

async fn log_version<L: HeadReads + ?Sized>(log: &L, db: &DbRef) -> HeadVersion {
    log.head(db).await.unwrap().unwrap().version
}

/// HEADS-v1, "Equivocation reaches the writer": a forged re-sign of the
/// writer's next batch end (another holder of its key got to every member
/// first) makes every member refuse the writer's seal. Nothing of the call
/// is stored, so the failure is definite, and it carries the evidence: a
/// held seal that equivocates with the one sent. The writer's capability is
/// compromised: every later append refuses `Fenced` before sending, and it
/// needs a reseal.
pub async fn a_forged_resign_is_a_definite_equivocation<H: LogHarness>(harness: &H, forge: impl FnOnce(&logkeeper_contract::SegmentRef)) {
    let log = harness.node(1);
    let db = harness.db(420);
    let (_, writer, segment, _) = hot_with(&log, &db, vec![record(b"a")]).await;
    forge(&segment);
    assert!(!writer.needs_reseal());
    let error = async {
        writer
            .send(Lsn(2), vec![record(b"b"), record(b"c")])?.await
    }.await
        .unwrap_err();
    let WriteError::Definite(Refusal::Equivocated {
        held: Some(held),
        sent,
    }) = &error
    else {
        panic!("expected Definite(Equivocated {{ held: Some(_), .. }}), got {error:?}");
    };
    assert_eq!((sent.previous_last, sent.last), (Lsn(1), Lsn(3)));
    assert_eq!(held.last, sent.last);
    assert!(held.equivocates(sent), "the evidence equivocates with the sent seal");
    assert!(sent.equivocates(held));
    // Compromised: refused before sending, at the next position or any.
    assert!(writer.needs_reseal());
    assert_eq!(
        async { writer.send(Lsn(4), vec![record(b"d")])?.await }.await.err(),
        Some(Refusal::Fenced.into())
    );
    assert_eq!(
        async { writer.send(Lsn(2), vec![record(b"b"), record(b"c")])?.await }.await.err(),
        Some(Refusal::Fenced.into())
    );
}
