//! Timed originals as entries (section 6.3), from the keeper's staging area
//! to a writer's inclusion proof.

use std::sync::atomic::{AtomicBool, Ordering};

use journal_contract::{Journal, JournalError};
use journal_history::{Anchor, Enrolled, JournalId};
use ring::signature::{Ed25519KeyPair, KeyPair};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use crate::stream::{
    timed::{TimedEvidence, TimedOrigin, TimedOriginal, TimedOriginalClock, TimedSample},
    writer::Writer,
};

use super::*;

const CERTIFICATE: [u8; 32] = [7; 32];
const SAMPLE_UPPER_MICROS: i64 = 100;

struct Clock {
    pair: Ed25519KeyPair,
    stream: StreamId,
}

impl TimedOriginalClock for Clock {
    fn authorize(&self, original: &TimedOriginal) -> bool {
        (self.stream == StreamId(0) || original.stream == self.stream)
            && original.receiver_certificate_sha256 == CERTIFICATE
    }

    fn sync_upper_micros(&self, _: &TimedOriginal) -> Option<i64> {
        Some(SAMPLE_UPPER_MICROS)
    }

    fn bounds_micros(&self, stream: StreamId, _: &[u8; 32]) -> Option<(i64, i64)> {
        (stream == self.stream).then_some((SAMPLE_UPPER_MICROS - 10, SAMPLE_UPPER_MICROS))
    }

    fn sign(&self, statement: &[u8]) -> Option<[u8; 64]> {
        self.pair.sign(statement).as_ref().try_into().ok()
    }
}

fn attestation_pair(seed: u8) -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap()
}

fn attestation_key(seed: u8) -> [u8; 32] {
    attestation_pair(seed).public_key().as_ref().try_into().unwrap()
}

/// Members whose attestation keys are those of seeds 1, 2 and 3.
fn attesting_members() -> [journal_history::Member; 3] {
    [1, 2, 3].map(|seed| journal_history::Member {
        attestation: Some(attestation_key(seed)),
        ..crate::stream::wire::test_member(KeeperId(u128::from(seed)))
    })
}

/// The anchor whose roster enrolls [`attesting_members`].
fn attesting_anchor() -> Anchor {
    let zones = ["a", "b", "c"];
    let members = attesting_members();
    Anchor::new(
        JournalId(1),
        [0, 1, 2].map(|slot| Enrolled {
            member: members[slot],
            zone: zones[slot].to_owned(),
        }),
    )
    .unwrap()
}

/// Gates on the in-process keepers: lost proof reads, an unreachable
/// keeper, held stages, and a record of every append.
struct Gates {
    lose_paths: AtomicBool,
    down: parking_lot::Mutex<Option<KeeperId>>,
    /// Permits that release held stages, when stages are held.
    stages: Option<Arc<Semaphore>>,
    /// One permit per stage that arrived.
    staged: Semaphore,
    appends: parking_lot::Mutex<Vec<(KeeperId, Vec<Entry>)>>,
}

impl Default for Gates {
    fn default() -> Self {
        Self {
            lose_paths: AtomicBool::new(false),
            down: parking_lot::Mutex::new(None),
            stages: None,
            staged: Semaphore::new(0),
            appends: parking_lot::Mutex::new(Vec::new()),
        }
    }
}

struct Gated(Arc<Local>, Arc<Gates>);

impl Transport for Gated {
    fn identity(&self) -> &Identity {
        self.0.identity()
    }

    fn call(&self, keeper: KeeperId, request: Request) -> BoxFuture<'_, CallResult> {
        Box::pin(async move {
            let gates = &self.1;
            match &request {
                Request::Path { .. } if gates.lose_paths.load(Ordering::SeqCst) => {
                    return Err(TransportError::Unreachable);
                }
                Request::Append { .. } | Request::Sync { .. }
                    if *gates.down.lock() == Some(keeper) =>
                {
                    return Err(TransportError::Unreachable);
                }
                Request::Append { entries, .. } => {
                    gates.appends.lock().push((keeper, entries.clone()));
                }
                Request::StageOriginal { .. } => {
                    gates.staged.add_permits(1);
                    if let Some(held) = &gates.stages {
                        held.acquire().await.unwrap().forget();
                    }
                }
                _ => {}
            }
            self.0.call(keeper, request).await
        })
    }
}

