use super::*;
use crate::test_support::{Scratch, block_on};
use std::io::Write;

fn identity() -> Identity {
    Identity::from_static("urn:logkeeper:writer:1")
}

fn genesis() -> Genesis {
    Genesis::new(Bytes::from_static(b"next contract"))
}

#[test]
fn same_identity_opens_an_independent_session() {
    block_on(async {
        let journal = MemoryJournal::default();
        let writer = journal.handle(identity());
        let restart = journal.handle(identity());
        let reader = journal.handle_without_write(identity());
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
    let stream = genesis().stream_id();
    block_on(async {
        let journal = FileJournal::open(&path, limits).unwrap();
        let writer = journal.handle(identity());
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
        assert!(FileJournal::open(&path, limits).is_err());
    });

    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"incomplete frame")
        .unwrap();

    block_on(async {
        let journal = FileJournal::open(&path, limits).unwrap();
        let restart = journal.handle(identity());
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
        let writer = journal.handle(identity());
        let reader = journal.reader(identity());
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
    block_on(async {
        let journal = MemoryJournal::default();
        let writer = journal.handle(identity());
        let next = journal.handle(identity());
        let stream = writer.create(genesis()).await.unwrap();
        let quiet_ms = 20_000;
        let quiet = Guard::Quiet { ms: quiet_ms };
        assert_eq!(writer.seal(stream, Epoch(1), quiet).await, Ok(Lsn(0)));
        assert_eq!(
            writer
                .append(stream, Epoch(1), Lsn(1), vec![Bytes::from_static(b"x")])
                .await,
            Ok(Lsn(1))
        );
        assert_eq!(
            next.seal(stream, Epoch(2), quiet).await,
            Err(JournalError::Unavailable)
        );
        assert_eq!(writer.seal(stream, Epoch(1), quiet).await, Ok(Lsn(1)));
        assert!(
            writer.head(stream, Mode::Linearizable).await.unwrap().mine,
            "a quiet refusal cannot fence the holder"
        );
        tokio::time::advance(Duration::from_millis(quiet_ms - 1)).await;
        assert_eq!(
            next.seal(stream, Epoch(2), quiet).await,
            Err(JournalError::Unavailable)
        );
        tokio::time::advance(Duration::from_millis(1)).await;
        assert_eq!(next.seal(stream, Epoch(2), quiet).await, Ok(Lsn(1)));
    });
}
