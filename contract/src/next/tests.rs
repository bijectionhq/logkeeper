use super::*;
use crate::test_support::{Scratch, block_on};
use std::io::Write;

fn identity() -> KeyDigest {
    [1; 32]
}

fn scope() -> Scope {
    Scope {
        cell: CellId::new("cell").unwrap(),
        pool: PoolId::new("pool").unwrap(),
    }
}

fn node() -> Principal {
    Principal::node(identity(), NodeId(1), scope())
}

fn reading() -> Principal {
    Principal::node(identity(), NodeId(1), reader_scope())
}

fn reader_scope() -> Scope {
    Scope {
        cell: CellId::new("cell").unwrap(),
        pool: PoolId::new("readers").unwrap(),
    }
}

fn genesis_with(limits: Limits) -> Genesis {
    Genesis::new(
        JournalId(1),
        GenesisSpec {
            nonce: 1,
            writer_scope: scope(),
            reader_scope: reader_scope(),
            quota_bytes: limits.quota_bytes,
            quiet_ms: crate::spec::REFERENCE_QUIET_MS,
            config: StreamConfig::default(),
            max_record_bytes: limits.max_record_bytes as u32,
            max_batch_bytes: limits.max_append_bytes as u32,
            durability: Durability::Quorum,
            fork: None,
        },
    )
}

fn genesis() -> Genesis {
    genesis_with(Limits {
        max_record_bytes: 1 << 10,
        max_append_bytes: 1 << 16,
        quota_bytes: 1 << 20,
    })
}

fn forked(cap: Option<i64>, at: u64) -> Genesis {
    let base = genesis();
    let mut spec = base.spec().clone();
    spec.fork = Some(ForkBasis {
        parent: StreamId(7),
        at: Lsn(at),
        image: [3; 32],
        cap,
    });
    Genesis::new(base.journal(), spec)
}

/// The fork cap is in the root bytes after the image (u8 0, or 1 then the
/// i64 big-endian two's complement), so it is part of the log id; any value
/// is well formed, with any `at`.
#[test]
fn fork_cap_is_in_the_log_id_and_only_its_shape_is_checked() {
    let uncapped = forked(None, 1);
    let bytes = uncapped.bytes();
    assert!(bytes.starts_with(b"logkeeper/log-genesis/v4\0"));
    assert_eq!(&bytes[bytes.len() - 33..], &[[3u8; 32].as_slice(), &[0]].concat()[..]);
    let negative = forked(Some(-2), 1);
    let bytes = negative.bytes();
    assert_eq!(
        &bytes[bytes.len() - 9..],
        &[1, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe]
    );
    let mut ids = std::collections::HashSet::new();
    for cap in [None, Some(0), Some(-2), Some(i64::MIN), Some(i64::MAX)] {
        for at in [1, u64::MAX] {
            let genesis = forked(cap, at);
            assert!(fork_well_formed(&genesis.spec().fork));
            assert_eq!(Genesis::decode(&genesis.bytes()), Some(genesis.clone()));
            assert!(ids.insert(genesis.stream_id()));
        }
    }
    assert_eq!(Genesis::decode(&[&negative.bytes()[..], &[0]].concat()), None);
    let mut bad = negative.bytes();
    let flag = bad.len() - 9;
    bad[flag] = 2;
    assert_eq!(Genesis::decode(&bad), None);
}

#[test]
fn view_reports_the_fork_cap() {
    block_on(async {
        let journal = MemoryJournal::default();
        let writer = journal.handle(node());
        let genesis = forked(Some(-1_700_000_000_000_000), 4);
        let stream = writer.create(genesis.clone()).await.unwrap();
        let view = writer.head(stream, Mode::Acknowledged).await.unwrap();
        assert_eq!(view.fork, genesis.spec().fork);
        assert_eq!(view.fork.unwrap().cap, Some(-1_700_000_000_000_000));
    });
}