/// Three keepers whose clocks sign with the keys of `seeds`, and the stream
/// whose genesis names [`attesting_members`].
struct Fixture {
    live: Arc<Local>,
    genesis: Genesis,
    stream: StreamId,
    _directories: Vec<TempDir>,
}

impl Fixture {
    fn new(nonce: u128, seeds: [u8; 3]) -> Self {
        Self::with_clocks(nonce, seeds, |_, clock| Arc::new(clock))
    }

    fn with_clocks(
        nonce: u128,
        seeds: [u8; 3],
        mut mount: impl FnMut(KeeperId, Clock) -> Arc<dyn TimedOriginalClock>,
    ) -> Self {
        let genesis = journal_history::genesis(
            JournalId(1),
            &CLIENT,
            nonce,
            LinkIndex(0),
            &attesting_members(),
        );
        let stream = genesis.stream_id();
        let directories: Vec<TempDir> = MEMBERS.iter().map(|_| tempdir().unwrap()).collect();
        let live = Arc::new(Local(
            MEMBERS
                .into_iter()
                .zip(&directories)
                .zip(seeds)
                .map(|((id, directory), seed)| {
                    let clock = mount(id, Clock {
                        pair: attestation_pair(seed),
                        stream,
                    });
                    let keeper = Keeper::open_with_clock(
                        directory.path(),
                        id,
                        Limits::default(),
                        test_history(id),
                        Arc::new(Allow),
                        clock,
                    )
                    .unwrap();
                    (id, keeper)
                })
                .collect(),
        ));
        Self {
            live,
            genesis,
            stream,
            _directories: directories,
        }
    }

    fn writer(&self, gates: &Arc<Gates>) -> Writer {
        Writer::new(
            Arc::new(Gated(self.live.clone(), gates.clone())),
            MEMBERS,
            attesting_anchor(),
        )
        .unwrap()
        .with_timed_original(1024)
    }

    fn original(&self, epoch: u64, at: u64, payload: &[u8], cutoff: i64) -> TimedOriginal {
        TimedOriginal {
            stream: self.stream,
            epoch: Epoch(epoch),
            at: Lsn(at),
            payload_sha256: Sha256::digest(payload).into(),
            exclusive_cutoff_micros: cutoff,
            receiver_certificate_sha256: CERTIFICATE,
        }
    }

    async fn wait_synced(&self, keepers: &[KeeperId], epoch: u64) {
        self.wait(keepers, |view| view.synced == Some(Epoch(epoch)))
            .await
    }

