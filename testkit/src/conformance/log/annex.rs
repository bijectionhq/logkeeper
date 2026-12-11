use std::sync::Arc;

use bytes::Bytes;
use logkeeper_contract::{Birth, HeadVersion, Heads, Lsn, MAX_HEAD_ANNEX, Next, HeadReads, Refusal, WriteError};

use super::support::{LogHarness, Roots, hot_seal, record, terminal};

pub(super) async fn annex_survives_seals_and_keeps_the_writer<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let host = harness.node(2);
    let db = harness.db(600);
    let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"root"))).await.unwrap();
    assert!(cold.annex.is_empty());
    assert_eq!(
        host.set_annex(&db, cold.version, Bytes::from(vec![0; MAX_HEAD_ANNEX + 1])).await,
        Err(Refusal::TooLarge { max: MAX_HEAD_ANNEX }.into()),
    );
    assert_eq!(log.head(&db).await.unwrap(), Some(cold.clone()));

    let annex = Bytes::from(vec![0xa7; MAX_HEAD_ANNEX]);
    let updated = host.set_annex(&db, cold.version, annex.clone()).await.unwrap();
    assert_eq!(updated.version, HeadVersion(cold.version.0 + 1));
    assert_eq!(updated.value, cold.value);
    assert_eq!(updated.annex, annex);
    assert_eq!(
        log.set_annex(&db, cold.version, Bytes::new()).await,
        Err(Refusal::HeadMoved { current: Box::new(updated.clone()) }.into()),
    );
    let (hot, writer) = hot_seal(&log, &db, updated.version).await;
    assert_eq!(hot.annex, annex);

    let annex = Bytes::from_static(b"\0\xffhost");
    let updated = host.set_annex(&db, hot.version, annex.clone()).await.unwrap();
    assert_eq!(updated.value, hot.value);
    assert_eq!(updated.version, HeadVersion(hot.version.0 + 1));
    assert_eq!(updated.annex, annex);
    assert_eq!(writer.send(Lsn(1), vec![record(b"a")]).unwrap().await.unwrap().end, Lsn(1));
    let old_segment = writer.segment().id;
    let writer = writer.reseal(None).await.unwrap();
    let rolled = log.head(&db).await.unwrap().unwrap();
    assert_eq!(rolled.annex, annex);
    assert_ne!(writer.segment().id, old_segment);

    let app = writer.send(Lsn(2), vec![record(b"b")]).unwrap().await.unwrap();
    let parked = log.seal(&db, rolled.version, Next::Park {
        root: Bytes::from_static(b"root@2"),
        through: app.end,
        chain: app.chain,
        last_masking: Lsn(0),
    }).await.unwrap().into_head();
    assert_eq!(parked.annex, annex);
    assert!(parked.value.checkpoint().is_some());
    roots.record_head(&db, &parked.value);

    // A write of the same bytes still bumps the register version. The
    // checkpoint and every other part of the parked head are preserved.
    let updated = host.set_annex(&db, parked.version, annex.clone()).await.unwrap();
    assert!(parked.differs_only_by_annex(&updated));
    assert_eq!(updated.value, parked.value);
    assert_eq!(updated.version, HeadVersion(parked.version.0 + 1));
    let ended = log.seal(&db, updated.version, terminal(2, b"")).await.unwrap().into_head();
    assert_eq!(ended.annex, annex);
    for expected in [updated.version, ended.version] {
        assert_eq!(
            host.set_annex(&db, expected, Bytes::new()).await,
            Err(Refusal::Ended { current: Box::new(ended.clone()) }.into()),
        );
    }
    assert_eq!(log.head(&db).await.unwrap(), Some(ended));
}

pub(super) async fn a_seal_retries_after_an_annex_write<H: LogHarness>(harness: &H) {
    let db = harness.db(601);
    let (sealer, host) = (harness.node(1), harness.node(2));
    let expected = sealer.birth(&db, Birth::empty(db.db, Bytes::from_static(b"root"))).await.unwrap();
    let annex = Bytes::from_static(b"new annex");
    let updated = host.set_annex(&db, expected.version, annex.clone()).await.unwrap();
    let next = Next::Hot { checkpoint: None };

    // Both calls used the old observation. The annex CAS won before the
    // seal's first read, so this caller supplies the comparison and retry.
    let Err(WriteError::Definite(Refusal::HeadMoved { current })) =
        sealer.seal(&db, expected.version, next.clone()).await
    else {
        panic!("the seal was called with a stale version");
    };
    assert_eq!(*current, updated);
    assert!(expected.differs_only_by_annex(&current));
    let sealed = sealer.seal(&db, current.version, next).await.unwrap().into_head();
    assert_eq!(sealed.annex, annex);
    assert_eq!(sealed.version, HeadVersion(updated.version.0 + 1));
    assert!(!updated.differs_only_by_annex(&sealed));
}

pub(super) async fn an_annex_write_retries_after_a_seal<H: LogHarness>(harness: &H) {
    let db = harness.db(602);
    let (sealer, host) = (harness.node(1), harness.node(2));
    let expected = sealer.birth(&db, Birth::empty(db.db, Bytes::from_static(b"root"))).await.unwrap();
    let (sealed, _writer) = hot_seal(&sealer, &db, expected.version).await;
    let annex = Bytes::from_static(b"new annex");

    let Err(WriteError::Definite(Refusal::HeadMoved { current })) =
        host.set_annex(&db, expected.version, annex.clone()).await
    else {
        panic!("the annex write was called with a stale version");
    };
    assert_eq!(*current, sealed);
    let updated = host.set_annex(&db, current.version, annex.clone()).await.unwrap();
    assert_eq!(updated.value, sealed.value);
    assert_eq!(updated.annex, annex);
    assert_eq!(updated.version, HeadVersion(sealed.version.0 + 1));
    assert_eq!(sealer.head(&db).await.unwrap(), Some(updated));
}
