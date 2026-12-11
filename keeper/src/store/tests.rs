use logkeeper_contract::Zone;
use logkeeper_proto::{OwnerReply, OwnerRequest};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use logkeeper_contract::{
    CellId, D_SEG, DbId, DbRef, FeedKey, FeedKeyRange, LOG_FORMAT, Lsn, Member, NodeId, PoolId,
    Predecessor, Scope, SegmentGenesis,
};

use logkeeper_proto::{Event, OwnerMutation, wire};

use super::change::{Change, Replay};
use super::checkpoint::Checkpoint;
use super::wal::{header, remove_covered, wal_name};
use super::*;
use crate::core::TestWriter;
use logkeeper_contract::OwnerReadError;

const WALL_US: i64 = 1_800_000_000_000_000;
const WAIT: Duration = Duration::from_secs(8);

fn genesis() -> SegmentGenesis {
    SegmentGenesis {
        domain: logkeeper_contract::DomainId::new("domain").unwrap(),
        format: LOG_FORMAT,
        feed_key: FeedKey::new(bytes::Bytes::from_static(b"key")).unwrap(),
        db: DbRef {
            cell: CellId::new("c1").unwrap(),
            pool: PoolId::new("p1").unwrap(),
            db: DbId(1),
        },
        writer: [1; 32],
        writer_node: NodeId(1),
        segment_key: TestWriter::key(1),
        base: Lsn(1),
        predecessor: Predecessor::Empty,
        members: ["a", "b", "c"]
            .into_iter()
            .zip(1u128..)
            .map(|(z, k)| Member {
                keeper: KeeperId(k),
                zone: Zone::new(z).unwrap(),
            })
            .collect(),
        masking_base: Lsn(0),
        nonce: ((WALL_US / 1_000) as u128) << 64 | 1,
    }
}

fn settings() -> StoreSettings {
    StoreSettings::new(
        KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None),
        1_000,
    )
}

fn caller() -> Caller {
    Caller {
        key: [1; 32],
        node: NodeId(1),
        scope: Scope {
            cell: CellId::new("c1").unwrap(),
            pool: PoolId::new("p1").unwrap(),
        },
        domain: Some(logkeeper_contract::DomainId::new("domain").unwrap()),
    }
}

fn open(dir: &Path) -> SegmentStore {
    open_source(dir, Arc::new(|| WALL_US))
}

fn open_source(dir: &Path, clock: WallClock) -> SegmentStore {
    let store = SegmentStore::open_with_clock(dir, settings(), clock).unwrap();
    test_source_lease(&store, &caller().scope);
    store
}

fn test_source_lease(store: &SegmentStore, scope: &Scope) {
    let raw = store.outbox_origin(scope).unwrap();
    let member = SourceIncarnation {
        keeper: raw.source,
        incarnation: 1,
    };
    if let Some(recorded) = store.recorded_source_lease(scope).unwrap() {
        assert_eq!(recorded, member);
        store.observe_recovered_source_lease(scope, member);
    }
    store
        .install_source_lease(
            scope.clone(),
            KeeperLease {
                member,
                store_generation: raw.incarnation,
                renewed_ms: (WALL_US / 1_000 - 1_000) as u64,
                ttl_ms: 600_000,
                drift_ms: 10,
                endpoint_digest: logkeeper_contract::root_digest(b"127.0.0.1:5448"),
            },
        )
        .unwrap();
}

fn step(store: &SegmentStore, request: SegRequest) -> SegReply {
    store.step(&caller(), request).unwrap()
}

fn create(store: &SegmentStore, genesis: &SegmentGenesis) {
    assert_eq!(
        step(
            store,
            SegRequest::Genesis {
                genesis: genesis.clone()
            }
        ),
        SegReply::Created
    );
}

fn query(store: &SegmentStore, genesis: &SegmentGenesis) -> SegReply {
    step(
        store,
        SegRequest::Query {
            segment: genesis.id(),
        },
    )
}

fn records(store: &SegmentStore, genesis: &SegmentGenesis, from: u64) -> SegReply {
    step(
        store,
        SegRequest::Read {
            segment: genesis.id(),
            from: Lsn(from),
            max: 10,
        },
    )
}

use crate::advances::local_tests::{
    AdvanceCursor, AdvanceInterval, AdvancePage, Advances, LocalReadError,
};

fn local_advances(
    store: &SegmentStore,
    cursor: Option<AdvanceCursor>,
    limit: u32,
) -> Result<Advances, LocalReadError> {
    let interval = AdvanceInterval {
        range: Default::default(),
        cursor,
    };
    store
        .commit
        .local_advances(&caller().scope, &[interval], limit)
}

fn advances(store: &SegmentStore, cursor: Option<AdvanceCursor>) -> AdvancePage {
    local_advances(store, cursor, 32).unwrap().pages.remove(0)
}

fn outbox_stream() -> AdvanceStream {
    AdvanceStream {
        scope: caller().scope,
        birth: 1,
        range: FeedKeyRange::default(),
    }
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for keeper");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn wal_round_trips_and_refuses_old_magic() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let g = genesis();
    let caller = Caller {
        key: [1; 32],
        node: logkeeper_contract::NodeId(1),
        scope: logkeeper_contract::Scope {
            cell: CellId::new("c1").unwrap(),
            pool: PoolId::new("p1").unwrap(),
        },
        domain: Some(logkeeper_contract::DomainId::new("domain").unwrap()),
    };
    assert_eq!(
        store
            .step(&caller, SegRequest::Genesis { genesis: g.clone() })
            .unwrap(),
        SegReply::Created
    );
    let mut tw = TestWriter::new(1, &g);
    let req = tw.append(
        vec![logkeeper_testkit::sealed_fixture(false, b"ciphertext")],
        Lsn(0),
    );
    assert!(matches!(
        store.step(&caller, req).unwrap(),
        SegReply::Accepted {
            accepted: Lsn(1),
            ..
        }
    ));
    drop(store);

    // Reopen replays the segment and its ciphertext record.
    let reopened = open(dir.path());
    assert_eq!(reopened.live(), 1);
    let SegReply::Records { records, .. } = reopened
        .step(
            &caller,
            SegRequest::Read {
                segment: g.id(),
                from: Lsn(1),
                max: 10,
            },
        )
        .unwrap()
    else {
        panic!("expected records");
    };
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].1.bytes.as_ref(), b"\0ciphertext");

    for (name, magic) in [
        ("segments.wal".to_owned(), b"LKSEGW18"),
        (wal_name(1), b"LKSEGW18"),
        ("checkpoint".to_owned(), b"LKCUT000"),
    ] {
        let old_dir = tempfile::tempdir().unwrap();
        std::fs::write(old_dir.path().join(&name), magic).unwrap();
        let err = SegmentStore::open(old_dir.path(), settings())
            .err()
            .unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("unsupported"));
    }
}

#[test]
fn old_segmented_wal_and_checkpoint_versions_are_refused() {
    for (name, old) in [
        (
            "checkpoint".into(),
            [
                b"LKCUT016".as_slice(),
                &[logkeeper_proto::wire::STORE_VERSION],
            ]
            .concat(),
        ),
        (
            "checkpoint".into(),
            [
                b"LKCUT015".as_slice(),
                &[logkeeper_proto::wire::STORE_VERSION],
            ]
            .concat(),
        ),
        (
            "checkpoint".into(),
            [
                b"LKCUT014".as_slice(),
                &[logkeeper_proto::wire::STORE_VERSION],
            ]
            .concat(),
        ),
        (
            "checkpoint".into(),
            [
                b"LKCUT013".as_slice(),
                &[logkeeper_proto::wire::STORE_VERSION],
            ]
            .concat(),
        ),
        (
            "checkpoint".into(),
            [
                b"LKCUT012".as_slice(),
                &[logkeeper_proto::wire::STORE_VERSION],
            ]
            .concat(),
        ),
        (
            "checkpoint".into(),
            [
                b"LKCUT011".as_slice(),
                &[logkeeper_proto::wire::STORE_VERSION],
            ]
            .concat(),
        ),
        (
            "checkpoint".into(),
            [
                b"LKCUT010".as_slice(),
                &[logkeeper_proto::wire::STORE_VERSION],
            ]
            .concat(),
        ),
        (
            "checkpoint".into(),
            [
                b"LKCUT009".as_slice(),
                &[logkeeper_proto::wire::STORE_VERSION],
            ]
            .concat(),
        ),
        ("advances/obsolete.snap".into(), b"LKADV002".to_vec()),
        (
            wal_name(1),
            [b"LKSEGW27".as_slice(), &[0xE7], &1u64.to_be_bytes()].concat(),
        ),
        (
            wal_name(1),
            [b"LKSEGW26".as_slice(), &[0xE8], &1u64.to_be_bytes()].concat(),
        ),
        (
            "checkpoint".into(),
            [
                b"LKCUT008".as_slice(),
                &[logkeeper_proto::wire::STORE_VERSION],
            ]
            .concat(),
        ),
        ("advances/obsolete.snap".into(), b"LKADV001".to_vec()),
        ("advances/obsolete.floor".into(), b"LKAFLO00".to_vec()),
        (
            "checkpoint".into(),
            [b"LKCUT007".as_slice(), &[0xE8]].concat(),
        ),
        (
            "slots/00000000000000000000000000000001.snap".into(),
            [b"LKSLOT07".as_slice(), &[0xE8]].concat(),
        ),
        ("advances/obsolete.snap".into(), b"LKADV000".to_vec()),
        (
            wal_name(1),
            [b"LKSEGW25".as_slice(), &[0xE9], &1u64.to_be_bytes()].concat(),
        ),
        (
            "checkpoint".into(),
            [b"LKCUT006".as_slice(), &[0xE9]].concat(),
        ),
        (
            "slots/00000000000000000000000000000001.snap".into(),
            [b"LKSLOT06".as_slice(), &[0xE9]].concat(),
        ),
        (
            wal_name(1),
            [b"LKSEGW24".as_slice(), &[0xEA], &1u64.to_be_bytes()].concat(),
        ),
        (
            "checkpoint".into(),
            [b"LKCUT005".as_slice(), &[0xEA]].concat(),
        ),
        (
            "slots/00000000000000000000000000000001.snap".into(),
            [b"LKSLOT05".as_slice(), &[0xEA]].concat(),
        ),
        (
            wal_name(1),
            [b"LKSEGW23".as_slice(), &[0xEB], &1u64.to_be_bytes()].concat(),
        ),
        (
            "checkpoint".into(),
            [b"LKCUT004".as_slice(), &[0xEB]].concat(),
        ),
        (
            "slots/00000000000000000000000000000001.snap".into(),
            [b"LKSLOT04".as_slice(), &[0xEB]].concat(),
        ),
        (
            wal_name(1),
            [b"LKSEGW22".as_slice(), &[0xEC], &1u64.to_be_bytes()].concat(),
        ),
        (
            "checkpoint".into(),
            [b"LKCUT003".as_slice(), &[0xEC]].concat(),
        ),
        (
            "slots/00000000000000000000000000000001.snap".into(),
            [b"LKSLOT03".as_slice(), &[0xEC]].concat(),
        ),
        (
            wal_name(1),
            [b"LKSEGW21".as_slice(), &[0xED], &1u64.to_be_bytes()].concat(),
        ),
        (
            "checkpoint".into(),
            [b"LKCUT002".as_slice(), &[0xED]].concat(),
        ),
        (
            "slots/00000000000000000000000000000001.snap".into(),
            [b"LKSLOT02".as_slice(), &[0xED]].concat(),
        ),
        (
            wal_name(1),
            [b"LKSEGW20".as_slice(), &[0xEE], &1u64.to_be_bytes()].concat(),
        ),
        (
            "checkpoint".into(),
            [b"LKCUT001".as_slice(), &[0xEE]].concat(),
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("slots")).unwrap();
        std::fs::create_dir(dir.path().join("advances")).unwrap();
        std::fs::write(dir.path().join(name), old).unwrap();
        let err = SegmentStore::open(dir.path(), settings()).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("unsupported"));
    }
}