    async fn wait(&self, keepers: &[KeeperId], ready: impl Fn(&StreamView) -> bool) {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let mut all = true;
                for keeper in keepers {
                    all &= matches!(
                        self.live.call(*keeper, check(self.stream)).await,
                        Ok(Reply::Checked(view)) if ready(&view)
                    );
                }
                if all {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the keepers did not reach the expected state");
    }
}

#[test]
fn stage_recovery_keeps_current_reservations_and_rejects_retired_formats() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    let path = test.dir.path();
    let streams = &test.engine.streams;
    let keeper = MEMBERS[0];
    let clock = Clock { pair: attestation_pair(1), stream: *A };
    let attestation = attestation_key(1);
    let payload = Bytes::from_static(b"timed");
    let original = TimedOriginal {
        stream: *A,
        epoch: Epoch(1),
        at: Lsn(1),
        payload_sha256: Sha256::digest(&payload).into(),
        exclusive_cutoff_micros: SAMPLE_UPPER_MICROS + 1,
        receiver_certificate_sha256: CERTIFICATE,
    };
    let ordinary = append(*A, 1, 1, &[b"ordinary"], 1);
    for exclusive_cutoff_micros in [SAMPLE_UPPER_MICROS, SAMPLE_UPPER_MICROS + 1] {
        let origin = TimedOrigin {
            original: TimedOriginal { exclusive_cutoff_micros, ..original },
            staging: [MEMBERS[0], MEMBERS[1]],
        };
        let dir = tempdir().unwrap();
        let path = dir.path();
        let mut stages = timed::Stages::open(path, streams, true).unwrap();
        let reply = stages
            .write(keeper, origin, payload.clone(), &clock, &attestation)
            .unwrap();
        if exclusive_cutoff_micros == SAMPLE_UPPER_MICROS {
            assert_eq!(reply, Reply::Refused(Refusal::Unauthorized));
        } else {
            assert!(matches!(&reply, Reply::OriginalSample(_)));
        }
        let mut reopened = timed::Stages::open(path, streams, false).unwrap();
        assert!(reopened.blocks(&ordinary));
        assert_eq!(
            reopened
                .write(keeper, origin, payload.clone(), &clock, &attestation)
                .unwrap(),
            reply
        );
    }

    // The previous per-stream file could reserve this live original without a sample.
    let mut retired = b"LKSTAGED".to_vec();
    let origin = TimedOrigin { original, staging: [MEMBERS[0], MEMBERS[1]] };
    retired.extend_from_slice(&origin.encode());
    retired.extend_from_slice(&payload);
    let stage_path = path
        .join("timed-original")
        .join(format!("{:032x}.stage", (*A).0));
    fs::create_dir_all(stage_path.parent().unwrap()).unwrap();
    fs::write(&stage_path, retired).unwrap();
    assert!(matches!(
        timed::Stages::open(path, streams, false),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData
            && error.to_string() == "unexpected timed stage file"
    ));

    // The first pack format omitted the physical ballot even for a live original.
    let retired_pack = tempdir().unwrap();
    let stage_path = retired_pack.path().join("timed-original/0000000000000000.batch");
    fs::create_dir(stage_path.parent().unwrap()).unwrap();
    let mut obsolete_pack = b"LKTMBAT1".to_vec();
    obsolete_pack.extend_from_slice(&1u32.to_be_bytes());
    obsolete_pack.extend_from_slice(&origin.encode());
    obsolete_pack.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    obsolete_pack.extend_from_slice(&payload);
    fs::write(stage_path, obsolete_pack).unwrap();
    assert!(matches!(
        timed::Stages::open(retired_pack.path(), streams, false),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData
            && error.to_string() == "invalid timed stage pack header"
    ));
}

#[test]
fn independent_timed_stages_share_syncs_and_recovery_cannot_resample() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.writer(*B);
    let streams = &test.engine.streams;
    let dir = tempdir().unwrap();
    let mut stages = timed::Stages::open(dir.path(), streams, true).unwrap();
    let payload = Bytes::from_static(b"timed");
    let keeper = MEMBERS[0];
    let attestation = attestation_key(1);
    let clock = Clock { pair: attestation_pair(1), stream: StreamId(0) };
    let origins = [*A, *B].map(|stream| TimedOrigin {
        original: TimedOriginal {
            stream,
            epoch: Epoch(1),
            at: Lsn(1),
            payload_sha256: Sha256::digest(&payload).into(),
            exclusive_cutoff_micros: SAMPLE_UPPER_MICROS + 1,
            receiver_certificate_sha256: CERTIFICATE,
        },
        staging: [MEMBERS[0], MEMBERS[1]],
    });
    let requests = origins.map(|origin| {
        stages.prepare(keeper, origin, origin.original.epoch, payload.clone(), attestation).unwrap()
    });
    let before = crate::stream::keeper::durability::syncs();
    let replies = stages.persist_group(keeper, &clock, Vec::from(requests)).unwrap();
    assert_eq!(crate::stream::keeper::durability::syncs() - before, 3);
    assert_eq!(replies.len(), 2);
    assert!(replies.iter().all(|reply| matches!(reply, Reply::OriginalSample(_))));

    let mut reopened = timed::Stages::open(dir.path(), streams, false).unwrap();
    for (origin, reply) in origins.into_iter().zip(&replies) {
        assert_eq!(
            &reopened.write(keeper, origin, payload.clone(), &clock, &attestation).unwrap(),
            reply,
        );
    }

    let path = dir.path().join("timed-original/0000000000000000.batch");
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    let samples = 2 * (16 + crate::stream::timed::SAMPLE_BYTES) as u64;
    file.set_len(file.metadata().unwrap().len() - samples + 1).unwrap();
    let mut reopened = timed::Stages::open(dir.path(), streams, false).unwrap();
    for origin in origins {
        assert!(reopened.blocks(&append(origin.original.stream, 1, 1, &[b"ordinary"], 1)));
        assert_eq!(
            reopened.write(keeper, origin, payload.clone(), &clock, &attestation).unwrap(),
            Reply::Refused(Refusal::Unauthorized),
        );
    }
}