#[test]
fn same_identity_opens_an_independent_session() {
    block_on(async {
        let journal = MemoryJournal::default();
        let writer = journal.handle(node());
        let restart = journal.handle(node());
        let reader = journal.handle(reading());
        let stream = writer.create(genesis()).await.unwrap();
        assert_eq!(
            writer
                .claim(stream, Epoch(1), Tenure::Writer)
                .await,
            Ok(Lsn(0))
        );
        assert_eq!(
            writer
                .claim(stream, Epoch(1), Tenure::Writer)
                .await,
            Ok(Lsn(0))
        );
        assert_eq!(
            restart
                .claim(stream, Epoch(1), Tenure::Writer)
                .await,
            Err(JournalError::Fenced {
                current: Epoch(1),
                tenure: Tenure::Writer
            })
        );
        assert_eq!(
            reader
                .claim(stream, Epoch(2), Tenure::Writer)
                .await,
            Err(JournalError::Unauthorized)
        );
        assert!(writer.head(stream, Mode::Linearizable).await.unwrap().mine);
        assert!(!restart.head(stream, Mode::Linearizable).await.unwrap().mine);
        assert!(!writer.head(stream, Mode::Acknowledged).await.unwrap().mine);
    });
}

#[test]
fn persisted_deltas_recover_the_floor_records_and_end_under_a_fresh_session() {
    let dir = Scratch::new();
    let path = dir.path().join("next");
    let limits = Limits {
        max_record_bytes: 10,
        max_append_bytes: 2,
        quota_bytes: 20,
    };
    let genesis = || genesis_with(limits);
    let stream = genesis().stream_id();
    block_on(async {
        let journal = FileJournal::open(&path).unwrap();
        let writer = journal.handle(node());
        assert_eq!(writer.create(genesis()).await, Ok(stream));
        assert_eq!(
            writer
                .claim(stream, Epoch(1), Tenure::Writer)
                .await,
            Ok(Lsn(0))
        );
        let record = Record::plain(&b"long"[..]);
        assert_eq!(
            writer
                .append(stream, Epoch(1), Lsn(1), vec![record.clone()])
                .await,
            Ok(Lsn(1))
        );
        assert_eq!(
            writer.append(stream, Epoch(1), Lsn(2), vec![record]).await,
            Ok(Lsn(2))
        );
        assert_eq!(writer.trim(stream, Epoch(1), Lsn(1)).await, Ok(()));
        assert_eq!(writer.end(stream, Epoch(1), Lsn(2), false).await, Ok(()));
        assert_eq!(writer.end(stream, Epoch(1), Lsn(2), false).await, Ok(()));
        assert!(FileJournal::open(&path).is_err());
    });

    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"incomplete frame")
        .unwrap();

    block_on(async {
        let journal = FileJournal::open(&path).unwrap();
        let restart = journal.handle(node());
        assert_eq!(
            restart.claim(stream, Epoch(2), Tenure::Writer).await,
            Err(JournalError::Ended { size: Lsn(2) })
        );
        let view = restart.head(stream, Mode::Linearizable).await.unwrap();
        assert_eq!(view.floor, Lsn(2));
        assert_eq!(view.retained_bytes, Some(4));
        assert!(view.ended);
        assert_eq!(
            restart.read(stream, Lsn(1), 10, Duration::ZERO).await,
            Err(JournalError::Trimmed { floor: Lsn(2) })
        );
        let page = restart
            .read(stream, Lsn(2), 10, Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(page.records, vec![(Lsn(2), Bytes::from_static(b"long"))]);
        assert!(page.ended);
        assert_eq!(
            restart.create(genesis()).await,
            Err(JournalError::Ended { size: Lsn(2) })
        );
    });
}

