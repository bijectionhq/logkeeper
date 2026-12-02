//! A synced WAL frame damaged on one keeper costs that keeper only the frame's
//! stream: it answers as a keeper that lost the stream, never votes for it
//! again, and keeps serving every other stream.
#![cfg(feature = "testing")]

use std::{path::PathBuf, time::Duration};

use bytes::Bytes;
use journal_contract::{Epoch, Journal, Lsn, StreamId};
use journal_history::LinkIndex;
use logkeeper::stream::{
    testing::{Cluster, Options},
    wire::{KeeperId, Refusal, Reply, Request},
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

async fn not_found(cluster: &Cluster, keeper: KeeperId, stream: StreamId) {
    let transport = cluster.transport(SUCCESSOR).unwrap();
    for request in [
        Request::Check { stream, epoch: Epoch(0) },
        Request::Seal {
            stream,
            epoch: Epoch(7),
            proposal: 1,
            chain_head: LinkIndex(0),
            certified: None,
        },
    ] {
        assert_eq!(
            within(transport.call(keeper, request)).await,
            Ok(Reply::Refused(Refusal::NotFound)),
            "a quarantined stream must answer as lost"
        );
    }
}

async fn rotted_frame_on_one_acknowledger_keeps_committed_records(rotted: u64) {
    let mut cluster = Cluster::in_memory(Options::new([APP, SUCCESSOR]))
        .await
        .unwrap();
    let writer = cluster.journal(APP).unwrap();
    let (stream, [a, b, _]) = committed_on_exactly(&cluster, &writer).await;
    drop(writer);

    cluster.stop(b).await.unwrap();
    let (_, latest, _) = rot(&cluster, b, rotted);
    assert!(latest, "the damaged frame is in the latest segment, which replay used to cut");
    cluster.restart(b).await.expect("B opens with the damaged frame's stream quarantined");
    cluster.heal();
    not_found(&cluster, b, stream).await;

    cluster.lose(&[a]).await.unwrap();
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
async fn a_stream_without_a_damaged_frame_keeps_serving_from_the_damaged_keeper() {
    let mut cluster = Cluster::in_memory(Options::new([APP, SUCCESSOR]))
        .await
        .unwrap();
    let writer = cluster.journal(APP).unwrap();
    let (damaged, [a, b, c]) = committed_on_exactly(&cluster, &writer).await;
    cluster.heal();
    let genesis = writer.genesis().await.unwrap();
    let intact = writer.create(genesis).await.unwrap();
    assert_eq!(within(writer.seal(intact, E1)).await, Ok(Lsn(0)));
    let mut ensemble = writer.ensemble(intact).await.unwrap();
    ensemble.sort();
    let mut expected = [a, b, c];
    expected.sort();
    assert_eq!(ensemble, expected, "both streams share one ensemble");
    // C misses the intact stream's record, so B's copy is one of only two.
    cluster.partition(APP, c);
    let kept = Bytes::from_static(b"a record of the stream without damage");
    assert_eq!(within(writer.append(intact, E1, Lsn(1), vec![kept.clone()])).await, Ok(Lsn(1)));
    drop(writer);

    cluster.stop(b).await.unwrap();
    rot(&cluster, b, 1);
    cluster.restart(b).await.unwrap();
    cluster.heal();
    not_found(&cluster, b, damaged).await;

    cluster.lose(&[a]).await.unwrap();
    let successor = cluster.journal(SUCCESSOR).unwrap();
    assert_eq!(
        within(successor.seal(intact, Epoch(2))).await,
        Ok(Lsn(1)),
        "B's intact copy still votes, and carries the record C missed"
    );
    let page = within(successor.read(intact, Lsn(1), 10, Duration::ZERO)).await.unwrap();
    assert_eq!(page.records, vec![(Lsn(1), kept)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_damaged_stream_moves_to_a_spare() {
    let mut cluster = Cluster::in_memory(Options::new([APP, SUCCESSOR])
        .spares(1)
        .zones(["zone-a", "zone-b", "zone-c", "zone-d"]))
        .await
        .unwrap();
    let writer = cluster.journal(APP).unwrap();
    let mut streams = Vec::new();
    for _ in 0..2 {
        let genesis = writer.genesis().await.unwrap();
        let stream = writer.create(genesis).await.unwrap();
        assert_eq!(within(writer.seal(stream, E1)).await, Ok(Lsn(0)));
        streams.push(stream);
    }
    let [damaged, intact] = streams[..] else { unreachable!() };
    let both = writer.ensemble(intact).await.unwrap();
    let b = *writer
        .ensemble(damaged)
        .await
        .unwrap()
        .iter()
        .find(|keeper| both.contains(keeper))
        .unwrap();
    assert_eq!(within(writer.append(damaged, E1, Lsn(1), vec![record(1)])).await, Ok(Lsn(1)));
    let kept = Bytes::from_static(b"the intact stream's first record");
    assert_eq!(within(writer.append(intact, E1, Lsn(1), vec![kept])).await, Ok(Lsn(1)));

    cluster.stop(b).await.unwrap();
    rot(&cluster, b, 1);
    cluster.restart(b).await.unwrap();

    // The live writer's next append reaches B, which answers NotFound.
    assert_eq!(within(writer.append(damaged, E1, Lsn(2), vec![record(2)])).await, Ok(Lsn(2)));
    let moved = within(async {
        loop {
            let ensemble = writer.ensemble(damaged).await.unwrap();
            if !ensemble.contains(&b) {
                return ensemble;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(moved.iter().all(|keeper| cluster.keepers().contains(keeper)), "{moved:?}");
    assert_eq!(writer.ensemble(intact).await.unwrap(), both, "the intact stream keeps B");
    assert_eq!(
        within(writer.append(intact, E1, Lsn(2), vec![record(2)])).await,
        Ok(Lsn(2))
    );
    let transport = cluster.transport(SUCCESSOR).unwrap();
    let checked = within(transport.call(b, Request::Check { stream: intact, epoch: Epoch(0) }))
        .await
        .unwrap();
    assert!(matches!(checked, Reply::Checked(view) if view.tail >= Lsn(1)), "B still serves the intact stream");
    let page = within(writer.read(damaged, Lsn(1), 10, Duration::ZERO)).await.unwrap();
    assert_eq!(page.records, vec![(Lsn(1), record(1)), (Lsn(2), record(2))]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_damaged_seal_frame_never_lets_the_keeper_promise_again() {
    let mut cluster = Cluster::in_memory(Options::new([APP, SUCCESSOR]))
        .await
        .unwrap();
    let writer = cluster.journal(APP).unwrap();
    let genesis = writer.genesis().await.unwrap();
    let stream = writer.create(genesis).await.unwrap();
    assert_eq!(within(writer.seal(stream, E1)).await, Ok(Lsn(0)));
    let b = writer.ensemble(stream).await.unwrap()[1];
    drop(writer);

    cluster.stop(b).await.unwrap();
    // The WAL logs a client identity only with the Seal that promised it.
    let paths = segments(&cluster, b);
    let mut rotted = false;
    for path in paths {
        let mut bytes = std::fs::read(&path).unwrap();
        if let Some(at) = bytes.windows(APP.len()).position(|window| window == APP.as_bytes()) {
            bytes[at + APP.len() - 1] ^= 0x5a;
            std::fs::write(&path, &bytes).unwrap();
            rotted = true;
        }
    }
    assert!(rotted, "the Seal frame was found");
    cluster.restart(b).await.unwrap();
    // Neither the promised epoch nor any other is offered to another identity.
    let transport = cluster.transport(SUCCESSOR).unwrap();
    for epoch in [E1, Epoch(2)] {
        let reply = within(transport.call(
            b,
            Request::Seal {
                stream,
                epoch,
                proposal: 9,
                chain_head: LinkIndex(0),
                certified: None,
            },
        ))
        .await;
        assert_eq!(reply, Ok(Reply::Refused(Refusal::NotFound)), "epoch {epoch:?}");
    }
    cluster.stop(b).await.unwrap();
    cluster.restart(b).await.unwrap();
    not_found(&cluster, b, stream).await;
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
    let durable_end = std::fs::metadata(&path).unwrap().len();
    // Simulate an interrupted append beyond the published end.
    use std::io::Write;
    std::fs::OpenOptions::new().append(true).open(&path).unwrap()
        .write_all(&[0, 0, 0, 100, 0, 0, 0, 0, 42]).unwrap();
    cluster.restart(b).await.expect("a torn final frame is cut, and the keeper opens");
    if path.exists() {
        assert_eq!(std::fs::metadata(&path).unwrap().len(), durable_end);
    }

    cluster.heal();
    let successor = cluster.journal(SUCCESSOR).unwrap();
    assert_eq!(within(successor.seal(stream, Epoch(2))).await, Ok(Lsn(RECORDS)));
    let page = within(successor.read(stream, Lsn(1), 10, Duration::ZERO)).await.unwrap();
    assert_eq!(page.records, (1..=RECORDS).map(|at| (Lsn(at), record(at))).collect::<Vec<_>>());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_segment_shorter_than_its_published_end_refuses_restart() {
    let mut cluster = Cluster::in_memory(Options::new([APP, SUCCESSOR]))
        .await
        .unwrap();
    let writer = cluster.journal(APP).unwrap();
    let (_, [_, keeper, _]) = committed_on_exactly(&cluster, &writer).await;
    drop(writer);
    cluster.stop(keeper).await.unwrap();

    let segment = segments(&cluster, keeper).pop().unwrap();
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(segment)
        .unwrap();
    let len = file.metadata().unwrap().len();
    assert!(len > 0);
    file.set_len(len - 1).unwrap();
    drop(file);

    let error = within(cluster.restart(keeper)).await.unwrap_err();
    assert!(
        error.to_string().contains("differs from its durable end"),
        "a short published segment must refuse startup: {error}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_corrupted_published_marker_refuses_restart() {
    let mut cluster = Cluster::in_memory(Options::new([APP, SUCCESSOR]))
        .await
        .unwrap();
    let writer = cluster.journal(APP).unwrap();
    let (_, [_, keeper, _]) = committed_on_exactly(&cluster, &writer).await;
    drop(writer);
    cluster.stop(keeper).await.unwrap();

    let marker = segments(&cluster, keeper)
        .pop()
        .unwrap()
        .with_extension("end");
    let mut bytes = std::fs::read(&marker).unwrap();
    let last = bytes.last_mut().expect("the keeper wrote a durable marker");
    *last ^= 1;
    std::fs::write(marker, bytes).unwrap();

    let error = within(cluster.restart(keeper)).await.unwrap_err();
    assert!(
        error.to_string().contains("invalid keeper WAL durable end"),
        "the keeper must refuse an untrustworthy published prefix: {error}"
    );
}
