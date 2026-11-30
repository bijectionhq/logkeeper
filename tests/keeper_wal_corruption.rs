//! A committed record whose synced WAL frame is later damaged on one of the
//! two keepers that acknowledged it must not vanish when the other is lost.
#![cfg(feature = "testing")]

use std::{path::PathBuf, time::Duration};

use bytes::Bytes;
use journal_contract::{Epoch, Journal, Lsn, StreamId};
use logkeeper::stream::{
    testing::{Cluster, Options},
    wire::KeeperId,
    writer::Writer,
};

const APP: &str = "urn:logkeeper:client:app";
const SUCCESSOR: &str = "urn:logkeeper:client:successor";
const E1: Epoch = Epoch(1);
const RECORDS: u64 = 3;

fn record(at: u64) -> Bytes {
    Bytes::from(format!("committed-record-{at}-0123456789abcdef0123456789abcdef"))
}

async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), future)
        .await
        .expect("timed out")
}

fn segments(cluster: &Cluster, keeper: KeeperId) -> Vec<PathBuf> {
    let dir = cluster.data_directory(keeper).join("segments");
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "seg"))
        .collect();
    paths.sort();
    paths
}

/// Flips one byte inside the payload of `record(at)` in the keeper's WAL and
/// returns the damaged segment, whether it is the latest, and its length.
fn rot(cluster: &Cluster, keeper: KeeperId, at: u64) -> (PathBuf, bool, u64) {
    let needle = record(at);
    let paths = segments(cluster, keeper);
    for (index, path) in paths.iter().enumerate() {
        let mut bytes = std::fs::read(path).unwrap();
        if let Some(offset) = bytes
            .windows(needle.len())
            .position(|window| window == needle.as_ref())
        {
            bytes[offset + needle.len() / 2] ^= 0x5a;
            std::fs::write(path, &bytes).unwrap();
            return (path.clone(), index + 1 == paths.len(), bytes.len() as u64);
        }
    }
    panic!("record {at} is in none of {paths:?}");
}

async fn committed_on_exactly(cluster: &Cluster, writer: &Writer) -> (StreamId, [KeeperId; 3]) {
    let genesis = writer.genesis().await.expect("a genesis");
    let stream = writer.create(genesis).await.expect("create");
    assert_eq!(within(writer.seal(stream, E1)).await, Ok(Lsn(0)));
    let ensemble = writer.ensemble(stream).await.unwrap();
    // C never sees the records, so each append's quorum is exactly {A, B}.
    cluster.partition(APP, ensemble[2]);
    for at in 1..=RECORDS {
        assert_eq!(
            within(writer.append(stream, E1, Lsn(at), vec![record(at)])).await,
            Ok(Lsn(at)),
            "acknowledged by A and B"
        );
    }
    let page = within(writer.read(stream, Lsn(1), 10, Duration::ZERO))
        .await
        .unwrap();
    assert_eq!(page.records.len() as u64, RECORDS, "{page:?}");
    (stream, ensemble)
}

async fn rotted_frame_on_one_acknowledger_keeps_committed_records(rotted: u64) {
    let mut cluster = Cluster::in_memory(Options::new([APP, SUCCESSOR]))
        .await
        .unwrap();
    let writer = cluster.journal(APP).unwrap();
    let (stream, [a, b, _]) = committed_on_exactly(&cluster, &writer).await;
    drop(writer);

    cluster.stop(b).await.unwrap();
    let (segment, latest, before) = rot(&cluster, b, rotted);
    assert!(latest, "the damaged frame is in the latest segment, which replay used to cut");
    let restarted = cluster.restart(b).await;
    assert!(
        restarted.as_ref().is_err_and(|error| error.to_string().contains("damaged frame")),
        "B must refuse to open rather than drop acknowledged records: {restarted:?}"
    );
    assert_eq!(std::fs::metadata(&segment).unwrap().len(), before, "the damaged segment is not truncated");

    cluster.lose(&[a]).await.unwrap();
    cluster.heal();
    let successor = cluster.journal(SUCCESSOR).unwrap();
    let sealed = tokio::time::timeout(Duration::from_secs(5), successor.seal(stream, Epoch(2))).await;
    assert!(
        !matches!(sealed, Ok(Ok(Lsn(end))) if end < RECORDS),
        "a successor must not seal a history shorter than the committed one: {sealed:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rotted_last_committed_frame_on_one_acknowledger_is_not_lost() {
    rotted_frame_on_one_acknowledger_keeps_committed_records(RECORDS).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rotted_committed_frame_followed_by_valid_frames_is_not_lost() {
    rotted_frame_on_one_acknowledger_keeps_committed_records(1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_torn_final_frame_is_cut_and_the_committed_history_survives() {
    let mut cluster = Cluster::in_memory(Options::new([APP, SUCCESSOR]))
        .await
        .unwrap();
    let writer = cluster.journal(APP).unwrap();
    let (stream, [_, b, _]) = committed_on_exactly(&cluster, &writer).await;
    drop(writer);

    cluster.stop(b).await.unwrap();
    let path = segments(&cluster, b).pop().unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let needle = record(RECORDS);
    let offset = bytes.windows(needle.len()).position(|window| window == needle.as_ref()).unwrap();
    // A write that never completed: the final frame stops partway through its payload.
    std::fs::OpenOptions::new().write(true).open(&path).unwrap()
        .set_len((offset + needle.len() / 2) as u64).unwrap();
    cluster.restart(b).await.expect("a torn final frame is cut, and the keeper opens");

    cluster.heal();
    let successor = cluster.journal(SUCCESSOR).unwrap();
    assert_eq!(within(successor.seal(stream, Epoch(2))).await, Ok(Lsn(RECORDS)));
    let page = within(successor.read(stream, Lsn(1), 10, Duration::ZERO)).await.unwrap();
    assert_eq!(page.records, (1..=RECORDS).map(|at| (Lsn(at), record(at))).collect::<Vec<_>>());
}
