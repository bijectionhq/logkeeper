use std::sync::Arc;

use bytes::Bytes;

use logkeeper_contract::{
    Birth,
    FetchedRoot, Heads, Lsn, Maintenance, Next, SegmentReads, Refusal, RootBasis, WriteError, chain_base,
    root_digest,
};

use super::support::{LogHarness, Roots, hot, hot_seal, record};

/// `drop_segment` requires a verified Checkpoint with `through >= E(S)` on a
/// fenced segment, deletes `K_S`, then asks keepers to drop bytes (`IDEAL.md` §0.1).
pub async fn drop_segment_requires_verified_covering_checkpoint<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let db = harness.db(250);
    let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    let (first, first_w) = hot_seal(&log, &db, cold.version).await;
    let s1 = hot(&first);
    let app1 = first_w
        .send(Lsn(1), vec![record(b"a")])
        .unwrap()
        .await
        .unwrap();
    let app2 = first_w
        .send(Lsn(2), vec![record(b"b")])
        .unwrap()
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
        .send(Lsn(3), vec![record(b"c")])
        .unwrap()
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