/// The last signed witness time survives a restart: a keeper whose clock
/// is now behind it signs that time again, never an earlier one; a
/// damaged witness file refuses to open.
#[test]
fn the_last_witness_time_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let ids = Arc::new(logkeeper_testkit::TestIdentities::new());
    let cell = CellId::new("c1").unwrap();
    let settings = StoreSettings::new(
        KeeperIdentity::signed(
            Zone::new("a").unwrap(),
            Some(cell.clone()),
            Arc::new(ids.issue(KeeperId(1))),
            ids.clone(),
        ),
        1_000,
    );
    let wall = Arc::new(AtomicI64::new(1_800_000_000_000_000));
    let clock: WallClock = {
        let wall = Arc::clone(&wall);
        Arc::new(move || wall.load(Ordering::SeqCst))
    };
    let caller = Caller {
        key: [1; 32],
        node: logkeeper_contract::NodeId(1),
        scope: logkeeper_contract::Scope {
            cell: cell.clone(),
            pool: PoolId::new("control").unwrap(),
        },
        domain: None,
    };
    let witness = |store: &SegmentStore| {
        let request = SegRequest::Witness {
            cell: cell.clone(),
            nonce: [3; 32],
        };
        match store.step(&caller, request).unwrap() {
            SegReply::Witnessed(answer) => answer.at_us,
            other => panic!("expected a witness, got {other:?}"),
        }
    };

    let store =
        SegmentStore::open_with_clock(dir.path(), settings.clone(), Arc::clone(&clock)).unwrap();
    let signed = witness(&store);
    assert_eq!(signed, 1_800_000_000_000_000);
    drop(store);

    // The clock went back an hour across the restart.
    wall.store(signed - 3_600_000_000, Ordering::SeqCst);
    let store =
        SegmentStore::open_with_clock(dir.path(), settings.clone(), Arc::clone(&clock)).unwrap();
    assert_eq!(witness(&store), signed);
    // Nothing went to the segment WAL.
    drop(store);
    assert_eq!(
        std::fs::read(dir.path().join(wal_name(1))).unwrap(),
        header(1).to_vec()
    );

    let mut damaged = std::fs::read(dir.path().join("witness")).unwrap();
    damaged[10] ^= 1;
    std::fs::write(dir.path().join("witness"), damaged).unwrap();
    assert!(SegmentStore::open_with_clock(dir.path(), settings, clock).is_err());
}

#[test]
fn restores_trimmed_snapshot_and_tail_after_a_torn_write() {
    let dir = tempfile::tempdir().unwrap();
    let g = genesis();
    let mut writer = TestWriter::new(1, &g);
    let store = open(dir.path());
    create(&store, &g);
    let append = |writer: &mut TestWriter, bytes| {
        writer.append(
            vec![logkeeper_testkit::sealed_fixture(false, bytes)],
            Lsn(0),
        )
    };
    step(&store, append(&mut writer, b"trimmed"));
    step(&store, writer.trim());
    let append2 = append(&mut writer, b"checkpointed");
    step(&store, append2.clone());
    step(&store, append2);
    step(&store, writer.beacon(Lsn(2)));
    step(&store, writer.beacon(Lsn(2)));
    let before = advances(&store, None);
    assert_eq!(before.entries.len(), 3);
    assert!(before.entries[2].links_onto(&before.entries[1]));
    assert_eq!(before.entries[2].seal.commit, Lsn(2));
    let checkpointed = records(&store, &g, 2);
    drop(store);

    let mut state = Published {
        segments: Segments::new(
            KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None),
            1_000,
            16,
        ),
        advances: AdvanceFeed::memory(),
    };
    let mut wal = Wal::open(dir.path(), &mut state).unwrap();
    wal.rotate().unwrap();
    let image = Checkpoint {
        cut: 1,
        floor: state.segments.genesis_floor(),
        slots: vec![(g.id(), state.segments.slot(g.id()).cloned())],
        advance_generation: state.advances.generation(),
        advances: state.advances.snapshot_dirty(),
    };
    image.save(dir.path()).unwrap();
    remove_covered(dir.path(), 0, 1).unwrap();
    assert!(!dir.path().join(wal_name(1)).exists());
    drop(wal);

    let store = open(dir.path());
    assert_eq!(records(&store, &g, 2), checkpointed);
    let cursor = before.next;
    let resumed = advances(&store, Some(cursor.clone()));
    assert!(resumed.entries.is_empty());
    assert_eq!(resumed.next, cursor);
    assert_eq!(advances(&store, None).entries, before.entries);
    step(&store, append(&mut writer, b"tail"));
    let expected = records(&store, &g, 2);
    drop(store);

    let tail = dir.path().join(wal_name(2));
    let before = tail.metadata().unwrap().len();
    OpenOptions::new()
        .append(true)
        .open(&tail)
        .unwrap()
        .write_all(&[0, 0, 0, 16, 0, 0, 0, 0, 99])
        .unwrap();
    let store = open(dir.path());
    assert_eq!(records(&store, &g, 2), expected);
    let recovered = advances(&store, Some(cursor.clone()));
    assert_eq!(recovered.next.generation, cursor.generation);
    assert_eq!(recovered.next.sequence, cursor.sequence + 1);
    assert_eq!(recovered.entries.len(), 1);
    assert_eq!(recovered.entries[0].seal.last, Lsn(3));
    assert_eq!(tail.metadata().unwrap().len(), before);
}

#[test]
fn startup_syncs_a_complete_active_tail_before_publishing_its_advances() {
    let dir = tempfile::tempdir().unwrap();
    let genesis = genesis();
    let store = open(dir.path());
    create(&store, &genesis);
    drop(store);

    let blank = || Published {
        segments: Segments::new(
            KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None),
            1_000,
            16,
        ),
        advances: AdvanceFeed::memory(),
    };
    let mut decided = blank();
    let mut wal = Wal::open(dir.path(), &mut decided).unwrap();
    let mut writer = TestWriter::new(1, &genesis);
    let request = writer.append(
        vec![logkeeper_testkit::sealed_fixture(false, b"tail")],
        Lsn(0),
    );
    let (reply, events) = decided
        .segments
        .durable_step(&caller(), 0, WALL_US, request);
    assert!(matches!(
        reply,
        SegReply::Accepted {
            accepted: Lsn(1),
            ..
        }
    ));
    let mut high = decided.advances.watermarks();
    let changes: Vec<_> = events
        .into_iter()
        .map(|event| {
            (
                Change::from_event(event, &decided.segments, &mut high, WALL_US),
                0,
            )
        })
        .collect();
    wal.write(&changes).unwrap();
    drop(wal);

    let failed = Wal::open_with_sync(dir.path(), &mut blank(), |_| {
        Err(io::Error::other("active tail sync failed"))
    });
    let error = failed
        .err()
        .expect("recovery must require a successful tail sync");
    assert_eq!(error.to_string(), "active tail sync failed");

    let recovered = open(dir.path());
    let page = advances(&recovered, None);
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].seal.last, Lsn(1));
}

#[test]
fn source_outbox_recovers_offsets_and_acceptance_times_from_checkpoint_and_wal() {
    let dir = tempfile::tempdir().unwrap();
    let time = Arc::new(AtomicI64::new(WALL_US));
    let clock_time = Arc::clone(&time);
    let clock: WallClock = Arc::new(move || clock_time.load(Ordering::SeqCst));
    let store = SegmentStore::open_with_clock(dir.path(), settings(), Arc::clone(&clock)).unwrap();
    let g = genesis();
    let mut other = g.clone();
    other.db.db = DbId(2);
    other.feed_key = FeedKey::new(b"keys".to_vec()).unwrap();
    let stream = AdvanceStream {
        range: FeedKeyRange {
            start: g.feed_key.clone(),
            end: Some(other.feed_key.clone()),
        },
        ..outbox_stream()
    };
    create(&store, &g);
    create(&store, &other);
    let mut writer = TestWriter::new(1, &g);
    let mut other_writer = TestWriter::new(1, &other);
    let append = |store: &SegmentStore, writer: &mut TestWriter| {
        let request = writer.append(
            vec![logkeeper_testkit::sealed_fixture(false, b"source")],
            Lsn(0),
        );
        assert!(matches!(step(store, request), SegReply::Accepted { .. }));
    };
    append(&store, &mut writer);
    append(&store, &mut other_writer);
    assert_eq!(
        store.take_advance_dispatch(1),
        vec![(caller().scope, g.feed_key.clone())]
    );
    time.store(WALL_US - 100, Ordering::SeqCst);
    append(&store, &mut writer);
    assert_eq!(
        store.take_advance_dispatch(1),
        vec![(caller().scope, other.feed_key.clone())]
    );
    assert_eq!(
        store.take_advance_dispatch(1),
        vec![(caller().scope, g.feed_key.clone())]
    );
    assert!(store.take_advance_dispatch(1).is_empty());

    let OutboxRead::Page {
        entries,
        next: first,
    } = store.advance_outbox(&stream, None, 1).unwrap()
    else {
        panic!("source has its first observation");
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].accepted_at_us, WALL_US);
    assert_eq!(first.offset, 1);
    assert_eq!(first.source, KeeperId(1));
    assert_eq!(first.stream, stream);
    drop(store);

    let mut published = Published {
        segments: Segments::new(settings().identity, 1_000, 16),
        advances: AdvanceFeed::memory(),
    };
    let mut wal = Wal::open(dir.path(), &mut published).unwrap();
    wal.rotate().unwrap();
    Checkpoint {
        cut: 1,
        floor: published.segments.genesis_floor(),
        slots: [g.id(), other.id()]
            .into_iter()
            .map(|id| (id, published.segments.slot(id).cloned()))
            .collect(),
        advance_generation: published.advances.generation(),
        advances: published.advances.snapshot_dirty(),
    }
    .save(dir.path())
    .unwrap();
    remove_covered(dir.path(), 0, 1).unwrap();
    drop(wal);

    let store = SegmentStore::open_with_clock(dir.path(), settings(), Arc::clone(&clock)).unwrap();
    time.store(WALL_US - 200, Ordering::SeqCst);
    append(&store, &mut writer);
    drop(store);
    let store = SegmentStore::open_with_clock(dir.path(), settings(), clock).unwrap();
    assert_eq!(
        store.take_advance_dispatch(2),
        vec![
            (caller().scope, g.feed_key.clone()),
            (caller().scope, other.feed_key.clone()),
        ]
    );
    let OutboxRead::Page { entries, next } =
        store.advance_outbox(&stream, Some(&first), 2).unwrap()
    else {
        panic!("resume after the original offset");
    };
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].evidence.sequence, 3);
    assert_eq!(entries[0].accepted_at_us, WALL_US - 100);
    assert_eq!(entries[1].evidence.sequence, 4);
    assert_eq!(entries[1].accepted_at_us, WALL_US - 200);
    assert!(entries.iter().all(|entry| entry.evidence.segment == g.id()));
    assert_eq!(next, OutboxPosition { offset: 4, ..first });
    assert_eq!(
        store.advance_outbox(&stream, Some(&next), 10).unwrap(),
        OutboxRead::Page {
            entries: Vec::new(),
            next: next.clone()
        }
    );
    assert_eq!(
        store
            .advance_outbox(&outbox_stream(), Some(&next), 1)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
    let another_source = OutboxPosition {
        source: KeeperId(2),
        ..next.clone()
    };
    assert_eq!(
        store
            .advance_outbox(&stream, Some(&another_source), 1)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );

    let lost = tempfile::tempdir().unwrap();
    let replacement = open(lost.path());
    let origin = OutboxPosition {
        offset: 0,
        ..next.clone()
    };
    let OutboxRead::Gap { floor } = replacement
        .advance_outbox(&stream, Some(&origin), 1)
        .unwrap()
    else {
        panic!("the old position must be refused after losing source state");
    };
    assert_ne!(floor.incarnation, next.incarnation);
    assert_eq!(floor.offset, 0);
    assert_eq!(floor.source, next.source);
}

#[test]
fn source_sequences_are_contiguous_per_stream_and_replayed_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    let left = genesis();
    let mut right = left.clone();
    right.db.db = DbId(2);
    right.feed_key = FeedKey::new(b"right".to_vec()).unwrap();
    let split = right.feed_key.clone();
    let left_stream = AdvanceStream {
        range: FeedKeyRange {
            start: FeedKey::default(),
            end: Some(split.clone()),
        },
        ..outbox_stream()
    };
    let right_stream = AdvanceStream {
        range: FeedKeyRange {
            start: split,
            end: None,
        },
        ..outbox_stream()
    };
    create(&store, &left);
    create(&store, &right);
    let mut left_writer = TestWriter::new(1, &left);
    let mut right_writer = TestWriter::new(1, &right);
    for writer in [&mut left_writer, &mut right_writer] {
        let append = writer.append(
            vec![logkeeper_testkit::sealed_fixture(false, b"first")],
            Lsn(0),
        );
        assert!(matches!(step(&store, append), SegReply::Accepted { .. }));
    }
    let append = left_writer.append(
        vec![logkeeper_testkit::sealed_fixture(false, b"second")],
        Lsn(0),
    );
    assert!(matches!(step(&store, append), SegReply::Accepted { .. }));
    let SourcePage::Entries {
        entries,
        next: first,
    } = store.source_advances(&left_stream, None, 1).unwrap()
    else {
        panic!("source has its first observation");
    };
    assert_eq!(entries[0].src_seq, 1);
    assert_eq!(entries[0].evidence.sequence, 1);
    let mut owner = crate::OwnerStream::new(left_stream.clone(), KeeperId(2), 1);
    assert!(owner.begin_backfill(first.source, 0, 2));
    assert_eq!(owner.ingest(entries.into_iter().next().unwrap()), Ok(1));
    let second = store
        .source_advances(&left_stream, Some(&first), 1)
        .unwrap();
    let SourcePage::Entries {
        entries,
        next: second_position,
    } = &second
    else {
        panic!("source has a second observation");
    };
    assert_eq!(entries[0].src_seq, 2);
    assert_eq!(entries[0].evidence.sequence, 3);
    assert_eq!(second_position.source, first.source);
    assert_eq!(entries[0].source, second_position.source);
    assert_eq!(owner.ingest(entries[0].clone()), Ok(2));
    assert!(
        matches!(store.source_advances(&right_stream, None, 1).unwrap(),
        SourcePage::Entries { entries, next } if next.sequence == 1
            && entries[0].evidence.sequence == 2)
    );
    drop(store);

    let store = open(dir.path());
    assert_eq!(
        store
            .source_advances(&left_stream, Some(&first), 1)
            .unwrap(),
        second
    );
    assert_eq!(
        store
            .source_advances(&left_stream, Some(second_position), 1)
            .unwrap(),
        SourcePage::Entries {
            entries: Vec::new(),
            next: second_position.clone()
        }
    );
    let blank = tempfile::tempdir().unwrap();
    let replacement = open(blank.path());
    let origin = SourcePosition {
        sequence: 0,
        ..first
    };
    replacement
        .install_source_lease(
            left_stream.scope.clone(),
            KeeperLease {
                member: SourceIncarnation {
                    keeper: origin.source.keeper,
                    incarnation: 2,
                },
                store_generation: replacement
                    .outbox_origin(&left_stream.scope)
                    .unwrap()
                    .incarnation,
                renewed_ms: (WALL_US / 1_000) as u64,
                ttl_ms: 600_000,
                drift_ms: 10,
                endpoint_digest: logkeeper_contract::root_digest(b"127.0.0.1:5448"),
            },
        )
        .unwrap();
    assert!(matches!(
        replacement.source_advances(&left_stream, Some(&origin), 0),
        Err(super::AdvanceStoreError::Busy(_))
    ));
}

