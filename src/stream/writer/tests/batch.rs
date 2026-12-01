//! Batch append: one keeper append per lane, prefix outcomes and identical retries.

use std::time::Duration;

use bytes::Bytes;
use journal_contract::{Epoch, Journal, JournalError, Lsn, MAX_APPEND_RECORDS};

use super::{
    E1, STREAM,
    keeper::{Fault, KEEPERS, Kind},
    record, started, started_with_append_records, writer,
};

fn batch(values: &[&'static str]) -> Vec<Bytes> {
    values.iter().map(|value| record(value)).collect()
}

async fn read_all(writer: &super::Writer) -> Vec<(Lsn, Bytes)> {
    writer
        .read(*STREAM, Lsn(1), 64, Duration::ZERO)
        .await
        .unwrap()
        .records
}

#[tokio::test(start_paused = true)]
async fn a_batch_is_one_keeper_append_per_lane() {
    let (network, writer) = started().await;
    let before = network.calls(Kind::Append).len();
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), batch(&["a", "b", "c", "d"]))
            .await,
        Ok(Lsn(4))
    );
    assert_eq!(
        network.calls(Kind::Append).len() - before,
        KEEPERS[..3].len(),
        "a batch is one entry on each lane"
    );
    assert_eq!(
        read_all(&writer).await,
        (1..=4)
            .zip(["a", "b", "c", "d"])
            .map(|(at, value)| (Lsn(at), record(value)))
            .collect::<Vec<_>>()
    );
}

#[tokio::test(start_paused = true)]
async fn an_unavailable_batch_completes_on_an_identical_retry() {
    let (network, writer) = started().await;
    network.down(KEEPERS[2], true);
    for keeper in KEEPERS[..2].iter().copied() {
        network.fault(keeper, Kind::Append, Fault::LoseReply);
    }
    let records = batch(&["a", "b", "c"]);
    assert_eq!(
        writer.append(*STREAM, E1, Lsn(1), records.clone()).await,
        Err(JournalError::Unavailable),
        "a batch whose replies were lost may have committed any prefix"
    );
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), batch(&["a", "x", "c"]))
            .await,
        Err(JournalError::Unavailable),
        "an unresolved batch cannot report a decided conflict"
    );
    assert_eq!(
        writer.append(*STREAM, E1, Lsn(1), records.clone()).await,
        Ok(Lsn(3))
    );
    assert_eq!(
        writer.append(*STREAM, E1, Lsn(1), records).await,
        Ok(Lsn(3)),
        "a committed batch completes again"
    );
    assert_eq!(
        read_all(&writer).await,
        (1..=3)
            .zip(["a", "b", "c"])
            .map(|(at, value)| (Lsn(at), record(value)))
            .collect::<Vec<_>>()
    );
}

#[tokio::test(start_paused = true)]
async fn a_retry_verifies_the_committed_overlap_and_appends_the_rest() {
    let (network, writer) = started().await;
    assert_eq!(
        writer.append(*STREAM, E1, Lsn(1), batch(&["a", "b", "c"])).await,
        Ok(Lsn(3))
    );
    let sent = network.calls(Kind::Append).len();
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), batch(&["a", "x", "c", "d"]))
            .await,
        Err(JournalError::Conflict { head: Lsn(3) }),
        "a different record in the committed overlap is a conflict"
    );
    assert_eq!(
        network.calls(Kind::Append).len(),
        sent,
        "a conflicting overlap sent unassigned bytes"
    );
    assert_eq!(
        writer
            .append(*STREAM, E1, Lsn(1), batch(&["a", "b", "c", "d"]))
            .await,
        Ok(Lsn(4))
    );
    assert_eq!(
        read_all(&writer).await,
        (1..=4)
            .zip(["a", "b", "c", "d"])
            .map(|(at, value)| (Lsn(at), record(value)))
            .collect::<Vec<_>>()
    );
}

#[tokio::test(start_paused = true)]
async fn a_prefix_of_a_batch_can_commit_and_reports_unavailable() {
    // One record per keeper append, so the batch commits record by record, and
    // every keeper refuses the oversized second record.
    let (network, writer) = started_with_append_records(1).await;
    let oversized = Bytes::from(vec![0; 65]);
    let records = vec![record("a"), oversized, record("c")];
    assert_eq!(
        writer.append(*STREAM, E1, Lsn(1), records.clone()).await,
        Err(JournalError::Unavailable),
        "a batch with a committed prefix never reports a definite error"
    );
    assert_eq!(read_all(&writer).await, [(Lsn(1), record("a"))]);
    assert_eq!(
        writer.append(*STREAM, E1, Lsn(1), records).await,
        Err(JournalError::Unavailable),
        "the identical retry completes the committed prefix only"
    );
    assert_eq!(
        writer.append(*STREAM, E1, Lsn(2), batch(&["b"])).await,
        Ok(Lsn(2))
    );
    // Coalesced into one keeper append, the same batch commits nothing.
    let (_, coalesced) = started().await;
    assert_eq!(
        coalesced
            .append(
                *STREAM,
                E1,
                Lsn(1),
                vec![record("a"), Bytes::from(vec![0; 65])]
            )
            .await,
        Err(JournalError::TooLarge { max: 64 })
    );
    assert!(read_all(&coalesced).await.is_empty());
    drop(network);
}

#[tokio::test(start_paused = true)]
async fn batch_limits_refuse_before_any_record_is_sent() {
    let (network, writer) = started().await;
    let sent = network.calls(Kind::Append).len();
    assert_eq!(
        writer
            .append(
                *STREAM,
                E1,
                Lsn(1),
                vec![Bytes::new(); MAX_APPEND_RECORDS + 1]
            )
            .await,
        Err(JournalError::TooLarge {
            max: MAX_APPEND_RECORDS
        })
    );
    assert_eq!(
        writer.append(*STREAM, E1, Lsn(1), Vec::new()).await,
        Err(JournalError::Conflict { head: Lsn(0) })
    );
    assert_eq!(network.calls(Kind::Append).len(), sent);
}

#[tokio::test(start_paused = true)]
async fn a_fenced_writer_refuses_subsequent_batches_with_the_current_epoch() {
    let (network, zombie) = started().await;
    assert_eq!(
        zombie.append(*STREAM, E1, Lsn(1), batch(&["prior"])).await,
        Ok(Lsn(1))
    );
    let successor = writer(&network, 2);
    assert_eq!(successor.seal(*STREAM, Epoch(2)).await, Ok(Lsn(1)));
    assert_eq!(
        zombie.append(*STREAM, E1, Lsn(2), batch(&["a", "b"])).await,
        Err(JournalError::Fenced { current: Epoch(2) })
    );
    assert_eq!(
        zombie.append(*STREAM, E1, Lsn(2), batch(&["c", "d"])).await,
        Err(JournalError::Fenced { current: Epoch(2) })
    );
}