#[test]
fn deletion_erases_a_retired_payload_without_losing_other_timed_witnesses() {
    let mut test = Harness::new(Limits::default());
    let third = stream(30);
    let streams = [*A, *B, third];
    for stream in streams {
        test.writer(stream);
    }
    let dir = tempdir().unwrap();
    let mut stages = timed::Stages::open(dir.path(), &test.engine.streams, true).unwrap();
    let payloads = [b"private timed payload".as_slice(), b"second stage".as_slice(), b"third stage".as_slice()];
    let attestation = attestation_key(1);
    let keeper = MEMBERS[0];
    let origins = streams.map(|stream| TimedOrigin {
        original: TimedOriginal {
            stream,
            epoch: Epoch(1),
            at: Lsn(1),
            payload_sha256: Sha256::digest(payloads[streams.iter().position(|&id| id == stream).unwrap()]).into(),
            exclusive_cutoff_micros: SAMPLE_UPPER_MICROS + 1,
            receiver_certificate_sha256: CERTIFICATE,
        },
        staging: [MEMBERS[0], MEMBERS[1]],
    });
    let requests = origins.into_iter().zip(payloads).map(|(origin, payload)| {
        stages.prepare(keeper, origin, origin.original.epoch, Bytes::copy_from_slice(payload), attestation).unwrap()
    }).collect();
    let clock = Clock { pair: attestation_pair(1), stream: StreamId(0) };
    let replies = stages.persist_group(keeper, &clock, requests).unwrap();
    let path = dir.path().join("timed-original/0000000000000000.batch");

    assert_eq!(test.send(append(*A, 1, 1, &[b"finished"], 1)), appended(Lsn(1)));
    stages.retire(*A, &test.engine.streams[&*A]);
    stages.reap().unwrap();
    assert!(fs::read(&path).unwrap().windows(payloads[0].len()).any(|window| window == payloads[0]));

    assert!(matches!(test.send(delete_link(*A, 1)), Reply::Appended { .. }));
    test.send(deletion(*A, 1));
    assert!(test.engine.streams[&*A].deleted);
    stages.retire(*A, &test.engine.streams[&*A]);
    stages.reap().unwrap();
    assert!(!fs::read(&path).unwrap().windows(payloads[0].len()).any(|window| window == payloads[0]));
    let mut reopened = timed::Stages::open(dir.path(), &test.engine.streams, false).unwrap();
    for index in 1..streams.len() {
        let reply = reopened.write(keeper, origins[index], Bytes::copy_from_slice(payloads[index]), &clock, &attestation).unwrap();
        assert_eq!(reply, replies[index]);
    }
}