#[test]
fn source_replay_retains_exact_numbered_floor_and_recognizes_unassigned_loss() {
    let dir = tempfile::tempdir().unwrap();
    let time = Arc::new(AtomicI64::new(WALL_US));
    let clock_time = Arc::clone(&time);
    let clock: WallClock = Arc::new(move || clock_time.load(Ordering::SeqCst));
    let stream = outbox_stream();
    let store = open_source(dir.path(), Arc::clone(&clock));
    let g = genesis();
    let mut writer = TestWriter::new(1, &g);
    create(&store, &g);
    let append = |store: &SegmentStore, writer: &mut TestWriter| {
        let append = writer.append(
            vec![logkeeper_testkit::sealed_fixture(false, b"source")],
            Lsn(0),
        );
        assert!(matches!(step(store, append), SegReply::Accepted { .. }));
    };
    append(&store, &mut writer);
    let SourcePage::Entries { next: first, .. } = store.source_advances(&stream, None, 1).unwrap()
    else {
        panic!("first observation exists");
    };
    time.store(WALL_US + 30_000_000, Ordering::SeqCst);
    append(&store, &mut writer);
    let SourcePage::Entries { next: second, .. } =
        store.source_advances(&stream, Some(&first), 1).unwrap()
    else {
        panic!("second observation exists");
    };
    drop(store);

    time.store(WALL_US + 60_000_000, Ordering::SeqCst);
    let store = open_source(dir.path(), Arc::clone(&clock));
    assert_eq!(
        store.source_advances(&stream, None, 1).unwrap(),
        SourcePage::Gap {
            floor: first.clone()
        }
    );
    assert!(
        matches!(store.source_advances(&stream, Some(&first), 1).unwrap(),
        SourcePage::Entries { entries, next } if next == second && entries[0].src_seq == 2)
    );
    append(&store, &mut writer);
    drop(store);

    time.store(WALL_US + 120_000_000, Ordering::SeqCst);
    let store = open_source(dir.path(), Arc::clone(&clock));
    let SourcePage::Gap { floor } = store.source_advances(&stream, Some(&second), 1).unwrap()
    else {
        panic!("the unassigned observation expired");
    };
    assert_eq!(floor.sequence, 3);
    assert_eq!(
        store.source_advances(&stream, Some(&second), 1).unwrap(),
        SourcePage::Gap {
            floor: floor.clone()
        }
    );
    append(&store, &mut writer);
    assert!(
        matches!(store.source_advances(&stream, Some(&floor), 1).unwrap(),
        SourcePage::Entries { entries, next } if next.sequence == 4 && entries[0].src_seq == 4)
    );
}

#[test]
fn append_acknowledges_while_source_assignment_is_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(open(dir.path()));
    let stream = outbox_stream();
    let g = genesis();
    create(&store, &g);
    let blocked = store.source_wals.hold(&stream);
    let (started, ready) = mpsc::channel();
    let reader = {
        let store = Arc::clone(&store);
        thread::spawn(move || {
            started.send(()).unwrap();
            store.source_advances(&stream, None, 1).unwrap()
        })
    };
    ready.recv_timeout(WAIT).unwrap();
    let (reply, result) = mpsc::channel();
    let writer = {
        let store = Arc::clone(&store);
        thread::spawn(move || {
            let request = TestWriter::new(1, &g).append(
                vec![logkeeper_testkit::sealed_fixture(false, b"independent")],
                Lsn(0),
            );
            reply.send(step(&store, request)).unwrap();
        })
    };
    assert!(matches!(
        result.recv_timeout(WAIT).unwrap(),
        SegReply::Accepted {
            accepted: Lsn(1),
            ..
        }
    ));
    drop(blocked);
    writer.join().unwrap();
    assert!(
        matches!(reader.join().unwrap(), SourcePage::Entries { entries, next }
        if next.sequence == 1 && entries[0].src_seq == 1)
    );
}

#[test]
fn authenticated_owner_forwarding_resumes_after_a_reopen() {
    use logkeeper_contract::{OwnerCheckpoint, OwnerCursor};

    let root = tempfile::tempdir().unwrap();
    let source_store = open(&root.path().join("source"));
    let g = genesis();
    create(&source_store, &g);
    let mut writer = TestWriter::new(1, &g);
    for _ in 0..2 {
        let append = writer.append(
            vec![logkeeper_testkit::sealed_fixture(false, b"forward")],
            Lsn(0),
        );
        assert!(matches!(
            step(&source_store, append),
            SegReply::Accepted { .. }
        ));
    }
    let stream = outbox_stream();
    let cut = source_store.sample_source_cut(&stream.scope).unwrap();
    let SourcePage::Entries { entries, next } =
        source_store.source_advances(&stream, None, 2).unwrap()
    else {
        panic!("expected a numbered source page");
    };
    let source = next.source;
    let watermark = source_store.source_watermark(&next, &cut).unwrap().unwrap();
    let idle = SourceIncarnation {
        keeper: KeeperId(2),
        incarnation: 2,
    };
    let snapshot = ViewSnapshot {
        transitions: Vec::new(),
        members: vec![source, idle],
        ranges: vec![logkeeper_proto::RangeId {
            bounds: stream.range.clone(),
            birth: stream.birth,
        }],
    };
    let owner_path = root.path().join("owner");
    let owner_clock = Arc::new(AtomicI64::new(WALL_US));
    let open_owner = || {
        let clock = Arc::clone(&owner_clock);
        let store = SegmentStore::open_with_clock(
            &owner_path,
            StoreSettings::new(
                KeeperIdentity::unsigned(
                    KeeperId(2),
                    Zone::new("b").unwrap(),
                    Some(stream.scope.cell.clone()),
                ),
                1_000,
            ),
            Arc::new(move || clock.load(Ordering::SeqCst)),
        )
        .unwrap();
        store.install_owner_view(stream.scope.clone(), 1, &snapshot);
        store
    };
    let owner = open_owner();
    let mut peer = caller();
    peer.scope.pool = PoolId::new(PoolId::KEEPERS).unwrap();
    let receive = |store: &SegmentStore, peer: &Caller, mutation| {
        let request = SegRequest::Owner(OwnerRequest::Apply {
            stream: stream.clone(),
            epoch: 1,
            mutation,
        });
        let request = wire::decode_request(&wire::encode_request(&request)).unwrap();
        store.step(peer, request).unwrap()
    };
    let send = |store: &SegmentStore, mutation| receive(store, &peer, mutation);
    let refused = SegReply::Refused(SegRefusal::NotInScope);
    let busy = SegReply::Refused(SegRefusal::Busy);
    let ack = |seq| SegReply::Owner(OwnerReply::Applied { seq });
    let read = |store: &SegmentStore, reader: &Caller, cursor| {
        let request = SegRequest::Owner(OwnerRequest::Read {
            delivered: None,
            epoch: 1,
            stream: stream.clone(),
            interval: stream.range.clone(),
            cursor,
            limit: 1,
        });
        let request = wire::decode_request(&wire::encode_request(&request)).unwrap();
        let reply = store.step(reader, request).unwrap();
        wire::decode_reply(&wire::encode_reply(&reply)).unwrap()
    };
    let tail = |store: &SegmentStore| {
        store
            .step(
                &caller(),
                SegRequest::Owner(OwnerRequest::Tail {
                    stream: stream.clone(),
                    epoch: 1,
                    hold: None,
                }),
            )
            .unwrap()
    };
    let start = OwnerMutation::Backfill {
        source,
        floor: 0,
        through: 2,
    };
    for outsider in [
        caller(),
        Caller {
            node: NodeId(3),
            ..peer.clone()
        },
        Caller {
            scope: Scope {
                cell: CellId::new("foreign").unwrap(),
                ..peer.scope.clone()
            },
            ..peer.clone()
        },
    ] {
        assert_eq!(receive(&owner, &outsider, start.clone()), refused);
    }
    assert_eq!(
        std::fs::read_dir(owner_path.join("advance-owner"))
            .unwrap()
            .count(),
        0
    );
    assert_eq!(read(&owner, &peer, None), refused);
    // R88: another data pool of the cell reads the feed only once this owner
    // has learned the stream pool's domain (fail closed before).
    let other_pool = Caller {
        node: NodeId(7),
        scope: Scope {
            pool: PoolId::new("p2").unwrap(),
            ..caller().scope
        },
        ..caller()
    };
    let other_domain = Caller {
        domain: Some(logkeeper_contract::DomainId::new("other").unwrap()),
        ..other_pool.clone()
    };
    assert_eq!(read(&owner, &other_pool, None), refused);
    assert_eq!(tail(&owner), busy);
    assert_eq!(send(&owner, start.clone()), ack(0));
    assert_eq!(read(&owner, &caller(), None), busy);
    assert_eq!(tail(&owner), busy);
    let close = OwnerMutation::Watermark {
        source,
        through: watermark.through.sequence,
        at_us: watermark.at_us,
    };
    assert_eq!(send(&owner, close.clone()), busy);
    assert_eq!(
        send(&owner, OwnerMutation::Forward(entries[1].clone())),
        busy
    );
    let mut forged = entries[0].clone();
    forged.evidence.seal.signature.0[0] ^= 1;
    assert_eq!(
        send(&owner, OwnerMutation::Forward(forged)),
        SegReply::Refused(SegRefusal::Malformed)
    );
    assert_eq!(
        send(&owner, OwnerMutation::Forward(entries[0].clone())),
        ack(1)
    );
    drop(owner);

    let owner = open_owner();
    assert_eq!(send(&owner, start), ack(1));
    assert_eq!(
        send(&owner, OwnerMutation::Forward(entries[0].clone())),
        ack(1)
    );
    assert_eq!(
        send(&owner, OwnerMutation::Forward(entries[1].clone())),
        ack(2)
    );
    assert_eq!(send(&owner, close), ack(2));
    assert_eq!(read(&owner, &caller(), None), busy);
    assert_eq!(tail(&owner), busy);
    let idle_caller = Caller {
        node: NodeId(2),
        ..peer.clone()
    };
    assert_eq!(
        receive(
            &owner,
            &idle_caller,
            OwnerMutation::Backfill {
                source: idle,
                floor: 0,
                through: 0
            }
        ),
        ack(0)
    );
    assert_eq!(
        receive(
            &owner,
            &idle_caller,
            OwnerMutation::Watermark {
                source: idle,
                through: 0,
                at_us: watermark.at_us - 1
            }
        ),
        ack(0)
    );
    let SegReply::Owner(OwnerReply::Page(first)) = read(&owner, &caller(), None) else {
        panic!("ready owner must expose the forwarded prefix");
    };
    assert_eq!(first.entries[0].advance, entries[0]);
    assert_eq!(first.next.owner, KeeperId(2));
    assert_eq!(first.complete_through, Some(watermark.at_us - 1));
    let SegReply::Owner(OwnerReply::Page(second)) = read(&owner, &caller(), Some(first.next))
    else {
        panic!("owner cursor must resume the same generation");
    };
    assert_eq!(second.entries[0].advance, entries[1]);
    assert_eq!(
        tail(&owner),
        SegReply::Owner(OwnerReply::Tail(second.next.clone()))
    );
    // R88: the reopened owner learned the pool's domain from the forwarded
    // geneses and the own-pool reader: a same-domain reader of another pool
    // reads the feed and its tail; another domain or a reserved pool never.
    let SegReply::Owner(OwnerReply::Page(across)) = read(&owner, &other_pool, None) else {
        panic!("a same-domain reader of another pool reads the pool feed");
    };
    assert_eq!(across.entries[0].advance, entries[0]);
    assert_eq!(
        owner
            .step(
                &other_pool,
                SegRequest::Owner(OwnerRequest::Tail {
                    stream: stream.clone(),
                    epoch: 1,
                    hold: None,
                }),
            )
            .unwrap(),
        SegReply::Owner(OwnerReply::Tail(second.next.clone()))
    );
    assert_eq!(read(&owner, &other_domain, None), refused);
    assert_eq!(
        read(
            &owner,
            &Caller {
                domain: None,
                ..other_pool.clone()
            },
            None
        ),
        refused
    );
    assert_eq!(read(&owner, &peer, None), refused);
    let position = OwnerCursor {
        stream: stream.clone(),
        generation: 4,
        owner: KeeperId(1),
        seq: 0,
    };
    let origin = OwnerMutation::Replicate {
        checkpoint: OwnerCheckpoint {
            position: position.clone(),
            previous: None,
            changes: Default::default(),
        },
        retired_before: None,
    };
    let delta = OwnerMutation::Replicate {
        checkpoint: OwnerCheckpoint {
            position: OwnerCursor { seq: 2, ..position },
            previous: Some(0),
            changes: [(source, 2)].into(),
        },
        retired_before: None,
    };
    assert_eq!(
        receive(
            &owner,
            &Caller {
                node: NodeId(3),
                ..peer.clone()
            },
            origin.clone()
        ),
        refused
    );
    assert_eq!(send(&owner, delta.clone()), busy);
    assert_eq!(send(&owner, origin), ack(0));
    assert_eq!(send(&owner, delta.clone()), ack(2));
    drop(owner);
    let owner = open_owner();
    assert_eq!(send(&owner, delta), ack(2));
    assert_eq!(tail(&owner), SegReply::Owner(OwnerReply::Tail(second.next)));
    owner_clock.store(WALL_US + 59_999_999, Ordering::SeqCst);
    owner.maintain_owner_advances().unwrap();
    assert_eq!(
        send(&owner, OwnerMutation::Forward(entries[0].clone())),
        ack(1)
    );
    owner_clock.store(WALL_US + 60_000_000, Ordering::SeqCst);
    owner.maintain_owner_advances().unwrap();
    assert_eq!(
        send(&owner, OwnerMutation::Forward(entries[0].clone())),
        busy
    );
    drop(owner);
    assert_eq!(
        send(
            &open_owner(),
            OwnerMutation::Backfill {
                source,
                floor: 2,
                through: 2
            }
        ),
        ack(2)
    );
}

