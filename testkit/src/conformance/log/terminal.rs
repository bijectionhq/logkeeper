use logkeeper_contract::{ColdImage, Cut};
use std::sync::Arc;

use bytes::Bytes;

use logkeeper_contract::{
    Birth,
    CheckpointEvidence, DbId, EMPTY_CHAIN, EndCause, Ending, Head, Heads, HeadVersion, Lsn,
    MAX_TERMINAL_MEMO, Next, NO_ROOT, HeadReads, SegmentReads, Record, Refusal, ResealFailed, RootBasis, WriteError,
};

use super::support::{LogHarness, Roots, hot_with, record, terminal};

pub async fn end_is_terminal<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(160);
    let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    let ended = log
        .seal(
            &db,
            cold.version,
            Next::End(Ending::Terminal {
                expected_end: Lsn(0),
                memo: Bytes::new(),
            }),
        )
        .await
        .unwrap()
        .into_head();
    assert!(matches!(
        ended.value,
        Head::End {
            end: Lsn(0),
            cause: EndCause::Terminal { last: None, .. },
            ..
        }
    ));
    assert_eq!(
        log.seal(
            &db,
            ended.version,
            Next::Hot {
                checkpoint: None,
            }
        )
        .await,
        Err(WriteError::Definite(Refusal::Ended {
            current: Box::new(ended.clone())
        }))
    );
    // Every other next is refused too, and the head never moves.
    for next in [
        Next::End(Ending::Terminal {
            expected_end: Lsn(0),
            memo: Bytes::new(),
        }),
        Next::End(Ending::Moved {
            to: (db.pool.clone(), DbId(161)),
            checkpoint: None,
        }),
        Next::Park {
            root: Bytes::from_static(b"r"),
            through: Lsn(0),
            chain: EMPTY_CHAIN,
            last_masking: Lsn(0),
        },
    ] {
        assert!(matches!(
            log.seal(&db, ended.version, next).await,
            Err(WriteError::Definite(Refusal::Ended { .. }))
        ));
    }
    assert_eq!(log.head(&db).await.unwrap(), Some(ended));
}

/// TM2: from Hot, the terminal seal fences the segment at a quorum and
/// records the final cut `E`: rootless, `last` is the fenced segment, the
/// basis is a `Sealed` checkpoint at `E` over `NO_ROOT`, the memo as given.
pub async fn a_terminal_seal_from_hot_records_the_final_cut<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(320);
    let (woke, _writer, segment, app) = hot_with(
        &log,
        &db,
        vec![Record::masking(Bytes::from_static(b"m"), [0; 32]), record(b"b")],
    )
    .await;
    let memo: &'static [u8] = b"\x01ids-cuts-and-digests";
    let ended = log.seal(&db, woke.version, terminal(2, memo)).await.unwrap().into_head();
    assert_eq!(ended.version, HeadVersion(woke.version.0 + 1));
    match &ended.value {
        Head::End {
            end,
            root,
            chain,
            basis,
            cause: EndCause::Terminal {
                last: Some(last),
                memo: recorded,
            },
            last_masking,
        } => {
            assert_eq!(*end, Lsn(2));
            assert_eq!(*root, None);
            assert_eq!(*chain, app.chain);
            assert_eq!(**last, segment.genesis);
            assert_eq!(&recorded[..], memo);
            assert_eq!(*last_masking, Lsn(1));
            match basis {
                RootBasis::Checkpoint(cp) => {
                    assert_eq!((cp.through, cp.chain, cp.root), (Lsn(2), app.chain, NO_ROOT));
                    assert!(matches!(cp.evidence, CheckpointEvidence::Sealed { .. }));
                    assert_eq!(cp.verify_evidence(&*harness.verifier()), Ok(()));
                }
                other => panic!("expected a sealed checkpoint basis, got {other:?}"),
            }
        }
        other => panic!("expected a terminal End, got {other:?}"),
    }
    assert!(log.query(&segment).await.unwrap().fenced);
    assert_eq!(
        ended.value.check_basis(&db, &*harness.verifier(), None),
        Ok(())
    );
    assert_eq!(log.head(&db).await.unwrap(), Some(ended));
}

