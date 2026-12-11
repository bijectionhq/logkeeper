use logkeeper_contract::{ColdImage, Cut};
use std::sync::Arc;

use bytes::Bytes;

use logkeeper_contract::{
    Birth,
    EndCause, Feed, FetchedRoot, Fresh, Head, Heads, HeadVersion, Lsn, Maintenance, Next,
    HeadReads, Predecessor, ReadResult, Record, Refusal, RootBasis, SegmentReads, WriteError,
    feed_via, root_digest,
};

use super::support::{LogHarness, Roots, hot, hot_seal, hot_with, record, resealed, terminal};

pub async fn wake_append_query_read<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(110);
    let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r0"))).await.unwrap();
    let (head, head_w) = hot_seal(&log, &db, cold.version).await;
    assert!(head.version > cold.version);
    let segment = hot(&head);
    assert_eq!(segment.genesis.base, Lsn(1));
    assert!(matches!(segment.genesis.predecessor, Predecessor::Empty));
    let app1 = head_w
        .send(Lsn(1), vec![record(b"a"), record(b"b")])
        .unwrap()
        .await
        .unwrap();
    assert_eq!(app1.end, Lsn(2));
    assert_eq!(
        async { head_w.send(Lsn(5), vec![record(b"x")])?.await }.await,
        Err(WriteError::Definite(Refusal::Gap { accepted: Lsn(2) }))
    );
    let app2 = head_w
        .send(Lsn(3), vec![record(b"c")])
        .unwrap()
        .await
        .unwrap();
    assert_eq!(app2.end, Lsn(3));
    assert_ne!(app2.chain, app1.chain);
    let query = log.query(&segment).await.unwrap();
    assert!(!query.fenced);
    assert_eq!(query.target, Lsn(3));
    assert!(query.committed());
    let page = log.read(&segment, Lsn(2), 10).await.unwrap();
    assert_eq!(page.chain, app2.chain);
    assert_eq!(
        page.records
            .iter()
            .map(|(at, r)| (at.0, r.bytes.clone()))
            .collect::<Vec<_>>(),
        vec![(2, Bytes::from_static(b"b")), (3, Bytes::from_static(b"c"))]
    );
    let (next, next_w) = hot_seal(&log, &db, head.version).await;
    let successor = hot(&next);
    assert_eq!(successor.genesis.base, Lsn(4));
    assert!(matches!(
        successor.genesis.predecessor,
        Predecessor::Segment { end: Lsn(3), .. }
    ));
    assert_eq!(
        async { head_w.send(Lsn(4), vec![record(b"late")])?.await }.await
            .ok(),
        None
    );
    assert_eq!(
        next_w.send(Lsn(4), vec![record(b"d")])
            .unwrap()
            .await
            .map(|a| a.end),
        Ok(Lsn(4))
    );
    let sealed = log.read(&segment, Lsn(1), 10).await.unwrap();
    assert!(sealed.sealed);
    assert_eq!(sealed.committed, Lsn(3));
    assert_eq!(sealed.records.len(), 3);
    assert_eq!(sealed.chain, app2.chain);
}

pub async fn masking_survives_parking<H: LogHarness>(harness: &H) {
    let roots = Roots::default();
    let log = harness.node_with(1, Arc::new(roots.clone()));
    let db = harness.db(190);
    let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    let (head, head_w) = hot_seal(&log, &db, cold.version).await;
    let segment = hot(&head);
    let records = vec![
        record(b"a"),
        Record::masking(Bytes::from_static(b"erase"), [0; 32]),
        record(b"c"),
    ];
    let app = head_w.send(Lsn(1), records.clone()).unwrap().await.unwrap();
    assert_eq!(log.query(&segment).await.unwrap().last_masking, Lsn(2));
    // Each record reads back with its own masking bit, which the log carries
    // as its sealed bytes' leading byte (bound by the leaf digest) and in the
    // AEAD AAD: readers derive and check it, and open the plaintext.
    let page = log.read(&segment, Lsn(1), 16).await.unwrap();
    assert_eq!(page.chain, app.chain);
    assert_eq!(
        page.records,
        records
            .into_iter()
            .enumerate()
            .map(|(i, r)| (Lsn(1 + i as u64), r))
            .collect::<Vec<_>>()
    );
    let parked = log
        .seal(
            &db,
            head.version,
            Next::Park {
                root: Bytes::from_static(b"r1"),
                through: Lsn(3),
                chain: app.chain,
                last_masking: Lsn(0),
            },
        )
        .await
        .unwrap()
        .into_head();
    roots.record_head(&db, &parked.value);
    assert!(matches!(
        &parked.value,
        Head::Cold(ColdImage {
            basis: RootBasis::Checkpoint(cp),
            cut: Cut { last_masking: Lsn(2), .. },
            ..
        }) if cp.last_masking == Lsn(2)
    ));
    let (woke, _woke_w) = hot_seal(&log, &db, parked.version).await;
    assert_eq!(hot(&woke).genesis.masking_base, Lsn(2));
}

