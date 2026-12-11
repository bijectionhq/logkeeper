use std::time::Duration;

use bytes::Bytes;
use logkeeper_contract::{
    AdvanceStream, Birth, ColdImage, FeedKey, FeedKeyRange, HeadVersion, Heads, HeldAdvance, Lsn, Next, OwnerCursor,
    PoolFeed, Refusal, Scope, SealAdvance,
};

use super::support::{LogHarness, record};

/// Exercise the owner-addressed pool feed on a fresh harness.
pub async fn run_advances<H: LogHarness>(harness: &H)
where
    H::Log: PoolFeed,
{
    let db = harness.db(1);
    let stream = AdvanceStream {
        scope: Scope { cell: db.cell.clone(), pool: db.pool.clone() },
        birth: 1, range: FeedKeyRange::default(),
    };
    let writer_node = harness.node(1);
    let reader = harness.node(2);
    let key = FeedKey::new(Bytes::from_static(b"m")).unwrap();
    let cold = writer_node.birth(&db, Birth {
        feed_key: key.clone(),
        image: ColdImage::empty(Bytes::from_static(b"root")),
        after: HeadVersion(0),
    }).await.unwrap();
    let writer = writer_node.seal(&db, cold.version, Next::Hot { checkpoint: None })
        .await.unwrap().into_parts().1.unwrap();
    let segment = writer.segment();
    let members: Vec<_> = segment.members().iter().map(|member| member.keeper).collect();
    let owners = stream.owners(&members);
    let mut cursor = reader.advance_position(&stream, 1, &owners).await.unwrap();
    assert_eq!(cursor.seq, 0);
    assert_eq!(cursor.owner, owners[0]);
    assert_eq!(
        harness.stranger().advances(&stream, 1, &owners, None, &stream.range, 1).await,
        Err(Refusal::NotInScope)
    );

    for last in 1..=3 {
        writer.send(Lsn(last), vec![record(b"record")]).unwrap().await.unwrap();
    }
    let mut unique: Vec<SealAdvance> = Vec::new();
    for _ in 0..64 {
        let page = reader.advances(&stream, 1, &owners, Some(&cursor), &stream.range, 1).await.unwrap();
        assert!(page.entries.len() <= 1);
        assert!(page.next.seq >= cursor.seq);
        if let Some(entry) = page.entries.into_iter().next() {
            assert_eq!(page.next.seq, entry.seq);
            assert!(entry.seq > cursor.seq);
            let source = entry.advance.source;
            let evidence = entry.advance.evidence;
            assert_eq!(evidence.db, db);
            assert_eq!(evidence.segment, segment.id);
            assert_eq!(evidence.feed_key, key);
            assert!(evidence.verifies(source.keeper, &stream.scope));
            if !unique.iter().any(|entry| entry.seal.last == evidence.seal.last && entry.seal.commit == evidence.seal.commit) {
                if let Some(before) = unique.last() {
                    assert!(evidence.links_onto(before));
                }
                unique.push(evidence);
            }
        }
        cursor = page.next;
        if unique.last().is_some_and(|entry| entry.seal.last == Lsn(3)) {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(unique.first().unwrap().seal.last, Lsn(1));
    assert_eq!(unique.first().unwrap().genesis.as_ref(), &segment.genesis);
    assert_eq!(unique.last().unwrap().seal.last, Lsn(3));
    assert!(!unique.last().unwrap().links_onto(unique.first().unwrap()));
    assert!(reader.advance_position(&stream, 1, &owners).await.unwrap().seq >= cursor.seq);

    // Settle any asynchronous commit-push beacon or trailing replica ack
    // from the appends above before testing an idle hold.
    let mut tail = reader.advance_position(&stream, 1, &owners).await.unwrap();
    for _ in 0..8 {
        match reader.await_advance(1, &tail, Duration::from_millis(20)).await.unwrap() {
            HeldAdvance::Elapsed => break,
            HeldAdvance::Advanced { tail: next } => {
                assert!(tail.passed_by(&next));
                tail = next;
            }
        }
    }
    // A held read at the owner's tail waits out its bound; one the tail
    // passed is answered at once with the tail.
    assert_eq!(reader.await_advance(1, &tail, Duration::from_millis(20)).await, Ok(HeldAdvance::Elapsed));
    let origin = OwnerCursor { seq: 0, ..tail.clone() };
    assert_eq!(
        reader.await_advance(1, &origin, Duration::from_secs(10)).await,
        Ok(HeldAdvance::Advanced { tail: tail.clone() }),
    );
    // A held read is woken by the next append, well before its bound.
    let held = reader.await_advance(1, &tail, Duration::from_secs(10));
    let (held, appended) = tokio::join!(held, writer.send(Lsn(4), vec![record(b"record")]).unwrap());
    appended.unwrap();
    let next = match held {
        Ok(HeldAdvance::Advanced { tail }) => tail,
        other => panic!("the append did not end the held read: {other:?}"),
    };
    assert!(tail.passed_by(&next));
    assert_eq!(next.owner, tail.owner);
    // R88: another pool of the storage domain reads the feed (once the
    // owner has seen the pool's domain, as here); another domain is refused,
    // as every read is.
    let across = harness.outsider();
    assert!(across.advance_position(&stream, 1, &owners).await.unwrap().seq >= next.seq);
    assert!(across.await_advance(1, &next, Duration::from_millis(20)).await.is_ok());
    assert_eq!(harness.stranger().await_advance(1, &tail, Duration::from_millis(20)).await, Err(Refusal::NotInScope));
}