/// TM2: from Cold, the terminal seal is exact on `through`; the cold root,
/// chain, basis and masking carry over, and `last` is `None`.
pub async fn a_terminal_seal_from_cold_records_the_parked_cut<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let db = harness.db(301);
    let (woke, _writer, _, app) = hot_with(&log, &db, vec![record(b"a")]).await;
    let parked = log
        .seal(
            &db,
            woke.version,
            Next::Park {
                root: Bytes::from_static(b"r@1"),
                through: Lsn(1),
                chain: app.chain,
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap()
        .into_head();
    roots.record_head(&db, &parked.value);
    let Head::Cold(ColdImage {
        root,
        basis,
        cut: Cut { through, chain, last_masking },
    }) = parked.value.clone()
    else {
        panic!("expected a parked head");
    };
    let ended = log.seal(&db, parked.version, terminal(1, b"")).await.unwrap().into_head();
    assert_eq!(
        ended.value,
        Head::End {
            end: through,
            root: Some(root),
            chain,
            basis,
            cause: EndCause::Terminal {
                last: None,
                memo: Bytes::new(),
            },
            last_masking,
        }
    );
    assert_eq!(ended.version, HeadVersion(parked.version.0 + 1));
}

/// TM2, class D: a terminal seal whose expected end is not the recovered
/// (Hot) or parked (Cold) end is refused `EndMismatch { actual }`, and the
/// head is unchanged.
pub async fn a_terminal_seal_with_another_end_is_refused_end_mismatch<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(302);
    let (woke, _writer, _, _) = hot_with(&log, &db, vec![record(b"a"), record(b"b")]).await;
    for expected in [0, 1, 3] {
        assert_eq!(
            log.seal(&db, woke.version, terminal(expected, b"")).await,
            Err(WriteError::Definite(Refusal::EndMismatch { actual: Lsn(2) }))
        );
        assert_eq!(log.head(&db).await.unwrap(), Some(woke.clone()));
    }
    let cold_db = harness.db(303);
    let cold = log.birth(&cold_db, Birth::empty(cold_db.db, Bytes::from_static(b"r"))).await.unwrap();
    assert_eq!(
        log.seal(&cold_db, cold.version, terminal(5, b"")).await,
        Err(WriteError::Definite(Refusal::EndMismatch { actual: Lsn(0) }))
    );
    assert_eq!(log.head(&cold_db).await.unwrap(), Some(cold));
}

/// TM3, class D: a terminal head is irrevocable. A wake (from any node), a
/// reseal and every other seal are refused `Ended { current }`, and the head
/// never moves.
pub async fn a_wake_of_a_terminal_head_is_refused_ended<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(304);
    let (woke, writer, _, _) = hot_with(&log, &db, vec![record(b"a")]).await;
    let ended = log.seal(&db, woke.version, terminal(1, b"")).await.unwrap().into_head();
    for node in [1, 2] {
        assert_eq!(
            harness
                .node(node)
                .seal(&db, ended.version, Next::Hot { checkpoint: None })
                .await,
            Err(WriteError::Definite(Refusal::Ended {
                current: Box::new(ended.clone())
            }))
        );
    }
    // The writer held across the terminal seal cannot reseal it, and gets
    // nothing back.
    match writer.reseal(None).await {
        Err(ResealFailed {
            error,
            writer: None,
        }) => assert_eq!(
            error,
            WriteError::Definite(Refusal::Ended {
                current: Box::new(ended.clone())
            })
        ),
        other => panic!("a reseal of an ended head: {other:?}"),
    }
    assert!(matches!(
        log.seal(&db, ended.version, terminal(1, b"")).await,
        Err(WriteError::Definite(Refusal::Ended { .. }))
    ));
    assert_eq!(log.head(&db).await.unwrap(), Some(ended));
}

/// TM5: a terminal seal disposes of nothing. The final segment's records
/// still read back (its `K_S` was not deleted and its keepers keep its
/// bytes), capped at the final cut.
pub async fn a_terminal_seal_disposes_of_nothing<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(305);
    let (woke, _writer, segment, app) = hot_with(&log, &db, vec![record(b"a"), record(b"b")]).await;
    let ended = log.seal(&db, woke.version, terminal(2, b"")).await.unwrap().into_head();
    assert!(matches!(ended.value, Head::End { end: Lsn(2), .. }));
    let page = log.read(&segment, Lsn(1), 10).await.unwrap();
    assert_eq!(
        page.records
            .iter()
            .map(|(at, r)| (at.0, r.bytes.clone()))
            .collect::<Vec<_>>(),
        vec![(1, Bytes::from_static(b"a")), (2, Bytes::from_static(b"b"))]
    );
    assert_eq!(page.committed, Lsn(2));
    assert!(page.sealed);
    assert_eq!(page.chain, app.chain);
}

/// TM7, class D: a terminal memo over `MAX_TERMINAL_MEMO` bytes is refused
/// `MemoTooLarge { len }` before any fence: the head is unchanged and the
/// writer keeps appending. A memo of exactly the limit is accepted.
pub async fn a_terminal_memo_over_the_limit_is_too_large<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(306);
    let (woke, writer, segment, _) = hot_with(&log, &db, vec![record(b"a")]).await;
    let over = Bytes::from(vec![1; MAX_TERMINAL_MEMO + 1]);
    assert_eq!(
        log.seal(
            &db,
            woke.version,
            Next::End(Ending::Terminal {
                expected_end: Lsn(1),
                memo: over,
            }),
        )
        .await,
        Err(WriteError::Definite(Refusal::MemoTooLarge {
            len: MAX_TERMINAL_MEMO + 1
        }))
    );
    assert_eq!(log.head(&db).await.unwrap(), Some(woke.clone()));
    assert!(!log.query(&segment).await.unwrap().fenced);
    assert_eq!(
        writer.send(Lsn(2), vec![record(b"b")])
            .unwrap()
            .await
            .map(|a| a.end),
        Ok(Lsn(2))
    );
    let limit = Bytes::from(vec![2; MAX_TERMINAL_MEMO]);
    let ended = log
        .seal(
            &db,
            woke.version,
            Next::End(Ending::Terminal {
                expected_end: Lsn(2),
                memo: limit.clone(),
            }),
        )
        .await
        .unwrap()
        .into_head();
    assert!(matches!(
        &ended.value,
        Head::End { cause: EndCause::Terminal { memo, .. }, .. } if *memo == limit
    ));
}
