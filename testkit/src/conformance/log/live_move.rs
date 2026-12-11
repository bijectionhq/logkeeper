//! R88: a live cross-pool takeover and foreign endings, over any
//! implementation that offers [`TakeOver`] (`Log` and `MemoryLog`).

use bytes::Bytes;

use logkeeper_contract::{
    Birth, EndCause, Ending, Head, HeadReads, HeadVersion, Heads, Lsn, Maintenance, Next, PoolId,
    Refusal, Sealed, SegmentReads, SegmentRef, WriteError,
};

use super::support::{LogHarness, hot_seal, record};
use crate::TakeOver;

/// A planned live move from pool `p` to pool `q` of one storage domain: the
/// old writer fences its segment `S`, a node of `q` takes the database over.
/// The epoch rises `v` < `v + 1` (`End { Moved { last: S } }` in `p`) <
/// `v + 2` (`Hot` in `q`); `q` reads `S` back and appends at `E + 1`; the old
/// writer loses both its appends and its head CAS.
pub async fn a_live_move_takes_a_hot_log_into_another_pool<H: LogHarness>(harness: &H)
where
    H::Log: TakeOver,
{
    let giver = harness.node(1);
    let db = harness.db(300);
    let cold = giver.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    let (hot, old_writer) = hot_seal(&giver, &db, cold.version).await;
    for last in 1..=2 {
        old_writer.send(Lsn(last), vec![record(b"r")]).unwrap().await.unwrap();
    }
    let segment: SegmentRef = old_writer.segment().clone();
    // A planned handoff: the writer fences first, so the adopter's fence
    // needs no silence.
    giver.fence(&segment).await.unwrap();

    let q = PoolId::new("receivers").unwrap();
    let receiver = harness.node_in(2, q.clone());
    // Into its own pool only: a move of a database of this pool is refused.
    assert_eq!(
        giver.take_over(&db, hot.version).await.err(),
        Some(WriteError::Definite(Refusal::InvalidBasis))
    );
    let Sealed::Hot { head, writer } = receiver.take_over(&db, hot.version).await.unwrap() else {
        panic!("a take-over answers the new hot head and its writer");
    };
    assert_eq!(head.version, HeadVersion(hot.version.0 + 2));

    let ended = giver.head(&db).await.unwrap().unwrap();
    assert_eq!(ended.version, HeadVersion(hot.version.0 + 1));
    match &ended.value {
        Head::End {
            end,
            cause: EndCause::Moved { to, last: Some(last) },
            ..
        } => {
            assert_eq!(*end, Lsn(2));
            assert_eq!(*to, (q.clone(), db.db));
            assert_eq!(SegmentRef::new((**last).clone()).id, segment.id);
        }
        other => panic!("the source ends Moved with its last segment, got {other:?}"),
    }

    // The receiver reads the moved records back through `S` and continues.
    let page = receiver.read(&segment, Lsn(1), 10).await.unwrap();
    assert_eq!(page.records.len(), 2);
    assert_eq!(writer.send(Lsn(3), vec![record(b"c")]).unwrap().await.map(|a| a.end), Ok(Lsn(3)));

    // The old writer loses: its appends and its head CAS.
    let appended = match old_writer.send(Lsn(3), vec![record(b"x")]) {
        Ok(pending) => pending.await.is_ok(),
        Err(_) => false,
    };
    assert!(!appended, "the old writer appended after the move");
    assert!(giver.seal(&db, hot.version, Next::Hot { checkpoint: None }).await.is_err());

    // A second adoption finds the target head taken, or completes nothing new.
    assert_eq!(
        harness.node_in(3, q).take_over(&db, hot.version).await.err(),
        Some(WriteError::Definite(Refusal::Exists))
    );
}

/// Another pool of the same storage domain may end a head (`Terminal`) but
/// not seal anything else on it; another storage domain may do neither, nor
/// take it over.
pub async fn foreign_endings_stay_inside_the_storage_domain<H: LogHarness>(harness: &H)
where
    H::Log: TakeOver,
{
    let owner = harness.node(1);
    let db = harness.db(301);
    let cold = owner.birth(&db, Birth::empty(db.db, Bytes::from_static(b"r"))).await.unwrap();
    let (hot, writer) = hot_seal(&owner, &db, cold.version).await;
    writer.send(Lsn(1), vec![record(b"a")]).unwrap().await.unwrap();
    owner.fence(writer.segment()).await.unwrap();

    let stranger = harness.stranger();
    let terminal = Next::End(Ending::Terminal {
        expected_end: Lsn(1),
        memo: Bytes::new(),
    });
    assert_eq!(
        stranger.seal(&db, hot.version, terminal.clone()).await.err(),
        Some(WriteError::Definite(Refusal::NotInScope))
    );
    assert_eq!(
        stranger.take_over(&db, hot.version).await.err(),
        Some(WriteError::Definite(Refusal::NotInScope))
    );

    let peer = harness.node_in(4, PoolId::new("peers").unwrap());
    assert_eq!(
        peer.seal(&db, hot.version, Next::Hot { checkpoint: None }).await.err(),
        Some(WriteError::Definite(Refusal::NotInScope))
    );
    let ended = peer.seal(&db, hot.version, terminal).await.unwrap().into_head();
    assert!(matches!(
        ended.value,
        Head::End { end: Lsn(1), cause: EndCause::Terminal { last: Some(_), .. }, .. }
    ));
    assert_eq!(ended.version, HeadVersion(hot.version.0 + 1));
}