#[test]
fn recovery_returns_the_timed_original_as_its_own_entry() {
    let mut test = Harness::new(Limits::default());
    test.writer(*A);
    test.send(append(*A, 1, 1, &[b"first", b"second"], 2));
    let payload = Bytes::from_static(b"timed");
    let evidence = Arc::new(TimedEvidence {
        origin: TimedOrigin {
            original: TimedOriginal {
                stream: *A,
                epoch: Epoch(1),
                at: Lsn(3),
                payload_sha256: Sha256::digest(&payload).into(),
                exclusive_cutoff_micros: SAMPLE_UPPER_MICROS + 1,
                receiver_certificate_sha256: CERTIFICATE,
            },
            staging: [MEMBERS[0], MEMBERS[1]],
        },
        samples: [TimedSample {
            upper_micros: SAMPLE_UPPER_MICROS,
            signature: [0; 64],
        }; 2],
    });
    let timed = Entry::Timed { evidence, payload };
    // Apply an admitted entry directly to exercise the checkpoint/page transition.
    test.engine
        .streams
        .get_mut(&*A)
        .unwrap()
        .apply(
            MEMBERS[0],
            Request::Append {
                stream: *A,
                epoch: Epoch(1),
                at: Lsn(3),
                entries: vec![timed.clone()],
                head: Lsn(3),
                chain_head: LinkIndex(0),
                certified: None,
            },
            None,
        )
        .unwrap();
    test.engine.wal.rotate(&test.engine.streams).unwrap();

    assert_eq!(
        test.send(recover(*A, 1, 1)),
        Reply::Entries {
            floor: Lsn(1),
            entries: vec![
                Entry::Records(vec![Bytes::from_static(b"first"), Bytes::from_static(b"second")]),
                timed.clone(),
            ],
            head: Lsn(3),
        },
    );
    assert_eq!(
        test.send(recover(*A, 1, 3)),
        Reply::Entries {
            floor: Lsn(1),
            entries: vec![timed],
            head: Lsn(3),
        },
    );
    assert_eq!(
        test.send(read(*A, 1)),
        page(1, 3, &[(1, b"first"), (2, b"second"), (3, b"timed")]),
    );

    test.engine.streams.get_mut(&*A).unwrap().chain = None;
    let error =
        timed::verify_retained(&test.engine.streams, &mut test.engine.wal.reader).unwrap_err();
    assert_eq!(error.to_string(), "retained timed evidence has no stream chain");
}

#[tokio::test]
async fn prove_timed_original_works_after_writer_replacement_but_an_equal_cutoff_never_commits() {
    let fixture = Fixture::new(40, [1, 2, 3]);
    let gates = Arc::new(Gates::default());
    let old = fixture.writer(&gates);
    let stream = old.create(fixture.genesis.clone()).await.unwrap();
    assert_eq!(stream, fixture.stream);
    assert_eq!(old.seal(stream, Epoch(1)).await, Ok(Lsn(0)));
    fixture.wait_synced(&MEMBERS[..2], 1).await;

    // The original commits, but the writer never learns its proof.
    gates.lose_paths.store(true, Ordering::SeqCst);
    let payload = Bytes::from_static(b"timely original");
    let accepted = fixture.original(1, 1, &payload, SAMPLE_UPPER_MICROS + 1);
    assert_eq!(
        old.append_timed_original(accepted, payload).await,
        Err(JournalError::Unavailable)
    );
    gates.lose_paths.store(false, Ordering::SeqCst);

    // A successor proves it under the anchor alone.
    let successor = fixture.writer(&Arc::new(Gates::default()));
    assert_eq!(successor.seal(stream, Epoch(2)).await, Ok(Lsn(1)));
    let inclusion = successor.prove_timed_original(accepted).await.unwrap();
    let leaf = *inclusion.verify(&attesting_anchor()).unwrap();
    assert_eq!(leaf.at, Lsn(1));
    assert_eq!(leaf.payload_sha256, accepted.payload_sha256);
    let timing = leaf.timing.unwrap();
    assert_eq!(timing.quorum_sync_upper_micros, SAMPLE_UPPER_MICROS);
    assert_eq!(timing.exclusive_cutoff_micros, accepted.exclusive_cutoff_micros);
    assert_ne!(timing.evidence_sha256, [0; 32]);

    fixture.wait_synced(&MEMBERS[..2], 2).await;
    let refused_payload = Bytes::from_static(b"at the cutoff");
    let refused = fixture.original(2, 2, &refused_payload, SAMPLE_UPPER_MICROS);
    assert!(
        successor
            .append_timed_original(refused, refused_payload)
            .await
            .is_err()
    );
    let next = fixture.writer(&Arc::new(Gates::default()));
    assert_eq!(next.seal(stream, Epoch(3)).await, Ok(Lsn(1)));
    assert_eq!(
        next.append(stream, Epoch(3), Lsn(2), vec![Bytes::from_static(b"settled slot")])
            .await,
        Ok(Lsn(2))
    );
    assert!(next.prove_timed_original(refused).await.is_err());
    assert_eq!(
        next.prove_timed_original(accepted).await.map(|i| i.leaf),
        Ok(leaf)
    );
}

