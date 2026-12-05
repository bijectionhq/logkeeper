use bytes::Bytes;
use logkeeper_contract::{
    AdvanceCursor, AdvanceInterval, AdvancePage, FeedKey, FeedKeyRange, Heads, KeeperId, Birth, ColdImage, HeadVersion,
    Lsn, Next, PoolFeed, Refusal, Scope,
};

use super::support::{LogHarness, record};

/// Exercise the pool feed on a fresh harness. The hooks model retention and
/// loss of the keeper feed without depending on the harness's storage implementation.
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
    assert_eq!(origin.next.sequence, 0);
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
        assert!(result.next.sequence >= cursor.sequence);
        if let Some(entry) = result.entries.into_iter().next() {
            assert!(entry.sequence > cursor.sequence);
            assert_eq!(result.next.sequence, entry.sequence);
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

    retain(keeper, 0);
    let Err(Refusal::CursorExpired { interval: 1, floor }) =
        reader.advances(keeper, &scope, &split, 1).await
    else {
        panic!("only the right interval lost entries");
    };
    assert!(floor.sequence > 0);
    assert_eq!(floor.generation, cursor.generation);
    assert_eq!(floor.scope, scope);
    assert_eq!(floor.range, split[1].range);
    let resumed = [
        split[0].clone(),
        AdvanceInterval { range: split[1].range.clone(), cursor: Some(floor.clone()) },
    ];
    let current = reader.advances(keeper, &scope, &resumed, 1).await.unwrap();
    assert!(current.pages.iter().all(|page| page.entries.is_empty()));
    assert_eq!(current.pages[0].next.sequence, current.pages[1].next.sequence);
    assert_eq!(current.pages[1].next, floor);
    retain(keeper, usize::MAX);
    restart(keeper);
    assert!(matches!(
        reader.advances(keeper, &scope, &resumed, 1).await,
        Err(Refusal::CursorExpired { floor: replacement, .. }) if replacement.generation != floor.generation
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
