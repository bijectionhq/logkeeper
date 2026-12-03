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
            max_record_bytes: limits.max_record_bytes as u32,
            max_batch_bytes: limits.max_append_bytes as u32,
            durability: Durability::Quorum,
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

#[test]
fn same_identity_opens_an_independent_session() {
    block_on(async {
        let journal = MemoryJournal::default();
        let writer = journal.handle(identity(), scope());
        let restart = journal.handle(identity(), scope());
        let reader = journal.handle(identity(), reader_scope());
        let stream = writer.create(genesis()).await.unwrap();
        assert_eq!(
            writer
                .seal(stream, Epoch(1), crate::next::Guard::None)
                .await,
            Ok(Lsn(0))
        );
        assert_eq!(
            writer
                .seal(stream, Epoch(1), crate::next::Guard::None)
                .await,
            Ok(Lsn(0))
        );
        assert_eq!(
            restart
                .seal(stream, Epoch(1), crate::next::Guard::None)
                .await,
            Err(JournalError::Fenced {
                current: Epoch(1),
                tenure: Tenure::Writer
            })
        );
        assert_eq!(
            reader
                .seal(stream, Epoch(2), crate::next::Guard::None)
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
        let writer = journal.handle(identity(), scope());
        assert_eq!(writer.create(genesis()).await, Ok(stream));
        assert_eq!(
            writer
                .seal(stream, Epoch(1), crate::next::Guard::None)
                .await,
            Ok(Lsn(0))
        );
        let record = Bytes::from_static(b"long");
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
        assert_eq!(writer.end(stream, Epoch(1), Lsn(2)).await, Ok(()));
        assert_eq!(writer.end(stream, Epoch(1), Lsn(2)).await, Ok(()));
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
        let restart = journal.handle(identity(), scope());
        assert_eq!(
            restart
                .seal(stream, Epoch(1), crate::next::Guard::None)
                .await,
            Err(JournalError::Fenced {
                current: Epoch(1),
                tenure: Tenure::Writer
            })
        );
        assert_eq!(
            restart
                .seal(stream, Epoch(2), crate::next::Guard::None)
                .await,
            Ok(Lsn(2))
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
        assert_eq!(restart.trim(stream, Epoch(2), Lsn(2)).await, Ok(()));
    });
}

#[test]
fn end_releases_a_waiting_reader_and_disables_new_waits() {
    block_on(async {
        let journal = MemoryJournal::default();
        let writer = journal.handle(identity(), scope());
        let reader = journal.reader(identity(), reader_scope());
        let stream = writer.create(genesis()).await.unwrap();
        writer
            .seal(stream, Epoch(1), crate::next::Guard::None)
            .await
            .unwrap();
        let before = tokio::time::Instant::now();
        let mut read = reader.read(stream, Lsn(1), 10, Duration::from_secs(30));
        std::future::poll_fn(|cx| {
            assert!(read.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        writer.end(stream, Epoch(1), Lsn(0)).await.unwrap();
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
fn guarded_writer_waits_for_recent_activity() {
    for (requested_ms, admitted_ms) in [(1_000, 1_000), (20_000, crate::spec::REFERENCE_QUIET_MS)] {
        block_on(async move {
            let journal = MemoryJournal::default();
            let writer = journal.handle(identity(), scope());
            let next = journal.handle(identity(), scope());
            let stream = writer.create(genesis()).await.unwrap();
            let quiet = Guard::Quiet { ms: requested_ms };
            let active = Err(JournalError::Active {
                quiet_ms: requested_ms,
            });
            assert_eq!(writer.seal(stream, Epoch(1), quiet).await, Ok(Lsn(0)));
            assert_eq!(
                writer
                    .append(stream, Epoch(1), Lsn(1), vec![Bytes::from_static(b"x")])
                    .await,
                Ok(Lsn(1))
            );
            assert_eq!(next.seal(stream, Epoch(2), quiet).await, active);
            assert_eq!(writer.seal(stream, Epoch(1), quiet).await, Ok(Lsn(1)));
            assert!(
                writer.head(stream, Mode::Linearizable).await.unwrap().mine,
                "a quiet refusal cannot fence the holder"
            );
            tokio::time::advance(Duration::from_millis(admitted_ms - 1)).await;
            assert_eq!(next.seal(stream, Epoch(2), quiet).await, active);
            tokio::time::advance(Duration::from_millis(1)).await;
            assert_eq!(next.seal(stream, Epoch(2), quiet).await, Ok(Lsn(1)));
        });
    }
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
        scope: scope(),
    };
    let mut stream = Stream::Absent;
    assert!(spec::apply(
        &mut stream,
        spec::Delta::Created(genesis_with(limits))
    ));
    assert!(spec::apply(
        &mut stream,
        spec::Delta::Sealed(Epoch(1), Holder::Session(1), identity()),
    ));
    let bytes = Bytes::from_static(b"ab");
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