#[test]
fn end_releases_a_waiting_reader_and_disables_new_waits() {
    block_on(async {
        let journal = MemoryJournal::default();
        let writer = journal.handle(node());
        let reader = journal.reader(reading());
        let stream = writer.create(genesis()).await.unwrap();
        writer
            .claim(stream, Epoch(1), Tenure::Writer)
            .await
            .unwrap();
        let before = tokio::time::Instant::now();
        let mut read = reader.read(stream, Lsn(1), 10, Duration::from_secs(30));
        std::future::poll_fn(|cx| {
            assert!(read.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        writer.end(stream, Epoch(1), Lsn(0), false).await.unwrap();
        assert!(read.await.unwrap().ended);
        assert!(
            reader
                .read(stream, Lsn(1), 10, Duration::from_secs(30))
                .await
                .unwrap()
                .ended
        );
        assert_eq!(before.elapsed(), Duration::ZERO);
    });
}

#[test]
fn a_competing_claim_waits_for_quiet_unless_released() {
    let quiet_ms = crate::spec::REFERENCE_QUIET_MS;
    block_on(async move {
        let journal = MemoryJournal::default();
        let writer = journal.handle(node());
        let next = journal.handle(Principal::node([2; 32], NodeId(2), scope()));
        let stream = writer.create(genesis()).await.unwrap();
        let active = Err(JournalError::Active { quiet_ms });
        assert_eq!(writer.claim(stream, Epoch(1), Tenure::Writer).await, Ok(Lsn(0)));
        assert_eq!(
            writer
                .append(stream, Epoch(1), Lsn(1), vec![Record::plain(&b"x"[..])])
                .await,
            Ok(Lsn(1))
        );
        assert_eq!(next.claim(stream, Epoch(2), Tenure::Writer).await, active);
        assert_eq!(writer.claim(stream, Epoch(1), Tenure::Writer).await, Ok(Lsn(1)));
        assert!(
            writer.head(stream, Mode::Linearizable).await.unwrap().mine,
            "an Active refusal cannot fence the holder"
        );
        tokio::time::advance(Duration::from_millis(quiet_ms - 1)).await;
        assert_eq!(next.claim(stream, Epoch(2), Tenure::Writer).await, active);
        tokio::time::advance(Duration::from_millis(1)).await;
        assert_eq!(next.claim(stream, Epoch(2), Tenure::Writer).await, Ok(Lsn(1)));

        // A release admits its addressee at once.
        assert_eq!(next.release(stream, Epoch(2), Some(NodeId(1))).await, Ok(()));
        assert_eq!(writer.claim(stream, Epoch(3), Tenure::Writer).await, Ok(Lsn(1)));
    });
}

#[test]
fn unknown_batch_effects_stop_at_the_first_refused_record() {
    use crate::spec::{self, Holder, Mut, Session, Stream};

    let limits = Limits {
        max_record_bytes: 8,
        max_append_bytes: 8,
        quota_bytes: 3,
    };
    let caller = Session {
        proposal: 1,
        key: identity(),
        node: NodeId(1),
        scope: scope(),
        steward: false,
    };
    let mut stream = Stream::Absent;
    assert!(spec::apply(
        &mut stream,
        spec::Delta::Created(genesis_with(limits))
    ));
    assert!(spec::apply(
        &mut stream,
        spec::Delta::Claimed(Epoch(1), Holder::Session(1), identity(), NodeId(1)),
    ));
    let bytes = Record::plain(&b"ab"[..]);
    let batch = Mut::Append(Epoch(1), Lsn(1), vec![bytes.clone(), bytes.clone()]);
    let decision = spec::decide(&stream, &caller, &batch);
    assert_eq!(decision.refusals, vec![JournalError::Full]);
    assert!(decision.success.is_none());

    let effects = spec::effects(&stream, &caller, &batch);
    assert_eq!(
        effects,
        vec![spec::Delta::Appended(Lsn(1), vec![(Epoch(1), bytes)])],
    );
    let [prefix]: [spec::Delta; 1] = effects.try_into().unwrap();
    assert!(spec::apply(&mut stream, prefix));
    assert_eq!(
        spec::view(&stream, &caller).unwrap().retained_bytes,
        Some(2),
    );
}