#[test]
fn owner_io_completes_while_the_segment_wal_lock_is_held() {
    let root = tempfile::tempdir().unwrap();
    let source_store = open(&root.path().join("source"));
    let g = genesis();
    create(&source_store, &g);
    let mut writer = TestWriter::new(1, &g);
    for _ in 0..2 {
        let append = writer.append(
            vec![logkeeper_testkit::sealed_fixture(false, b"forward")],
            Lsn(0),
        );
        assert!(matches!(
            step(&source_store, append),
            SegReply::Accepted { .. }
        ));
    }
    let stream = outbox_stream();
    let cut = source_store.sample_source_cut(&stream.scope).unwrap();
    let SourcePage::Entries { entries, next } =
        source_store.source_advances(&stream, None, 2).unwrap()
    else {
        panic!("expected a numbered source page");
    };
    let source = next.source;
    let watermark = source_store.source_watermark(&next, &cut).unwrap().unwrap();
    // As in authenticated_owner_forwarding_resumes_after_a_reopen, the idle member makes keeper 2 an owner.
    let idle = SourceIncarnation {
        keeper: KeeperId(2),
        incarnation: 2,
    };
    let snapshot = ViewSnapshot {
        transitions: Vec::new(),
        members: vec![source, idle],
        ranges: vec![logkeeper_proto::RangeId {
            bounds: stream.range.clone(),
            birth: stream.birth,
        }],
    };
    let owner = SegmentStore::open_with_clock(
        &root.path().join("owner"),
        StoreSettings::new(
            KeeperIdentity::unsigned(
                KeeperId(2),
                Zone::new("b").unwrap(),
                Some(stream.scope.cell.clone()),
            ),
            1_000,
        ),
        Arc::new(|| WALL_US),
    )
    .unwrap();
    owner.install_owner_view(stream.scope.clone(), 1, &snapshot);
    let mut peer = caller();
    peer.scope.pool = PoolId::new(PoolId::KEEPERS).unwrap();
    let idle_peer = Caller {
        node: NodeId(2),
        ..peer.clone()
    };
    let ack = |seq| SegReply::Owner(OwnerReply::Applied { seq });
    let mutations = [
        (
            peer.clone(),
            OwnerMutation::Backfill {
                source,
                floor: 0,
                through: 2,
            },
            ack(0),
        ),
        (
            peer.clone(),
            OwnerMutation::Forward(entries[0].clone()),
            ack(1),
        ),
        (
            peer.clone(),
            OwnerMutation::Forward(entries[1].clone()),
            ack(2),
        ),
        (
            peer,
            OwnerMutation::Watermark {
                source,
                through: watermark.through.sequence,
                at_us: watermark.at_us,
            },
            ack(2),
        ),
        (
            idle_peer.clone(),
            OwnerMutation::Backfill {
                source: idle,
                floor: 0,
                through: 0,
            },
            ack(0),
        ),
        (
            idle_peer,
            OwnerMutation::Watermark {
                source: idle,
                through: 0,
                at_us: watermark.at_us - 1,
            },
            ack(0),
        ),
    ];
    let (owner, stream) = (&owner, &stream);
    thread::scope(|scope| {
        // Declared inside the scope so a timeout panic releases the locks before the join.
        let held = owner.commit.hold_wal_locks();
        let (done, finished) = mpsc::channel();
        scope.spawn(move || {
            for (from, mutation, expected) in mutations {
                let request = SegRequest::Owner(OwnerRequest::Apply {
                    stream: stream.clone(),
                    epoch: 1,
                    mutation,
                });
                assert_eq!(owner.step(&from, request).unwrap(), expected);
            }
            let read = SegRequest::Owner(OwnerRequest::Read {
                delivered: None,
                epoch: 1,
                stream: stream.clone(),
                interval: stream.range.clone(),
                cursor: None,
                limit: 2,
            });
            let page = owner.step(&caller(), read).unwrap();
            let tail = owner
                .step(
                    &caller(),
                    SegRequest::Owner(OwnerRequest::Tail {
                        stream: stream.clone(),
                        epoch: 1,
                        hold: None,
                    }),
                )
                .unwrap();
            done.send((page, tail)).unwrap();
        });
        let (page, tail) = finished
            .recv_timeout(WAIT)
            .expect("owner I/O did not complete: it panicked or waited for the segment WAL lock");
        drop(held);
        let SegReply::Owner(OwnerReply::Page(page)) = page else {
            panic!("a ready owner serves its page while the segment WAL lock is held");
        };
        assert_eq!(
            page.entries
                .iter()
                .map(|entry| entry.advance.clone())
                .collect::<Vec<_>>(),
            entries
        );
        assert_eq!(tail, SegReply::Owner(OwnerReply::Tail(page.next)));
    });
}

#[test]
fn keeper_refuses_an_unsupported_source_lease_record() {
    let dir = tempfile::tempdir().unwrap();
    let scope = caller().scope;
    let store = open(dir.path());
    assert!(store.recorded_source_lease(&scope).unwrap().is_some());
    drop(store);
    let lease = std::fs::read_dir(dir.path().join("advance-lease"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::write(lease, b"LKSLEAS0").unwrap();
    let store =
        SegmentStore::open_with_clock(dir.path(), settings(), Arc::new(|| WALL_US)).unwrap();
    let error = store.recorded_source_lease(&scope).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(
        error
            .to_string()
            .contains("unsupported source lease format")
    );
}

#[test]
fn keeper_refuses_a_lost_source_wal_directory_with_a_live_incarnation() {
    let dir = tempfile::tempdir().unwrap();
    drop(open(dir.path()));
    std::fs::remove_dir(dir.path().join("advance-source")).unwrap();
    let error = SegmentStore::open(dir.path(), settings())
        .err()
        .expect("cannot recover source assignments");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(error.to_string().contains("missing source WAL directory"));
}

#[test]
fn source_watermark_survives_reopen_and_bounds_later_assignments_after_clock_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let time = Arc::new(AtomicI64::new(WALL_US));
    let clock_time = Arc::clone(&time);
    let clock: WallClock = Arc::new(move || clock_time.load(Ordering::SeqCst));
    let stream = outbox_stream();
    let store = open_source(dir.path(), Arc::clone(&clock));
    let g = genesis();
    create(&store, &g);
    let mut writer = TestWriter::new(1, &g);
    let append = |store: &SegmentStore, writer: &mut TestWriter| {
        let append = writer.append(
            vec![logkeeper_testkit::sealed_fixture(false, b"source")],
            Lsn(0),
        );
        assert!(matches!(step(store, append), SegReply::Accepted { .. }));
    };
    append(&store, &mut writer);
    let SourcePage::Entries {
        mut entries,
        next: first,
    } = store.source_advances(&stream, None, 1).unwrap()
    else {
        panic!("source has its first observation");
    };
    let mut owner = crate::OwnerStream::new(stream.clone(), KeeperId(2), 1);
    assert!(owner.begin_backfill(first.source, 0, 1));
    assert_eq!(owner.ingest(entries.pop().unwrap()), Ok(1));
    time.store(WALL_US + 5_000, Ordering::SeqCst);
    let cut = store.sample_source_cut(&stream.scope).unwrap();
    let watermark = store
        .source_watermark(&first, &cut)
        .unwrap()
        .expect("forwarded tail covers the cut");
    assert_eq!(watermark.at_us, WALL_US + 5_000);
    let other_scope = Scope {
        pool: PoolId::new("other").unwrap(),
        ..stream.scope.clone()
    };
    test_source_lease(&store, &other_scope);
    let other_cut = store.sample_source_cut(&other_scope).unwrap();
    assert!(matches!(
        store.source_watermark(&first, &other_cut),
        Err(super::AdvanceStoreError::Invalid(_))
    ));
    assert!(owner.watermark(
        watermark.through.source,
        watermark.through.sequence,
        watermark.at_us,
        1
    ));
    drop(store);

    time.store(WALL_US - 1_000, Ordering::SeqCst);
    let store = open_source(dir.path(), Arc::clone(&clock));
    let rolled_back = store.sample_source_cut(&stream.scope).unwrap();
    assert_eq!(
        store.source_watermark(&first, &rolled_back).unwrap(),
        Some(watermark.clone())
    );
    append(&store, &mut writer);
    let uncovered = store.sample_source_cut(&stream.scope).unwrap();
    assert_eq!(store.source_watermark(&first, &uncovered).unwrap(), None);
    let second = store.source_advances(&stream, Some(&first), 1).unwrap();
    let SourcePage::Entries { entries, next } = &second else {
        panic!("source has its second observation");
    };
    assert_eq!(entries[0].accepted_at_us, watermark.at_us);
    assert_eq!(owner.ingest(entries[0].clone()), Ok(2));
    let OutboxRead::Page { entries, .. } = store.advance_outbox(&stream, None, 2).unwrap() else {
        panic!("the segment WAL still holds its original acceptance times");
    };
    assert_eq!(entries[1].accepted_at_us, WALL_US - 1_000);

    time.store(WALL_US + 9_000, Ordering::SeqCst);
    let later = store.sample_source_cut(&stream.scope).unwrap();
    assert!(store.source_watermark(next, &later).unwrap().is_some());
    drop(store);
    let store = open_source(dir.path(), clock);
    assert_eq!(
        store.source_advances(&stream, Some(&first), 1).unwrap(),
        second
    );
}

#[test]
fn partial_checkpoint_publication_skips_covered_slots_and_feed_shards_independently() {
    let dir = tempfile::tempdir().unwrap();
    let g = genesis();
    let mut other = g.clone();
    other.nonce += 1;
    other.feed_key = FeedKey::new(b"other".to_vec()).unwrap();
    let store = open(dir.path());
    create(&store, &g);
    create(&store, &other);
    let append = |genesis: &SegmentGenesis| {
        TestWriter::new(1, genesis).append(
            vec![logkeeper_testkit::sealed_fixture(false, b"data")],
            Lsn(0),
        )
    };
    step(&store, append(&g));
    step(&store, append(&other));
    step(&store, SegRequest::Fence { segment: g.id() });
    step(&store, SegRequest::Drop { segment: g.id() });
    let dropped = query(&store, &g);
    let untouched = records(&store, &other, 1);
    let evidence = advances(&store, None);
    drop(store);

    let mut state = Published {
        segments: Segments::new(
            KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None),
            1_000,
            16,
        ),
        advances: AdvanceFeed::memory(),
    };
    let mut wal = Wal::open(dir.path(), &mut state).unwrap();
    wal.rotate().unwrap();
    let manifest = std::fs::read(dir.path().join("checkpoint")).unwrap();
    let mut shards = state.advances.snapshot_dirty();
    shards.shards.retain(|((_, key), _)| *key == other.feed_key);
    Checkpoint {
        cut: 1,
        floor: 0,
        slots: vec![(g.id(), state.segments.slot(g.id()).cloned())],
        advance_generation: state.advances.generation(),
        advances: shards,
    }
    .save(dir.path())
    .unwrap();
    // Model power loss with a slot image and a different key's feed image
    // ahead of the published cut.
    std::fs::write(dir.path().join("checkpoint"), manifest).unwrap();
    drop(wal);
    let store = open(dir.path());
    assert_eq!(query(&store, &g), dropped);
    assert_eq!(records(&store, &other, 1), untouched);
    assert_eq!(advances(&store, None), evidence);
    assert!(dir.path().join(wal_name(1)).exists());
}

