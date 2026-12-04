use bytes::Bytes;
use logkeeper_contract::{
    EndCause, Ending, Feed, Head, Heads, Lsn, MAX_SPLIT_FILTER_BYTES, MAX_SPLIT_SUCCESSORS,
    Maintenance, Next, Reads, Refusal, ResealFailed, UnknownCause, WriteError,
};

use crate::{FaultLog, LogCall};

use super::support::{LogHarness, hot_with, record, terminal};

pub(super) async fn a_hot_split_settles_and_closes_the_source<H: LogHarness>(harness: &H) {
    let owner = FaultLog::new(harness.node(1));
    let sealer = FaultLog::new(harness.node(1));
    let db = harness.db(440);
    let (woke, writer, segment, app) = hot_with(&owner, &db, vec![record(b"a")]).await;
    let successors = vec![
        (harness.db(441), Bytes::from_static(b"\0left")),
        (harness.db(442), Bytes::from_static(b"\xffright")),
    ];
    let ending = Ending::Split {
        expected_end: Lsn(1),
        successors: successors.clone(),
    };
    let next = Next::End(ending.clone());

    let unknown = WriteError::unknown(UnknownCause::Register);
    sealer.inject(LogCall::Seal, unknown.clone());
    assert_eq!(
        sealer.seal(&db, woke.version, next.clone()).await,
        Err(unknown)
    );
    let observed = sealer.head(&db).await.unwrap().unwrap();
    assert_eq!(observed, woke);
    assert!(!ending.settled_by(&observed.value));

    let (settled, installed) = sealer
        .seal(&db, woke.version, next.clone())
        .await
        .unwrap()
        .into_parts();
    assert!(installed.is_none());
    assert_eq!(settled.version.0, woke.version.0 + 1);
    assert!(matches!(
        &settled.value,
        Head::End { end: Lsn(1), root: None, cause: EndCause::Split { successors: recorded }, chain, .. }
            if recorded == &successors && chain == &app.chain
    ));
    let observed = owner.head(&db).await.unwrap().unwrap();
    assert_eq!(observed, settled);
    assert!(ending.settled_by(&observed.value));
    let mut reordered = successors;
    reordered.reverse();
    assert!(
        !Ending::Split {
            expected_end: Lsn(1),
            successors: reordered
        }
        .settled_by(&observed.value)
    );
    let header = settled.value.split_segment().unwrap();
    assert_eq!(header.id(), segment.id);
    assert_eq!(
        settled.value.check_basis(&db, &*harness.verifier(), None),
        Ok(())
    );
    assert!(matches!(
        owner.feed(&db, Lsn(1), 10).await.unwrap(),
        Feed::Records { records, committed: Lsn(1) } if records == vec![(Lsn(1), record(b"a"))]
    ));

    let ended = WriteError::Definite(Refusal::Ended {
        current: Box::new(settled.clone()),
    });
    assert_eq!(
        owner.seal(&db, woke.version, next).await,
        Err(ended.clone())
    );
    assert_eq!(
        owner.seal(&db, settled.version, terminal(1, b"")).await,
        Err(ended.clone())
    );
    assert_eq!(owner.fence(&segment).await, Err(ended.clone()));
    assert_eq!(
        writer.append(Lsn(2), vec![record(b"b")]).await,
        Err(ended.clone())
    );
    assert!(
        matches!(writer.reseal(None).await, Err(ResealFailed { error, writer: None }) if error == ended)
    );
    assert_eq!(owner.head(&db).await.unwrap(), Some(settled));
}

pub(super) async fn a_parked_split_carries_the_exact_cut<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(443);
    let root = Bytes::from_static(b"birth");
    let parked = log.create(&db, root.clone()).await.unwrap();
    let successors = vec![(harness.db(444), Bytes::new())];
    let split = |expected_end| {
        Next::End(Ending::Split {
            expected_end,
            successors: successors.clone(),
        })
    };
    assert_eq!(
        log.seal(&db, parked.version, split(Lsn(1))).await,
        Err(WriteError::Definite(Refusal::EndMismatch {
            actual: Lsn(0)
        }))
    );
    assert_eq!(log.head(&db).await.unwrap(), Some(parked.clone()));
    let head = log
        .seal(&db, parked.version, split(Lsn(0)))
        .await
        .unwrap()
        .into_head();
    assert!(matches!(
        &head.value,
        Head::End { end: Lsn(0), root: Some(saved), cause: EndCause::Split { .. }, .. }
            if saved == &root
    ));
    assert!(head.value.split_segment().is_none());
}

pub(super) async fn invalid_split_successors_are_refused_before_any_fence<H: LogHarness>(
    harness: &H,
) {
    let log = harness.node(1);
    let db = harness.db(445);
    let (hot, writer, segment, _) = hot_with(&log, &db, vec![record(b"a")]).await;
    let child = harness.db(446);
    let elsewhere = logkeeper_contract::PoolId::new("elsewhere").unwrap();
    let duplicate = logkeeper_contract::DbRef {
        pool: elsewhere.clone(),
        ..child.clone()
    };
    let parent = logkeeper_contract::DbRef {
        pool: elsewhere,
        ..db.clone()
    };
    for (successors, refusal) in [
        (
            (0..=MAX_SPLIT_SUCCESSORS)
                .map(|i| (harness.db(450 + i as u128), Bytes::new()))
                .collect(),
            Refusal::TooLarge {
                max: MAX_SPLIT_SUCCESSORS,
            },
        ),
        (
            vec![(
                child.clone(),
                Bytes::from(vec![0; MAX_SPLIT_FILTER_BYTES + 1]),
            )],
            Refusal::TooLarge {
                max: MAX_SPLIT_FILTER_BYTES,
            },
        ),
        (
            vec![
                (child, Bytes::new()),
                (duplicate, Bytes::from_static(b"different")),
            ],
            Refusal::InvalidBasis,
        ),
        (vec![(parent, Bytes::new())], Refusal::InvalidBasis),
    ] {
        assert_eq!(
            log.seal(
                &db,
                hot.version,
                Next::End(Ending::Split {
                    expected_end: Lsn(1),
                    successors
                })
            )
            .await,
            Err(WriteError::Definite(refusal))
        );
        assert_eq!(log.head(&db).await.unwrap(), Some(hot.clone()));
        assert!(!log.query(&segment).await.unwrap().fenced);
    }
    assert_eq!(
        writer.append(Lsn(2), vec![record(b"b")]).await.unwrap().end,
        Lsn(2)
    );
}
