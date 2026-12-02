use std::{future, time::Duration};

use bytes::Bytes;
use journal_contract::next::{Epoch, Guard, Journal, JournalError, Lsn, Mode, Reader, Tenure};
use tokio::sync::oneshot;

use crate::stream::{
    proposer::driver::RPC_TIMEOUT,
    testing::next::{Cluster, Options},
};

const PRINCIPAL: &str = "urn:logkeeper:client:kernel-session";
const FIRST: Epoch = Epoch(1);
const SECOND: Epoch = Epoch(2);

#[tokio::test]
async fn dropping_the_last_clone_stops_pending_background_work() {
    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL])).await.unwrap();
    let writer = cluster.journal(PRINCIPAL).unwrap();
    let clone = writer.clone();
    let (start, started) = oneshot::channel();
    let (complete, mut completed) = oneshot::channel();
    writer.0.spawn(async move {
        start.send(()).unwrap();
        future::pending::<()>().await;
        let _ = complete.send(());
    });
    started.await.unwrap();
    drop(writer);
    assert_eq!(
        completed.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    );
    drop(clone);
    assert!(matches!(
        tokio::time::timeout(RPC_TIMEOUT, completed).await,
        Ok(Err(_))
    ));
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_clone_republishes_its_seal_and_a_fresh_handle_is_fenced() {
    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL])).await.unwrap();
    let writer = cluster.journal(PRINCIPAL).unwrap();
    let clone = writer.clone();
    let stream = writer.create(cluster.genesis(11)).await.unwrap();
    assert_eq!(writer.seal(stream, FIRST, Guard::None).await, Ok(Lsn(0)));
    assert_eq!(
        writer
            .append(stream, FIRST, Lsn(1), vec![Bytes::from_static(b"one")])
            .await,
        Ok(Lsn(1))
    );
    assert_eq!(clone.seal(stream, FIRST, Guard::None).await, Ok(Lsn(1)));
    let own = clone.head(stream, Mode::Linearizable).await.unwrap();
    assert!(own.mine);
    assert_eq!(own.retained_bytes, Some(3));
    assert!(!writer.head(stream, Mode::Acknowledged).await.unwrap().mine);

    let restarted = cluster.journal(PRINCIPAL).unwrap();
    assert_eq!(
        restarted.seal(stream, FIRST, Guard::None).await,
        Err(JournalError::Fenced {
            current: FIRST,
            tenure: Tenure::Writer
        })
    );
    assert!(
        !restarted
            .head(stream, Mode::Linearizable)
            .await
            .unwrap()
            .mine
    );
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_owned_takeover_does_not_reopen_the_previous_ballot() {
    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL])).await.unwrap();
    let writer = cluster.journal(PRINCIPAL).unwrap();
    let stream = writer.create(cluster.genesis(12)).await.unwrap();
    let one = Bytes::from_static(b"one");
    assert_eq!(writer.seal(stream, FIRST, Guard::None).await, Ok(Lsn(0)));
    assert_eq!(
        writer
            .append(stream, FIRST, Lsn(1), vec![one.clone()])
            .await,
        Ok(Lsn(1))
    );
    assert_eq!(writer.seal(stream, SECOND, Guard::None).await, Ok(Lsn(1)));
    let fenced = JournalError::Fenced {
        current: SECOND,
        tenure: Tenure::Writer,
    };
    assert_eq!(
        writer.seal(stream, FIRST, Guard::None).await,
        Err(fenced.clone())
    );
    assert_eq!(
        writer
            .append(stream, FIRST, Lsn(2), vec![Bytes::from_static(b"old")])
            .await,
        Err(fenced)
    );
    let two = Bytes::from_static(b"two");
    assert_eq!(
        writer
            .append(stream, SECOND, Lsn(2), vec![two.clone()])
            .await,
        Ok(Lsn(2))
    );
    assert_eq!(
        writer
            .read(stream, Lsn(1), 2, Duration::ZERO)
            .await
            .unwrap()
            .records,
        vec![(Lsn(1), one), (Lsn(2), two)]
    );
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn quiet_writer_seal_can_retry_the_same_ballot_without_a_guard() {
    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL])).await.unwrap();
    let writer = cluster.journal(PRINCIPAL).unwrap();
    let stream = writer.create(cluster.genesis(14)).await.unwrap();
    assert_eq!(writer.seal(stream, FIRST, Guard::None).await, Ok(Lsn(0)));
    assert_eq!(
        writer
            .append(stream, FIRST, Lsn(1), vec![Bytes::from_static(b"active")])
            .await,
        Ok(Lsn(1))
    );
    let candidate = cluster.journal(PRINCIPAL).unwrap();
    let guard = Guard::Quiet {
        ms: cluster.params().quiet_ms,
    };
    assert_eq!(
        candidate.seal(stream, SECOND, guard).await,
        Err(JournalError::Unavailable)
    );
    assert!(writer.head(stream, Mode::Linearizable).await.unwrap().mine);
    assert_eq!(
        candidate.seal(stream, SECOND, Guard::None).await,
        Ok(Lsn(1))
    );
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_live_watch_replaces_a_silent_member_without_another_seal() {
    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL]).spares(1).seed(15))
        .await
        .unwrap();
    let writer = cluster.journal(PRINCIPAL).unwrap();
    let stream = writer.create(cluster.genesis(15)).await.unwrap();
    assert_eq!(writer.seal(stream, FIRST, Guard::None).await, Ok(Lsn(0)));
    let lost = cluster.keepers()[0];
    let spare = cluster.spares()[0];
    cluster.stop(lost).await.unwrap();

    tokio::time::timeout(RPC_TIMEOUT * 5, async {
        loop {
            if writer.verified_chain(stream).await.is_ok_and(|chain| {
                chain
                    .ensemble()
                    .iter()
                    .any(|(member, _)| member.keeper == spare)
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the live writer should restore its ensemble");

    let view = writer.head(stream, Mode::Linearizable).await.unwrap();
    assert!(view.mine);
    assert_eq!(view.epoch, Some(FIRST));
    assert_eq!(
        writer
            .append(
                stream,
                FIRST,
                Lsn(1),
                vec![Bytes::from_static(b"after move")]
            )
            .await,
        Ok(Lsn(1))
    );
    cluster.shutdown().await.unwrap();
}

#[tokio::test]
async fn end_keeps_the_final_size_across_seal_and_trim() {
    let mut cluster = Cluster::in_memory(Options::new([PRINCIPAL])).await.unwrap();
    let writer = cluster.journal(PRINCIPAL).unwrap();
    let genesis = cluster.genesis(13);
    let stream = writer.create(genesis.clone()).await.unwrap();
    assert_eq!(writer.seal(stream, FIRST, Guard::None).await, Ok(Lsn(0)));
    assert_eq!(
        writer
            .append(stream, FIRST, Lsn(1), vec![Bytes::from_static(b"final")])
            .await,
        Ok(Lsn(1))
    );
    assert_eq!(writer.end(stream, FIRST, Lsn(1)).await, Ok(()));

    let successor = cluster.journal(PRINCIPAL).unwrap();
    assert_eq!(
        successor.create(genesis).await,
        Err(JournalError::Ended { size: Lsn(1) })
    );
    assert_eq!(
        successor.seal(stream, SECOND, Guard::None).await,
        Ok(Lsn(1))
    );
    let sealed = successor.head(stream, Mode::Linearizable).await.unwrap();
    assert!(sealed.ended);
    assert_eq!(sealed.head, Lsn(1));

    assert_eq!(successor.trim(stream, SECOND, Lsn(1)).await, Ok(()));
    let view = successor.head(stream, Mode::Linearizable).await.unwrap();
    assert!(view.ended);
    assert_eq!((view.head, view.floor), (Lsn(1), Lsn(2)));
    let page = successor
        .read(stream, Lsn(2), 1, Duration::from_secs(30))
        .await
        .unwrap();
    assert!(page.ended);
    assert!(page.records.is_empty());
    cluster.shutdown().await.unwrap();
}