#[test]
fn reopen_refuses_a_slot_or_feed_image_at_the_last_wal_generation() {
    // AUDIT3-S1-restart: an image cut must lie strictly below the active WAL
    // generation `last`. The partial-checkpoint regression only publishes
    // images at cut 1 < last = 2, so it cannot see `>= last` weakened to `> last`.
    let image_at = |cut: u64, slot: bool| -> io::Result<()> {
        let dir = tempfile::tempdir().unwrap();
        let g = genesis();
        let store = open(dir.path());
        create(&store, &g);
        let append = TestWriter::new(1, &g).append(
            vec![logkeeper_testkit::sealed_fixture(false, b"data")],
            Lsn(0),
        );
        assert!(matches!(step(&store, append), SegReply::Accepted { .. }));
        drop(store);

        let mut state = Published {
            segments: Segments::new(
                KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None),
                1_000,
                16,
            ),
            advances: AdvanceFeed::memory(),
        };
        let mut wal = Wal::open(dir.path(), &mut state).unwrap();
        // The active generation is now `last` = 2.
        wal.rotate().unwrap();
        let manifest = std::fs::read(dir.path().join("checkpoint")).unwrap();
        let mut shards = state.advances.snapshot_dirty();
        let slots = if slot {
            shards.shards.clear();
            vec![(g.id(), state.segments.slot(g.id()).cloned())]
        } else {
            assert!(shards.shards.iter().any(|((_, key), _)| *key == g.feed_key));
            Vec::new()
        };
        Checkpoint {
            cut,
            floor: 0,
            slots,
            advance_generation: state.advances.generation(),
            advances: shards,
        }
        .save(dir.path())
        .unwrap();
        // Power loss before the manifest for `cut` commits.
        std::fs::write(dir.path().join("checkpoint"), manifest).unwrap();
        drop(wal);

        let mut reopened = Published {
            segments: Segments::new(
                KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None),
                1_000,
                16,
            ),
            advances: AdvanceFeed::memory(),
        };
        let reopen = Wal::open(dir.path(), &mut reopened).map(drop);
        reopen
    };
    for slot in [true, false] {
        // Control: an image strictly between the manifest cut and `last` is accepted.
        image_at(1, slot).unwrap();
        let error = image_at(2, slot).expect_err("an image at `last` must be refused");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(
            error
                .to_string()
                .contains("checkpoint image beyond the closed WAL"),
            "{error}"
        );
    }
}

#[test]
fn expired_tombstones_cannot_be_recreated_even_after_clock_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let clock_us = Arc::new(AtomicI64::new(WALL_US));
    let clock: WallClock = {
        let clock_us = Arc::clone(&clock_us);
        Arc::new(move || clock_us.load(Ordering::SeqCst))
    };
    let store = SegmentStore::open_with_clock(dir.path(), settings(), Arc::clone(&clock)).unwrap();
    let g = genesis();
    create(&store, &g);
    let append = TestWriter::new(1, &g).append(
        vec![logkeeper_testkit::sealed_fixture(false, b"late")],
        Lsn(0),
    );
    step(&store, SegRequest::Fence { segment: g.id() });
    step(&store, SegRequest::Drop { segment: g.id() });
    let retry = SegRequest::Genesis { genesis: g.clone() };
    assert_eq!(
        step(&store, retry.clone()),
        SegReply::Refused(SegRefusal::Fenced)
    );
    assert_eq!(
        step(&store, append.clone()),
        SegReply::Refused(SegRefusal::Expired)
    );

    clock_us.store(WALL_US + D_SEG.as_micros() as i64, Ordering::SeqCst);
    wait_until(|| query(&store, &g) == SegReply::Refused(SegRefusal::NotFound));
    drop(store);
    // Force checkpoint and deletion of the WAL carrying the cutoff.
    let mut state = Published {
        segments: Segments::new(
            KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None),
            1_000,
            16,
        ),
        advances: AdvanceFeed::memory(),
    };
    let mut wal = Wal::open(dir.path(), &mut state).unwrap();
    assert!(state.segments.slot(g.id()).is_none());
    wal.rotate().unwrap();
    Checkpoint {
        cut: 1,
        floor: state.segments.genesis_floor(),
        slots: vec![(g.id(), None)],
        advance_generation: state.advances.generation(),
        advances: state.advances.snapshot_dirty(),
    }
    .save(dir.path())
    .unwrap();
    remove_covered(dir.path(), 0, 1).unwrap();
    drop(wal);

    clock_us.store(WALL_US, Ordering::SeqCst);
    let store = SegmentStore::open_with_clock(dir.path(), settings(), clock).unwrap();
    assert_eq!(step(&store, retry), SegReply::Refused(SegRefusal::Expired));
    assert_eq!(
        step(&store, append),
        SegReply::Refused(SegRefusal::NotFound)
    );
    let mut fresh = g;
    fresh.nonce += 1 << 64;
    create(&store, &fresh);
}

#[test]
fn next_group_decides_during_sync_and_reads_see_only_synced_records() {
    let dir = tempfile::tempdir().unwrap();
    let armed = Arc::new(AtomicBool::new(false));
    let (group_started, collecting) = mpsc::channel();
    let (finish_group, group_release) = mpsc::channel();
    let (sync_started, started) = mpsc::channel();
    let (release, sync_release) = mpsc::channel();
    let before_group = {
        let armed = Arc::clone(&armed);
        let group_release = Mutex::new(group_release);
        Arc::new(move || {
            if armed.load(Ordering::SeqCst) {
                group_started.send(()).map_err(io::Error::other)?;
                group_release
                    .lock()
                    .recv_timeout(WAIT)
                    .map_err(io::Error::other)?;
            }
            Ok(())
        })
    };
    let before_sync = {
        let armed = Arc::clone(&armed);
        let sync_release = Mutex::new(sync_release);
        Arc::new(move || {
            if armed.load(Ordering::SeqCst) {
                sync_started.send(()).map_err(io::Error::other)?;
                sync_release
                    .lock()
                    .recv_timeout(WAIT)
                    .map_err(io::Error::other)?;
            }
            Ok(())
        })
    };
    let hooks = CommitHooks {
        before_group: Some(before_group),
        before_sync: Some(before_sync),
        ..CommitHooks::default()
    };
    let identities = Arc::new(logkeeper_testkit::TestIdentities::new());
    let identity = KeeperIdentity::signed(
        Zone::new("a").unwrap(),
        Some(caller().scope.cell),
        Arc::new(identities.issue(KeeperId(1))),
        identities,
    );
    let store = Arc::new(
        SegmentStore::open_inner(
            dir.path(),
            StoreSettings::new(identity, 1_000),
            Arc::new(|| WALL_US),
            hooks,
        )
        .unwrap(),
    );
    test_source_lease(&store, &caller().scope);
    let g = genesis();
    create(&store, &g);
    armed.store(true, Ordering::SeqCst);

    let mut writer = TestWriter::new(1, &g);
    let mut submit = |value| {
        let request = writer.append(
            vec![logkeeper_testkit::sealed_fixture(false, &[value])],
            Lsn(0),
        );
        let store = Arc::clone(&store);
        let (reply, result) = mpsc::channel();
        let task = thread::spawn(move || {
            reply.send(step(&store, request)).unwrap();
        });
        (result, task)
    };
    let (first, t1) = submit(1);
    collecting.recv_timeout(WAIT).unwrap();
    let (second, t2) = submit(2);
    wait_until(|| store.commit.pending() == 2);
    let (third, t3) = submit(3);
    wait_until(|| store.commit.pending() == 3);
    finish_group.send(()).unwrap();
    started.recv_timeout(WAIT).unwrap();
    assert!(first.try_recv().is_err());
    assert!(second.try_recv().is_err());
    assert!(third.try_recv().is_err());
    assert!(
        matches!(records(&store, &g, 1), SegReply::Records { records, .. } if records.is_empty())
    );
    assert!(advances(&store, None).entries.is_empty());
    assert!(store.take_advance_dispatch(1).is_empty());
    let stream = outbox_stream();
    let OutboxRead::Page {
        entries,
        next: origin,
    } = store.advance_outbox(&stream, None, 1).unwrap()
    else {
        panic!("source has no durable observations yet");
    };
    assert!(entries.is_empty());
    assert_eq!(origin.offset, 0);
    let SourcePage::Entries {
        next: source_origin,
        ..
    } = store.source_advances(&stream, None, 1).unwrap()
    else {
        panic!("source has no numbered observations yet");
    };
    let cut = store.sample_source_cut(&stream.scope).unwrap();
    assert_eq!(store.source_watermark(&source_origin, &cut).unwrap(), None);
    assert_eq!(store.prepare_source_backfill(&stream, &cut).unwrap(), None);
    let witness = step(
        &store,
        SegRequest::Witness {
            cell: caller().scope.cell,
            nonce: [4; 32],
        },
    );
    assert!(matches!(witness, SegReply::Witnessed(signed) if signed.at_us == WALL_US));
    assert!(
        first.try_recv().is_err(),
        "witness publication does not release the WAL group"
    );
    let (fourth, t4) = submit(4);
    wait_until(|| store.commit.pending() == 1);
    assert!(
        fourth.try_recv().is_err(),
        "staged decision still waits for sync"
    );

    release.send(()).unwrap();
    collecting.recv_timeout(WAIT).unwrap();
    assert!(matches!(
        first.recv_timeout(WAIT).unwrap(),
        SegReply::Accepted {
            accepted: Lsn(1),
            ..
        }
    ));
    assert!(matches!(
        second.recv_timeout(WAIT).unwrap(),
        SegReply::Accepted {
            accepted: Lsn(2),
            ..
        }
    ));
    assert!(matches!(
        third.recv_timeout(WAIT).unwrap(),
        SegReply::Accepted {
            accepted: Lsn(3),
            ..
        }
    ));
    assert_eq!(advances(&store, None).entries.len(), 3);
    let OutboxRead::Page { entries, next } =
        store.advance_outbox(&stream, Some(&origin), 10).unwrap()
    else {
        panic!("synced observations must be in the outbox");
    };
    assert_eq!(entries.len(), 3);
    assert_eq!(next.offset, 3);
    let SourcePage::Entries {
        next: source_tail, ..
    } = store
        .source_advances(&stream, Some(&source_origin), 10)
        .unwrap()
    else {
        panic!("source numbers the synced group");
    };
    assert_eq!(source_tail.sequence, 3);
    let later_cut = store.sample_source_cut(&stream.scope).unwrap();
    assert_eq!(
        store.source_watermark(&source_tail, &later_cut).unwrap(),
        None
    );
    assert_eq!(
        store
            .source_watermark(&source_tail, &cut)
            .unwrap()
            .unwrap()
            .at_us,
        WALL_US
    );
    let backfill = store
        .prepare_source_backfill(&stream, &cut)
        .unwrap()
        .unwrap();
    assert_eq!(backfill.floor, source_origin);
    assert_eq!(backfill.watermark.through, source_tail);
    assert_eq!(backfill.watermark.at_us, WALL_US);
    finish_group.send(()).unwrap();
    started.recv_timeout(WAIT).unwrap();
    assert!(fourth.try_recv().is_err());
    assert_eq!(advances(&store, None).entries.len(), 3);
    release.send(()).unwrap();
    assert!(matches!(
        fourth.recv_timeout(WAIT).unwrap(),
        SegReply::Accepted {
            accepted: Lsn(4),
            ..
        }
    ));
    let SourcePage::Entries {
        next: source_tail, ..
    } = store
        .source_advances(&stream, Some(&source_tail), 1)
        .unwrap()
    else {
        panic!("source numbers the final observation");
    };
    assert_eq!(
        store
            .source_watermark(&source_tail, &later_cut)
            .unwrap()
            .unwrap()
            .at_us,
        WALL_US
    );
    for task in [t1, t2, t3, t4] {
        task.join().unwrap();
    }
    assert_eq!(advances(&store, None).entries.len(), 4);
    let expected = records(&store, &g, 1);
    drop(store);
    assert_eq!(records(&open(dir.path()), &g, 1), expected);
}

