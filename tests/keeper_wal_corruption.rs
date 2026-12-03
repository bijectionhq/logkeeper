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

// Integration tests link the library without cfg(test), even with feature testing.
#[test]
fn keeper_library_accepts_only_full_sync_with_testing_feature() {
    use logkeeper::stream::transport::SyncMode;

    assert_eq!(
        serde_json::from_str::<SyncMode>("\"full\"").unwrap(),
        SyncMode::Full,
    );
    assert!(serde_json::from_str::<SyncMode>("\"fsync\"").is_err());
}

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

mod kernel_recovery {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::Arc,
    };

    use bytes::Bytes;
    use journal_history::{
        Digest, JournalId, KeeperId, Lsn, StreamId,
        attest::{Certificate, RosterEntry, stamp::Stamp},
        kernel::{
            Ballot, Entry, Genesis, Guard, Link, LinkKind, Member, Params, QUIET_MIN_MS, Tenure,
        },
    };
    use logkeeper::stream::{
        keeper::engine::{Caller, KernelKeeper, KernelKeeperConfig, Outputs},
        kwire::{CopyStatus, JoinRole, KReply, KRequest, Record, Refusal, Reply, Request},
        transport::IdentityClass,
    };

    use super::within;

    const KEEPER: KeeperId = KeeperId(1);
    const CALLER: Caller = Caller {
        identity: [7; 32],
        class: IdentityClass::Writer,
    };
    const BALLOT: Ballot = Ballot {
        epoch: 1,
        identity: [7; 32],
        proposal: 1,
        tenure: Tenure::Writer,
    };
    const VICTIM: &[u8] = b"kernel WAL victim whose durable material will be damaged";
    const NEIGHBOUR: &[u8] = b"another stream with an acknowledged record";

    struct NoOutputs;

    impl Outputs for NoOutputs {
        fn stamp(&self, _: Digest) -> Option<Stamp> {
            None
        }

        fn enrollment(&self) -> Option<(RosterEntry, [u8; 64])> {
            None
        }

        fn sign(&self, _: StreamId, _: &Genesis, _: &[Entry<Record<Bytes>>]) -> Vec<Certificate> {
            Vec::new()
        }
    }

    fn config(keeper: KeeperId) -> KernelKeeperConfig {
        KernelKeeperConfig {
            keeper,
            key: [keeper.0 as u8; 32],
            reserve_bytes: 4096,
        }
    }

    fn genesis(nonce: u128) -> Genesis {
        Genesis {
            journal: JournalId(1),
            creator: CALLER.identity,
            nonce,
            roster_at: Lsn(1),
            params: Params {
                n: 3,
                quiet_ms: QUIET_MIN_MS,
                quota_bytes: 4096,
                max_record_bytes: 1024,
                max_batch_bytes: 1024,
            },
            members: (1..=3)
                .map(|id| {
                    (
                        Member {
                            keeper: KeeperId(id),
                            key: [id as u8; 32],
                        },
                        format!("zone-{id}"),
                    )
                })
                .collect(),
        }
    }

    async fn call(keeper: &KernelKeeper, request: Request) -> Reply {
        keeper.call(CALLER, request).await.unwrap()
    }

    async fn kernel_call(
        keeper: &KernelKeeper,
        stream: StreamId,
        request: KRequest<Bytes>,
    ) -> KReply<Bytes> {
        let reply = call(keeper, Request::kernel(stream, request)).await;
        let Reply::Kernel { kernel, .. } = reply else {
            panic!("expected a kernel reply: {reply:?}")
        };
        kernel
    }

    async fn prepare_commit(keeper: &KernelKeeper, genesis: Genesis) -> StreamId {
        let stream = genesis.stream_id().unwrap();
        assert_eq!(
            kernel_call(
                keeper,
                stream,
                KRequest::Join {
                    genesis,
                    role: JoinRole::Create
                }
            )
            .await,
            KReply::Joined
        );
        assert!(matches!(
            kernel_call(
                keeper,
                stream,
                KRequest::Promise {
                    b: BALLOT,
                    guard: Guard::None
                }
            )
            .await,
            KReply::Promised { .. }
        ));
        stream
    }

    async fn accept(keeper: &KernelKeeper, stream: StreamId, payload: &'static [u8]) {
        let seal = Link {
            epoch: BALLOT.epoch,
            at: Lsn(0),
            kind: LinkKind::Seal {
                proposal: BALLOT.proposal,
                tenure: BALLOT.tenure,
            },
        };
        assert_eq!(
            kernel_call(
                keeper,
                stream,
                KRequest::Accept {
                    b: BALLOT,
                    start: 0,
                    entries: vec![
                        Entry::Link(seal),
                        Entry::Record(Record::Payload(Bytes::from_static(payload)))
                    ],
                    cut: 2,
                    floor: Lsn(1),
                }
            )
            .await,
            KReply::Accepted { len: 2 }
        );
    }

    async fn committed(
        keeper: &KernelKeeper,
        genesis: Genesis,
        payload: &'static [u8],
    ) -> StreamId {
        let stream = prepare_commit(keeper, genesis).await;
        accept(keeper, stream, payload).await;
        stream
    }

    fn damage_payload(path: &Path) -> Option<Vec<u8>> {
        let original = fs::read(path).unwrap();
        let at = original
            .windows(VICTIM.len())
            .position(|bytes| bytes == VICTIM)?;
        let mut damaged = original.clone();
        damaged[at + VICTIM.len() / 2] ^= 0x80;
        fs::write(path, damaged).unwrap();
        Some(original)
    }

    fn corrupt_payload(directory: &Path, extension: &str) -> (PathBuf, Vec<u8>) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|suffix| suffix != extension) {
                continue;
            }
            if let Some(original) = damage_payload(&path) {
                return (path, original);
            }
        }
        panic!("the acknowledged victim record was missing from {directory:?}")
    }

    fn remove_leaf(data: &Path, stream: StreamId) -> (PathBuf, Vec<u8>) {
        let path = data
            .join("leaves-v6")
            .join(format!("{:032x}.leaf", stream.0));
        let original = fs::read(&path).unwrap();
        assert!(
            !original.is_empty(),
            "the acknowledged trim must retain the leaf"
        );
        fs::remove_file(&path).unwrap();
        (path, original)
    }

    async fn assert_gone_and_neighbour(
        keeper: &KernelKeeper,
        victim: StreamId,
        neighbour: StreamId,
    ) {
        let Reply::Listed(listed) = call(
            keeper,
            Request::List {
                cursor: None,
                member: KEEPER,
                max: 8,
            },
        )
        .await
        else {
            panic!("expected a keeper lifecycle listing");
        };
        assert_eq!(listed.len(), 2);
        assert!(
            listed
                .iter()
                .any(|copy| copy.stream == victim && copy.status == CopyStatus::Gone)
        );
        assert!(
            listed
                .iter()
                .any(|copy| copy.stream == neighbour && copy.status == CopyStatus::Live)
        );
        assert_eq!(
            kernel_call(
                keeper,
                victim,
                KRequest::Promise {
                    b: Ballot { epoch: 2, ..BALLOT },
                    guard: Guard::None
                }
            )
            .await,
            KReply::Gone
        );
        assert_eq!(
            kernel_call(
                keeper,
                victim,
                KRequest::Join {
                    genesis: genesis(1),
                    role: JoinRole::Create
                }
            )
            .await,
            KReply::Gone
        );
        for request in [
            Request::Read {
                stream: victim,
                from: Lsn(1),
                max: 1,
                wait_ms: 0,
            },
            Request::Leaves {
                stream: victim,
                from: Lsn(1),
                max: 1,
            },
            Request::Path {
                stream: victim,
                at: Lsn(1),
                size: Lsn(1),
            },
        ] {
            assert_eq!(
                call(keeper, request).await,
                Reply::Refused(Refusal::NotFound)
            );
        }
        assert_eq!(
            call(
                keeper,
                Request::Read {
                    stream: neighbour,
                    from: Lsn(1),
                    max: 1,
                    wait_ms: 0
                }
            )
            .await,
            Reply::Records {
                floor: Lsn(1),
                records: vec![(Lsn(1), Bytes::from_static(NEIGHBOUR))],
                head: Lsn(1),
                ended: false,
            }
        );
    }

    enum Damage {
        WalBody,
        FirstFrame,
        LedgerGap,
    }

    async fn recovery_after_media_damage(damage: Damage) {
        let fixture = tempfile::tempdir().unwrap();
        let identity = fixture.path().join("identity");
        let data = fixture.path().join("data");
        let (mut keeper, mut run) =
            KernelKeeper::enroll(&identity, &data, config(KEEPER), Arc::new(NoOutputs))
                .await
                .unwrap();
        let neighbour = committed(&keeper, genesis(2), NEIGHBOUR).await;
        let victim = prepare_commit(&keeper, genesis(1)).await;
        let first = if matches!(damage, Damage::FirstFrame) {
            drop(keeper);
            run.await.unwrap().unwrap();
            (keeper, run) =
                KernelKeeper::reopen(&identity, &data, config(KEEPER), Arc::new(NoOutputs))
                    .await
                    .unwrap();
            let segment = data.join("segments/00000000000000000001.seg");
            assert_eq!(fs::metadata(&segment).unwrap().len(), 0);
            Some(segment)
        } else {
            None
        };
        // The victim's Accept occupies the first frame of the newly rolled
        // segment in the FirstFrame case.
        accept(&keeper, victim, VICTIM).await;
        if matches!(damage, Damage::LedgerGap) {
            assert_eq!(
                kernel_call(
                    &keeper,
                    victim,
                    KRequest::Trim {
                        b: BALLOT,
                        through: Lsn(1)
                    }
                )
                .await,
                KReply::Trimmed { floor: Lsn(2) }
            );
        }
        drop(keeper);
        run.await.unwrap().unwrap();

        let (path, original) = match damage {
            Damage::WalBody => corrupt_payload(&data.join("segments"), "seg"),
            Damage::FirstFrame => {
                let path = first.unwrap();
                let original = damage_payload(&path).expect("victim in the segment's first frame");
                (path, original)
            }
            Damage::LedgerGap => remove_leaf(&data, victim),
        };
        let (keeper, run) =
            KernelKeeper::reopen(&identity, &data, config(KEEPER), Arc::new(NoOutputs))
                .await
                .unwrap();
        assert_gone_and_neighbour(&keeper, victim, neighbour).await;
        drop(keeper);
        run.await.unwrap().unwrap();

        // The recovered keeper must have published Lose. Restoring the original
        // bytes prevents the next startup from learning loss from the same damage.
        fs::write(path, original).unwrap();
        let (keeper, run) =
            KernelKeeper::reopen(&identity, &data, config(KEEPER), Arc::new(NoOutputs))
                .await
                .unwrap();
        assert_gone_and_neighbour(&keeper, victim, neighbour).await;
        drop(keeper);
        run.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn kernel_wal_body_damage_durably_loses_only_the_affected_stream() {
        within(recovery_after_media_damage(Damage::WalBody)).await;
    }

    #[tokio::test]
    async fn kernel_first_frame_damage_durably_loses_only_the_affected_stream() {
        within(recovery_after_media_damage(Damage::FirstFrame)).await;
    }

    #[tokio::test]
    async fn kernel_ledger_gap_durably_loses_only_the_affected_stream() {
        within(recovery_after_media_damage(Damage::LedgerGap)).await;
    }

    #[tokio::test]
    async fn kernel_damaged_page_cannot_supply_salvage_after_losing_another_member() {
        within(async {
            let disk = tempfile::tempdir().unwrap();
            let identity = disk.path().join("identity");
            let data = disk.path().join("data");
            let (mut keeper, mut run) =
                KernelKeeper::enroll(&identity, &data, config(KEEPER), Arc::new(NoOutputs))
                    .await
                    .unwrap();
            let victim = committed(&keeper, genesis(1), VICTIM).await;
            let neighbour = committed(&keeper, genesis(2), NEIGHBOUR).await;

            let other_disk = tempfile::tempdir().unwrap();
            let (other, other_run) = KernelKeeper::enroll(
                &other_disk.path().join("identity"),
                &other_disk.path().join("data"),
                config(KeeperId(2)),
                Arc::new(NoOutputs),
            )
            .await
            .unwrap();
            assert_eq!(committed(&other, genesis(1), VICTIM).await, victim);

            // Roll real WAL segments across boots. Promise changes keep the
            // neighbour's record bytes and trigger the engine's checkpoint.
            for epoch in 2..=5 {
                drop(keeper);
                run.await.unwrap().unwrap();
                (keeper, run) =
                    KernelKeeper::reopen(&identity, &data, config(KEEPER), Arc::new(NoOutputs))
                        .await
                        .unwrap();
                assert!(matches!(
                    kernel_call(
                        &keeper,
                        neighbour,
                        KRequest::Promise {
                            b: Ballot { epoch, ..BALLOT },
                            guard: Guard::None,
                        }
                    )
                    .await,
                    KReply::Promised { .. }
                ));
            }
            // A subsequent request waits behind the checkpoint publication.
            assert!(matches!(
                call(
                    &keeper,
                    Request::Read {
                        stream: victim,
                        from: Lsn(1),
                        max: 1,
                        wait_ms: 0,
                    }
                )
                .await,
                Reply::Records { .. }
            ));

            let (path, original) = corrupt_payload(&data, "v6");
            assert_eq!(
                call(
                    &keeper,
                    Request::Read {
                        stream: victim,
                        from: Lsn(1),
                        max: 1,
                        wait_ms: 0,
                    }
                )
                .await,
                Reply::Refused(Refusal::NotFound)
            );
            drop(other);
            other_run.await.unwrap().unwrap();
            drop(other_disk);
            assert_gone_and_neighbour(&keeper, victim, neighbour).await;

            drop(keeper);
            run.await.unwrap().unwrap();
            fs::write(path, original).unwrap();
            let (keeper, run) =
                KernelKeeper::reopen(&identity, &data, config(KEEPER), Arc::new(NoOutputs))
                    .await
                    .unwrap();
            assert_gone_and_neighbour(&keeper, victim, neighbour).await;
            drop(keeper);
            run.await.unwrap().unwrap();
        })
        .await;
    }
}