#[tokio::test]
async fn a_timed_entry_is_never_coalesced_with_a_batch() {
    let fixture = Fixture::new(41, [1, 2, 3]);
    let gates = Arc::new(Gates::default());
    let writer = fixture.writer(&gates);
    let stream = writer.create(fixture.genesis.clone()).await.unwrap();
    writer.seal(stream, Epoch(1)).await.unwrap();
    fixture.wait_synced(&MEMBERS, 1).await;

    // The third member misses every entry, then catches up from the
    // writer's retained history in as few appends as its lane allows.
    let lagging = MEMBERS[2];
    *gates.down.lock() = Some(lagging);
    let record = || Bytes::from_static(b"record");
    assert_eq!(
        writer
            .append(stream, Epoch(1), Lsn(1), vec![record(), record(), record()])
            .await,
        Ok(Lsn(3))
    );
    let payload = Bytes::from_static(b"timed");
    let original = fixture.original(1, 4, &payload, SAMPLE_UPPER_MICROS + 1);
    writer.append_timed_original(original, payload).await.unwrap();
    assert_eq!(
        writer
            .append(stream, Epoch(1), Lsn(5), vec![record(), record(), record()])
            .await,
        Ok(Lsn(7))
    );
    *gates.down.lock() = None;
    writer
        .append(stream, Epoch(1), Lsn(8), vec![record()])
        .await
        .unwrap();
    fixture.wait(&[lagging], |view| view.tail >= Lsn(8)).await;

    let appends = gates.appends.lock();
    let timed = |entry: &Entry| matches!(entry, Entry::Timed { .. });
    assert!(
        appends
            .iter()
            .filter(|(keeper, _)| *keeper == lagging)
            .any(|(_, entries)| entries.iter().any(timed)),
        "the lagging member received the timed entry by append"
    );
    for (keeper, entries) in appends.iter() {
        if entries.iter().any(timed) {
            assert_eq!(entries.len(), 1, "a timed entry shared an append to {keeper:?}");
        }
    }
}