#[test]
fn failed_sync_never_publishes_or_acknowledges_the_batch() {
    let dir = tempfile::tempdir().unwrap();
    let fail = Arc::new(AtomicBool::new(false));
    let before_sync = {
        let fail = Arc::clone(&fail);
        Arc::new(move || {
            if fail.load(Ordering::SeqCst) {
                return Err(io::Error::other("simulated failed WAL sync"));
            }
            Ok(())
        })
    };
    let store = SegmentStore::open_inner(
        dir.path(),
        settings(),
        Arc::new(|| WALL_US),
        CommitHooks {
            before_sync: Some(before_sync),
            ..CommitHooks::default()
        },
    )
    .unwrap();
    let g = genesis();
    create(&store, &g);
    fail.store(true, Ordering::SeqCst);
    let request = TestWriter::new(1, &g).append(
        vec![logkeeper_testkit::sealed_fixture(false, b"unsynced")],
        Lsn(0),
    );
    assert!(store.step(&caller(), request.clone()).is_err());
    assert!(store.step(&caller(), request).is_err());
    assert!(
        matches!(records(&store, &g, 1), SegReply::Records { records, .. } if records.is_empty())
    );
    assert!(advances(&store, None).entries.is_empty());
}

#[test]
fn failed_sync_stops_decisions_while_a_checkpoint_is_in_flight() {
    let dir = tempfile::tempdir().unwrap();
    let g = genesis();
    let mut other = g.clone();
    other.nonce += 1;
    let store = open(dir.path());
    create(&store, &g);
    create(&store, &other);
    drop(store);

    let mut state = Published {
        segments: Segments::new(
            KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None),
            1_000,
            16,
        ),
        advances: AdvanceFeed::memory(),
    };
    let mut wal = Wal::open(dir.path(), &mut state).unwrap();
    wal.rotate().unwrap();
    drop(wal);

    let (checkpoint_started, checkpoint_in_flight) = mpsc::channel();
    let (checkpoint_resume, checkpoint_release) = mpsc::channel();
    let checkpoint_release = Mutex::new(checkpoint_release);
    let (sync_started, syncing) = mpsc::channel();
    let (fail_sync, fail_signal) = mpsc::channel();
    let fail_signal = Mutex::new(fail_signal);
    let hooks = CommitHooks {
        before_checkpoint: Some(Arc::new(move || {
            checkpoint_started.send(()).map_err(io::Error::other)?;
            checkpoint_release.lock().recv().map_err(io::Error::other)
        })),
        before_sync: Some(Arc::new(move || {
            sync_started.send(()).map_err(io::Error::other)?;
            fail_signal
                .lock()
                .recv_timeout(WAIT)
                .map_err(io::Error::other)?;
            Err(io::Error::other("simulated failed WAL sync"))
        })),
        ..CommitHooks::default()
    };
    let store = Arc::new(
        SegmentStore::open_inner(dir.path(), settings(), Arc::new(|| WALL_US), hooks).unwrap(),
    );
    // Drop the sender before the store if an assertion fails, unblocking the checkpoint.
    let release_checkpoint = checkpoint_resume;
    checkpoint_in_flight.recv_timeout(WAIT).unwrap();

    let mut writer = TestWriter::new(1, &g);
    let append = writer.append(
        vec![logkeeper_testkit::sealed_fixture(false, b"unsynced")],
        Lsn(0),
    );
    let submit = |request| {
        let (reply, result) = mpsc::channel();
        let store = Arc::clone(&store);
        let task = thread::spawn(move || reply.send(store.step(&caller(), request)).unwrap());
        (result, task)
    };
    let (append_result, append_task) = submit(append);
    syncing.recv_timeout(WAIT).unwrap();
    let next = writer.append(
        vec![logkeeper_testkit::sealed_fixture(false, b"staged")],
        Lsn(0),
    );
    let (next_result, next_task) = submit(next);
    wait_until(|| store.commit.pending() == 1);
    fail_sync.send(()).unwrap();
    let error = append_result.recv_timeout(WAIT).unwrap().unwrap_err();
    assert_eq!(error.to_string(), "simulated failed WAL sync");
    // A duplicate genesis on another slot would reply without waiting for a ticket.
    let (duplicate_result, duplicate_task) = submit(SegRequest::Genesis { genesis: other });
    for result in [duplicate_result, next_result] {
        let error = result.recv_timeout(WAIT).unwrap().unwrap_err();
        assert_eq!(error.to_string(), "simulated failed WAL sync");
    }
    release_checkpoint.send(()).unwrap();
    duplicate_task.join().unwrap();
    append_task.join().unwrap();
    next_task.join().unwrap();
}

#[test]
fn trim_and_compaction_preserve_all_three_batch_commitments() {
    let dir = tempfile::tempdir().unwrap();
    let g = genesis();
    let mut writer = TestWriter::new(1, &g);
    let store = open(dir.path());
    create(&store, &g);
    let commits = [[1; 32], [2; 32], [3; 32]];
    let ciphertexts = commits.map(|plain_commit| {
        let mut record = logkeeper_testkit::sealed_fixture(false, b"ciphertext");
        record.plain_commit = plain_commit;
        record
    });
    let append = writer.append(ciphertexts.to_vec(), Lsn(0));
    assert!(matches!(
        step(&store, append),
        SegReply::Accepted {
            accepted: Lsn(3),
            ..
        }
    ));
    step(&store, writer.beacon(Lsn(3)));
    step(
        &store,
        SegRequest::Trim {
            segment: g.id(),
            through: Lsn(1),
        },
    );
    drop(store);

    let mut state = Published {
        segments: Segments::new(
            KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None),
            1_000,
            16,
        ),
        advances: AdvanceFeed::memory(),
    };
    let mut wal = Wal::open(dir.path(), &mut state).unwrap();
    wal.rotate().unwrap();
    let image = Checkpoint {
        cut: 1,
        floor: state.segments.genesis_floor(),
        slots: vec![(g.id(), state.segments.slot(g.id()).cloned())],
        advance_generation: state.advances.generation(),
        advances: state.advances.snapshot_dirty(),
    };
    image.save(dir.path()).unwrap();
    remove_covered(dir.path(), 0, 1).unwrap();
    drop(wal);

    let store = open(dir.path());
    assert_eq!(
        records(&store, &g, 1),
        SegReply::Refused(SegRefusal::Trimmed { base: Lsn(2) }),
    );
    let SegReply::Records {
        records: remaining,
        plain_prefix,
        ..
    } = records(&store, &g, 2)
    else {
        panic!("expected retained ciphertext");
    };
    assert_eq!(plain_prefix, vec![commits[0]]);
    assert_eq!(
        remaining,
        vec![
            (Lsn(2), ciphertexts[1].clone()),
            (Lsn(3), ciphertexts[2].clone())
        ]
    );
    let SegReply::PlainBatch(batch) = step(
        &store,
        SegRequest::PlainBatch {
            segment: g.id(),
            at: Lsn(1),
        },
    ) else {
        panic!("expected commitments including the trimmed position");
    };
    assert_eq!(batch.commits, commits);
    for (at, record) in remaining {
        assert!(batch.seal.verifies_plain_commitment(
            &g.header(),
            at,
            &record.plain_commit,
            &batch.path(at).unwrap()
        ));
    }
}

#[test]
fn reopen_refuses_a_checkpoint_with_a_mismatching_tip_root() {
    let dir = tempfile::tempdir().unwrap();
    let g = genesis();
    let store = open(dir.path());
    create(&store, &g);
    let mut writer = TestWriter::new(1, &g);
    let append = writer.append(
        vec![logkeeper_testkit::sealed_fixture(false, b"ciphertext")],
        Lsn(0),
    );
    assert!(matches!(
        step(&store, append),
        SegReply::Accepted {
            accepted: Lsn(1),
            ..
        }
    ));
    assert!(matches!(
        step(&store, writer.beacon(Lsn(1))),
        SegReply::State(_)
    ));
    drop(store);

    let mut state = Published {
        segments: Segments::new(
            KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None),
            1_000,
            16,
        ),
        advances: AdvanceFeed::memory(),
    };
    let mut wal = Wal::open(dir.path(), &mut state).unwrap();
    wal.rotate().unwrap();
    Checkpoint {
        cut: 1,
        floor: state.segments.genesis_floor(),
        slots: vec![(g.id(), state.segments.slot(g.id()).cloned())],
        advance_generation: state.advances.generation(),
        advances: state.advances.snapshot_dirty(),
    }
    .save(dir.path())
    .unwrap();
    remove_covered(dir.path(), 0, 1).unwrap();
    drop(wal);
    drop(open(dir.path()));

    let path = dir
        .path()
        .join("slots")
        .join(format!("{:032x}.snap", g.id().0));
    let image = std::fs::read(&path).unwrap();
    let magic = format::store_magic(b"LKSLOT:");
    let mut frames = image.strip_prefix(&magic).unwrap();
    format::required_frame(&mut frames).unwrap(); // Slot header.
    format::required_frame(&mut frames).unwrap(); // Genesis.
    let mut damaged = image[..image.len() - frames.len()].to_vec();
    let body = format::required_frame(&mut frames).unwrap();
    let Some(SegReply::State(mut state)) = logkeeper_proto::wire::decode_reply(&body) else {
        panic!("expected a checkpoint state frame");
    };
    assert_eq!(state.signed.unwrap().commit, Lsn(1));
    state.tip.as_mut().unwrap().plain_root[0] ^= 1;
    let body = logkeeper_proto::wire::encode_reply(&SegReply::State(state));
    format::frame(&mut damaged, &body).unwrap();
    damaged.extend_from_slice(frames);
    std::fs::write(path, damaged).unwrap();

    let error = SegmentStore::open(dir.path(), settings())
        .err()
        .expect("mismatching tip must refuse reopen");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        error.to_string(),
        "keeper store: checkpoint state plaintext root mismatch"
    );
}

#[test]
fn wal_frame_covered_by_a_slot_image_cannot_publish_mismatching_commitments() {
    let g = genesis();
    let mut writer = TestWriter::new(1, &g);
    let SegRequest::Append {
        at,
        mut records,
        seal,
        ..
    } = writer.append(
        vec![logkeeper_testkit::sealed_fixture(false, b"ct")],
        Lsn(0),
    )
    else {
        unreachable!();
    };
    records[0].plain_commit[0] ^= 1;
    let change = Change::Advance {
        event: Event::Accepted {
            segment: g.id(),
            at,
            records,
            seals: vec![seal],
            witnessed_us: WALL_US,
        },
        genesis: std::sync::Arc::new(g),
        sequence: 1,
        at_us: WALL_US,
    };
    let mut state = Published {
        segments: Segments::new(
            KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), None),
            1_000,
            16,
        ),
        advances: AdvanceFeed::memory(),
    };
    assert_eq!(
        change.apply(&mut state, 0, Replay::SlotCovered, false),
        Err(SegRefusal::PlainRootMismatch { seal }),
    );
    assert!(!state.advances.has_dirty());
}

#[test]
fn the_advance_window_is_timed_and_gaps_are_local_to_the_requested_keys() {
    let g = Arc::new(genesis());
    let mut other = (*g).clone();
    other.db.pool = PoolId::new("other").unwrap();
    let other = Arc::new(other);
    let SegRequest::Append { seal, .. } = TestWriter::new(1, &g).append(
        vec![logkeeper_testkit::sealed_fixture(false, b"data")],
        Lsn(0),
    ) else {
        unreachable!();
    };
    let scope = caller().scope;
    let other_scope = crate::advances::scope_of(&other);
    let mut feed = AdvanceFeed::memory();
    let all = AdvanceInterval {
        range: FeedKeyRange::default(),
        cursor: None,
    };
    let origin = feed
        .page(&scope, std::slice::from_ref(&all), 1)
        .unwrap()
        .pages
        .remove(0)
        .next;

    for _ in 0..4_097 {
        feed.record(g.id(), Arc::clone(&g), seal, WALL_US);
    }
    feed.record(other.id(), Arc::clone(&other), seal, WALL_US + 1);
    let left = AdvanceInterval {
        range: FeedKeyRange {
            start: FeedKey::default(),
            end: Some(g.feed_key.clone()),
        },
        cursor: Some(origin.clone()),
    };
    let right = AdvanceInterval {
        range: FeedKeyRange {
            start: g.feed_key.clone(),
            end: None,
        },
        cursor: Some(origin),
    };
    let split = [left.clone(), right.clone()];
    let left_stream = AdvanceStream {
        scope: scope.clone(),
        birth: 1,
        range: left.range.clone(),
    };
    let right_stream = AdvanceStream {
        scope: scope.clone(),
        birth: 1,
        range: right.range.clone(),
    };
    let select = |feed: &AdvanceFeed, stream, limit| {
        feed.select_outbox(KeeperId(1), stream, None, limit)
            .unwrap()
            .load()
            .unwrap()
    };
    feed.prune(WALL_US + 59_999_999, usize::MAX);
    let before = feed.page(&scope, &split, 1).unwrap();
    assert!(before.pages[0].entries.is_empty());
    assert_eq!(before.pages[0].next.sequence, 4_097);
    assert_eq!(before.pages[1].entries[0].sequence, 1);

    let isolated = feed
        .page(&other_scope, std::slice::from_ref(&all), 1)
        .unwrap();
    assert_eq!(isolated.pages[0].next.sequence, 1);
    feed.set_byte_limit(0);
    let Err(LocalReadError::CursorExpired { interval: 1, floor }) = feed.page(&scope, &split, 1)
    else {
        panic!("only the right interval has a gap");
    };
    assert_eq!(floor.sequence, 4_097);
    assert_eq!(floor.range, right.range);
    assert!(matches!(select(&feed, &right_stream, 1),
        OutboxRead::Gap { floor } if floor.offset == 4_097));
    assert!(matches!(select(&feed, &left_stream, 1),
        OutboxRead::Page { entries, next } if entries.is_empty() && next.offset == 4_097));
    assert!(matches!(select(&feed, &left_stream, 0),
        OutboxRead::Page { entries, next } if entries.is_empty() && next.offset == 0));
    let left_current = AdvanceInterval {
        cursor: Some(before.pages[0].next.clone()),
        ..left
    };
    assert_eq!(
        feed.page(
            &scope,
            &[
                left_current.clone(),
                AdvanceInterval {
                    cursor: Some(floor.clone()),
                    ..right.clone()
                }
            ],
            1
        )
        .unwrap()
        .pages[1]
            .next,
        floor
    );

    feed.prune(WALL_US + 60_000_000, usize::MAX);
    assert_eq!(
        feed.page(&scope, &[left_current, right], 0),
        Err(LocalReadError::CursorExpired { interval: 1, floor })
    );
    // Once the key is reclaimed, an older cursor uses the scope watermark.
    let Err(LocalReadError::CursorExpired { interval: 0, floor }) = feed.page(&scope, &split, 1)
    else {
        panic!("a cursor below the reclaimed floor must reconcile");
    };
    assert_eq!(floor.sequence, 4_097);
    assert_eq!(floor.range, split[0].range);
    assert!(matches!(select(&feed, &left_stream, 1),
        OutboxRead::Gap { floor } if floor.offset == 4_097));
    assert!(matches!(
        feed.page(&other_scope, &[all], 1),
        Err(LocalReadError::CursorExpired {
            floor: AdvanceCursor { sequence: 1, .. },
            ..
        })
    ));
}

