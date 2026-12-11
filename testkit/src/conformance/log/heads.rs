use logkeeper_contract::{ColdImage, Cut};
use std::sync::Arc;

use bytes::Bytes;

use logkeeper_contract::{
    Birth,
    BatchSeal, Checkpoint, EMPTY_CHAIN, Ending, Head, Heads, HeadVersion, LossEvidence, Lsn, Next,
    Predecessor, HeadReads, Refusal, RootBasis, Signature, WriteError, root_digest,
};

use super::support::{LogHarness, Roots, hot, hot_seal, parts, record};

pub async fn create_is_create_only<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(100);
    let mut exhausted = Birth::empty(db.db, Bytes::from_static(b"never written"));
    exhausted.after = HeadVersion(u64::MAX);
    assert_eq!(
        log.birth(&db, exhausted).await,
        Err(WriteError::Definite(Refusal::Corrupted)),
    );
    assert_eq!(log.head(&db).await.unwrap(), None);
    let created = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"root"))).await.unwrap();
    assert!(matches!(
        &created.value,
        Head::Cold(ColdImage {
            basis: RootBasis::Empty,
            cut: Cut { through: Lsn(0), chain: EMPTY_CHAIN, last_masking: Lsn(0) },
            ..
        })
    ));
    assert_eq!(log.head(&db).await.unwrap(), Some(created.clone()));
    assert_eq!(
        harness
            .node(2)
            .birth(&db, Birth::empty(db.db, Bytes::from_static(b"other")))
            .await,
        Err(WriteError::Definite(Refusal::Exists))
    );
    let unknown = harness.db(101);
    assert_eq!(log.head(&unknown).await.unwrap(), None);
}

pub async fn seal_from_a_stale_version_conflicts<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(120);
    let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    let (woke, _woke_w) = hot_seal(&log, &db, cold.version).await;
    match log
        .seal(
            &db,
            cold.version,
            Next::End(Ending::Terminal {
                expected_end: Lsn(0),
                memo: Bytes::new(),
            }),
        )
        .await
    {
        Err(WriteError::Definite(Refusal::HeadMoved { current })) => assert_eq!(*current, woke),
        other => panic!("stale seal: {other:?}"),
    }
    // The stale seal changed nothing.
    assert_eq!(log.head(&db).await.unwrap(), Some(woke));
}

pub async fn concurrent_seals_one_wins<H: LogHarness>(harness: &H) {
    let db = harness.db(130);
    let (a, b) = (harness.node(1), harness.node(2));
    let cold = a.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    let (ra, rb) = futures_join(
        a.seal(
            &db,
            cold.version,
            Next::Hot {
                checkpoint: None,
            },
        ),
        b.seal(
            &db,
            cold.version,
            Next::Hot {
                checkpoint: None,
            },
        ),
    )
    .await;
    // The loser's seal failed, so it holds no writer: only the winner can
    // append to the installed segment.
    let (won, loser_key) = match (ra, rb) {
        (Ok(sealed), Err(WriteError::Definite(Refusal::HeadMoved { .. }))) => (sealed, harness.key(2)),
        (Err(WriteError::Definite(Refusal::HeadMoved { .. })), Ok(sealed)) => (sealed, harness.key(1)),
        other => panic!("exactly one seal must win: {other:?}"),
    };
    let (winner, writer) = parts(won);
    assert_eq!(a.head(&db).await.unwrap(), Some(winner.clone()));
    let segment = hot(&winner);
    assert_ne!(segment.genesis.writer, loser_key);
    assert_eq!(writer.segment(), &segment);
    assert_eq!(
        writer
            .send(Lsn(1), vec![record(b"yes")])
            .unwrap()
            .await
            .map(|a| a.end),
        Ok(Lsn(1))
    );
}

/// `NotFound`, class D (API-v1 §5.1): a seal of a database that was never
/// created is refused for every next, and writes nothing: the head stays
/// absent and a later `create` lands at version 1.
pub async fn seal_of_an_absent_head_writes_nothing<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(313);
    for next in [
        Next::Hot { checkpoint: None },
        Next::Park {
            root: Bytes::from_static(b"r"),
            through: Lsn(0),
            chain: EMPTY_CHAIN,
            last_masking: Lsn(0),
        },
        Next::End(Ending::Terminal {
            expected_end: Lsn(0),
            memo: Bytes::new(),
        }),
    ] {
        assert_eq!(
            log.seal(&db, HeadVersion(1), next).await,
            Err(WriteError::Definite(Refusal::NotFound))
        );
        assert_eq!(log.head(&db).await, Ok(None));
    }
    let created = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    assert_eq!(created.version, HeadVersion(1));
}