#[tokio::test]
async fn a_held_timed_sample_does_not_block_another_streams_wal() {
    struct PausedClock {
        clock: Clock,
        gate: parking_lot::Mutex<Option<(
            oneshot::Sender<()>,
            std::sync::mpsc::Receiver<()>,
        )>>,
    }

    impl TimedOriginalClock for PausedClock {
        fn authorize(&self, original: &TimedOriginal) -> bool { self.clock.authorize(original) }
        fn sync_upper_micros(&self, original: &TimedOriginal) -> Option<i64> {
            if let Some((entered, release)) = self.gate.lock().take() {
                let _ = entered.send(());
                release.recv_timeout(Duration::from_secs(10)).ok()?;
            }
            self.clock.sync_upper_micros(original)
        }
        fn bounds_micros(&self, stream: StreamId, challenge: &[u8; 32]) -> Option<(i64, i64)> {
            self.clock.bounds_micros(stream, challenge)
        }
        fn sign(&self, statement: &[u8]) -> Option<[u8; 64]> { self.clock.sign(statement) }
    }

    let (entered, wait) = oneshot::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let mut pause = Some((entered, resume));
    let fixture = Fixture::with_clocks(44, [1, 2, 3], |keeper, clock| {
        if keeper == MEMBERS[0] {
            Arc::new(PausedClock { clock, gate: parking_lot::Mutex::new(pause.take()) })
        } else {
            Arc::new(clock)
        }
    });
    let writer = fixture.writer(&Arc::new(Gates::default()));
    let stream = writer.create(fixture.genesis.clone()).await.unwrap();
    let other = writer.create(journal_history::genesis(
        JournalId(1), &CLIENT, 45, LinkIndex(0), &attesting_members(),
    )).await.unwrap();
    writer.seal(stream, Epoch(1)).await.unwrap();
    writer.seal(other, Epoch(1)).await.unwrap();
    fixture.wait_synced(&MEMBERS[..2], 1).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(fixture.live.call(MEMBERS[0], check(other)).await,
                Ok(Reply::Checked(view)) if view.synced == Some(Epoch(1))) { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();

    let live = fixture.live.clone();
    let payload = Bytes::from_static(b"timed");
    let original = fixture.original(1, 1, &payload, SAMPLE_UPPER_MICROS + 1);
    let stage = tokio::spawn(async move {
        live.call(MEMBERS[0], Request::StageOriginal { stream, original, payload }).await
    });
    tokio::time::timeout(Duration::from_secs(5), wait).await.unwrap().unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(2),
        fixture.live.call(MEMBERS[0], append(other, 1, 1, &[b"ordinary"], 0)),
    ).await.unwrap().unwrap();
    assert!(matches!(reply, Reply::Appended { .. }));
    assert!(!stage.is_finished());
    release.send(()).unwrap();
    assert!(matches!(stage.await.unwrap(), Ok(Reply::OriginalSample(_))));
}

#[tokio::test]
async fn a_held_quorum_clock_sample_does_not_block_another_sample_or_the_wal() {
    struct PausedBounds {
        clock: Clock,
        gate: parking_lot::Mutex<Option<(oneshot::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    }

    impl TimedOriginalClock for PausedBounds {
        fn authorize(&self, original: &TimedOriginal) -> bool { self.clock.authorize(original) }
        fn sync_upper_micros(&self, original: &TimedOriginal) -> Option<i64> {
            self.clock.sync_upper_micros(original)
        }
        fn bounds_micros(&self, stream: StreamId, challenge: &[u8; 32]) -> Option<(i64, i64)> {
            let gate = self.gate.lock().take();
            if let Some((entered, release)) = gate {
                let _ = entered.send(());
                release.recv_timeout(Duration::from_secs(10)).ok()?;
            }
            self.clock.bounds_micros(stream, challenge)
        }
        fn sign(&self, statement: &[u8]) -> Option<[u8; 64]> { self.clock.sign(statement) }
    }

    let (entered, wait) = oneshot::channel();
    let (release, resume) = std::sync::mpsc::channel();
    let mut pause = Some((entered, resume));
    let fixture = Fixture::with_clocks(46, [1, 2, 3], |keeper, clock| {
        if keeper == MEMBERS[0] {
            Arc::new(PausedBounds { clock, gate: parking_lot::Mutex::new(pause.take()) })
        } else {
            Arc::new(clock)
        }
    });
    let writer = fixture.writer(&Arc::new(Gates::default()));
    let stream = writer.create(fixture.genesis.clone()).await.unwrap();
    let other = writer.create(journal_history::genesis(
        JournalId(1), &CLIENT, 47, LinkIndex(0), &attesting_members(),
    )).await.unwrap();
    writer.seal(stream, Epoch(1)).await.unwrap();
    writer.seal(other, Epoch(1)).await.unwrap();
    fixture.wait_synced(&MEMBERS[..2], 1).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(fixture.live.call(MEMBERS[0], check(other)).await,
                Ok(Reply::Checked(view)) if view.synced == Some(Epoch(1))) { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();

    let held = tokio::spawn({
        let live = fixture.live.clone();
        async move { live.call(MEMBERS[0], Request::SampleClock { stream, challenge: [1; 32] }).await }
    });
    tokio::time::timeout(Duration::from_secs(5), wait).await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        let sample = fixture.live.call(MEMBERS[0], Request::SampleClock { stream, challenge: [2; 32] }).await;
        assert!(matches!(sample, Ok(Reply::ClockSample(_))));
        assert!(matches!(fixture.live.call(MEMBERS[0], append(other, 1, 1, &[b"ordinary"], 0)).await, Ok(Reply::Appended { .. })));
    }).await.unwrap();
    assert!(!held.is_finished());
    release.send(()).unwrap();
    assert!(matches!(held.await.unwrap(), Ok(Reply::ClockSample(_))));
}