#[test]
fn idle_maintenance_removes_the_checkpoint_and_reopen_preserves_floor_and_sequence() {
    let dir = tempfile::tempdir().unwrap();
    let g = genesis();
    let store = open(dir.path());
    create(&store, &g);
    let origin = advances(&store, None).next;
    let stream = outbox_stream();
    let OutboxRead::Page {
        entries,
        next: source_origin,
    } = store.advance_outbox(&stream, None, 1).unwrap()
    else {
        panic!("source has no observations yet");
    };
    assert!(entries.is_empty());
    let mut writer = TestWriter::new(1, &g);
    let append = writer.append(
        vec![logkeeper_testkit::sealed_fixture(false, b"expired")],
        Lsn(0),
    );
    assert!(matches!(step(&store, append), SegReply::Accepted { .. }));
    let tail = advances(&store, None).next;
    drop(store);

    let mut state = Published {
        segments: Segments::new(settings().identity, 1_000, 16),
        advances: AdvanceFeed::memory(),
    };
    let mut wal = Wal::open(dir.path(), &mut state).unwrap();
    wal.rotate().unwrap();
    Checkpoint {
        cut: 1,
        floor: state.segments.genesis_floor(),
        slots: vec![(g.id(), state.segments.slot(g.id()).cloned())],
        advance_generation: state.advances.generation(),
        advances: state.advances.snapshot_dirty(),
    }
    .save(dir.path())
    .unwrap();
    remove_covered(dir.path(), 0, 1).unwrap();
    drop(wal);

    let shard_files = || {
        std::fs::read_dir(dir.path().join("advances"))
            .unwrap()
            .filter_map(|file| file.unwrap().file_name().to_str().map(str::to_owned))
            .filter(|name| name.ends_with(".snap"))
            .count()
    };
    assert_eq!(shard_files(), 1);
    let now = Arc::new(AtomicI64::new(WALL_US));
    let clock = Arc::clone(&now);
    let store = SegmentStore::open_with_clock(
        dir.path(),
        settings(),
        Arc::new(move || clock.load(Ordering::SeqCst)),
    )
    .unwrap();
    now.store(WALL_US + 60_000_000, Ordering::SeqCst);
    wait_until(|| shard_files() == 0);
    drop(store);

    let store = open(dir.path());
    assert_eq!(
        local_advances(&store, Some(origin), 32),
        Err(LocalReadError::CursorExpired {
            interval: 0,
            floor: tail.clone()
        }),
    );
    let OutboxRead::Gap { floor } = store
        .advance_outbox(&stream, Some(&source_origin), 1)
        .unwrap()
    else {
        panic!("source must report its reclaimed floor after reopening");
    };
    assert_eq!(
        floor,
        OutboxPosition {
            offset: tail.sequence,
            ..source_origin
        }
    );
    let page = advances(&store, Some(tail.clone()));
    assert!(page.entries.is_empty());
    assert_eq!(page.next, tail);
    let append = writer.append(
        vec![logkeeper_testkit::sealed_fixture(false, b"reopened shard")],
        Lsn(0),
    );
    assert!(matches!(step(&store, append), SegReply::Accepted { .. }));
    let page = advances(&store, Some(tail.clone()));
    assert_eq!(page.entries[0].sequence, tail.sequence + 1);
    assert_eq!(page.next.generation, tail.generation);
    assert!(
        matches!(store.advance_outbox(&stream, Some(&floor), 1).unwrap(),
        OutboxRead::Page { entries, next } if entries.len() == 1
            && next.incarnation == floor.incarnation && next.offset == floor.offset + 1)
    );
}

#[test]
fn a_removal_marker_ahead_of_the_cut_covers_only_its_shard() {
    use crate::advances::ShardImage;

    let dir = tempfile::tempdir().unwrap();
    let g = genesis();
    let mut other = g.clone();
    other.nonce += 1;
    other.feed_key = FeedKey::new(b"other".to_vec()).unwrap();
    let scope = caller().scope;
    let store = open(dir.path());
    let origin = advances(&store, None).next;
    for genesis in [&g, &other] {
        create(&store, genesis);
        let append = TestWriter::new(1, genesis).append(
            vec![logkeeper_testkit::sealed_fixture(false, b"data")],
            Lsn(0),
        );
        assert!(matches!(step(&store, append), SegReply::Accepted { .. }));
    }
    drop(store);

    let mut state = Published {
        segments: Segments::new(settings().identity, 1_000, 16),
        advances: AdvanceFeed::memory(),
    };
    let mut wal = Wal::open(dir.path(), &mut state).unwrap();
    wal.rotate().unwrap();
    let advance_dir = dir.path().join("advances");
    super::advance_checkpoint::save_floor(&advance_dir, &scope, 1).unwrap();
    super::advance_checkpoint::save(
        &advance_dir,
        1,
        &(scope, g.feed_key.clone()),
        &ShardImage::Removed(1),
    )
    .unwrap();
    // Crash before the manifest commits this cut. The active WAL still has
    // both keys' advances, but only the first is covered by the marker.
    drop(wal);
    let store = open(dir.path());
    let Err(LocalReadError::CursorExpired { interval: 0, floor }) =
        local_advances(&store, Some(origin), 32)
    else {
        panic!("expected a durable retirement floor");
    };
    assert_eq!(floor.sequence, 1);
    let page = advances(&store, Some(floor));
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].feed_key, other.feed_key);
    assert_eq!(page.next.sequence, 2);
    assert!(matches!(records(&store, &g, 1), SegReply::Records { .. }));
}

