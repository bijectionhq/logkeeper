use bytes::Bytes;
use logkeeper_contract::{
    AdvanceCursor, AdvanceInterval, AdvancePage, FeedKey, FeedKeyRange, Heads, KeeperId, Birth, ColdImage, HeadVersion,
    Lsn, Next, PoolFeed, Refusal, Scope,
};

use super::support::{LogHarness, record};

/// Exercise the pool feed on a fresh harness. The hooks model retention and
/// a keeper restart without depending on the harness's storage implementation.
pub async fn run_advances<H: LogHarness>(
    harness: &H,
    retain: impl Fn(KeeperId, usize),
    restart: impl Fn(KeeperId),
) where
    H::Log: PoolFeed,
{
    let db = harness.db(1);
    let scope = Scope { cell: db.cell.clone(), pool: db.pool.clone() };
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
    assert_eq!(segment.genesis.feed_key, key);
    let keeper = segment.members()[0].keeper;
    let origin = page(&reader, keeper, &scope, None).await.unwrap();
    assert!(origin.entries.is_empty());
    assert_eq!(origin.next.keeper_seq, 0);
    assert_eq!(
        page(&harness.outsider(), keeper, &scope, None).await,
        Err(Refusal::NotInScope)
    );

    for last in 1..=3 {
        writer.append(Lsn(last), vec![record(b"record")]).await.unwrap();
    }
    let mut cursor = origin.next.clone();
    let mut entries = Vec::new();
    for _ in 0..64 {
        let result = page(&reader, keeper, &scope, Some(cursor.clone())).await.unwrap();
        assert!(result.entries.len() <= 1);
        assert!(result.next.keeper_seq >= cursor.keeper_seq);
        if let Some(entry) = result.entries.into_iter().next() {
            assert!(entry.keeper_seq > cursor.keeper_seq);
            assert_eq!(result.next.keeper_seq, entry.keeper_seq);
            assert_eq!(entry.db, db);
            assert_eq!(entry.segment, segment.id);
            assert_eq!(entry.feed_key, key);
            assert!(entry.verifies(keeper, &scope));
            if let Some(before) = entries.last() {
                assert!(entry.links_onto(before));
            }
            entries.push(entry);
        }
        cursor = result.next;
        if entries.last().is_some_and(|entry| entry.seal.last == Lsn(3)) {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(entries.first().unwrap().seal.last, Lsn(1));
    assert_eq!(entries.first().unwrap().genesis.as_ref(), &segment.genesis);
    assert_eq!(entries.last().unwrap().seal.last, Lsn(3));
    assert!(!entries.last().unwrap().links_onto(entries.first().unwrap()));

    // The boundary belongs only to the right child. Each child inherits the
    // parent's cursor and proceeds at its own rate.
    let split = [
        AdvanceInterval {
            range: FeedKeyRange { start: FeedKey::default(), end: Some(key.clone()) },
            cursor: Some(origin.next.clone()),
        },
        AdvanceInterval {
            range: FeedKeyRange { start: key, end: None },
            cursor: Some(origin.next.clone()),
        },
    ];
    let split_page = reader.advances(keeper, &scope, &split, 1).await.unwrap();
    assert!(split_page.pages[0].entries.is_empty());
    assert_eq!(split_page.pages[1].entries[0], entries[0]);
    assert!(matches!(
        page(&reader, keeper, &scope, Some(split_page.pages[1].next.clone())).await,
        Err(Refusal::CursorExpired { interval: 0, .. })
    ));

    retain(keeper, 1);
    let Err(Refusal::CursorExpired { interval: 0, floor, incarnation }) =
        page(&reader, keeper, &scope, Some(origin.next.clone())).await
    else {
        panic!("a cursor below the retained floor must expire");
    };
    assert!(floor > 0);
    assert_eq!(incarnation, cursor.incarnation);
    assert_eq!(
        page(&reader, keeper, &scope, None).await,
        Err(Refusal::CursorExpired { interval: 0, floor, incarnation })
    );
    let resume = AdvanceCursor { incarnation, keeper_seq: floor, ..origin.next };
    let result = page(&reader, keeper, &scope, Some(resume)).await.unwrap();
    assert_eq!(result.entries.len(), 1);
    assert_eq!(result.entries[0].seal.last, Lsn(3));
    assert_eq!(result.entries[0].genesis.as_ref(), &segment.genesis);

    restart(keeper);
    assert!(matches!(
        page(&reader, keeper, &scope, Some(result.next)).await,
        Err(Refusal::CursorExpired { incarnation: new, .. }) if new != incarnation
    ));
}

async fn page(
    reader: &impl PoolFeed,
    keeper: KeeperId,
    scope: &Scope,
    cursor: Option<AdvanceCursor>,
) -> Result<AdvancePage, Refusal> {
    let request = [AdvanceInterval { range: FeedKeyRange::default(), cursor }];
    Ok(reader.advances(keeper, scope, &request, 1).await?.pages.remove(0))
}