#[tokio::test]
async fn a_stage_is_signed_only_under_the_chain_attestation_key() {
    // The first staging member's clock signs with a key its chain does not name.
    let fixture = Fixture::new(42, [9, 2, 3]);
    let gates = Arc::new(Gates::default());
    let writer = fixture.writer(&gates);
    let stream = writer.create(fixture.genesis.clone()).await.unwrap();
    writer.seal(stream, Epoch(1)).await.unwrap();
    fixture.wait_synced(&MEMBERS[..2], 1).await;
    let payload = Bytes::from_static(b"timed");
    let original = fixture.original(1, 1, &payload, SAMPLE_UPPER_MICROS + 1);
    assert_eq!(
        fixture
            .live
            .call(
                MEMBERS[0],
                Request::StageOriginal {
                    stream,
                    original,
                    payload: payload.clone(),
                },
            )
            .await,
        Ok(Reply::Refused(Refusal::Unauthorized))
    );
    assert!(writer.append_timed_original(original, payload).await.is_err());
    assert_eq!(writer.head(stream).await, Ok(Lsn(0)));
}

/// Written against the reservation, which is all that exists before P6.
/// P6 completes it: start a `reconfigure` while the stage is held and assert
/// that its `Reconfigure` link waits until the reservation resolves.
#[tokio::test]
async fn the_barrier_waits_for_an_outstanding_reservation() {
    let fixture = Fixture::new(43, [1, 2, 3]);
    let held = Arc::new(Semaphore::new(0));
    let gates = Arc::new(Gates {
        stages: Some(held.clone()),
        ..Gates::default()
    });
    let writer = fixture.writer(&gates);
    let stream = writer.create(fixture.genesis.clone()).await.unwrap();
    writer.seal(stream, Epoch(1)).await.unwrap();
    fixture.wait_synced(&MEMBERS[..2], 1).await;

    let payload = Bytes::from_static(b"timed");
    let original = fixture.original(1, 1, &payload, SAMPLE_UPPER_MICROS + 1);
    let timed = tokio::spawn({
        let writer = writer.clone();
        async move { writer.append_timed_original(original, payload).await }
    });
    // Both stages are outstanding, so the position is reserved.
    gates.staged.acquire_many(2).await.unwrap().forget();
    assert_eq!(
        writer
            .append(stream, Epoch(1), Lsn(1), vec![Bytes::from_static(b"other")])
            .await,
        Err(JournalError::Unavailable),
        "an outstanding reservation holds its position"
    );
    held.add_permits(2);
    let inclusion = timed.await.unwrap().unwrap();
    assert_eq!(inclusion.leaf.at, Lsn(1));
    // The resolved reservation releases the stream.
    assert_eq!(
        writer
            .append(stream, Epoch(1), Lsn(2), vec![Bytes::from_static(b"after")])
            .await,
        Ok(Lsn(2))
    );
}