#[test]
fn checkpoint_advance_payloads_are_loaded_only_when_selected() {
    let dir = tempfile::tempdir().unwrap();
    let g = genesis();
    let store = open(dir.path());
    create(&store, &g);
    let append = TestWriter::new(1, &g).append(
        vec![logkeeper_testkit::sealed_fixture(false, b"checkpointed")],
        Lsn(0),
    );
    assert!(matches!(step(&store, append), SegReply::Accepted { .. }));
    drop(store);

    let mut state = Published {
        segments: Segments::new(settings().identity, 1_000, 16),
        advances: AdvanceFeed::memory(),
    };
    let mut wal = Wal::open(dir.path(), &mut state).unwrap();
    wal.rotate().unwrap();
    Checkpoint {
        cut: 1,
        floor: state.segments.genesis_floor(),
        slots: vec![(g.id(), state.segments.slot(g.id()).cloned())],
        advance_generation: state.advances.generation(),
        advances: state.advances.snapshot_dirty(),
    }
    .save(dir.path())
    .unwrap();
    remove_covered(dir.path(), 0, 1).unwrap();
    drop(wal);

    let path = std::fs::read_dir(dir.path().join("advances"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut bytes = std::fs::read(&path).unwrap();
    // Leave the header and index frames intact and break a payload frame CRC.
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(path, bytes).unwrap();
    let store = open(dir.path());
    assert!(local_advances(&store, None, 0).is_ok());
    assert_eq!(
        local_advances(&store, None, 32),
        Err(LocalReadError::Unavailable)
    );
}

#[test]
fn owner_wal_replays_positions_watermarks_and_replicated_checkpoints() {
    let dir = tempfile::tempdir().unwrap();
    let segment_dir = dir.path().join("segments");
    let store = open(&segment_dir);
    let g = genesis();
    create(&store, &g);
    let mut writer = TestWriter::new(1, &g);
    for _ in 0..2 {
        let request = writer.append(
            vec![logkeeper_testkit::sealed_fixture(false, b"owner")],
            Lsn(0),
        );
        assert!(matches!(step(&store, request), SegReply::Accepted { .. }));
    }
    let stream = outbox_stream();
    let SourcePage::Entries { entries, next } = store.source_advances(&stream, None, 2).unwrap()
    else {
        panic!("source WAL has two durable assignments");
    };
    let source = next.source;
    let mut entries = entries.into_iter();
    let first = entries.next().unwrap();
    let last = entries.next().unwrap();

    let a_path = dir.path().join("owner-a");
    let b_path = dir.path().join("owner-b");
    let mut a = OwnerJournal::open(&a_path, stream.clone(), KeeperId(1)).unwrap();
    let mut b = OwnerJournal::open(&b_path, stream.clone(), KeeperId(2)).unwrap();
    assert!(a.begin_backfill(source, 0, 0).unwrap());
    assert!(b.begin_backfill(source, 0, 2).unwrap());
    assert!(
        b.replicate_checkpoint(a.checkpoint(WALL_US).unwrap(), WALL_US)
            .unwrap()
    );
    assert_eq!(a.ingest(first.clone()).unwrap(), Ok(1));
    let checkpoint = a.checkpoint(WALL_US).unwrap();
    assert!(b.replicate_checkpoint(checkpoint.clone(), WALL_US).unwrap());
    assert_eq!(a.ingest(last.clone()).unwrap(), Ok(2));
    assert_eq!(b.ingest(first).unwrap(), Ok(1));
    assert_eq!(b.ingest(last.clone()).unwrap(), Ok(2));
    assert!(b.watermark(source, 2, WALL_US + 1, 1).unwrap());
    drop((a, b));

    let mut a = OwnerJournal::open(&a_path, stream.clone(), KeeperId(1)).unwrap();
    let mut b = OwnerJournal::open(&b_path, stream.clone(), KeeperId(2)).unwrap();
    let resumed = a
        .page(Some(&checkpoint.position), &stream.range, 1)
        .unwrap();
    assert_eq!(resumed.entries[0].seq, 2);
    assert_eq!(resumed.entries[0].advance, last);
    assert_eq!(b.ingest(last.clone()).unwrap(), Ok(2));
    let translated = b
        .page(Some(&checkpoint.position), &stream.range, 1)
        .unwrap();
    assert_eq!(translated.entries[0].advance, last);
    assert_eq!(translated.next.owner, KeeperId(2));
    assert_eq!(translated.next.seq, 2);
    assert_eq!(translated.complete_through, Some(WALL_US + 1));

    let second = a.checkpoint(WALL_US + 1_000_000).unwrap();
    assert_eq!(second.previous, Some(1));
    assert!(b.replicate_checkpoint(second.clone(), WALL_US).unwrap());
    let tail = b.page(Some(&second.position), &stream.range, 1).unwrap();
    assert!(tail.entries.is_empty());
    assert_eq!(tail.next, translated.next);

    assert!(a.prune(WALL_US + 60_000_000).unwrap());
    drop(a);
    let mut a = OwnerJournal::open(&a_path, stream.clone(), KeeperId(1)).unwrap();
    let Err(OwnerReadError::CursorExpired { floor }) =
        a.page(Some(&checkpoint.position), &stream.range, 1)
    else {
        panic!("reopen preserves the reclaimed owner's floor");
    };
    assert_eq!(floor, second.position);
    assert!(!a.prune(WALL_US + 60_000_001).unwrap());
    let request = writer.append(
        vec![logkeeper_testkit::sealed_fixture(false, b"owner")],
        Lsn(0),
    );
    assert!(matches!(step(&store, request), SegReply::Accepted { .. }));
    let SourcePage::Entries { mut entries, .. } =
        store.source_advances(&stream, Some(&next), 1).unwrap()
    else {
        panic!("source WAL has another durable assignment");
    };
    let entry = entries.remove(0);
    assert_eq!(a.ingest(entry).unwrap(), Ok(3));
    assert_eq!(
        a.page(Some(&floor), &stream.range, 1).unwrap().entries[0].seq,
        3
    );
}

#[test]
fn expiry_fences_new_sequences_without_blocking_append_or_numbered_replay() {
    let directory = tempfile::tempdir().unwrap();
    let now = Arc::new(AtomicI64::new(WALL_US));
    let for_clock = Arc::clone(&now);
    let store = SegmentStore::open_with_clock(
        directory.path(),
        settings(),
        Arc::new(move || for_clock.load(Ordering::SeqCst)),
    )
    .unwrap();
    let stream = outbox_stream();
    let raw = store.outbox_origin(&stream.scope).unwrap();
    let lease = KeeperLease {
        member: SourceIncarnation {
            keeper: raw.source,
            incarnation: 1,
        },
        store_generation: raw.incarnation,
        renewed_ms: (WALL_US / 1_000) as u64,
        ttl_ms: 10_000,
        drift_ms: 10,
        endpoint_digest: logkeeper_contract::root_digest(b"127.0.0.1:5448"),
    };
    store
        .install_source_lease(stream.scope.clone(), lease.clone())
        .unwrap();
    let genesis = genesis();
    create(&store, &genesis);
    let mut writer = TestWriter::new(1, &genesis);
    let append = |writer: &mut TestWriter| {
        assert!(matches!(
            step(
                &store,
                writer.append(
                    vec![logkeeper_testkit::sealed_fixture(false, b"lease")],
                    Lsn(0)
                )
            ),
            SegReply::Accepted { .. }
        ));
    };
    append(&mut writer);
    let SourcePage::Entries { next: first, .. } = store.source_advances(&stream, None, 1).unwrap()
    else {
        panic!("first source entry")
    };
    let cut = store.sample_source_cut(&stream.scope).unwrap();
    append(&mut writer);
    now.store(WALL_US + 9_990_000, Ordering::SeqCst);
    assert!(matches!(
        store.source_advances(&stream, Some(&first), 1),
        Err(super::AdvanceStoreError::Busy(_))
    ));
    now.store(WALL_US + 1_000, Ordering::SeqCst);
    assert!(matches!(
        store.sample_source_cut(&stream.scope),
        Err(super::AdvanceStoreError::Busy(_))
    ));
    assert_eq!(
        store
            .prepare_source_backfill(&stream, &cut)
            .unwrap()
            .unwrap()
            .watermark
            .through,
        first
    );
    let origin = SourcePosition {
        sequence: 0,
        ..first.clone()
    };
    assert!(
        matches!(store.source_advances(&stream, Some(&origin), 1).unwrap(), SourcePage::Entries { entries, next }
        if next == first && entries.len() == 1)
    );
    let next_lease = KeeperLease {
        member: SourceIncarnation {
            incarnation: 2,
            ..lease.member
        },
        renewed_ms: (WALL_US / 1_000 + 1) as u64,
        ..lease
    };
    store
        .install_source_lease(stream.scope.clone(), next_lease.clone())
        .unwrap();
    let SourcePage::Entries { next, .. } = store.source_advances(&stream, None, 1).unwrap() else {
        panic!("fresh source numbering")
    };
    assert_eq!((next.source, next.sequence), (next_lease.member, 1));
    store.fence_source_lease(&stream.scope, next_lease.member);
    assert!(matches!(
        store.install_source_lease(stream.scope.clone(), next_lease),
        Err(super::AdvanceStoreError::Busy(_))
    ));
    assert!(matches!(
        store.source_advances(&stream, Some(&next), 1),
        Err(super::AdvanceStoreError::Busy(_))
    ));
}

#[test]
fn a_new_owner_waits_for_current_watermarks_and_accepts_a_prior_owners_relay() {
    use logkeeper_contract::{OwnerCheckpoint, OwnerCursor};

    let directory = tempfile::tempdir().unwrap();
    let scope = caller().scope;
    let stream = outbox_stream();
    let source = SourceIncarnation {
        keeper: KeeperId(1),
        incarnation: 1,
    };
    let added = SourceIncarnation {
        keeper: KeeperId(2),
        incarnation: 2,
    };
    let store = SegmentStore::open_with_clock(
        directory.path(),
        StoreSettings::new(
            KeeperIdentity::unsigned(
                added.keeper,
                Zone::new("b").unwrap(),
                Some(scope.cell.clone()),
            ),
            1_000,
        ),
        Arc::new(|| WALL_US),
    )
    .unwrap();
    let before = ViewSnapshot {
        transitions: Vec::new(),
        members: vec![source],
        ranges: vec![logkeeper_proto::RangeId {
            birth: stream.birth,
            bounds: stream.range.clone(),
        }],
    };
    let current = ViewSnapshot {
        members: vec![source, added],
        ..before.clone()
    };
    store.install_owner_view(scope.clone(), 1, &before);
    store.install_owner_view(scope.clone(), 2, &current);
    let send = |peer: SourceIncarnation, mutation| {
        let caller = Caller {
            node: NodeId(peer.keeper.0),
            key: [1; 32],
            scope: Scope {
                pool: PoolId::new(PoolId::KEEPERS).unwrap(),
                ..scope.clone()
            },
            domain: None,
        };
        store
            .step(
                &caller,
                SegRequest::Owner(OwnerRequest::Apply {
                    stream: stream.clone(),
                    epoch: 2,
                    mutation,
                }),
            )
            .unwrap()
    };
    let old = OwnerCursor {
        stream: stream.clone(),
        owner: source.keeper,
        generation: 14,
        seq: 1,
    };
    let read = |view| {
        store
            .step(
                &caller(),
                SegRequest::Owner(OwnerRequest::Read {
                    delivered: None,
                    stream: stream.clone(),
                    interval: stream.range.clone(),
                    cursor: Some(old.clone()),
                    epoch: view,
                    limit: 1,
                }),
            )
            .unwrap()
    };
    let busy = SegReply::Refused(SegRefusal::Busy);
    assert_eq!(read(1), busy);
    for (member, at_us) in [(source, 11), (added, 7)] {
        assert_eq!(read(2), busy);
        assert_eq!(
            send(
                member,
                OwnerMutation::Backfill {
                    source: member,
                    floor: 0,
                    through: 0
                }
            ),
            SegReply::Owner(OwnerReply::Applied { seq: 0 })
        );
        assert_eq!(
            send(
                member,
                OwnerMutation::Watermark {
                    source: member,
                    through: 0,
                    at_us
                }
            ),
            SegReply::Owner(OwnerReply::Applied { seq: 0 })
        );
    }
    assert_eq!(
        read(2),
        busy,
        "all members are ready, but the issuing checkpoint has not arrived"
    );
    let handoff = OwnerMutation::Relay {
        predecessor: 1,
        checkpoint: OwnerCheckpoint {
            position: old.clone(),
            previous: None,
            changes: Default::default(),
        },
        retired_before: None,
    };
    assert_eq!(send(added, handoff.clone()), busy);
    assert_eq!(
        send(source, handoff),
        SegReply::Owner(OwnerReply::Applied { seq: 1 })
    );
    let SegReply::Owner(OwnerReply::Page(ready)) = read(2) else {
        panic!("backfilled owner")
    };
    assert!(ready.entries.is_empty());
    assert_eq!(ready.complete_through, Some(7));
    assert_eq!(ready.next.owner, added.keeper);
}

#[test]
fn source_boundaries_partition_split_and_merge_across_reopen() {
    use logkeeper_contract::{FeedKey, RangeTransition};

    let dir = tempfile::tempdir().unwrap();
    let parent = outbox_stream();
    let split_key = FeedKey::new(vec![b'm']).unwrap();
    let left = AdvanceStream {
        birth: 2,
        range: FeedKeyRange {
            start: parent.range.start.clone(),
            end: Some(split_key.clone()),
        },
        ..parent.clone()
    };
    let right = AdvanceStream {
        birth: 2,
        range: FeedKeyRange {
            start: split_key,
            end: None,
        },
        ..parent.clone()
    };
    let merged = AdvanceStream {
        birth: 3,
        ..parent.clone()
    };
    let split = RangeTransition {
        scope: parent.scope.clone(),
        view: 2,
        predecessors: vec![parent.clone()],
        successors: vec![left.clone(), right.clone()],
    };
    let merge = RangeTransition {
        scope: parent.scope.clone(),
        view: 3,
        predecessors: vec![left.clone(), right.clone()],
        successors: vec![merged.clone()],
    };
    let g = genesis();
    let active = if left.range.contains(&g.feed_key) {
        &left
    } else {
        &right
    };
    let inactive = if active == &left { &right } else { &left };
    let mut writer = TestWriter::new(1, &g);
    let store = open(dir.path());
    create(&store, &g);
    let append = |store: &SegmentStore, writer: &mut TestWriter| {
        let request = writer.append(
            vec![logkeeper_testkit::sealed_fixture(false, b"range")],
            Lsn(0),
        );
        assert!(matches!(step(store, request), SegReply::Accepted { .. }));
    };
    append(&store, &mut writer);
    let source = store.source_identity(&parent.scope).unwrap();
    store.apply_source_transition(&split, source).unwrap();
    append(&store, &mut writer);
    let cut = store.sample_source_cut(&parent.scope).unwrap();
    let before = store
        .prepare_source_backfill(&parent, &cut)
        .unwrap()
        .unwrap();
    assert_eq!(before.watermark.through.sequence, 1);
    assert_eq!(before.marker.as_ref().unwrap().sequence, 2);
    assert_eq!(before.marker.as_ref().unwrap().view, 2);
    assert!(matches!(store.source_advances(active, None, 2).unwrap(),
        SourcePage::Entries { entries, next } if next.sequence == 1 && entries[0].evidence.seal.last == Lsn(2)));
    drop(store);

    let store = open(dir.path());
    store.apply_source_transition(&split, source).unwrap();
    assert_eq!(
        store
            .prepare_source_backfill(&parent, &cut)
            .unwrap()
            .unwrap(),
        before
    );
    store.apply_source_transition(&merge, source).unwrap();
    append(&store, &mut writer);
    let cut = store.sample_source_cut(&parent.scope).unwrap();
    for (stream, seq) in [(active, 2), (inactive, 1)] {
        let boundary = store
            .prepare_source_backfill(stream, &cut)
            .unwrap()
            .unwrap()
            .marker
            .unwrap();
        assert_eq!((boundary.view, boundary.sequence), (3, seq));
    }
    assert!(matches!(store.source_advances(&merged, None, 2).unwrap(),
        SourcePage::Entries { entries, next } if next.sequence == 1 && entries[0].evidence.seal.last == Lsn(3)));
}

#[test]
fn a_departed_predecessor_owner_accepts_catchup_within_grace() {
    let directory = tempfile::tempdir().unwrap();
    let scope = caller().scope;
    let stream = outbox_stream();
    let departed = SourceIncarnation {
        keeper: KeeperId(1),
        incarnation: 1,
    };
    let successor = SourceIncarnation {
        keeper: KeeperId(2),
        incarnation: 2,
    };
    let now = Arc::new(AtomicI64::new(WALL_US));
    let clock = Arc::clone(&now);
    let store = SegmentStore::open_with_clock(
        directory.path(),
        StoreSettings::new(
            KeeperIdentity::unsigned(
                departed.keeper,
                Zone::new("a").unwrap(),
                Some(scope.cell.clone()),
            ),
            1_000,
        ),
        Arc::new(move || clock.load(Ordering::SeqCst)),
    )
    .unwrap();
    let range = logkeeper_proto::RangeId {
        birth: stream.birth,
        bounds: stream.range.clone(),
    };
    let before = ViewSnapshot {
        transitions: Vec::new(),
        members: vec![departed],
        ranges: vec![range.clone()],
    };
    let after = ViewSnapshot {
        transitions: Vec::new(),
        members: vec![successor],
        ranges: vec![range],
    };
    store.install_owner_view(scope.clone(), 1, &before);
    store.install_owner_view(scope.clone(), 2, &after);

    let owner_caller = Caller {
        node: NodeId(successor.keeper.0),
        key: [2; 32],
        scope: Scope {
            pool: PoolId::new(PoolId::KEEPERS).unwrap(),
            ..scope.clone()
        },
        domain: None,
    };
    let catchup = |generation| {
        SegRequest::Owner(OwnerRequest::Apply {
            stream: stream.clone(),
            epoch: 2,
            mutation: OwnerMutation::Catchup { generation },
        })
    };
    for generation in [99, 7] {
        assert_eq!(
            store.step(&owner_caller, catchup(generation)).unwrap(),
            SegReply::Owner(OwnerReply::Applied { seq: 0 })
        );
    }
    assert_eq!(
        store.take_owner_catchups(4),
        vec![OwnerCatchup::Deliver {
            stream: stream.clone(),
            view: 2,
            owner: successor.keeper,
            generation: 7
        }],
    );

    // Once the predecessor view grace window elapses, Catchup is refused.
    now.store(WALL_US + 60_000_000, Ordering::SeqCst);
    assert_eq!(
        store.step(&owner_caller, catchup(7)).unwrap(),
        SegReply::Refused(SegRefusal::Busy)
    );
    assert!(store.take_owner_catchups(4).is_empty());
}