pub async fn outsiders_are_refused<H: LogHarness>(harness: &H) {
    let db = harness.db(180);
    assert_eq!(
        harness
            .outsider()
            .birth(&db, Birth::empty(db.db, Bytes::from_static(b"r")))
            .await,
        Err(WriteError::Definite(Refusal::NotInScope))
    );
}

pub async fn head_versions_rise_by_one_per_cas<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let db = harness.db(270);
    let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    assert_eq!(cold.version, HeadVersion(1));
    let (woke, woke_w) = hot_seal(&log, &db, cold.version).await;
    assert_eq!(woke.version, HeadVersion(2));
    let app = woke_w
        .send(Lsn(1), vec![record(b"a")])
        .unwrap()
        .await
        .unwrap();
    assert_eq!(log.head(&db).await.unwrap().unwrap().version, HeadVersion(2));
    let park = |through| Next::Park {
        root: Bytes::from_static(b"r@1"),
        through: Lsn(through),
        chain: app.chain,
        last_masking: Lsn(0),
    };
    assert!(log.seal(&db, woke.version, park(2)).await.is_err());
    assert!(log.seal(&db, cold.version, park(1)).await.is_err());
    let parked = log.seal(&db, woke.version, park(1)).await.unwrap().into_head();
    roots.record_head(&db, &parked.value);
    assert_eq!(parked.version, HeadVersion(3));
    let (again, _again_w) = hot_seal(&log, &db, parked.version).await;
    assert_eq!(again.version, HeadVersion(4));
}

pub async fn a_declared_loss_needs_evidence<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(230);
    let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    let (woke, _woke_w) = hot_seal(&log, &db, cold.version).await;
    let seg = hot(&woke);
    let members = seg.genesis.members.clone();
    let evidence = |n: usize| LossEvidence {
        keepers: members.iter().take(n).map(|m| m.keeper).collect(),
        statement: Bytes::from_static(b"terminated"),
    };
    let lost = |evidence, durable| {
        Next::End(Ending::Lost {
            evidence,
            durable,
            successor: None,
        })
    };
    // Evidence that does not cover a lost quorum: refused before any fence.
    for keepers in [0, 1] {
        assert_eq!(
            log.seal(&db, woke.version, lost(evidence(keepers), None)).await,
            Err(WriteError::Definite(Refusal::UnprovenLoss))
        );
    }
    // A loss from a cold head: nothing to lose.
    let other_db = harness.db(231);
    let other = log.birth(&other_db, Birth::empty(other_db.db, Bytes::from_static(b"r"))).await.unwrap();
    assert_eq!(
        log.seal(&other_db, other.version, lost(evidence(2), None)).await,
        Err(WriteError::Definite(Refusal::UnprovenLoss))
    );
    assert_eq!(log.head(&other_db).await.unwrap(), Some(other));
    // A durable checkpoint is verified before any fence.
    let fake_cp = Checkpoint::committed(
        &seg,
        seg.genesis.base,
        [1; 32],
        root_digest(b"r"),
        Lsn(0),
        BatchSeal {
            last: seg.genesis.base,
            previous_last: Lsn(seg.genesis.base.0 - 1),
            previous: [0; 32],
            chain: [1; 32],
            plain_root: [0; 32],
            commit: seg.genesis.base,
            signature: Signature([0; 64]),
        },
    );
    assert!(matches!(
        log.seal(&db, woke.version, lost(evidence(2), Some(fake_cp))).await,
        Err(WriteError::Definite(Refusal::InvalidBasis | Refusal::RootUnavailable))
    ));
    assert_eq!(log.head(&db).await.unwrap().unwrap().version, woke.version);
    // Quorum still reachable -> NotLost, and the head is unchanged (class D).
    assert_eq!(
        log.seal(&db, woke.version, lost(evidence(2), None)).await,
        Err(WriteError::Definite(Refusal::NotLost))
    );
    assert_eq!(log.head(&db).await.unwrap(), Some(woke.clone()));
    let (failed_over, _failed_over_w) = hot_seal(&harness.node(2), &db, woke.version).await;
    assert!(matches!(
        &failed_over.value,
        Head::Hot { genesis, .. } if matches!(genesis.predecessor, Predecessor::Segment { .. })
    ));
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