pub async fn predecessors_are_walkable<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(220);
    let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    let (first, first_w) = hot_seal(&log, &db, cold.version).await;
    let s1 = hot(&first);
    assert_eq!(log.predecessor(&s1).await, Ok(None));
    first_w.send(Lsn(1), vec![record(b"a")]).unwrap().await.unwrap();
    let (second, _second_w) = hot_seal(&log, &db, first.version).await;
    let s2 = hot(&second);
    assert_eq!(log.predecessor(&s2).await, Ok(Some(s1)));
}

pub async fn a_feed_walks_down_to_the_history<H: LogHarness>(harness: &H) {
    let roots = Arc::new(Roots::default());
    let log = harness.node_with(1, roots.clone());
    let reader = harness.node(2);
    let db = harness.db(260);
    assert_eq!(reader.feed(&db, Lsn(1), 16).await, Err(Refusal::NotFound));
    let heads: &dyn HeadReads = &reader;
    let segments: &dyn SegmentReads = &log;
    let cold = log.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    assert_eq!(
        reader.feed(&db, Lsn(1), 16).await,
        Ok(Feed::Records {
            records: Vec::new(),
            committed: Lsn(0)
        })
    );
    let (first, first_w) = hot_seal(&log, &db, cold.version).await;
    let s1 = hot(&first);
    let app2 = first_w
        .send(Lsn(1), vec![record(b"a"), record(b"b")])
        .unwrap()
        .await
        .unwrap();
    let root2 = Bytes::from_static(b"r2");
    let cp2 = first_w
        .checkpoint(Lsn(2), root_digest(&root2), Lsn(0))
        .unwrap();
    // Refused before root is fetchable (checkpoint-gated trim).
    assert_eq!(log.trim(&s1, &cp2).await, Err(WriteError::Definite(Refusal::RootUnavailable)));
    roots.put(FetchedRoot {
        bytes: root2,
        db: db.clone(),
        through: Lsn(2),
        chain: app2.chain,
        basis: RootBasis::Checkpoint(Box::new(cp2.clone())),
    });
    let second_w = resealed(first_w.reseal(None).await);
    let second = log.head(&db).await.unwrap().unwrap();
    let s2 = hot(&second);
    assert_eq!(second_w.segment(), &s2);
    let app3 = second_w.send(Lsn(3), vec![record(b"c")]).unwrap().await.unwrap();
    let records = |feed: ReadResult<Feed>| match feed {
        Ok(Feed::Records { records, .. }) => records,
        other => panic!("expected records, got {other:?}"),
    };
    assert_eq!(
        records(feed_via(heads, segments, &db, Lsn(1), 16).await),
        vec![(Lsn(1), record(b"a")), (Lsn(2), record(b"b"))]
    );
    assert_eq!(
        records(reader.feed(&db, Lsn(3), 16).await),
        vec![(Lsn(3), record(b"c"))]
    );
    // Wrong-db checkpoint is refused on trim.
    let mut wrong_db = cp2.clone();
    wrong_db.db = harness.db(99);
    assert_eq!(log.trim(&s1, &wrong_db).await, Err(WriteError::Definite(Refusal::InvalidBasis)));
    // Overflowing `through` (u64::MAX, where through + 1 would overflow) is refused on trim.
    let mut overflow = cp2.clone();
    overflow.through = Lsn(u64::MAX);
    assert_eq!(log.trim(&s1, &overflow).await, Err(WriteError::Definite(Refusal::InvalidBasis)));
    // Verified checkpoint trims prefix <= 2 (lowest retained position base = 3).
    log.trim(&s1, &cp2).await.unwrap();
    assert_eq!(
        reader.read(&s1, Lsn(2), 16).await,
        Err(Refusal::Trimmed { base: Lsn(3) })
    );
    assert_eq!(
        reader.feed(&db, Lsn(1), 16).await,
        Ok(Feed::History { through: Lsn(2) })
    );
    log.seal(
        &db,
        second.version,
        Next::Park {
            root: Bytes::from_static(b"r3"),
            through: Lsn(3),
            chain: app3.chain,
            last_masking: Lsn(0),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        reader.feed(&db, Lsn(2), 16).await,
        Ok(Feed::History { through: Lsn(3) })
    );
}

/// TM4 (API-v1 §4.4): after a terminal seal from Hot, reads, fresh reads and
/// feeds keep answering at the final cut `end`, from any node: the feed walks
/// down from `last`, the fenced final segment, through its predecessors, and
/// never returns a record above `end`. A terminal end from Cold feeds history.
pub async fn reads_and_feeds_answer_at_the_final_cut<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(311);
    let (woke, first_w, first, _) = hot_with(&log, &db, vec![record(b"a"), record(b"b")]).await;
    let last_w = resealed(first_w.reseal(None).await);
    let resealed = log.head(&db).await.unwrap().unwrap();
    assert_eq!(resealed.version, HeadVersion(woke.version.0 + 1));
    let last = hot(&resealed);
    assert_eq!(last_w.segment(), &last);
    assert_eq!(last.genesis.base, Lsn(3));
    last_w.send(Lsn(3), vec![record(b"c")]).unwrap().await.unwrap();
    let ended = log.seal(&db, resealed.version, terminal(3, b"")).await.unwrap().into_head();
    let rec = |at: u64, bytes: &'static [u8]| (Lsn(at), record(bytes));
    for reader in [harness.node(1), harness.node(2)] {
        assert!(matches!(reader.fresh(&db).await, Ok(Fresh::Settled(head)) if head == ended));
        assert_eq!(
            reader.feed(&db, Lsn(1), 16).await,
            Ok(Feed::Records {
                records: vec![rec(1, b"a"), rec(2, b"b")],
                committed: Lsn(2),
            })
        );
        assert_eq!(
            reader.feed(&db, Lsn(3), 16).await,
            Ok(Feed::Records {
                records: vec![rec(3, b"c")],
                committed: Lsn(3),
            })
        );
        assert_eq!(
            reader.feed(&db, Lsn(4), 16).await,
            Ok(Feed::Records {
                records: Vec::new(),
                committed: Lsn(3),
            })
        );
        let page = reader.read(&last, Lsn(1), 16).await.unwrap();
        assert_eq!(page.records, vec![rec(3, b"c")]);
        assert_eq!((page.committed, page.sealed), (Lsn(3), true));
        let page = reader.read(&first, Lsn(1), 16).await.unwrap();
        assert_eq!(page.records, vec![rec(1, b"a"), rec(2, b"b")]);
        assert_eq!((page.committed, page.sealed), (Lsn(2), true));
        assert_eq!(reader.predecessor(&last).await, Ok(Some(first.clone())));
    }

    // From Cold: no final segment, so a feed below the end is history.
    let cold_db = harness.db(312);
    let cold = log.birth(&cold_db, Birth::empty(cold_db.db, Bytes::from_static(b"r"))).await.unwrap();
    let ended = log.seal(&cold_db, cold.version, terminal(0, b"")).await.unwrap().into_head();
    assert!(matches!(
        ended.value,
        Head::End { cause: EndCause::Terminal { last: None, .. }, .. }
    ));
    assert_eq!(
        log.feed(&cold_db, Lsn(0), 16).await,
        Ok(Feed::History { through: Lsn(0) })
    );
    assert_eq!(
        log.feed(&cold_db, Lsn(1), 16).await,
        Ok(Feed::Records {
            records: Vec::new(),
            committed: Lsn(0),
        })
    );
}
